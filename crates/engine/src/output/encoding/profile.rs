//! A destination-free video/audio profile for output destinations.

use std::time::{Duration, Instant};

use anyhow::Result;
use ffmpeg_next::{codec, frame};

use crate::{AudioOutputMode, AudioTrackSettings, EncodingConfig, OutputConfig};

use super::{
    EncodeFrame, EncodedPacket, EncodingWorkers,
    audio::{AudioFrameBuffer, open_audio_encoder},
    video::{VideoGop, open_video_encoder},
};

pub(in crate::output) struct EncodingProfile {
    workers: EncodingWorkers,
    audio_buffer: Option<AudioFrameBuffer>,
    timing: Option<crate::output::diagnostics::PrimaryTiming>,
    video_time_base: ffmpeg_next::Rational,
}

#[derive(Clone)]
pub(in crate::output) struct RenditionParameters {
    pub video: codec::Parameters,
    pub audio: Vec<codec::Parameters>,
}

impl EncodingProfile {
    pub(in crate::output) fn open_shared(
        program: &OutputConfig,
        encode: &EncodingConfig,
        gop: VideoGop,
        audio_mode: AudioOutputMode,
        settings: &[AudioTrackSettings; 2],
        shared_audio: Option<Vec<codec::Parameters>>,
    ) -> Result<(Self, RenditionParameters)> {
        let global_header = true;
        let closed_gop = true;
        let mut cfg = program.clone();
        cfg.width = encode.width;
        cfg.height = encode.height;
        cfg.video_codec = encode.video_codec.clone();
        cfg.video_options = encode.video_options.clone();
        cfg.audio_codec = encode.audio_codec.clone();
        cfg.audio_options = encode.audio_options.clone();
        cfg.audio_bitrate = encode.audio_bitrate;
        cfg.audio_track_settings.clone_from(settings);
        let video = open_video_encoder(
            0,
            &cfg,
            global_header,
            None,
            (program.width, program.height),
            Some(gop),
            closed_gop,
        )?;
        let video_parameters = codec::Parameters::from(&video.encoder);
        let (audio_parameters, audio_streams) = if let Some(parameters) = shared_audio {
            (parameters, Vec::new())
        } else {
            let mut streams = audio_mode
                .layouts()
                .enumerate()
                .map(|(index, layout)| {
                    open_audio_encoder(index + 1, &cfg, global_header, None, layout)
                })
                .collect::<Result<Vec<_>>>()?;
            super::AudioOutputStream::use_frame_size(&mut streams, cfg.sample_rate);
            let parameters = streams
                .iter()
                .map(|audio| codec::Parameters::from(&audio.encoder))
                .collect();

            (parameters, streams)
        };
        let has_audio = !audio_streams.is_empty();
        let workers = EncodingWorkers::start(vec![video], audio_streams)?;

        Ok((
            Self {
                timing: (program.output_timing_diagnostics && log::log_enabled!(log::Level::Trace))
                    .then(|| {
                        crate::output::diagnostics::PrimaryTiming::new(
                            program.channel_id.unwrap_or_default(),
                        )
                    }),
                video_time_base: program.video_time_base,
                audio_buffer: has_audio
                    .then(|| AudioFrameBuffer::new(cfg.sample_rate, workers.audio_frame_size)),
                workers,
            },
            RenditionParameters {
                video: video_parameters,
                audio: audio_parameters,
            },
        ))
    }

