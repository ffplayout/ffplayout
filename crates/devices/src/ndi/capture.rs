use std::time::Duration;

use anyhow::{Context, Result, ensure};
use ffmpeg_next::{
    ChannelLayout,
    format::{Pixel, Sample, sample::Type},
    frame,
};
use grafton_ndi::{
    Finder, FinderOptions, PixelFormat, Receiver, ReceiverColorFormat, ReceiverItemRef,
    ReceiverOptions, ScanType,
};

use crate::capture::{CapturedFrame, packed_video};

pub(crate) struct NdiCapture(Receiver);

impl NdiCapture {
    pub(crate) fn open(identifier: &str) -> Result<Self> {
        let ndi = super::open_runtime().context("loading the NDI runtime")?;
        let finder = Finder::new(&ndi, &FinderOptions::new().show_local_sources(true))?;
        let start = std::time::Instant::now();
        loop {
            let sources = finder.current_sources()?;
            if let Some(source) = sources
                .into_iter()
                .find(|source| source.name() == identifier)
            {
                let opts = ReceiverOptions::new(source)
                    .color_format(ReceiverColorFormat::UyvyBgra)
                    .allow_video_fields(false);
                return Ok(Self(Receiver::new(&ndi, &opts)?));
            }
            ensure!(
                start.elapsed() < Duration::from_secs(2),
                "NDI source {identifier:?} not found"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub(crate) fn receive(&self, timeout: Duration) -> Result<Option<CapturedFrame>> {
        match self.0.capture_any_ref(timeout)? {
            Some(ReceiverItemRef::Video(video)) => {
                let Some(timestamp) = video.timestamp() else {
                    return Ok(None);
                };
                if video.scan_type() != ScanType::Progressive {
                    return Ok(None);
                }
                let (pixel, bytes_per_pixel) = match video.pixel_format() {
                    PixelFormat::Uyvy | PixelFormat::Uyva => (Pixel::UYVY422, 2),
                    PixelFormat::Bgra | PixelFormat::Bgrx => (Pixel::BGRA, 4),
                    _ => return Ok(None),
                };
                let width = video.width();
                let height = video.height();
                let plane = video.plane(0).context("NDI video has no pixel plane")?;
                let frame = packed_video(
                    pixel,
                    width,
                    height,
                    width as usize * bytes_per_pixel,
                    plane.rows(),
                )?;
                Ok(Some(CapturedFrame::Video(timestamp.ticks() / 10, frame)))
            }
            Some(ReceiverItemRef::Audio(audio)) => {
                let Some(timestamp) = audio.timestamp() else {
                    return Ok(None);
                };
                let layout = match audio.num_channels() {
                    1 => ChannelLayout::MONO,
                    2 => ChannelLayout::STEREO,
                    6 => ChannelLayout::_5POINT1_BACK,
                    _ => return Ok(None),
                };
                let samples = audio.num_samples().try_into()?;
                let rate = audio.sample_rate();
                ensure!(
                    (8_000..=192_000).contains(&rate) && (1..=rate as usize).contains(&samples),
                    "invalid NDI audio frame"
                );
                let mut frame = frame::Audio::new(Sample::F32(Type::Planar), samples, layout);
                ensure!(
                    frame.planes() == layout.channels() as usize,
                    "could not allocate NDI audio"
                );
                frame.set_rate(rate);
                for channel in 0..audio.num_channels() as usize {
                    let source = audio
                        .channel_data(channel)
                        .context("NDI audio channel missing")?;
                    frame.plane_mut::<f32>(channel).copy_from_slice(source);
                }
                Ok(Some(CapturedFrame::Audio(timestamp.ticks() / 10, frame)))
            }
            _ => Ok(None),
        }
    }
}

pub(crate) fn discover() -> Result<Vec<(String, String)>> {
    let ndi = super::open_runtime().context("loading the NDI runtime")?;
    let finder = Finder::new(&ndi, &FinderOptions::new().show_local_sources(true))?;
    std::thread::sleep(Duration::from_millis(750));
    let mut names: Vec<_> = finder
        .current_sources()?
        .into_iter()
        .map(|source| source.name().to_owned())
        .collect();
    names.sort_unstable();
    names.dedup();

    Ok(names.into_iter().map(|name| (name.clone(), name)).collect())
}
