use std::{array, ptr};

use anyhow::{Context, Result, ensure};
use ffmpeg_next::{
    ChannelLayout, Rational, Rescale, ffi,
    format::{Pixel, Sample, sample::Type},
    frame,
    software::{resampling, scaling},
};
use grafton_ndi::{
    BorrowedAudioFrame, BorrowedVideoFrame, FrameRate, Ndi, PixelFormat, ScanType, Sender,
    SenderOptions, Timecode,
};

use crate::{
    OutputConfig, ProgramAudioLayout,
    utils::{
        ffmpeg::{for_stereo_source_range, is_entirely_stereo_source},
        pipeline_queue::PipelineControl,
    },
};

use super::ndi_name::NdiName;

pub(super) struct NdiOutput {
    // Fields drop in order; the SDK must release the name before another worker can claim it.
    sender: Sender,
    _lease: NdiName,
    name: String,
    video_clock: Rational,
    audio_clock: Rational,
    rate: FrameRate,
    size: (u32, u32),
    scaler: Option<scaling::Context>,
    video: Option<UyvyBuffer>,
    downmix: Option<resampling::Context>,
    audio: Vec<f32>,
}

impl NdiOutput {
    pub(super) fn open(
        name: &str,
        output: &OutputConfig,
        program: &OutputConfig,
        control: &PipelineControl,
    ) -> Result<Self> {
        ensure!(
            !name.trim().is_empty() && !name.contains('\0'),
            "invalid NDI source name"
        );
        let size = (output.width, output.height);

        Self::validate_size(size)?;

        let lease = NdiName::acquire(name, control)?;
        let ndi = Ndi::new().context("loading the NDI 6 runtime")?;
        // The program clock already paces the raw queue and supplies both timecodes.
        let sender = Sender::new(
            &ndi,
            &SenderOptions::new(name)
                .clock_audio(false)
                .clock_video(false),
        )
        .context("creating the NDI sender")?;
        let downmix = (program.program_audio_layout == ProgramAudioLayout::Surround51)
            .then(|| {
                let format = Sample::F32(Type::Planar);

                resampling::Context::get(
                    format,
                    ChannelLayout::_5POINT1_BACK,
                    program.sample_rate,
                    format,
                    ChannelLayout::STEREO,
                    program.sample_rate,
                )
            })
            .transpose()?;

        Ok(Self {
            sender,
            _lease: lease,
            name: name.into(),
            video_clock: program.video_time_base,
            audio_clock: program.audio_time_base,
            rate: FrameRate::new(program.fps, 1)?,
            size,
            scaler: None,
            video: None,
            downmix,
            audio: Vec::new(),
        })
    }

    pub(super) fn identifier(&self) -> &str {
        &self.name
    }

    pub(super) fn resize(&mut self, size: (u32, u32)) -> Result<()> {
        if self.size != size {
            Self::validate_size(size)?;
            self.size = size;
            self.scaler = None;
            self.video = None;
        }

        Ok(())
    }

    fn validate_size((width, height): (u32, u32)) -> Result<()> {
        ensure!(
            width > 0 && width.is_multiple_of(2) && height > 0,
            "NDI UYVY requires a positive size and even width"
        );

        Ok(())
    }

    pub(super) fn video(&mut self, input: &frame::Video) -> Result<()> {
        let (width, height) = self.size;
        let (data, stride, initialized_padding) =
            if input.format() == Pixel::UYVY422 && (input.width(), input.height()) == self.size {
                (input.data(0), input.stride(0), false)
            } else {
                if self.scaler.as_ref().is_none_or(|scaler| {
                    let definition = scaler.input();

                    (definition.format, definition.width, definition.height)
                        != (input.format(), input.width(), input.height())
                }) {
                    self.scaler = Some(scaling::Context::get(
                        input.format(),
                        input.width(),
                        input.height(),
                        Pixel::UYVY422,
                        width,
                        height,
                        scaling::Flags::BILINEAR,
                    )?);
                }

                if self.video.is_none() {
                    self.video = Some(UyvyBuffer::new(width, height)?);
                }

                let video = self.video.as_mut().context("NDI video buffer")?;
                let scaler = self.scaler.as_mut().context("NDI video scaler")?;

                video.scale(scaler, input, height)?;

                (&video.bytes[video.offset..], video.stride, true)
            };
        let frame = BorrowedVideoFrame::builder(data, width, height, PixelFormat::Uyvy)
            .line_stride_bytes(stride)
            .allow_send_from_padding_and_tail(initialized_padding)
            .frame_rate(self.rate)
            .build()?
            .with_timecode(timecode(input.pts(), self.video_clock));

        self.sender.send_video(&frame)?;

        Ok(())
    }

