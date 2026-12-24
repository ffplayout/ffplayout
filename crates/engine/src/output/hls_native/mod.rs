//! FFmpeg adapter for the codec-independent ff-hls packager.
use std::{borrow::Cow, path::Path, sync::Arc};

use anyhow::{Context, Result, ensure};
use ff_hls::{Config, Cue, MediaPacket, Packager, RenditionConfig, Subtitle, http::HttpTarget};
use ffmpeg_next::{Packet, Rational, Rescale, format, rescale};

mod codecs;
mod container;
mod fmp4;
mod memory;

use crate::utils::{
    config::{HlsSubtitle, HlsVariant, OutputConfig},
    ffmpeg::reference_packet,
};

use codecs::Codecs;
use container::{ContainerWriter, Track};

pub(super) fn is_aac_lc(parameters: &ffmpeg_next::codec::Parameters) -> bool {
    codecs::aac_codec(parameters).as_deref() == Some("mp4a.40.2")
}

pub(super) fn segment_container(video: &str, audio: &str, container: Option<&str>) -> Result<bool> {
    crate::native_hls_copy_uses_fmp4(video, audio, container).map_err(anyhow::Error::msg)
}

pub(super) enum Resources {
    Local(Option<super::hls::HlsReplacement>),
    Http(Arc<super::mux::NetworkShutdown>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CopyAudioRendition {
    pub name: String,
    pub title: String,
    pub language: String,
    pub default: bool,
    pub autoselect: bool,
}

pub(super) struct NativeHls {
    packager: Packager<Packet, ContainerWriter>,
    time_bases: Vec<Rational>,
    renditions: usize,
    additional_audio: usize,
    codecs: Vec<Codecs>,
}

impl NativeHls {
    pub fn has_delivered(&self) -> bool {
        !self.packager.is_remote() || self.packager.has_published()
    }

    pub(super) fn copy_phase(&self) -> &'static str {
        if self.packager.copy_stalled() {
            "failed"
        } else if self.packager.has_published() {
            "running"
        } else {
            "connecting"
        }
    }

    pub fn new(
        template: &format::context::Output,
        path: &str,
        config: &OutputConfig,
        variants: &[HlsVariant],
        subtitle: Option<&HlsSubtitle>,
        timing: (u32, u32),
        resources: Resources,
    ) -> Result<Self> {
        Self::new_with_copy_audio(
            template,
            path,
            config,
            variants,
            subtitle,
            timing,
            (resources, Vec::new()),
        )
    }

    pub(super) fn new_with_copy_audio(
        template: &format::context::Output,
        path: &str,
        config: &OutputConfig,
        variants: &[HlsVariant],
        subtitle: Option<&HlsSubtitle>,
        (segment_seconds, list_size): (u32, u32),
        (resources, copy_audio): (Resources, Vec<CopyAudioRendition>),
    ) -> Result<Self> {
        let (replacement, http) = match resources {
            Resources::Local(replacement) => {
                ensure!(!path.contains("://"), "unsupported native HLS target");

                (replacement, None)
            }
            Resources::Http(shutdown) => {
                let auth = config
                    .hls_http_auth
                    .as_ref()
                    .map_err(|error| anyhow::anyhow!("{error}"))?;

                (
                    None,
                    Some(HttpTarget::new(
                        path,
                        move || shutdown.interrupted(),
                        auth.as_ref(),
                    )?),
                )
            }
        };

        ensure!(
            config.metadata_options.is_empty(),
            "native HLS does not yet support custom container metadata"
        );

        let path = Path::new(path);
        let parent = if http.is_some() {
            Path::new("")
        } else {
            path.parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
        };
        let stem = path
            .file_stem()
            .and_then(|value| value.to_str())
            .context("HLS output name missing")?;
        let mut renditions = Vec::new();
        let mut tracks = Vec::new();
        let mut codecs = Vec::new();
        let mut fragmented = None;

        for index in 0..variants.len().max(1) {
            let video = template
                .stream(index * 2)
                .context("native HLS video stream missing")?;
            let audio = template
                .stream(index * 2 + 1)
                .context("native HLS audio stream missing")?;
            let video_parameters = video.parameters();
            let audio_parameters = audio.parameters();

            let rendition_fragmented = segment_container(
                video_parameters.id().name(),
                audio_parameters.id().name(),
                config
                    .muxer_options
                    .get("hls_segment_type")
                    .map(String::as_str),
            )?;
            ensure!(
                fragmented.is_none_or(|value| value == rendition_fragmented),
                "native HLS renditions must use the same segment container"
            );
            fragmented = Some(rendition_fragmented);

            // SAFETY: the live template owns both codec parameter allocations.
            let (width, height, video_rate, audio_rate) = unsafe {
                let parameters = &*video_parameters.as_ptr();

                (
                    parameters.width as u32,
                    parameters.height as u32,
                    parameters.bit_rate.max(0) as u64,
                    (*audio_parameters.as_ptr()).bit_rate.max(0) as u64,
                )
            };
            let variant = variants.get(index);
            let bandwidth = variant
                .map_or(video_rate.max(config.video_maxrate()), |variant| {
                    variant.video_bitrate
                })
                .saturating_add(
                    audio_rate
                        .max(variant.map_or(config.audio_bitrate, |variant| variant.audio_bitrate)),
                );

            let declaration =
                (!rendition_fragmented).then(|| Codecs::new(&video_parameters, &audio_parameters));

            renditions.push(RenditionConfig {
                name: variant
                    .map_or(stem, |variant| variant.name.as_str())
                    .to_owned(),
                width,
                height,
                bandwidth: bandwidth.max(128_000) * 12 / 10,
                codecs: declaration
                    .as_ref()
                    .and_then(Codecs::value)
                    .unwrap_or_default(),
            });
            codecs.extend(declaration);
            tracks.push([
                Track {
                    parameters: video_parameters.clone(),
                    time_base: video.time_base(),
                },
                Track {
                    parameters: audio_parameters.clone(),
                    time_base: audio.time_base(),
                },
            ]);
        }

        let count = renditions.len();
        let surround_audio =
            config.audio_output_mode == crate::AudioOutputMode::StereoAndSurround51;
        let surround = if surround_audio {
            let stream = template
                .stream(count * 2)
                .context("native HLS surround stream missing")?;

            Some(Track {
                parameters: stream.parameters().clone(),
                time_base: stream.time_base(),
            })
        } else {
            None
        };
        if let Some(track) = &surround {
            crate::native_hls_uses_fmp4(
                tracks[0][0].parameters.id().name(),
                track.parameters.id().name(),
                config
                    .muxer_options
                    .get("hls_segment_type")
                    .map(String::as_str),
            )
            .map_err(anyhow::Error::msg)?;

            // SAFETY: the track owns these immutable codec parameters.
            let surround_rate = unsafe { (*track.parameters.as_ptr()).bit_rate.max(0) as u64 };
            let stereo_rate = unsafe { (*tracks[0][1].parameters.as_ptr()).bit_rate.max(0) as u64 };
            let difference = surround_rate.saturating_sub(stereo_rate) * 12 / 10;

            for rendition in &mut renditions {
                rendition.bandwidth = rendition.bandwidth.saturating_add(difference);
            }
        }
        let mut additional_audio: Vec<_> = surround.into_iter().collect();
        for index in 1..copy_audio.len() {
            let stream = template
                .stream(count * 2 + index - 1)
                .context("missing alternate HLS audio stream")?;
            let parameters = stream.parameters();

            ensure!(
                segment_container(
                    tracks[0][0].parameters.id().name(),
                    parameters.id().name(),
                    config
                        .muxer_options
                        .get("hls_segment_type")
                        .map(String::as_str)
                )? == fragmented.unwrap_or_default(),
                "all HLS audio renditions must use the same segment container"
            );
            additional_audio.push(Track {
                parameters,
                time_base: stream.time_base(),
            });
        }
        let additional_audio_count = additional_audio.len();
        let audio_settings = config.audio_track_settings.clone();
        let shared_audio = surround_audio
            || config
                .muxer_options
                .get("hls_shared_audio")
                .is_some_and(|value| value == "1");
        let config = Config {
            directory: parent.to_owned(),
            shared_audio,
            surround_audio,
            renditions,
            subtitle: subtitle.map(|subtitle| Subtitle {
                name: subtitle.name.clone(),
                language: subtitle.language.clone(),
                default: subtitle.default,
            }),
            master_playlist: (!variants.is_empty()
                || subtitle.is_some()
                || shared_audio
                || config
                    .muxer_options
                    .get("hls_copy_source_variants")
                    .is_some_and(|value| value == "1"))
            .then(|| "master.m3u8".to_owned()),
            segment_seconds,
            video_fps: f64::from(config.frame_rate()).ceil() as u32,
            list_size,
            delete_threshold: config
                .muxer_options
                .get("hls_delete_threshold")
                .map(|value| value.parse::<u32>())
                .transpose()
                .context("invalid native HLS delete threshold")?
                .unwrap_or(1),
            program_date_time: config
                .muxer_options
                .get("hls_flags")
                .is_some_and(|flags| flags.split('+').any(|flag| flag == "program_date_time")),
        };
        let counters = replacement
            .as_ref()
            .map(|previous| (previous.next_sequence, previous.discontinuity_sequence));
        let writer = ContainerWriter::new(
            tracks,
            fragmented.unwrap_or_default(),
            config.shared_audio,
            (additional_audio, copy_audio),
            audio_settings,
            replacement,
            http,
        );
        let packager = if let Some((next, discontinuities)) = counters {
            Packager::new_replacing(config, writer, next, discontinuities)?
        } else {
            Packager::new(config, writer)?
        };

        Ok(Self {
            packager,
            time_bases: template
                .streams()
                .map(|stream| stream.time_base())
                .collect(),
            renditions: count,
            additional_audio: additional_audio_count,
            codecs,
        })
    }

    pub(super) fn cut_copy(&mut self, boundary: i64) -> Result<()> {
        self.packager.change_configuration(boundary, |_| {})
    }

    pub(super) fn set_copy_bandwidths(&mut self, bandwidths: impl IntoIterator<Item = u64>) {
        self.packager.set_copy_bandwidths(bandwidths);
    }

    pub(super) fn enable_stream_copy(&mut self) {
        self.packager.enable_stream_copy();
    }

    pub(super) fn set_copy_parameters(
        &mut self,
        boundary_us: i64,
        video: ffmpeg_next::codec::Parameters,
        audio: ffmpeg_next::codec::Parameters,
    ) -> Result<()> {
        self.set_copy_ladder_parameters(boundary_us, vec![video, audio])
    }

    pub(super) fn set_copy_ladder_parameters(
        &mut self,
        boundary_us: i64,
        mut parameters: Vec<ffmpeg_next::codec::Parameters>,
    ) -> Result<()> {
        ensure!(
            parameters.len() == self.renditions * 2 + self.additional_audio,
            "copy configuration must preserve the HLS track topology"
        );
        let additional = parameters
            .split_off(self.renditions * 2)
            .into_iter()
            .map(|parameters| Track {
                parameters,
                time_base: rescale::TIME_BASE,
            })
            .collect();
        let mut metadata = Vec::with_capacity(self.renditions);
        let mut tracks = Vec::with_capacity(self.renditions);

        let mut parameters = parameters.into_iter();
        let pairs = std::iter::from_fn(|| Some([parameters.next()?, parameters.next()?]));
        for (index, [video, audio]) in pairs.enumerate() {
            // SAFETY: video owns these parameters.
            let (width, height) = unsafe {
                let video = &*video.as_ptr();
                (video.width as u32, video.height as u32)
            };
            let declaration = self.codecs.get_mut(index).map(|codecs| {
                *codecs = Codecs::new(&video, &audio);

                codecs.value().unwrap_or_default()
            });
            metadata.push((width, height, declaration.unwrap_or_default()));
            tracks.push([
                Track {
                    parameters: video,
                    time_base: rescale::TIME_BASE,
                },
                Track {
                    parameters: audio,
                    time_base: rescale::TIME_BASE,
                },
            ]);
        }

        self.packager.change_configuration(boundary_us, |writer| {
            writer.set_copy_tracks(tracks, additional);
        })?;

        for (index, (width, height, declaration)) in metadata.into_iter().enumerate() {
            self.packager.set_copy_video_size(index, width, height);
            self.packager.set_codecs(index, declaration)?;
        }

        Ok(())
    }

    pub fn write(&mut self, packet: &Packet) -> Result<()> {
        self.write_packet(Cow::Borrowed(packet))
    }

    pub(super) fn write_owned(&mut self, payload: Packet) -> Result<()> {
        self.write_packet(Cow::Owned(payload))
    }

    fn write_packet(&mut self, payload: Cow<'_, Packet>) -> Result<()> {
        let packet = payload.as_ref();
        let stream = packet.stream();
        let time_base = *self
            .time_bases
            .get(stream)
            .context("native HLS stream missing")?;
        let pts = packet.pts().context("native HLS requires packet PTS")?;
        let pts_us = pts.rescale(time_base, rescale::TIME_BASE);
        let duration_us = packet.duration().rescale(time_base, rescale::TIME_BASE);
        let is_additional_audio =
            (self.renditions * 2..self.renditions * 2 + self.additional_audio).contains(&stream);

        if stream >= self.renditions * 2 && !is_additional_audio {
            return self.packager.write_cue(Cue {
                start_ms: pts_us / 1000,
                end_ms: (pts_us + duration_us) / 1000,
                text: std::str::from_utf8(packet.data().context("subtitle payload missing")?)?
                    .to_owned(),
            });
        }

        if !is_additional_audio
            && let Some(codecs) = self
                .codecs
                .get_mut(stream / 2)
                .and_then(|codecs| codecs.observe(packet))
        {
            self.packager.set_codecs(stream / 2, codecs)?;
        }

        self.packager.write(MediaPacket {
            stream,
            pts_us,
            dts_us: packet
                .dts()
                .unwrap_or(pts)
                .rescale(time_base, rescale::TIME_BASE),
            duration_us,
            keyframe: packet.is_key(),
            bytes: packet.size(),
            payload: match payload {
                Cow::Borrowed(packet) => reference_packet(packet)?,
                Cow::Owned(packet) => packet,
            },
        })
    }

    pub fn finish(&mut self) -> Result<()> {
        self.packager.finish()
    }
}
