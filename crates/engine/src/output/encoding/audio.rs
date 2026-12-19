use std::{collections::VecDeque, ops::Range};

use anyhow::{Context, Result, ensure};
use ffmpeg_next::{
    Packet, Rational, Rescale, codec, ffi, frame, software::resampling,
    util::channel_layout::ChannelLayout,
};

use crate::{
    HlsVariant, OutputConfig, ProgramAudioLayout,
    utils::{
        config::{audio_encoder_context, engine_audio_sample_format},
        ffmpeg::{
            for_stereo_source_range, is_entirely_stereo_source, mark_stereo_source_ranges,
            reference_audio_frame, reference_packet, silent_audio,
        },
    },
};

pub(in crate::output) struct AudioOutputStream {
    pub(in crate::output) stream_indices: Vec<usize>,
    pub(in crate::output) encoder: codec::encoder::audio::Encoder,
    pub(in crate::output) resampler: Option<resampling::Context>,
    stereo_downmix: Option<resampling::Context>,
    upmix: bool,
    reframe: Option<Box<AudioFrameBuffer>>,
    routing: Option<ChannelRouting>,
    rate_conversion: Option<Box<RateConversion>>,
}

struct RateConversion {
    resampler: resampling::Context,
    buffer: AudioFrameBuffer,
    next_pts: Option<i64>,
}

impl RateConversion {
    fn frames(&mut self, frame: &mut frame::Audio) -> Result<AudioFrames> {
        frame.set_pts(self.next_pts);
        self.next_pts = self.next_pts.map(|pts| pts + frame.samples() as i64);
        self.buffer.push(frame)
    }
}

struct ChannelRouting {
    output: ProgramAudioLayout,
    sources: [Option<usize>; 6],
}

impl ChannelRouting {
    fn apply(&self, source: &frame::Audio) -> frame::Audio {
        let mut output = silent_audio(source.rate(), self.output.ffmpeg(), source.samples(), 0);
        output.set_pts(source.pts());

        for (destination, &input) in self.sources.iter().enumerate() {
            if let Some(input) = input {
                output
                    .plane_mut::<f32>(destination)
                    .copy_from_slice(source.plane::<f32>(input));
            }
        }

        output
    }
}

impl AudioOutputStream {
    pub(in crate::output) fn input_time_base(&self) -> Rational {
        self.rate_conversion.as_ref().map_or_else(
            || self.encoder.time_base(),
            |conversion| Rational(1, conversion.resampler.input().rate as i32),
        )
    }

    fn adapt(&mut self, frame: &frame::Audio) -> Result<Option<frame::Audio>> {
        if let Some(routing) = &self.routing {
            Ok(Some(routing.apply(frame)))
        } else if let Some(downmix) = &mut self.stereo_downmix {
            Ok(Some(stereo_from_program(frame, downmix)?))
        } else if self.upmix {
            upmix_stereo_ranges(frame)
        } else {
            Ok(None)
        }
    }

    pub(in crate::output) fn submit(&mut self, frame: &frame::Audio) -> Result<()> {
        let adapted = self.adapt(frame)?;

        self.encode(adapted.as_ref().unwrap_or(frame))
    }

    fn encode(&mut self, frame: &frame::Audio) -> Result<()> {
        if let Some(resampler) = &mut self.resampler {
            let mut converted = frame::Audio::empty();
            resampler
                .run(frame, &mut converted)
                .context("converting audio for the encoder")?;
            converted.set_pts(frame.pts());
            self.encoder.send_frame(&converted)?;
        } else {
            self.encoder.send_frame(frame)?;
        }

        Ok(())
    }

    pub(in crate::output) fn use_frame_size(streams: &mut [Self], sample_rate: u32) {
        let Some((primary, others)) = streams.split_first_mut() else {
            return;
        };
        let primary_size = primary.encoder.frame_size();

        for stream in others {
            if stream.encoder.frame_size() != primary_size {
                stream.reframe_input(sample_rate);
            }
        }
    }

    pub(in crate::output) fn reframe_input(&mut self, sample_rate: u32) {
        let size = self.encoder.frame_size();

        if size > 0 && self.rate_conversion.is_none() {
            self.reframe = Some(Box::new(AudioFrameBuffer::new(sample_rate, size as usize)));
        }
    }

