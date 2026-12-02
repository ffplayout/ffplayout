use anyhow::Result;
use ffmpeg_next::frame;

use super::{AudioEffect, AudioEffectsControl, samples::with_program_audio};

pub(crate) struct GainEffect(pub(super) ff_audio::volume::GainEffect);

impl GainEffect {
    pub(crate) fn new(control: AudioEffectsControl, rate: u32) -> Self {
        Self(ff_audio::volume::GainEffect::new(control, rate))
    }
}

impl AudioEffect for GainEffect {
    fn process(&mut self, frame: &mut frame::Audio) -> Result<()> {
        with_program_audio(frame, |audio| {
            ff_audio::AudioEffect::process(&mut self.0, audio);
        })
    }
}

#[cfg(test)]
mod tests {
    use ffmpeg_next::{
        ChannelLayout,
        format::sample::{Sample, Type},
    };

    use super::*;

    #[test]
    fn gain_applies_to_every_program_channel_without_changing_timestamps() {
        let mut gain = GainEffect::new(AudioEffectsControl::new(0.5).unwrap(), 48_000);

        for layout in [ChannelLayout::MONO, ChannelLayout::_5POINT1_BACK] {
            let mut audio = frame::Audio::new(Sample::F32(Type::Planar), 480, layout);

            audio.set_rate(48_000);
            audio.set_pts(Some(96_000));

            for channel in 0..audio.planes() {
                audio
                    .plane_mut::<f32>(channel)
                    .fill((channel + 1) as f32 / 8.0);
            }

            gain.process(&mut audio).unwrap();

            assert_eq!(audio.channel_layout(), layout);
            assert_eq!(audio.pts(), Some(96_000));

            for channel in 0..audio.planes() {
                let expected = (channel + 1) as f32 / 16.0;

                assert!(
                    audio
                        .plane::<f32>(channel)
                        .iter()
                        .all(|&sample| sample == expected)
                );
            }
        }
    }
}
