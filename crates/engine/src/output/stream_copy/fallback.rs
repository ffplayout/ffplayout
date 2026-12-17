use anyhow::{Context, Result, ensure};
use ffmpeg_next::{Rescale, codec, frame, rescale};

use crate::{
    AudioOutputMode, EncodingConfig, LogoFade, OutputConfig, PlaybackControl, ProgramAudioLayout,
    SourceInputOptions,
    playout::{
        AudioRoute, ExternalAudioInput, PlaybackSkipped, Timeline, play_clip_with_audio_track,
    },
};

use super::{StreamCopy, Track};
use crate::output::{
    FrameOutput,
    encoding::{
        AudioOutputStream, EncodedPacket, EncodingProfile,
        audio::{AudioFrameBuffer, open_audio_encoder},
        video::VideoGop,
    },
};

pub(super) struct Source<'a> {
    pub path: &'a str,
    pub options: &'a SourceInputOptions,
    pub external_audio: Option<&'a str>,
    pub audio_track: Option<usize>,
    pub additional_audio: Option<&'a [Option<(&'a str, usize)>]>,
    pub seek: f64,
    pub duration: f64,
}

pub(super) fn transcode(
    copy: &mut StreamCopy,
    path: &str,
    options: &SourceInputOptions,
    seek: f64,
    duration: f64,
) -> Result<bool> {
    let baseline = copy.baseline.as_ref().context("missing copy baseline")?;
    let (mut config, encode) = profile(&baseline[0], &baseline[1])?;
    config.channel_id = copy.destinations[0].config.channel_id;
    let (profile, parameters) = EncodingProfile::open_shared(
        &config,
        &encode,
        segment_gop(copy)?,
        AudioOutputMode::Single(config.program_audio_layout),
        &Default::default(),
        None,
    )?;
    let tracks = [
        Track {
            parameters: parameters.video,
            index: baseline[0].index,
            time_base: baseline[0].time_base,
            frame_rate: baseline[0].frame_rate,
        },
        Track {
            parameters: parameters
                .audio
                .into_iter()
                .next()
                .context("missing fallback audio encoder")?,
            index: baseline[1].index,
            time_base: baseline[1].time_base,
            frame_rate: baseline[1].frame_rate,
        },
    ];
    copy.configure_tracks(&tracks, true)?;
    copy.tracks = Some(tracks);

    play_encoded(
        copy,
        profile,
        &config,
        2,
        false,
        Vec::new(),
        Source {
            path,
            options,
            external_audio: None,
            audio_track: None,
            additional_audio: None,
            seek,
            duration,
        },
    )
}

fn profile(video: &Track, audio: &Track) -> Result<(OutputConfig, EncodingConfig)> {
    let candidates: &[&str] = match video.parameters.id() {
        codec::Id::H264 => &["libx264"],
        codec::Id::HEVC => &["libx265"],
        codec::Id::AV1 => &["libsvtav1", "libaom-av1"],
        other => anyhow::bail!("no stream copy fallback encoder for {}", other.name()),
    };
    let video_codec = candidates
        .iter()
        .copied()
        .find(|name| codec::encoder::find_by_name(name).is_some())
        .with_context(|| {
            format!(
                "no available copy fallback encoder for {}",
                video.parameters.id().name()
            )
        })?;
    let audio_codec = match audio.parameters.id() {
        codec::Id::AAC => "aac",
        codec::Id::OPUS => "libopus",
        other => anyhow::bail!("no stream copy fallback encoder for {}", other.name()),
    };

    // SAFETY: the baseline owns both parameter allocations.
    let (width, height, rate, channels) = unsafe {
        let v = &*video.parameters.as_ptr();
        let a = &*audio.parameters.as_ptr();
        (v.width, v.height, a.sample_rate, a.ch_layout.nb_channels)
    };
    let fps = video.frame_rate;
    ensure!(
        width > 0 && height > 0 && rate > 0 && fps.numerator() > 0 && fps.denominator() > 0,
        "copy transcode fallback requires known video dimensions and frame rate and audio sample rate"
    );

    let mut config = OutputConfig::with_frame_rate(width as u32, height as u32, fps, rate as u32);
    let layout = match channels {
        1 => ProgramAudioLayout::Mono,
        2 => ProgramAudioLayout::Stereo,
        _ => anyhow::bail!("copy transcode fallback supports mono or stereo audio"),
    };
    config.program_audio_layout = layout;

    let encode = EncodingConfig {
        width: config.width,
        height: config.height,
        video_codec: video_codec.into(),
        video_options: match video_codec {
            "libx264" | "libx265" => [
                ("preset".into(), "veryfast".into()),
                ("tune".into(), "zerolatency".into()),
            ]
            .into(),
            "libsvtav1" => [("preset".into(), "9".into())].into(),
            "libaom-av1" => [
                ("cpu-used".into(), "8".into()),
                ("lag-in-frames".into(), "0".into()),
            ]
            .into(),
            _ => Default::default(),
        },
        audio_codec: audio_codec.into(),
        audio_options: Default::default(),
        audio_bitrate: config.audio_bitrate,
    };
    Ok((config, encode))
}