    pub(super) fn audio(&mut self, input: &frame::Audio) -> Result<()> {
        if input.samples() == 0 {
            return Ok(());
        }

        pack_audio(input, self.downmix.as_mut(), &mut self.audio)?;

        let frame =
            BorrowedAudioFrame::builder(&self.audio, input.rate(), 2, input.samples().try_into()?)
                .build()?
                .with_timecode(timecode(input.pts(), self.audio_clock));

        self.sender.send_audio(&frame);

        Ok(())
    }
}

struct UyvyBuffer {
    bytes: Vec<u8>,
    stride: usize,
    offset: usize,
}

impl UyvyBuffer {
    fn new(width: u32, height: u32) -> Result<Self> {
        // Keep the pointer and every row aligned like an FFmpeg video frame.
        const ALIGNMENT: usize = 32;
        let stride = PixelFormat::Uyvy
            .line_stride_bytes(width)?
            .next_multiple_of(ALIGNMENT);
        let length = PixelFormat::Uyvy.send_buffer_len(
            width,
            height,
            Some(stride),
            ScanType::Progressive,
        )?;
        let mut bytes = vec![0_u8; length + ALIGNMENT - 1];
        let offset = bytes.as_ptr().align_offset(ALIGNMENT);

        bytes.truncate(length + offset);

        Ok(Self {
            bytes,
            stride,
            offset,
        })
    }

    fn scale(
        &mut self,
        scaler: &mut scaling::Context,
        input: &frame::Video,
        height: u32,
    ) -> Result<()> {
        let output = [
            self.bytes[self.offset..].as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        ];
        let stride = [i32::try_from(self.stride)?, 0, 0, 0];
        let input_height = i32::try_from(input.height())?;

        // SAFETY: the source belongs to the borrowed FFmpeg frame. The scaler
        // was built for these formats and dimensions. The UYVY plane has height
        // rows of the supplied stride followed by NDI's initialized tail.
        let rows = unsafe {
            let frame = &*input.as_ptr();

            ffi::sws_scale(
                scaler.as_mut_ptr(),
                frame.data.as_ptr().cast(),
                frame.linesize.as_ptr(),
                0,
                input_height,
                output.as_ptr(),
                stride.as_ptr(),
            )
        };

        if rows < 0 {
            return Err(ffmpeg_next::Error::from(rows)).context("scaling NDI video");
        }

        ensure!(
            rows as u32 == height,
            "incomplete NDI video frame ({rows} of {height} rows)"
        );

        Ok(())
    }
}

fn pack_audio(
    input: &frame::Audio,
    downmix: Option<&mut resampling::Context>,
    output: &mut Vec<f32>,
) -> Result<()> {
    ensure!(
        input.format() == Sample::F32(Type::Planar),
        "NDI requires planar f32 program audio"
    );

    if let Some(downmix) = downmix {
        ensure!(
            input.channel_layout() == ChannelLayout::_5POINT1_BACK,
            "unexpected NDI downmix input layout"
        );

        if !is_entirely_stereo_source(input) {
            let samples = input.samples();
            let count = i32::try_from(samples)?;
            let source: [*const u8; 6] =
                array::from_fn(|channel| input.plane::<f32>(channel).as_ptr().cast());

            output.resize(2 * samples, 0.0);

            let (left, right) = output.split_at_mut(samples);
            let destination = [left.as_mut_ptr().cast(), right.as_mut_ptr().cast()];

            // SAFETY: each pointer addresses an initialized f32 plane of count
            // samples. The output ranges are disjoint, and the same-rate
            // context is configured for six input planes and two output planes.
            let converted = unsafe {
                ffi::swr_convert(
                    downmix.as_mut_ptr(),
                    destination.as_ptr(),
                    count,
                    source.as_ptr(),
                    count,
                )
            };

            if converted < 0 {
                return Err(ffmpeg_next::Error::from(converted)).context("downmixing NDI audio");
            }

            ensure!(
                converted == count,
                "NDI downmix produced {converted} of {count} samples"
            );

            for_stereo_source_range(input, |range| {
                left[range.clone()].copy_from_slice(&input.plane::<f32>(0)[range.clone()]);
                right[range.clone()].copy_from_slice(&input.plane::<f32>(1)[range]);
            });

            return Ok(());
        }
    } else {
        ensure!(input.channels() == 2, "NDI requires stereo program audio");
    }

    // FFmpeg can store the planes separately. NDI expects one planar allocation.
    output.clear();
    output.extend_from_slice(input.plane::<f32>(0));
    output.extend_from_slice(input.plane::<f32>(1));

    Ok(())
}

