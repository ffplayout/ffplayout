use anyhow::Result;
use ffmpeg_next::frame;

#[cfg(feature = "ndi-output")]
mod ndi;
#[cfg(feature = "ndi-output")]
mod ndi_name;

use crate::{OutputConfig, utils::pipeline_queue::PipelineControl};

use super::parallel::{DeviceBackend, OutputDestination, OutputTarget};

pub(super) struct Device {
    #[cfg(feature = "ndi-output")]
    ndi: ndi::NdiOutput,
}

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

        let device = match backend {
            DeviceBackend::Ndi => Self::open_ndi(identifier, destination, program, control)?,
        };

        program.output_status.set(destination.id, "running", None);

        Ok(Some(device))
    }

    pub(super) fn update(
        mut current: Option<Self>,
        destination: &OutputDestination,
        program: &OutputConfig,
        control: &PipelineControl,
    ) -> Result<Option<Self>> {
        #[cfg(feature = "ndi-output")]
        if let Some(device) = current.as_mut()
            && let OutputTarget::Device {
                backend: DeviceBackend::Ndi,
                identifier,
            } = &destination.target
            && destination.config.delivery_enabled
            && device.ndi.identifier() == identifier
        {
            device
                .ndi
                .resize((destination.config.width, destination.config.height))?;

            return Ok(current);
        }

        // Release the advertised source before creating a replacement.
        current.take();

        Self::open(destination, program, control)
    }

    #[cfg(feature = "ndi-output")]
    fn open_ndi(
        identifier: &str,
        destination: &OutputDestination,
        program: &OutputConfig,
        control: &PipelineControl,
    ) -> Result<Self> {
        Ok(Self {
            ndi: ndi::NdiOutput::open(identifier, &destination.config, program, control)?,
        })
    }

    #[cfg(not(feature = "ndi-output"))]
    fn open_ndi(
        _: &str,
        _: &OutputDestination,
        _: &OutputConfig,
        _: &PipelineControl,
    ) -> Result<Self> {
        anyhow::bail!("NDI output requires a build with the ndi-output feature")
    }

    pub(super) fn video(&mut self, _frame: &frame::Video) -> Result<()> {
        #[cfg(feature = "ndi-output")]
        return self.ndi.video(_frame);

        #[cfg(not(feature = "ndi-output"))]
        unreachable!()
    }

    pub(super) fn audio(&mut self, _frame: &frame::Audio) -> Result<()> {
        #[cfg(feature = "ndi-output")]
        return self.ndi.audio(_frame);

        #[cfg(not(feature = "ndi-output"))]
        unreachable!()
    }
}