fn segment_gop(copy: &StreamCopy) -> Result<VideoGop> {
    match copy.destinations[0].target {
        super::CopyTarget::Hls {
            segment_seconds, ..
        } => Ok(VideoGop::ProgramSeconds(segment_seconds)),
        super::CopyTarget::Stream { .. } if copy.destinations[0].supports_stream_fallback() => {
            Ok(VideoGop::ProgramSeconds(2))
        }
        _ => anyhow::bail!("unsupported copy transcode fallback output"),
    }
}

pub(super) fn transcode_fixed(copy: &mut StreamCopy, source: Source<'_>) -> Result<bool> {
    let mut config = copy.destinations[0].config.clone();
    let largest = copy
        .fixed_variants
        .iter()
        .max_by_key(|variant| u64::from(variant.width) * u64::from(variant.height))
        .context("configured HLS ladder is empty")?;
    config.width = largest.width;
    config.height = largest.height;
    if copy
        .fixed_variants
        .iter()
        .any(|variant| variant.format.audio_layout == Some(ProgramAudioLayout::Surround51))
    {
        config.program_audio_layout = ProgramAudioLayout::Surround51;
    }
    let shared_audio = super::ladder::configured_shared_audio(&config);
    let companions = prepare_companion_audio(copy, &config, &source)?;
    let (profile, parameters) = EncodingProfile::open_copy_ladder(
        &config,
        &copy.fixed_variants,
        segment_gop(copy)?,
        shared_audio,
    )?;
    let mut tracks = Vec::with_capacity(parameters.len() * 2);
    for (index, parameters) in parameters.into_iter().enumerate() {
        tracks.push(Track {
            index: index * 2,
            time_base: rescale::TIME_BASE,
            frame_rate: copy.fixed_variants[index]
                .format
                .frame_rate
                .unwrap_or_else(|| config.frame_rate()),
            parameters: parameters.video,
        });
        tracks.push(Track {
            index: index * 2 + 1,
            time_base: rescale::TIME_BASE,
            frame_rate: ffmpeg_next::Rational(0, 1),
            parameters: parameters
                .audio
                .into_iter()
                .next()
                .context("missing fallback audio encoder")?,
        });
    }

    for (index, audio) in companions.iter().enumerate() {
        tracks.push(Track {
            index: copy.fixed_variants.len() * 2 + index,
            time_base: rescale::TIME_BASE,
            frame_rate: ffmpeg_next::Rational(0, 1),
            parameters: codec::Parameters::from(&audio.encoder.encoder),
        });
    }

    let stream_count = tracks.len();
    let ladder = super::ladder::Ladder::configured(copy, tracks);
    super::ladder::prepare_output(copy, &ladder)?;
    copy.ladder = Some(ladder);
    copy.ladder_transcoded = true;
    play_encoded(
        copy,
        profile,
        &config,
        stream_count,
        shared_audio,
        companions,
        source,
    )
}