fn timecode(pts: Option<i64>, time_base: Rational) -> Timecode {
    pts.map_or(Timecode::SYNTHESIZE, |pts| {
        Timecode::from_ticks(pts.rescale(time_base, Rational(1, 10_000_000)))
    })
}

#[cfg(test)]
mod tests {
    use std::{
        env,
        process::Command,
        time::{Duration, Instant},
    };

    use super::*;
    use crate::{DeviceBackend, OutputDestination, OutputTarget, output::parallel::ParallelOutput};

    #[test]
    fn audio_and_video_timecodes_use_the_same_units() {
        assert_eq!(timecode(Some(25), Rational(1, 25)).ticks(), 10_000_000);
        assert_eq!(
            timecode(Some(48_000), Rational(1, 48_000)).ticks(),
            10_000_000
        );
    }

    #[test]
    fn scaling_writes_into_the_reusable_ndi_send_buffer() {
        let (width, height) = (718, 480);
        let mut input = frame::Video::new(Pixel::YUV420P, width, height);

        for (plane, level) in [64, 96, 160].into_iter().enumerate() {
            input.data_mut(plane).fill(level);
        }

        let mut scaler = scaling::Context::get(
            Pixel::YUV420P,
            width,
            height,
            Pixel::UYVY422,
            width,
            height,
            scaling::Flags::BILINEAR,
        )
        .unwrap();
        let mut video = UyvyBuffer::new(width, height).unwrap();
        let buffer = video.bytes.as_ptr();
        let mut reference = frame::Video::empty();

        scaler.run(&input, &mut reference).unwrap();
        video.scale(&mut scaler, &input, height).unwrap();
        video.scale(&mut scaler, &input, height).unwrap();

        let data = &video.bytes[video.offset..];
        let frame = BorrowedVideoFrame::builder(data, width, height, PixelFormat::Uyvy)
            .line_stride_bytes(video.stride)
            .allow_send_from_padding_and_tail(true)
            .build()
            .unwrap();

        assert!(frame.sends_in_place());
        assert_eq!(video.bytes.as_ptr(), buffer);
        assert!(
            data[video.stride * height as usize..]
                .iter()
                .all(|&byte| byte == 0)
        );

        let active = width as usize * 2;
        for (actual, expected) in data
            .chunks_exact(video.stride)
            .zip(reference.data(0).chunks_exact(reference.stride(0)))
        {
            assert_eq!(&actual[..active], &expected[..active]);
        }
    }

