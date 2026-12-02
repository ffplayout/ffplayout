pub use ff_audio::{LoudnessMeterControl, LoudnessMetrics};
use ffmpeg_next::frame;

#[cfg(feature = "desktop-base")]
use crate::audio_mixer::samples::stereo_planes;
use crate::{ProgramAudioLayout, audio_mixer::samples::program_planes};

#[cfg(any(test, feature = "desktop-base"))]
pub struct LoudnessAnalyzer(ff_audio::LoudnessAnalyzer);
#[cfg(any(test, feature = "desktop-base"))]
impl LoudnessAnalyzer {
    #[cfg(test)]
    pub fn new(rate: u32) -> Result<Self, ff_audio::AnalysisError> {
        ff_audio::LoudnessAnalyzer::new(rate).map(Self)
    }

    #[cfg(feature = "desktop-base")]
    pub(crate) fn new_display_meter(rate: u32) -> Result<Self, ff_audio::AnalysisError> {
        ff_audio::LoudnessAnalyzer::new_display_meter(rate).map(Self)
    }

    #[cfg(test)]
    pub(crate) fn process_samples(&mut self, left: &[f32], right: &[f32]) -> LoudnessMetrics {
        self.0.process_samples(left, right)
    }

    #[cfg(feature = "desktop-base")]
    pub fn process_frame(&mut self, frame: &frame::Audio) -> LoudnessMetrics {
        let (left, right) = stereo_planes(frame).unwrap_or((&[], &[]));

        self.0.process_samples(left, right)
    }
}

pub(crate) struct LoudnessMeter {
    meter: ff_audio::LoudnessMeter,
    layout: ProgramAudioLayout,
}

impl LoudnessMeter {
    #[cfg(any(test, feature = "desktop-base"))]
    pub(crate) fn new(rate: u32, control: LoudnessMeterControl) -> Self {
        Self::new_for_layout(rate, control, ProgramAudioLayout::Stereo)
    }

    pub(crate) fn new_for_layout(
        rate: u32,
        control: LoudnessMeterControl,
        layout: ProgramAudioLayout,
    ) -> Self {
        Self {
            meter: ff_audio::LoudnessMeter::new_for_layout(rate, control, layout.speakers()),
            layout,
        }
    }

    pub(crate) fn process_frame(&mut self, frame: &frame::Audio) {
        match self.layout {
            ProgramAudioLayout::Mono => self.process_planar::<1>(frame),
            ProgramAudioLayout::Stereo => self.process_planar::<2>(frame),
            ProgramAudioLayout::Surround51 => self.process_planar::<6>(frame),
        }
    }

    fn process_planar<const N: usize>(&mut self, frame: &frame::Audio) {
        let planes = program_planes(frame, self.layout).unwrap_or([&[]; N]);

        self.meter.process_planar(planes);
    }
}