    pub(in crate::output) fn open_copy_ladder(
        program: &OutputConfig,
        variants: &[crate::HlsVariant],
        gop: VideoGop,
        shared_audio: bool,
    ) -> Result<(Self, Vec<RenditionParameters>)> {
        let mut videos = Vec::with_capacity(variants.len());
        let mut audio = Vec::with_capacity(variants.len());
        let mut parameters = Vec::with_capacity(variants.len());
        let mut shared = None;

        for (index, variant) in variants.iter().enumerate() {
            let mut rendition;
            let video_program = if let Some(rate) = variant.format.frame_rate {
                rendition = program.clone();
                rendition.video_time_base = rate.invert();
                &rendition
            } else {
                program
            };

            let mut video = open_video_encoder(
                index * 2,
                video_program,
                true,
                Some(variant),
                (program.width, program.height),
                Some(gop),
                true,
            )?;
            video.set_copy_source_time_base(program.video_time_base);
            let video_parameters = codec::Parameters::from(&video.encoder);
            let audio_parameters = if let Some(shared) = &shared {
                codec::Parameters::clone(shared)
            } else {
                let stream = open_audio_encoder(
                    index * 2 + 1,
                    program,
                    true,
                    Some(variant),
                    variant
                        .format
                        .audio_layout
                        .unwrap_or(crate::ProgramAudioLayout::Stereo),
                )?;
                let parameters = codec::Parameters::from(&stream.encoder);
                if shared_audio {
                    shared = Some(parameters.clone());
                }
                audio.push(stream);

                parameters
            };

            videos.push(video);
            parameters.push(RenditionParameters {
                video: video_parameters,
                audio: vec![audio_parameters],
            });
        }

        super::AudioOutputStream::use_frame_size(&mut audio, program.sample_rate);
        let workers = EncodingWorkers::start(videos, audio)?;
        let audio_buffer = Some(AudioFrameBuffer::new(
            program.sample_rate,
            workers.audio_frame_size,
        ));

        Ok((
            Self {
                audio_buffer,
                workers,
                video_time_base: program.video_time_base,
                timing: None,
            },
            parameters,
        ))
    }

    pub(in crate::output) fn video_frame(
        &mut self,
        frame: &frame::Video,
        mut emit: impl FnMut(EncodedPacket) -> Result<()>,
    ) -> Result<()> {
        let entered = self.timing.as_mut().map(|timing| {
            timing.begin();
            Instant::now()
        });
        let timing = &mut self.timing;
        let result = self
            .workers
            .submit(EncodingWorkers::video_frame(frame)?, |packet| {
                let queued = entered.map(|_| Instant::now());
                let result = emit(packet);
                if let (Some(timing), Some(queued)) = (timing.as_mut(), queued) {
                    timing.packet(queued.elapsed());
                }
                result
            });
        if let (Some(timing), Some(entered)) = (self.timing.as_mut(), entered) {
            timing.finish(
                frame.pts(),
                self.video_time_base,
                entered,
                entered.elapsed(),
                Duration::ZERO,
            );
        }

        result
    }

    pub(in crate::output) fn audio(
        &mut self,
        frame: &frame::Audio,
        known_finite: bool,
        mut emit: impl FnMut(EncodedPacket) -> Result<()>,
    ) -> Result<()> {
        let Some(buffer) = &mut self.audio_buffer else {
            return Ok(());
        };

        for frame in buffer.push_with_finiteness(frame, known_finite)? {
            self.workers.submit(EncodeFrame::Audio(frame), &mut emit)?;
        }

        Ok(())
    }

    pub(in crate::output) fn audio_frame_size(&self) -> usize {
        self.workers.audio_frame_size
    }

    pub(in crate::output) fn finish(
        mut self,
        mut emit: impl FnMut(EncodedPacket) -> Result<()>,
    ) -> Result<()> {
        if let Some(buffer) = &mut self.audio_buffer {
            for frame in buffer.finish()? {
                self.workers.submit(EncodeFrame::Audio(frame), &mut emit)?;
            }
        }

        self.workers.finish(emit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn borrowed_audio_does_not_open_an_encoder_or_allocate_a_sample_buffer() {
        ffmpeg_next::init().unwrap();

        let program = OutputConfig::new(64, 64, 25, 48_000);
        let audio =
            open_audio_encoder(1, &program, true, None, crate::ProgramAudioLayout::Stereo).unwrap();
        let parameters = codec::Parameters::from(&audio.encoder);
        let encode = EncodingConfig {
            width: 64,
            height: 64,
            video_codec: "libx264".into(),
            video_options: [("preset".into(), "ultrafast".into())].into(),
            // Opening this encoder would fail: the borrowed parameters must suffice.
            audio_codec: "nonexistent-audio-encoder".into(),
            audio_options: Default::default(),
            audio_bitrate: program.audio_bitrate,
        };
        let (profile, returned) = EncodingProfile::open_shared(
            &program,
            &encode,
            VideoGop::Frames(25),
            AudioOutputMode::default(),
            &Default::default(),
            Some(vec![parameters]),
        )
        .unwrap();

        assert!(profile.audio_buffer.is_none());
        assert_eq!(profile.workers.audio_frame_size, 0);
        assert_eq!(returned.audio[0].id(), codec::Id::AAC);
        profile.finish(|_| Ok(())).unwrap();
    }
}