    pub(in crate::output) fn submit_and_drain(
        &mut self,
        frame: &frame::Audio,
        mut emit: impl FnMut(Packet, usize, Rational) -> Result<()>,
    ) -> Result<()> {
        if self.rate_conversion.is_some() {
            let adapted = self.adapt(frame)?;
            let frame = adapted.as_ref().unwrap_or(frame);
            let conversion = self.rate_conversion.as_mut().expect("checked conversion");
            let mut converted =
                crate::playout::resample_audio_frame(&mut conversion.resampler, frame)?;
            if conversion.next_pts.is_none() {
                conversion.next_pts = frame.pts().map(|pts| {
                    pts.rescale(Rational(1, frame.rate() as i32), self.encoder.time_base())
                });
            }

            for frame in conversion.frames(&mut converted)? {
                self.encode(&frame)?;
                self.drain(&mut emit)?;
            }
        } else if let Some(buffer) = &mut self.reframe {
            for frame in buffer.push(frame)? {
                self.submit(&frame)?;
                self.drain(&mut emit)?;
            }
        } else {
            self.submit(frame)?;
            self.drain(&mut emit)?;
        }

        Ok(())
    }

    pub(in crate::output) fn drain(
        &mut self,
        mut emit: impl FnMut(Packet, usize, Rational) -> Result<()>,
    ) -> Result<()> {
        let mut packet = Packet::empty();

        while super::packet_received(self.encoder.receive_packet(&mut packet))
            .context("receiving encoded audio packet")?
        {
            if let Some((&last, others)) = self.stream_indices.split_last() {
                for &stream in others {
                    emit(reference_packet(&packet)?, stream, self.encoder.time_base())?;
                }

                emit(packet, last, self.encoder.time_base())?;
            }

            packet = Packet::empty();
        }

        Ok(())
    }

    pub(in crate::output) fn flush_resampler(
        &mut self,
        mut emit: impl FnMut(Packet, usize, Rational) -> Result<()>,
    ) -> Result<()> {
        if self.rate_conversion.is_some() {
            loop {
                let conversion = self.rate_conversion.as_mut().expect("checked conversion");
                let output = *conversion.resampler.output();
                let mut converted = frame::Audio::new(
                    output.format,
                    self.encoder.frame_size().max(1024) as usize,
                    output.channel_layout,
                );
                converted.set_rate(output.rate);
                let delay = conversion.resampler.flush(&mut converted)?;

                for frame in conversion.frames(&mut converted)? {
                    self.encode(&frame)?;
                    self.drain(&mut emit)?;
                }

                if delay.is_none() || converted.samples() == 0 {
                    break;
                }
            }

            let tail = self
                .rate_conversion
                .as_mut()
                .expect("checked conversion")
                .buffer
                .finish()?;
            for frame in tail {
                self.encode(&frame)?;
                self.drain(&mut emit)?;
            }
        }

        if let Some(buffer) = &mut self.reframe {
            for frame in buffer.finish()? {
                self.submit(&frame)?;
                self.drain(&mut emit)?;
            }
        }

        loop {
            let Some(resampler) = &mut self.resampler else {
                return Ok(());
            };
            let output = *resampler.output();
            let mut converted = frame::Audio::new(
                output.format,
                self.encoder.frame_size() as usize,
                output.channel_layout,
            );
            converted.set_rate(output.rate);
            let delay = resampler.flush(&mut converted)?;

            if converted.samples() > 0 {
                self.encoder.send_frame(&converted)?;
            }
            self.drain(&mut emit)?;

            if delay.is_none() {
                return Ok(());
            }
        }
    }
}

fn stereo_from_program(
    source: &frame::Audio,
    downmix: &mut resampling::Context,
) -> Result<frame::Audio> {
    if is_entirely_stereo_source(source) {
        return reference_audio_planes(source, ChannelLayout::STEREO, [(source, 0), (source, 1)]);
    }

    let mut stereo = frame::Audio::empty();

    downmix.run(source, &mut stereo).with_context(|| {
        format!(
            "downmixing {:?} at {} Hz",
            source.channel_layout(),
            source.rate()
        )
    })?;
    stereo.set_pts(source.pts());

    for_stereo_source_range(source, |range| {
        for channel in 0..2 {
            stereo.plane_mut::<f32>(channel)[range.clone()]
                .copy_from_slice(&source.plane::<f32>(channel)[range.clone()]);
        }
    });

    Ok(stereo)
}

