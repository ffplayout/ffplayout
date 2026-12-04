use std::ops::Range;

use anyhow::Result;
use ffmpeg_next::{ChannelLayout, Rational, frame};

#[cfg(ffplayout_decklink)]
mod decklink;
#[cfg(feature = "ndi-output")]
mod ndi;

#[cfg(ffplayout_decklink)]
pub use decklink::decklink_devices;

#[cfg(not(ffplayout_decklink))]
pub fn decklink_devices() -> Result<Vec<(String, String)>> {
    anyhow::bail!("DeckLink is unavailable in this build")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceBackend {
    Ndi,
    DeckLink,
}

impl DeviceBackend {
    pub const fn is_available(self) -> bool {
        match self {
            Self::Ndi => cfg!(feature = "ndi-output"),
            Self::DeckLink => cfg!(ffplayout_decklink),
        }
    }
}

#[derive(Clone, Copy)]
pub struct ProgramFormat {
    pub fps: u32,
    pub sample_rate: u32,
    pub video_time_base: Rational,
    pub audio_time_base: Rational,
    pub audio_layout: ChannelLayout,
}

pub struct Device(Backend);

enum Backend {
    #[cfg(ffplayout_decklink)]
    DeckLink(Box<decklink::DeckLinkOutput>),
    #[cfg(feature = "ndi-output")]
    Ndi(Box<ndi::NdiOutput>),
}

impl Device {
    pub fn open(
        backend: DeviceBackend,
        identifier: &str,
        size: (u32, u32),
        program: ProgramFormat,
        check: impl Fn() -> Result<()>,
    ) -> Result<Self> {
        match backend {
            DeviceBackend::Ndi => Self::open_ndi(identifier, size, program, check),
            DeviceBackend::DeckLink => Self::open_decklink(identifier, size, program),
        }
    }

    /// Keep a compatible device open during a destination update.
    pub fn reconfigure(
        &mut self,
        _backend: DeviceBackend,
        _identifier: &str,
        _size: (u32, u32),
        _program: ProgramFormat,
    ) -> Result<bool> {
        match &mut self.0 {
            #[cfg(feature = "ndi-output")]
            Backend::Ndi(output)
                if _backend == DeviceBackend::Ndi && output.identifier() == _identifier =>
            {
                output.resize(_size)?;

                Ok(true)
            }
            #[cfg(ffplayout_decklink)]
            Backend::DeckLink(output)
                if _backend == DeviceBackend::DeckLink && output.identifier() == _identifier =>
            {
                decklink::validate_format(_size, _program)?;

                Ok(true)
            }
            _ => Ok(false),
        }
    }

    #[cfg(feature = "ndi-output")]
    fn open_ndi(
        identifier: &str,
        size: (u32, u32),
        program: ProgramFormat,
        check: impl Fn() -> Result<()>,
    ) -> Result<Self> {
        Ok(Self(Backend::Ndi(Box::new(ndi::NdiOutput::open(
            identifier, size, program, check,
        )?))))
    }

    #[cfg(not(feature = "ndi-output"))]
    fn open_ndi(
        _: &str,
        _: (u32, u32),
        _: ProgramFormat,
        _: impl Fn() -> Result<()>,
    ) -> Result<Self> {
        anyhow::bail!("NDI output requires a build with the ndi-output feature")
    }

    #[cfg(ffplayout_decklink)]
    fn open_decklink(identifier: &str, size: (u32, u32), program: ProgramFormat) -> Result<Self> {
        Ok(Self(Backend::DeckLink(Box::new(
            decklink::DeckLinkOutput::open(identifier, size, program)?,
        ))))
    }

    #[cfg(not(ffplayout_decklink))]
    fn open_decklink(_: &str, _: (u32, u32), _: ProgramFormat) -> Result<Self> {
        anyhow::bail!("DeckLink output is unavailable in this build")
    }

    pub fn set_playout_rate(&self, _rate: f64) -> Result<()> {
        #[cfg(ffplayout_decklink)]
        if matches!(self.0, Backend::DeckLink(_))
            && _rate.is_finite()
            && _rate > 0.0
            && _rate != 1.0
        {
            anyhow::bail!("DeckLink requires normal playout speed");
        }

        Ok(())
    }

    pub fn video(
        &mut self,
        _frame: &frame::Video,
        _running: impl Fn() -> Result<()>,
    ) -> Result<()> {
        match &mut self.0 {
            #[cfg(ffplayout_decklink)]
            Backend::DeckLink(output) => output.video(_frame, _running),
            #[cfg(feature = "ndi-output")]
            Backend::Ndi(output) => output.video(_frame),
            #[cfg(not(any(ffplayout_decklink, feature = "ndi-output")))]
            _ => unreachable!(),
        }
    }

    /// Stereo ranges identify the samples whose original channels are still
    /// available in the front pair of a 5.1 program frame.
    pub fn audio(
        &mut self,
        _frame: &frame::Audio,
        _stereo_ranges: impl Iterator<Item = Range<usize>> + Clone,
        _running: impl Fn() -> Result<()>,
    ) -> Result<()> {
        match &mut self.0 {
            #[cfg(ffplayout_decklink)]
            Backend::DeckLink(output) => output.audio(_frame, _stereo_ranges, _running),
            #[cfg(feature = "ndi-output")]
            Backend::Ndi(output) => output.audio(_frame, _stereo_ranges),
            #[cfg(not(any(ffplayout_decklink, feature = "ndi-output")))]
            _ => unreachable!(),
        }
    }
}

#[cfg(any(ffplayout_decklink, feature = "ndi-output"))]
fn entirely_stereo(samples: usize, ranges: impl Iterator<Item = Range<usize>>) -> bool {
    let end = ranges.fold(0, |end, range| {
        if range.start <= end {
            end.max(range.end)
        } else {
            end
        }
    });

    end == samples
}