    #[test]
    fn audio_downmix_reuses_the_send_buffer_and_preserves_stereo_ranges() {
        use crate::utils::ffmpeg::{mark_stereo_source, mark_stereo_source_ranges, silent_audio};

        let mut input = silent_audio(48_000, ChannelLayout::_5POINT1_BACK, 8, 24);

        input.plane_mut::<f32>(0).fill(0.5);
        input.plane_mut::<f32>(1).fill(0.25);
        input.plane_mut::<f32>(2).fill(1.0);
        mark_stereo_source_ranges(&mut input, [2..4, 6..8]);

        let context = || {
            resampling::Context::get(
                input.format(),
                input.channel_layout(),
                input.rate(),
                input.format(),
                ChannelLayout::STEREO,
                input.rate(),
            )
            .unwrap()
        };
        let mut downmix = context();
        let mut reference = frame::Audio::empty();

        context().run(&input, &mut reference).unwrap();

        let mut output = Vec::new();

        pack_audio(&input, Some(&mut downmix), &mut output).unwrap();

        let buffer = output.as_ptr();
        for channel in 0..2 {
            for index in 0..input.samples() {
                let expected = if (2..4).contains(&index) || (6..8).contains(&index) {
                    input.plane::<f32>(channel)[index]
                } else {
                    reference.plane::<f32>(channel)[index]
                };
                assert_eq!(output[channel * input.samples() + index], expected);
            }
        }

        pack_audio(&input, Some(&mut downmix), &mut output).unwrap();

        assert_eq!(output.as_ptr(), buffer);

        mark_stereo_source(&mut input);
        pack_audio(&input, Some(&mut downmix), &mut output).unwrap();

        assert_eq!(output.as_ptr(), buffer);
        assert_eq!(&output[..8], &[0.5; 8]);
        assert_eq!(&output[8..], &[0.25; 8]);
    }

    #[test]
    #[ignore = "requires NDI 6 and VIRTUAL_NDI pointing to the virtual-ndi binary"]
    fn virtual_ndi_receives_program_audio_and_video() {
        ffmpeg_next::init().unwrap();

        let probe =
            env::var_os("VIRTUAL_NDI").expect("set VIRTUAL_NDI to the virtual-ndi executable");
        let name = format!("ffplayout test {}", std::process::id());
        let mut program = OutputConfig::new(320, 180, 25, 48_000)
            .with_program_audio_layout(ProgramAudioLayout::Surround51);
        let mut output = program.clone();
        output.width = 1920;
        output.height = 1080;
        program.destinations.push(OutputDestination {
            id: 1,
            config: output,
            target: OutputTarget::Device {
                backend: DeviceBackend::Ndi,
                identifier: name.clone(),
            },
        });
        let directory = tempfile::tempdir().unwrap();
        let playlist = directory.path().join("stream.m3u8");

        program.destinations.push(OutputDestination {
            id: 2,
            config: program.clone(),
            target: OutputTarget::Hls {
                playlist: playlist.to_string_lossy().into_owned(),
                variants: Vec::new(),
                subtitle: None,
                segment_seconds: 1,
                list_size: 6,
            },
        });

        let playout = ParallelOutput::start(&program, true).unwrap();
        let receiver = std::thread::spawn(move || {
            Command::new(probe)
                .args([
                    "probe",
                    "--source",
                    &name,
                    "--timeout",
                    "4",
                    "--duration",
                    "3",
                    "--expect-test-signal",
                ])
                .output()
                .unwrap()
        });
        let mut video = frame::Video::new(Pixel::YUV420P, 320, 180);
        let mut audio = frame::Audio::new(
            Sample::F32(Type::Planar),
            1920,
            ChannelLayout::_5POINT1_BACK,
        );
        audio.set_rate(48_000);
        for plane in 0..video.planes() {
            video
                .data_mut(plane)
                .fill(if plane == 0 { 96 } else { 128 });
        }
        for plane in 0..audio.planes() {
            audio.plane_mut::<f32>(plane).fill(0.1);
        }

        let deadline = Instant::now() + Duration::from_secs(12);
        let mut index = 0;
        while !receiver.is_finished() && Instant::now() < deadline {
            video.set_pts(Some(index));
            audio.set_pts(Some(index * 1920));

            playout.encode_video(&video).unwrap_or_else(|error| {
                panic!("{error:#}: {:?}", program.output_status.snapshot())
            });
            playout.encode_audio(&audio).unwrap();
            index += 1;
        }

        let result = receiver.join().unwrap();
        let stdout = String::from_utf8_lossy(&result.stdout);
        let stderr = String::from_utf8_lossy(&result.stderr);

        assert!(result.status.success(), "{stdout}\n{stderr}");
        assert!(
            std::fs::read_to_string(playlist)
                .unwrap()
                .contains("#EXTINF:")
        );
        println!("{stdout}");
    }
}
