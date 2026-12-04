use anyhow::{Result, ensure};
use ff_devices::{DeviceBackend, ProgramFormat};
use ffmpeg_next::{ChannelLayout, frame};

#[cfg(all(test, any(feature = "ndi-output", feature = "decklink-output")))]
mod tests;

use crate::{
    AudioOutputMode, OutputConfig, ProgramAudioLayout,
    utils::{ffmpeg::stereo_source_ranges, pipeline_queue::PipelineControl},
};

use super::parallel::{OutputDestination, OutputTarget};

pub(super) struct Device(ff_devices::Device);

impl Device {
    pub(super) fn open(
        destination: &OutputDestination,
        program: &OutputConfig,
        control: &PipelineControl,
    ) -> Result<Option<Self>> {
        let OutputTarget::Device {
            backend,
            identifier,
        } = &destination.target
        else {
            return Ok(None);
        };

        if !destination.config.delivery_enabled {
            program.output_status.set(destination.id, "stopped", None);

            return Ok(None);
        }

        let (size, format) = device_format(*backend, destination, program)?;
        let device =
            ff_devices::Device::open(*backend, identifier, size, format, || control.check())?;

        program.output_status.set(destination.id, "running", None);

        Ok(Some(Self(device)))
    }

    pub(super) fn update(
        mut current: Option<Self>,
        destination: &OutputDestination,
        program: &OutputConfig,
        control: &PipelineControl,
    ) -> Result<Option<Self>> {
        if let Some(device) = current.as_mut()
            && let OutputTarget::Device {
                backend,
                identifier,
            } = &destination.target
            && destination.config.delivery_enabled
        {
            let (size, format) = device_format(*backend, destination, program)?;

            if device.0.reconfigure(*backend, identifier, size, format)? {
                return Ok(current);
            }
        }

        // Release the current device before opening its replacement.
        drop(current);

        Self::open(destination, program, control)
    }

    pub(super) fn set_playout_rate(&self, rate: f64) -> Result<()> {
        self.0.set_playout_rate(rate)
    }

    pub(super) fn video(&mut self, frame: &frame::Video, control: &PipelineControl) -> Result<()> {
        self.0.video(frame, || control.check())
    }

    pub(super) fn audio(&mut self, frame: &frame::Audio, control: &PipelineControl) -> Result<()> {
        let metadata = frame.metadata();
        let stereo_ranges = (frame.channel_layout() == ChannelLayout::_5POINT1_BACK)
            .then(|| stereo_source_ranges(&metadata, frame.samples()))
            .into_iter()
            .flatten();

        self.0.audio(frame, stereo_ranges, || control.check())
    }
}

fn device_format(
    backend: DeviceBackend,
    destination: &OutputDestination,
    program: &OutputConfig,
) -> Result<((u32, u32), ProgramFormat)> {
    let output = &destination.config;

    if backend == DeviceBackend::DeckLink && backend.is_available() {
        ensure!(
            output.audio_output_mode == AudioOutputMode::Single(ProgramAudioLayout::Stereo),
            "DeckLink requires a stereo output"
        );
    }

    Ok((
        (output.width, output.height),
        ProgramFormat {
            fps: program.fps,
            sample_rate: program.sample_rate,
            video_time_base: program.video_time_base,
            audio_time_base: program.audio_time_base,
            audio_layout: program.program_audio_layout.ffmpeg(),
        },
    ))
}