fn prepare_companion_audio(
    copy: &StreamCopy,
    config: &OutputConfig,
    source: &Source<'_>,
) -> Result<Vec<CompanionAudio>> {
    if copy.fixed_audio.is_empty() {
        return Ok(Vec::new());
    }

    copy.fixed_audio
        .iter()
        .enumerate()
        .map(|(index, track)| {
            let location = source.additional_audio.map_or(
                Some((source.path, (track.source_track - 1) as usize)),
                |mapped| mapped[index],
            );
            let location = location.map(|(path, ordinal)| {
                if path == source.path {
                    CompanionSource::Embedded(ordinal)
                } else {
                    CompanionSource::Separate(path.to_owned(), ordinal)
                }
            });
            let encoder = open_audio_encoder(
                copy.fixed_variants.len() * 2 + index,
                config,
                true,
                None,
                ProgramAudioLayout::Stereo,
            )?;
            let buffer =
                AudioFrameBuffer::new(config.sample_rate, encoder.encoder.frame_size() as usize);

            Ok(CompanionAudio {
                location,
                input: None,
                encoder,
                buffer,
                timeline: Timeline::new(),
            })
        })
        .collect()
}

fn play_encoded(
    copy: &mut StreamCopy,
    profile: EncodingProfile,
    config: &OutputConfig,
    stream_count: usize,
    shared_audio: bool,
    companions: Vec<CompanionAudio>,
    source: Source<'_>,
) -> Result<bool> {
    copy.encoding_clip = true;

    let Source {
        path,
        options,
        external_audio,
        audio_track,
        additional_audio: _,
        seek,
        duration,
    } = source;
    let control = copy.control.for_copy_input(copy.slot_deadline);
    let audio_track = audio_track.unwrap_or(copy.audio_track);
    let interleave = stream_count > 2 || copy.destinations[0].supports_stream_fallback();
    let start = copy.timeline;
    let length = (duration * 1_000_000.0).round() as i64;
    let mut sink = PacketSink {
        copy,
        start,
        length,
        ends: vec![start; stream_count],
        first_video: vec![true; (stream_count - companions.len()) / 2],
        pending: (0..stream_count)
            .map(|_| std::collections::VecDeque::new())
            .collect(),
        shared_audio,
        interleave,
        buffered_bytes: 0,
        buffered_packets: 0,
    };
    let mut output = FallbackOutput {
        profile,
        sink: &mut sink,
        companions,
        config,
        control: &control,
        options,
    };
    let played = play_clip_with_audio_track(
        path,
        external_audio,
        options,
        config,
        &mut Timeline::new(),
        &mut output,
        Some(seek),
        Some(duration),
        None,
        LogoFade::default(),
        &control,
        Some(audio_track),
    );
    let FallbackOutput {
        profile,
        companions,
        ..
    } = output;

    let result = played
        .and_then(|()| profile.finish(|packet| sink.write(packet)))
        .and_then(|()| {
            for mut audio in companions {
                audio.finish(&mut sink)?;
            }
            Ok(())
        })
        .and_then(|()| sink.drain(true));
    if let Err(error) = result {
        sink.copy.timeline = sink.copy.timeline.max(sink.copy.last_end);
        if error.downcast_ref::<PlaybackSkipped>().is_some() || sink.copy.interrupted() {
            return Ok(false);
        }

        return Err(error).context("transcoding copy fallback");
    }

    let end = start + length;
    ensure!(
        sink.ends
            .iter()
            .enumerate()
            .all(|(index, pts)| !sink.active(index) || pts.abs_diff(end) <= 100_000),
        "copy fallback did not reach the scheduled A/V boundary"
    );
    sink.copy.timeline = end;

    Ok(sink.copy.wait_until(end))
}