fn upmix_stereo_ranges(source: &frame::Audio) -> Result<Option<frame::Audio>> {
    let mut mixed = None;
    for_stereo_source_range(source, |range| {
        let left = source.plane::<f32>(0);
        let right = source.plane::<f32>(1);
        let mixed = mixed.get_or_insert_with(|| {
            let mut frame =
                frame::Audio::new(source.format(), source.samples(), ChannelLayout::SURROUND);

            if range != (0..source.samples()) {
                for (plane, channel) in [2, 4, 5].into_iter().enumerate() {
                    frame
                        .plane_mut::<f32>(plane)
                        .copy_from_slice(source.plane::<f32>(channel));
                }
            }

            frame
        });

        // Front L/R and LFE stay untouched. Keep native surround outside the
        // stereo-derived ranges, including when a frame straddles a clip boundary.
        for (plane, (left_gain, right_gain)) in [(0.25, 0.25), (0.25, -0.25), (-0.25, 0.25)]
            .into_iter()
            .enumerate()
        {
            let output = &mut mixed.plane_mut::<f32>(plane)[range.clone()];
            for ((output, left), right) in output
                .iter_mut()
                .zip(&left[range.clone()])
                .zip(&right[range.clone()])
            {
                *output = left * left_gain + right * right_gain;
            }
        }
    });
    let Some(mixed) = mixed else {
        return Ok(None);
    };

    reference_audio_planes(
        source,
        ChannelLayout::_5POINT1_BACK,
        [
            (source, 0),
            (source, 1),
            (&mixed, 0),
            (source, 3),
            (&mixed, 1),
            (&mixed, 2),
        ],
    )
    .map(Some)
}

/// Assemble a read-only planar frame from existing reference-counted buffers.
fn reference_audio_planes<const N: usize>(
    source: &frame::Audio,
    layout: ChannelLayout,
    planes: [(&frame::Audio, usize); N],
) -> Result<frame::Audio> {
    let mut output = frame::Audio::empty();
    output.set_channel_layout(layout);
    output.set_format(source.format());
    output.set_samples(source.samples());
    output.set_rate(source.rate());
    output.set_pts(source.pts());

    // SAFETY: all inputs are live, planar FFmpeg frames with at most six channels.
    // The new AVFrame owns the references as soon as they are assigned. Its
    // extended_data points at its inline data array, which holds all these planes.
    unsafe {
        let frame = &mut *output.as_mut_ptr();
        frame.linesize[0] = i32::MAX;
        for (destination, (input, channel)) in planes.into_iter().enumerate() {
            let input = input.as_ptr();
            let buffer = ffi::av_frame_get_plane_buffer(input.cast_mut(), channel as i32);
            ensure!(
                !buffer.is_null(),
                "audio plane has no reference-counted buffer"
            );
            let reference = ffi::av_buffer_ref(buffer);
            ensure!(!reference.is_null(), "could not reference audio plane");
            frame.buf[destination] = reference;
            frame.data[destination] = *(*input).extended_data.add(channel);
            frame.linesize[0] = frame.linesize[0].min((*input).linesize[0]);
        }
    }

    Ok(output)
}

pub(in crate::output) fn open_audio_encoder(
    stream_index: usize,
    cfg: &OutputConfig,
    global_header: bool,
    variant: Option<&HlsVariant>,
    layout: ProgramAudioLayout,
) -> Result<AudioOutputStream> {
    let settings = cfg.audio_track(layout);
    let codec_name = settings.codec.as_deref().unwrap_or(&cfg.audio_codec).trim();
    let audio_codec = if codec_name.is_empty() {
        codec::encoder::find(codec::Id::AAC)
    } else {
        codec::encoder::find_by_name(codec_name)
    }
    .with_context(|| format!("audio encoder {codec_name:?} not found"))?;
    let output_layout = layout.ffmpeg();
    let output_rate = variant
        .and_then(|variant| variant.format.sample_rate)
        .unwrap_or(cfg.sample_rate);
    let audio_ctx = audio_encoder_context(
        audio_codec,
        settings.encoder_options_for(&cfg.audio_codec, &cfg.audio_options),
        output_rate,
        settings
            .bitrate
            .unwrap_or_else(|| variant.map_or(cfg.audio_bitrate, |variant| variant.audio_bitrate)),
        if output_rate == cfg.sample_rate {
            cfg.audio_time_base
        } else {
            Rational(1, output_rate as i32)
        },
        output_layout,
        global_header,
    )
    .map_err(anyhow::Error::msg)?;
    let input_sample_format = engine_audio_sample_format();
    let program_layout = cfg.program_audio_layout.ffmpeg();
    settings
        .validate_channel_map(cfg.program_audio_layout, layout)
        .map_err(anyhow::Error::msg)?;
    let routing = (!settings.channel_map.is_empty()).then(|| ChannelRouting {
        output: layout,
        sources: std::array::from_fn(|index| {
            let destination = layout.channel_names().get(index)?;
            let source = settings.channel_map.get(*destination)?;

            cfg.program_audio_layout
                .channel_names()
                .iter()
                .position(|name| *name == source)
        }),
    });
    let stereo_downmix = (routing.is_none()
        && program_layout == ChannelLayout::_5POINT1_BACK
        && output_layout == ChannelLayout::STEREO)
        .then(|| {
            resampling::Context::get(
                input_sample_format,
                program_layout,
                cfg.sample_rate,
                input_sample_format,
                ChannelLayout::STEREO,
                cfg.sample_rate,
            )
        })
        .transpose()?;
    let input_layout = if routing.is_some() {
        output_layout
    } else if stereo_downmix.is_some() {
        ChannelLayout::STEREO
    } else {
        program_layout
    };
    let encoder_sample_format = audio_ctx.format();
    let audio_encoder = audio_ctx.open_as(audio_codec)?;
    let rate_conversion = (output_rate != cfg.sample_rate)
        .then(|| -> Result<_> {
            Ok(Box::new(RateConversion {
                resampler: resampling::Context::get(
                    input_sample_format,
                    input_layout,
                    cfg.sample_rate,
                    input_sample_format,
                    input_layout,
                    output_rate,
                )?,
                buffer: AudioFrameBuffer::new(output_rate, audio_encoder.frame_size() as usize),
                next_pts: None,
            }))
        })
        .transpose()?;
    let resampler = (encoder_sample_format != input_sample_format || input_layout != output_layout)
        .then(|| {
            resampling::Context::get(
                input_sample_format,
                input_layout,
                output_rate,
                encoder_sample_format,
                output_layout,
                output_rate,
            )
        })
        .transpose()?;

    Ok(AudioOutputStream {
        stream_indices: vec![stream_index],
        encoder: audio_encoder,
        reframe: None,
        routing,
        resampler,
        stereo_downmix,
        rate_conversion,
        upmix: program_layout == ChannelLayout::_5POINT1_BACK
            && output_layout == ChannelLayout::_5POINT1_BACK,
    })
}

/// Converts processed planar audio into codec-sized frames. The same framing
/// and timestamp-discontinuity policy applies to every encoding profile.
pub(in crate::output) struct AudioFrameBuffer {
    pub(in crate::output) samples: Vec<VecDeque<f32>>,
    channel_mask: Option<u64>,
    stereo_sources: VecDeque<Range<usize>>,
    pts: Option<i64>,
    rate: u32,
    size: usize,
}

pub(in crate::output) enum AudioFrames {
    Single(frame::Audio),
    Buffered(Vec<frame::Audio>),
}

impl IntoIterator for AudioFrames {
    type Item = frame::Audio;
    type IntoIter =
        std::iter::Chain<std::option::IntoIter<frame::Audio>, std::vec::IntoIter<frame::Audio>>;

    fn into_iter(self) -> Self::IntoIter {
        let (single, multiple) = match self {
            Self::Single(frame) => (Some(frame), Vec::new()),
            Self::Buffered(frames) => (None, frames),
        };
        single.into_iter().chain(multiple)
    }
}