struct PacketSink<'a> {
    copy: &'a mut StreamCopy,
    start: i64,
    length: i64,
    ends: Vec<i64>,
    first_video: Vec<bool>,
    pending: Vec<std::collections::VecDeque<ffmpeg_next::Packet>>,
    shared_audio: bool,
    interleave: bool,
    buffered_bytes: usize,
    buffered_packets: usize,
}

impl PacketSink<'_> {
    fn active(&self, stream: usize) -> bool {
        !self.shared_audio
            || stream <= 1
            || stream >= self.first_video.len() * 2
            || stream.is_multiple_of(2)
    }

    fn write(&mut self, encoded: EncodedPacket) -> Result<()> {
        let EncodedPacket {
            mut packet,
            stream,
            time_base,
        } = encoded;

        packet.rescale_ts(time_base, rescale::TIME_BASE);
        if stream < self.first_video.len() * 2 && stream.is_multiple_of(2) {
            if self.first_video[stream / 2] {
                ensure!(
                    packet.is_key() && packet.pts() == Some(0),
                    "copy fallback must begin with a keyframe on the common clock"
                );
                self.first_video[stream / 2] = false;
            }
            if packet.duration() <= 0 {
                packet.set_duration(1.rescale(time_base, rescale::TIME_BASE));
            }
        }

        // Keep the original single-output path. Multiple encoders can have
        // different delays, so wait for a packet from every active track.
        if !self.interleave {
            return self.send(packet, stream);
        }

        self.buffered_bytes += packet.size();
        self.buffered_packets += 1;
        ensure!(
            self.buffered_bytes <= 64 * 1024 * 1024 && self.buffered_packets <= 4096,
            "copy fallback encoders exceed the interleave buffer"
        );
        self.pending[stream].push_back(packet);

        self.drain(false)
    }

    fn drain(&mut self, finishing: bool) -> Result<()> {
        while finishing
            || self
                .pending
                .iter()
                .enumerate()
                .all(|(index, queue)| !self.active(index) || !queue.is_empty())
        {
            let Some(stream) = self
                .pending
                .iter()
                .enumerate()
                .filter_map(|(index, queue)| {
                    let packet = queue.front()?;
                    Some((
                        index,
                        packet.dts().or_else(|| packet.pts()).unwrap_or(i64::MIN),
                    ))
                })
                .min_by_key(|&(_, timestamp)| timestamp)
                .map(|(index, _)| index)
            else {
                break;
            };
            let packet = self.pending[stream]
                .pop_front()
                .expect("selected nonempty queue");

            self.buffered_bytes -= packet.size();
            self.buffered_packets -= 1;
            self.send(packet, stream)?;
        }

        Ok(())
    }

    fn send(&mut self, packet: ffmpeg_next::Packet, stream: usize) -> Result<()> {
        if !self
            .copy
            .write_packet(packet, stream, 0, self.length, self.start, &mut self.ends)?
        {
            return Err(PlaybackSkipped.into());
        }

        Ok(())
    }
}

struct FallbackOutput<'a, 'b> {
    profile: EncodingProfile,
    sink: &'a mut PacketSink<'b>,
    companions: Vec<CompanionAudio>,
    config: &'a OutputConfig,
    control: &'a PlaybackControl,
    options: &'a SourceInputOptions,
}

impl FrameOutput for FallbackOutput<'_, '_> {
    fn audio_frame_size(&self) -> usize {
        self.profile.audio_frame_size()
    }

    fn encode_video(&mut self, frame: &frame::Video) -> Result<()> {
        self.profile
            .video_frame(frame, |packet| self.sink.write(packet))
    }

    fn encode_audio(&mut self, frame: &frame::Audio) -> Result<()> {
        self.profile
            .audio(frame, false, |packet| self.sink.write(packet))?;
        if self.companions.is_empty() {
            return Ok(());
        }

        let end = frame
            .pts()
            .context("missing copy fallback audio timestamp")?
            + frame.samples() as i64;

        self.advance_copy_audio(end)
    }

    fn copy_audio_routes(
        &mut self,
        input: &ffmpeg_next::format::context::Input,
        timeline: &Timeline,
        origin_us: i64,
        seek_us: i64,
        duration: Option<f64>,
    ) -> Result<Vec<AudioRoute>> {
        let mut routes = Vec::new();

        for companion in &mut self.companions {
            companion.timeline = *timeline;
            companion.input = match &companion.location {
                Some(CompanionSource::Embedded(ordinal)) => ExternalAudioInput::embedded(
                    input,
                    *ordinal,
                    self.config,
                    timeline,
                    (origin_us, seek_us, duration),
                    &mut routes,
                )?,
                Some(CompanionSource::Separate(path, ordinal)) => {
                    let audio = self.options.open(path, Some(self.control))?;

                    if audio
                        .streams()
                        .filter(|stream| {
                            stream.parameters().medium() == ffmpeg_next::media::Type::Audio
                        })
                        .nth(*ordinal)
                        .is_none()
                    {
                        None
                    } else {
                        Some(ExternalAudioInput::from_input(
                            audio,
                            path,
                            self.config,
                            timeline,
                            Some(seek_us as f64 / 1_000_000.0),
                            duration,
                            Some(*ordinal),
                            Some(origin_us),
                        )?)
                    }
                }
                None => None,
            };
        }

        Ok(routes)
    }

    fn advance_copy_audio(&mut self, end: i64) -> Result<()> {
        for companion in &mut self.companions {
            let mut output = CompanionEncoder {
                encoder: &mut companion.encoder,
                buffer: &mut companion.buffer,
                sink: self.sink,
            };
            ExternalAudioInput::advance_copy_track(
                companion.input.as_mut(),
                self.config,
                &mut companion.timeline,
                &mut output,
                end,
                self.control,
            )?;
        }

        Ok(())
    }
}

enum CompanionSource {
    Embedded(usize),
    Separate(String, usize),
}

struct CompanionAudio {
    location: Option<CompanionSource>,
    input: Option<ExternalAudioInput>,
    encoder: AudioOutputStream,
    buffer: AudioFrameBuffer,
    timeline: Timeline,
}

impl CompanionAudio {
    fn finish(&mut self, sink: &mut PacketSink<'_>) -> Result<()> {
        for frame in self.buffer.finish()? {
            self.encoder
                .submit_and_drain(&frame, |packet, stream, time_base| {
                    sink.write(EncodedPacket {
                        packet,
                        stream,
                        time_base,
                    })
                })?;
        }
        self.encoder.flush_resampler(|packet, stream, time_base| {
            sink.write(EncodedPacket {
                packet,
                stream,
                time_base,
            })
        })?;
        self.encoder.encoder.send_eof()?;
        self.encoder.drain(|packet, stream, time_base| {
            sink.write(EncodedPacket {
                packet,
                stream,
                time_base,
            })
        })
    }
}

struct CompanionEncoder<'a, 'b> {
    encoder: &'a mut AudioOutputStream,
    buffer: &'a mut AudioFrameBuffer,
    sink: &'a mut PacketSink<'b>,
}

impl FrameOutput for CompanionEncoder<'_, '_> {
    fn audio_frame_size(&self) -> usize {
        self.encoder.encoder.frame_size() as usize
    }

    fn encode_video(&mut self, _frame: &frame::Video) -> Result<()> {
        anyhow::bail!("unexpected video on an HLS alternate audio track")
    }

    fn encode_audio(&mut self, frame: &frame::Audio) -> Result<()> {
        for frame in self.buffer.push(frame)? {
            self.encoder
                .submit_and_drain(&frame, |packet, stream, time_base| {
                    self.sink.write(EncodedPacket {
                        packet,
                        stream,
                        time_base,
                    })
                })?;
        }

        Ok(())
    }
}