impl AudioFrameBuffer {
    pub(in crate::output) fn new(rate: u32, size: usize) -> Self {
        Self {
            samples: Vec::new(),
            channel_mask: None,
            stereo_sources: VecDeque::new(),
            pts: None,
            rate,
            size,
        }
    }

    pub(in crate::output) fn push(&mut self, frame: &frame::Audio) -> Result<AudioFrames> {
        self.push_with_finiteness(frame, false)
    }

    pub(in crate::output) fn push_with_finiteness(
        &mut self,
        frame: &frame::Audio,
        known_finite: bool,
    ) -> Result<AudioFrames> {
        if frame.samples() == 0 {
            return Ok(AudioFrames::Buffered(Vec::new()));
        }

        let layout = frame.channel_layout();
        let channels = layout.channels() as usize;

        ensure!(
            frame.format() == engine_audio_sample_format()
                && layout.0.order == ffi::AVChannelOrder::AV_CHANNEL_ORDER_NATIVE
                && channels > 0
                && frame.planes() == channels,
            "audio frame buffer requires planar float audio with a valid channel layout"
        );
        let channel_mask = layout.bits();

        if let Some(expected) = self.channel_mask {
            ensure!(
                channel_mask == expected && channels == self.samples.len(),
                "audio frame buffer channel layout changed"
            );
        } else {
            self.channel_mask = Some(channel_mask);
            self.samples.resize_with(channels, Default::default);
        }

        let mut frames = Vec::new();

        if !self.samples[0].is_empty()
            && frame
                .pts()
                .zip(self.pts)
                .is_some_and(|(pts, start)| pts != start + self.samples[0].len() as i64)
        {
            self.finish_into(&mut frames)?;
        }

        if self.samples[0].is_empty() {
            self.pts = frame.pts();
        }

        // Processed AAC-sized frames usually already match the encoder. Keep
        // their FFmpeg buffers rather than copying through a second FIFO.
        if self.size > 0
            && self.samples[0].is_empty()
            && frame.samples() == self.size
            && frame.rate() == self.rate
            && (known_finite
                || (0..channels).all(|channel| {
                    frame
                        .plane::<f32>(channel)
                        .iter()
                        .all(|sample| sample.is_finite())
                }))
        {
            let referenced = reference_audio_frame(frame)?;
            self.pts = frame.pts().map(|pts| pts + self.size as i64);

            return if frames.is_empty() {
                Ok(AudioFrames::Single(referenced))
            } else {
                frames.push(referenced);
                Ok(AudioFrames::Buffered(frames))
            };
        }

        if layout == ChannelLayout::_5POINT1_BACK {
            let offset = self.samples[0].len();

            for_stereo_source_range(frame, |range| {
                let range = offset + range.start..offset + range.end;

                if let Some(last) = self.stereo_sources.back_mut()
                    && last.end == range.start
                {
                    last.end = range.end;
                } else {
                    self.stereo_sources.push_back(range);
                }
            });
        }

        for (channel, samples) in self.samples.iter_mut().enumerate() {
            let plane = frame.plane::<f32>(channel);
            if known_finite {
                samples.extend(plane.iter().copied());
            } else {
                samples.extend(
                    plane
                        .iter()
                        .map(|sample| if sample.is_finite() { *sample } else { 0.0 }),
                );
            }
        }
        self.drain_into(&mut frames)?;

        Ok(AudioFrames::Buffered(frames))
    }

    pub(in crate::output) fn finish(&mut self) -> Result<Vec<frame::Audio>> {
        let mut frames = Vec::new();

        self.finish_into(&mut frames)?;

        Ok(frames)
    }

    fn finish_into(&mut self, frames: &mut Vec<frame::Audio>) -> Result<()> {
        if self.samples.first().is_none_or(VecDeque::is_empty) {
            return Ok(());
        }

        if self.size == 0 {
            return Err(anyhow::anyhow!(
                "audio encoder reported a frame size of zero"
            ));
        }

        for samples in &mut self.samples {
            samples.resize(self.size, 0.0);
        }
        self.drain_into(frames)
    }

    fn drain_into(&mut self, frames: &mut Vec<frame::Audio>) -> Result<()> {
        if self.size == 0 {
            return Err(anyhow::anyhow!(
                "audio encoder reported a frame size of zero"
            ));
        }

        while self
            .samples
            .iter()
            .all(|samples| samples.len() >= self.size)
        {
            let mut frame = frame::Audio::new(
                engine_audio_sample_format(),
                self.size,
                ChannelLayout(ffi::AVChannelLayout {
                    order: ffi::AVChannelOrder::AV_CHANNEL_ORDER_NATIVE,
                    nb_channels: self.samples.len() as i32,
                    u: ffi::AVChannelLayout__bindgen_ty_1 {
                        mask: self
                            .channel_mask
                            .context("audio frame buffer has no channel layout")?,
                    },
                    opaque: std::ptr::null_mut(),
                }),
            );
            frame.set_rate(self.rate);
            frame.set_pts(self.pts);
            mark_stereo_source_ranges(
                &mut frame,
                self.stereo_sources
                    .iter()
                    .take_while(|range| range.start < self.size)
                    .map(|range| range.start..range.end.min(self.size)),
            );
            while self
                .stereo_sources
                .front()
                .is_some_and(|range| range.end <= self.size)
            {
                self.stereo_sources.pop_front();
            }

            for range in &mut self.stereo_sources {
                range.start = range.start.saturating_sub(self.size);
                range.end -= self.size;
            }

            for (channel, samples) in self.samples.iter_mut().enumerate() {
                let plane = frame.plane_mut::<f32>(channel);
                let (front, back) = samples.as_slices();
                let first = front.len().min(self.size);
                plane[..first].copy_from_slice(&front[..first]);
                plane[first..self.size].copy_from_slice(&back[..self.size - first]);
                samples.drain(..self.size);
            }
            self.pts = self.pts.map(|pts| pts + self.size as i64);
            frames.push(frame);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::utils::ffmpeg::{mark_stereo_source, silent_audio, trim_audio_start};

    use super::*;

    #[test]
    fn custom_routing_copies_selected_speakers_and_preserves_the_clock() {
        let mut source = silent_audio(48_000, ChannelLayout::_5POINT1_BACK, 3, 1440);
        source.plane_mut::<f32>(2).copy_from_slice(&[0.1, 0.2, 0.3]);
        let routing = ChannelRouting {
            output: ProgramAudioLayout::Stereo,
            sources: [Some(2), None, None, None, None, None],
        };
        let output = routing.apply(&source);

        assert_eq!(output.pts(), Some(1440));
        assert_eq!(output.rate(), 48_000);
        assert_eq!(output.channel_layout(), ChannelLayout::STEREO);
        assert_eq!(output.plane::<f32>(0), &[0.1, 0.2, 0.3]);
        assert_eq!(output.plane::<f32>(1), &[0.0; 3]);
    }

    fn audio(samples: &[f32], pts: i64) -> frame::Audio {
        let mut frame = frame::Audio::new(
            engine_audio_sample_format(),
            samples.len(),
            ChannelLayout::STEREO,
        );
        frame.set_rate(48_000);
        frame.set_pts(Some(pts));
        for channel in 0..2 {
            frame.plane_mut::<f32>(channel).copy_from_slice(samples);
        }

        frame
    }

    #[test]
    fn matching_frames_share_storage_without_changing_samples_or_timestamps() {
        let input = audio(&[0.1, 0.2, 0.3, 0.4], 123);
        let mut buffer = AudioFrameBuffer::new(48_000, 4);
        let output = buffer.push(&input).unwrap();
        assert!(matches!(output, AudioFrames::Single(_)));
        let output: Vec<_> = output.into_iter().collect();
        assert_eq!(output.len(), 1);
        assert_eq!(output[0].pts(), input.pts());
        for channel in 0..2 {
            assert_eq!(output[0].plane::<f32>(channel), input.plane::<f32>(channel));
            assert_eq!(
                output[0].data(channel).as_ptr(),
                input.data(channel).as_ptr()
            );
        }
        assert!(buffer.finish().unwrap().is_empty());
    }

    #[test]
    fn upmix_keeps_the_stereo_mix_and_native_surround_at_a_partial_frame_boundary() {
        let layout = ChannelLayout::_5POINT1_BACK;
        let mut buffer = AudioFrameBuffer::new(48_000, 4);
        let mut stereo = silent_audio(48_000, layout, 3, 100);
        let mut native = silent_audio(48_000, layout, 2, 103);

        stereo.plane_mut::<f32>(0).fill(0.5);
        stereo.plane_mut::<f32>(1).fill(0.25);
        mark_stereo_source(&mut stereo);
        native.plane_mut::<f32>(2).fill(0.4);
        native.plane_mut::<f32>(3).fill(0.1);
        native.plane_mut::<f32>(4).fill(0.2);
        native.plane_mut::<f32>(5).fill(0.3);

        // Live overlap handling can trim a source frame before it reaches
        // the interleaved encoder frame.
        let stereo = trim_audio_start(&stereo, 1).unwrap();
        assert!(buffer.push(&stereo).unwrap().into_iter().next().is_none());

        let source = buffer.push(&native).unwrap().into_iter().next().unwrap();
        let surround = upmix_stereo_ranges(&source).unwrap().unwrap();
        let mut downmix = resampling::Context::get(
            source.format(),
            layout,
            48_000,
            source.format(),
            ChannelLayout::STEREO,
            48_000,
        )
        .unwrap();
        let stereo = stereo_from_program(&source, &mut downmix).unwrap();

        assert_eq!(source.pts(), Some(101));
        assert_eq!(surround.pts(), source.pts());
        for channel in [0, 1, 3] {
            assert_eq!(
                surround.plane::<f32>(channel).as_ptr(),
                source.plane::<f32>(channel).as_ptr()
            );
        }
        assert_eq!(stereo.pts(), source.pts());
        assert_eq!(surround.plane::<f32>(0), &[0.5, 0.5, 0.0, 0.0]);
        assert_eq!(surround.plane::<f32>(1), &[0.25, 0.25, 0.0, 0.0]);
        assert_eq!(surround.plane::<f32>(2), &[0.1875, 0.1875, 0.4, 0.4]);
        assert_eq!(surround.plane::<f32>(3), &[0.0, 0.0, 0.1, 0.1]);
        assert_eq!(surround.plane::<f32>(4), &[0.0625, 0.0625, 0.2, 0.2]);
        assert_eq!(surround.plane::<f32>(5), &[-0.0625, -0.0625, 0.3, 0.3]);
        assert_eq!(&stereo.plane::<f32>(0)[..2], &[0.5, 0.5]);
        assert_eq!(&stereo.plane::<f32>(1)[..2], &[0.25, 0.25]);
        assert!(stereo.plane::<f32>(0)[2] > 0.0);
        assert!(stereo.plane::<f32>(1)[2] > 0.0);
        assert_eq!(&source.plane::<f32>(2)[..2], &[0.0, 0.0]);
    }

    #[test]
    fn wholly_stereo_audio_references_front_planes_without_downmixing() {
        let layout = ChannelLayout::_5POINT1_BACK;
        let mut source = silent_audio(48_000, layout, 4, 17);
        source.plane_mut::<f32>(0).fill(0.5);
        mark_stereo_source(&mut source);
        let mut downmix = resampling::Context::get(
            source.format(),
            layout,
            48_000,
            source.format(),
            ChannelLayout::STEREO,
            48_000,
        )
        .unwrap();
        let stereo = stereo_from_program(&source, &mut downmix).unwrap();

        assert_eq!(stereo.channel_layout(), ChannelLayout::STEREO);
        assert_eq!(stereo.pts(), Some(17));
        for channel in 0..2 {
            assert_eq!(
                stereo.plane::<f32>(channel).as_ptr(),
                source.plane::<f32>(channel).as_ptr()
            );
        }
        drop(source);
        assert_eq!(stereo.plane::<f32>(0), &[0.5; 4]);
    }

    #[test]
    fn buffers_mono_and_surround_without_reordering_channels() {
        for layout in [ChannelLayout::MONO, ChannelLayout::_5POINT1] {
            let mut buffer = AudioFrameBuffer::new(48_000, 4);

            for pts in [240, 242] {
                let mut frame = frame::Audio::new(engine_audio_sample_format(), 2, layout);

                frame.set_rate(48_000);
                frame.set_pts(Some(pts));
                for channel in 0..layout.channels() as usize {
                    frame.plane_mut::<f32>(channel).fill(channel as f32 + 1.0);
                }

                let frames: Vec<_> = buffer.push(&frame).unwrap().into_iter().collect();

                if pts == 240 {
                    assert!(frames.is_empty());
                    continue;
                }

                assert_eq!(frames.len(), 1);
                assert_eq!(frames[0].pts(), Some(240));
                assert_eq!(frames[0].channel_layout(), layout);

                for channel in 0..layout.channels() as usize {
                    assert_eq!(frames[0].plane::<f32>(channel), &[channel as f32 + 1.0; 4]);
                }
            }

            assert!(buffer.finish().unwrap().is_empty());
        }
    }

    #[test]
    fn partial_frames_preserve_order_across_fifo_wrap_and_pad_only_the_tail() {
        let mut buffer = AudioFrameBuffer::new(48_000, 4);
        assert!(
            buffer
                .push(&audio(&[0.0, 1.0, 2.0], 100))
                .unwrap()
                .into_iter()
                .next()
                .is_none()
        );
        let first: Vec<_> = buffer
            .push(&audio(&[3.0, 4.0, 5.0], 103))
            .unwrap()
            .into_iter()
            .collect();
        let second: Vec<_> = buffer
            .push(&audio(&[6.0, 7.0, 8.0], 106))
            .unwrap()
            .into_iter()
            .collect();
        let tail = buffer.finish().unwrap();
        for (output, expected, pts) in [
            (&first[0], [0.0, 1.0, 2.0, 3.0], 100),
            (&second[0], [4.0, 5.0, 6.0, 7.0], 104),
            (&tail[0], [8.0, 0.0, 0.0, 0.0], 108),
        ] {
            assert_eq!(output.pts(), Some(pts));
            for channel in 0..2 {
                assert_eq!(output.plane::<f32>(channel), expected);
            }
        }
    }

    #[test]
    fn matching_frames_still_sanitize_nonfinite_samples_and_flush_discontinuities() {
        let mut buffer = AudioFrameBuffer::new(48_000, 4);
        assert!(
            buffer
                .push(&audio(&[1.0, 2.0], 10))
                .unwrap()
                .into_iter()
                .next()
                .is_none()
        );
        let output: Vec<_> = buffer
            .push(&audio(&[3.0, f32::NAN, f32::INFINITY, 4.0], 100))
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(output.len(), 2);
        assert_eq!(output[0].pts(), Some(10));
        assert_eq!(output[0].plane::<f32>(0), [1.0, 2.0, 0.0, 0.0]);
        assert_eq!(output[1].pts(), Some(100));
        assert_eq!(output[1].plane::<f32>(0), [3.0, 0.0, 0.0, 4.0]);
    }

    #[test]
    fn discontinuity_flushes_before_matching_frame_and_large_frames_are_split() {
        let mut buffer = AudioFrameBuffer::new(48_000, 4);
        assert!(
            buffer
                .push(&audio(&[1.0, 2.0], 10))
                .unwrap()
                .into_iter()
                .next()
                .is_none()
        );
        let matching = audio(&[3.0, 4.0, 5.0, 6.0], 100);
        let output: Vec<_> = buffer.push(&matching).unwrap().into_iter().collect();
        assert_eq!(output.len(), 2);
        assert_eq!(output[0].pts(), Some(10));
        assert_eq!(output[0].plane::<f32>(0), [1.0, 2.0, 0.0, 0.0]);
        assert_eq!(output[1].pts(), Some(100));
        assert_eq!(output[1].data(0).as_ptr(), matching.data(0).as_ptr());

        let output: Vec<_> = buffer
            .push(&audio(
                &[7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0],
                104,
            ))
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(output.len(), 2);
        assert_eq!(output[0].pts(), Some(104));
        assert_eq!(output[0].plane::<f32>(0), [7.0, 8.0, 9.0, 10.0]);
        assert_eq!(output[1].pts(), Some(108));
        assert_eq!(output[1].plane::<f32>(0), [11.0, 12.0, 13.0, 14.0]);
        let tail = buffer.finish().unwrap();
        assert_eq!(tail[0].pts(), Some(112));
        assert_eq!(tail[0].plane::<f32>(0), [15.0, 0.0, 0.0, 0.0]);
    }
}
