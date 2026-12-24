use std::{
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use ffmpeg_next::{Dictionary, Packet, Rational, Rescale, codec, ffi, format, media, rescale};

mod fallback;
mod input;
mod ladder;
mod silence;
#[cfg(test)]
mod tests;
mod worker;

use crate::{
    OutputConfig, PlaybackControl, SourceInputOptions,
    utils::{
        ffmpeg::{reference_packet, unopened_output},
        helper::{is_network_url, open_network_output_with_callback},
    },
};

use self::{
    input::{Interleave, PacketInput},
    silence::Silence,
    worker::{CopyWorker, Message},
};

use super::{
    hls::{HlsSession, master_playlist_path, resolved_variant_playlist_path},
    hls_native::{CopyAudioRendition, NativeHls, Resources, segment_container},
    mux::NetworkShutdown,
    parallel::CopyTracks,
};

#[derive(Clone)]
pub enum CopyTarget {
    Hls {
        path: String,
        segment_seconds: u32,
        list_size: u32,
    },
    Stream {
        path: String,
        muxer: String,
    },
}

struct Destination {
    id: i32,
    target: CopyTarget,
    config: OutputConfig,
    worker: Option<CopyWorker>,
    retired: bool,
}

enum Writer {
    Hls {
        output: Box<NativeHls>,
        _session: Option<HlsSession>,
    },
    Stream(format::context::Output),
}

#[derive(Clone)]
struct Track {
    index: usize,
    time_base: Rational,
    frame_rate: Rational,
    parameters: codec::Parameters,
}

impl Track {
    fn new(stream: format::stream::Stream<'_>) -> Self {
        let time_base = stream.time_base();
        Self {
            index: stream.index(),
            time_base,
            frame_rate: stream.avg_frame_rate(),
            parameters: stream.parameters().clone(),
        }
    }

    fn matches(&self, other: &Self) -> bool {
        // SAFETY: both tracks own their codec parameters and their extradata.
        unsafe {
            let a = &*self.parameters.as_ptr();
            let b = &*other.parameters.as_ptr();

            self.frame_rate == other.frame_rate
                && a.codec_id == b.codec_id
                && a.width == b.width
                && a.height == b.height
                && a.format == b.format
                && a.profile == b.profile
                && a.level == b.level
                && a.sample_rate == b.sample_rate
                && a.field_order == b.field_order
                && Rational::from(a.framerate) == Rational::from(b.framerate)
                && ffi::av_channel_layout_compare(&a.ch_layout, &b.ch_layout) == 0
                && a.extradata_size == b.extradata_size
                && (a.extradata_size == 0 || codec_headers(a) == codec_headers(b))
        }
    }
}

unsafe fn codec_headers(parameters: &ffi::AVCodecParameters) -> &[u8] {
    // SAFETY: callers borrow initialized FFmpeg parameters.
    unsafe { std::slice::from_raw_parts(parameters.extradata, parameters.extradata_size as usize) }
}

struct VideoFiller {
    input: PacketInput,
    track: Track,
    start: i64,
    origin: Option<i64>,
    pending: Option<Packet>,
}

pub enum FolderClipResult {
    Played,
    Interrupted,
    Skipped(anyhow::Error),
}

/// Owns muxers and the program clock across successive playlist items.
pub struct StreamCopy {
    destinations: Vec<Destination>,
    tracks: Option<[Track; 2]>,
    fallback_enabled: bool,
    baseline: Option<[Track; 2]>,
    ladder_mode: bool,
    fixed_variants: Vec<crate::HlsVariant>,
    fixed_audio: Vec<crate::HlsCopyAudioTrack>,
    ladder_transcoded: bool,
    ladder: Option<ladder::Ladder>,
    timeline: i64,
    last_end: i64,
    last_dts: Vec<Option<i64>>,
    wall_start: Instant,
    control: PlaybackControl,
    paced: bool,
    opened: bool,
    filler: Option<String>,
    audio_track: usize,
    slot_deadline: Option<Instant>,
    checking_folder_input: bool,
    on_clip_start: Option<Box<dyn FnOnce(bool) + Send>>,
    encoding_clip: bool,
}

impl StreamCopy {
    pub fn new(
        targets: Vec<(i32, CopyTarget, OutputConfig)>,
        control: PlaybackControl,
    ) -> Result<Self> {
        ensure!(!targets.is_empty(), "copy mode requires an output");

        crate::init_ffmpeg(&targets[0].2)?;

        for (id, _, config) in &targets {
            config.output_status.set(*id, "connecting", None);
        }

        let paced = targets.iter().any(|(_, target, _)| match target {
            CopyTarget::Hls { .. } => true,
            CopyTarget::Stream { path, .. } => is_network_url(path),
        });

        Ok(Self {
            destinations: targets
                .into_iter()
                .map(|(id, target, config)| Destination {
                    id,
                    target,
                    config,
                    worker: None,
                    retired: false,
                })
                .collect(),
            tracks: None,
            fallback_enabled: false,
            baseline: None,
            ladder_mode: false,
            fixed_variants: Vec::new(),
            fixed_audio: Vec::new(),
            ladder_transcoded: false,
            ladder: None,
            timeline: 0,
            last_end: 0,
            last_dts: vec![None; 2],
            wall_start: Instant::now(),
            control,
            paced,
            opened: false,
            filler: None,
            audio_track: 0,
            slot_deadline: None,
            checking_folder_input: false,
            on_clip_start: None,
            encoding_clip: false,
        })
    }

    pub fn select_audio_track(&mut self, ordinal: u32) -> Result<()> {
        ensure!(
            !self.opened
                && (1..=64).contains(&ordinal)
                && (ordinal == 1 || !self.ladder_mode || self.fallback_enabled),
            "invalid copy audio track selection"
        );
        crate::HlsCopyAudioTrack::validate_group(&self.fixed_audio, ordinal)
            .map_err(anyhow::Error::msg)?;

        self.audio_track = (ordinal - 1) as usize;

        Ok(())
    }

    pub fn set_filler(&mut self, path: Option<String>) {
        self.filler = path;
    }

    pub fn stopping(&self) -> bool {
        self.control.restart_or_shutdown_requested()
    }

    /// Play compatible filler up to the broadcast boundary. When there is no
    /// filler, hold the program clock during the wait instead of opening an
    /// empty source or sending the next day's first clip early.
    pub fn pad_until(&mut self, deadline: Instant) -> Result<()> {
        self.slot_deadline = Some(deadline);
        let filler = self.filler.clone();
        let remaining = deadline.saturating_duration_since(Instant::now());
        let interrupted = self.control.copy_io_interrupted();

        let result = if remaining.is_zero() || interrupted {
            Ok(true)
        } else if let Some(path) = filler {
            self.play_clip(
                &path,
                &SourceInputOptions::default(),
                0.0,
                remaining.as_secs_f64(),
            )
        } else {
            Ok(true)
        };

        // A filler can have no complete keyframe or audio access unit in the
        // time left. Let the regular playlist resume at the same deadline.
        let should_wait = match result {
            Ok(played) => played || Instant::now() >= deadline,
            Err(error) => {
                if Instant::now() < deadline {
                    log::warn!("Stream copy rollover filler: {error:#}");
                }

                true
            }
        };

        self.slot_deadline = None;
        self.timeline = self.timeline.max(self.last_end);

        if should_wait && !interrupted {
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());

                if remaining.is_zero() || self.interrupted() {
                    break;
                }

                thread::sleep(remaining.min(Duration::from_millis(10)));
            }
        }

        if let Some(anchor) =
            Instant::now().checked_sub(Duration::from_micros(self.timeline.max(0) as u64))
        {
            self.wall_start = anchor;
        }

        Ok(())
    }

    pub fn enable_transcode_fallback(&mut self) -> Result<()> {
        ensure!(
            !self.opened
                && self.destinations.len() == 1
                && (matches!(self.destinations[0].target, CopyTarget::Hls { .. })
                    || self.destinations[0].supports_stream_fallback()),
            "copy transcode fallback requires one native HLS, RTMP, SRT or UDP output"
        );
        let destination = &mut self.destinations[0];
        if matches!(&destination.target, CopyTarget::Stream { muxer, .. } if muxer == "mpegts") {
            destination
                .config
                .muxer_options
                .entry("mpegts_flags".into())
                .or_default()
                .push_str("+initial_discontinuity");
            destination
                .config
                .muxer_options
                .insert("mpegts_copyts".into(), "1".into());
        }
        if destination.supports_stream_fallback() {
            destination
                .config
                .muxer_options
                .insert("avoid_negative_ts".into(), "disabled".into());
        }
        self.fallback_enabled = true;

        Ok(())
    }

    pub fn enable_hls_source_variants(&mut self) -> Result<()> {
        ensure!(
            !self.opened
                && (self.audio_track == 0 || self.fallback_enabled)
                && self.destinations.len() == 1
                && matches!(self.destinations[0].target, CopyTarget::Hls { .. }),
            "HLS source variants require a single native HLS output and source audio track 1 or transcode fallback"
        );
        self.destinations[0]
            .config
            .muxer_options
            .insert("hls_copy_source_variants".into(), "1".into());
        self.ladder_mode = true;

        Ok(())
    }

    /// Keep the native HLS ladder fixed to the destination's encoder configuration.
    pub fn configure_hls_copy_ladder(&mut self, variants: Vec<crate::HlsVariant>) -> Result<()> {
        ensure!(
            !self.opened
                && self.destinations.len() == 1
                && self.fallback_enabled
                && !variants.is_empty(),
            "a configured HLS copy ladder requires a single destination and transcode fallback"
        );
        let destination = &self.destinations[0];
        let CopyTarget::Hls {
            segment_seconds, ..
        } = destination.target
        else {
            anyhow::bail!("a configured HLS copy ladder requires native HLS");
        };
        for variant in &variants {
            variant
                .format
                .validate(
                    destination.config.frame_rate(),
                    segment_seconds,
                    ladder::configured_shared_audio(&destination.config),
                )
                .map_err(anyhow::Error::msg)?;
        }
        self.fixed_variants = variants;

        Ok(())
    }

    pub fn configure_hls_copy_audio(
        &mut self,
        tracks: Vec<crate::HlsCopyAudioTrack>,
    ) -> Result<()> {
        ensure!(
            !self.opened
                && !self.fixed_variants.is_empty()
                && ladder::configured_shared_audio(&self.destinations[0].config),
            "additional audio requires a fixed HLS copy ladder with shared audio"
        );
        crate::HlsCopyAudioTrack::validate_group(&tracks, (self.audio_track + 1) as u32)
            .map_err(anyhow::Error::msg)?;
        self.fixed_audio = tracks;

        Ok(())
    }

    /// A folder can skip an unusable input until the first output operation.
    /// Once the worker or clock may have changed, propagate errors to the supervisor.
    pub fn play_folder_clip(
        &mut self,
        path: &str,
        options: &SourceInputOptions,
        duration: f64,
    ) -> Result<FolderClipResult> {
        self.play_folder_clip_with_start(path, options, duration, || {})
    }

    /// Notify the caller only once a destination has accepted the first packet.
    pub fn play_folder_clip_with_start(
        &mut self,
        path: &str,
        options: &SourceInputOptions,
        duration: f64,
        on_start: impl FnOnce() + Send + 'static,
    ) -> Result<FolderClipResult> {
        self.play_folder_clip_with_mode(path, options, duration, move |_| on_start())
    }

    /// The callback receives true when the accepted packets were encoded.
    pub fn play_folder_clip_with_mode(
        &mut self,
        path: &str,
        options: &SourceInputOptions,
        duration: f64,
        on_start: impl FnOnce(bool) + Send + 'static,
    ) -> Result<FolderClipResult> {
        self.checking_folder_input = true;
        let result = self.play_clip_with_mode(path, options, 0.0, duration, on_start);
        let checking = std::mem::take(&mut self.checking_folder_input);

        match result {
            Ok(true) => Ok(FolderClipResult::Played),
            Ok(false) => Ok(FolderClipResult::Interrupted),
            Err(error) if checking => Ok(FolderClipResult::Skipped(error)),
            Err(error) => Err(error),
        }
    }

    /// Report the playback mode once the first packet is accepted.
    pub fn play_clip_with_mode(
        &mut self,
        path: &str,
        options: &SourceInputOptions,
        seek: f64,
        duration: f64,
        on_start: impl FnOnce(bool) + Send + 'static,
    ) -> Result<bool> {
        self.on_clip_start = Some(Box::new(on_start));
        self.encoding_clip = false;
        let result = self.play_clip(path, options, seek, duration);

        self.on_clip_start = None;
        self.encoding_clip = false;

        result
    }

    /// Returns false if playback was interrupted by a control request.
    pub fn play_clip(
        &mut self,
        path: &str,
        options: &SourceInputOptions,
        seek: f64,
        duration: f64,
    ) -> Result<bool> {
        ensure!(
            !path.is_empty(),
            "copy mode requires compatible pre-encoded media for this slot"
        );
        ensure!(
            seek.is_finite() && seek >= 0.0 && duration.is_finite() && duration > 0.0,
            "invalid copy clip range"
        );

        if self.ladder_mode || !self.fixed_variants.is_empty() {
            ensure!(
                !self.fallback_enabled || !self.fixed_variants.is_empty(),
                "combining source variants with fallback requires a configured HLS ladder"
            );
            return ladder::play(self, path, options, seek, duration);
        }

        let control = self.control.clone();
        let deadline = self.slot_deadline;
        let input = match options.open_packets(path, move || {
            control.copy_io_interrupted()
                || deadline.is_some_and(|deadline| Instant::now() >= deadline)
        }) {
            Ok(input) => input,
            Err(_) if self.interrupted() => return Ok(false),
            Err(error) => return Err(error).context("opening copy input"),
        };
        let single_video_track = self.fallback_enabled
            && input
                .streams()
                .filter(|s| s.parameters().medium() == media::Type::Video)
                .count()
                == 1;
        let video = Track::new(
            input
                .streams()
                .find(|stream| stream.parameters().medium() == media::Type::Video)
                .context("copy input has no video track in the demuxer headers")?,
        );
        let audio = input
            .streams()
            .filter(|stream| stream.parameters().medium() == media::Type::Audio)
            .nth(self.audio_track)
            .map(Track::new);
        let missing_audio = audio.is_none();
        let audio = audio
            .or_else(|| {
                self.tracks.as_ref().map(|previous| Track {
                    index: usize::MAX,
                    ..previous[1].clone()
                })
            })
            .context(
                "copy input is missing audio and no output audio track has been established",
            )?;
        let mut tracks = [video, audio];
        let [video, audio] = &mut tracks;
        let (mut input, start) =
            match PacketInput::prepare(input, video, (!missing_audio).then_some(audio), seek) {
                Err(_) if self.interrupted() => return Ok(false),
                result => result?,
            };
        if self.fallback_enabled
            && self.slot_deadline.is_none()
            && let Some(baseline) = &self.baseline
            && !tracks
                .iter()
                .zip(baseline)
                .all(|(track, established)| track.matches(established))
        {
            ensure!(
                single_video_track && !is_network_url(path),
                "copy transcode fallback requires a local clip with a single video track"
            );
            drop(input);

            log::info!(channel = self.destinations[0].config.channel_id.unwrap_or_default();
                        "Transcoding clip because its tracks differ from the initial copy profile");

            return fallback::transcode(self, path, options, seek, duration);
        }

        let silence = Silence::from_track(&tracks[1]);

        ensure!(
            !missing_audio || silence.is_some(),
            "no compatible pre-encoded silence for the missing audio track"
        );

        let requested = start + (seek * 1_000_000.0).round() as i64;
        let length = (duration * 1_000_000.0).round() as i64;
        let mut source_start = None;
        let mut source_end = [0; 2];
        let mut audio_prefix = Vec::new();
        let mut prefix_bytes = 0;
        let mut offset = 0;
        let mut passed_cut = [false, missing_audio];

        let mut interleave = Interleave::default();
        let mut video_filler = None;
        let mut silence_end = i64::MIN;
        let mut last_video_dts = i64::MIN;
        let mut video_probe = None;
        let mut next_video_dts = i64::MIN;
        let mut confirmed_video_end = false;
        let mut video_probe_failed = false;

        loop {
            if self.interrupted() {
                self.timeline = self.timeline.max(self.last_end);
                return Ok(false);
            }

            let (index, packet) = match interleave.next(&mut input, &tracks, passed_cut) {
                Ok(Some(item)) => item,
                Ok(None) => break,
                Err(_) if self.interrupted() => {
                    self.timeline = self.timeline.max(self.last_end);
                    return Ok(false);
                }
                Err(error) => return Err(error).context("reading copy input packet"),
            };

            let pts = packet.pts().context("copy packet has no PTS")?;
            let dts = packet.dts().unwrap_or(pts);

            if source_start.is_none() {
                if index == 1 {
                    prefix_bytes += packet.size();
                    ensure!(
                        audio_prefix.len() < 1024 && prefix_bytes <= 8 * 1024 * 1024,
                        "copy input did not reach a video keyframe within the audio buffer limit"
                    );
                    audio_prefix.push(packet);

                    continue;
                }

                if index != 0 || !packet.is_key() {
                    continue;
                }

                ensure!(
                    seek == 0.0 || pts <= requested,
                    "copy clip in-point has no preceding video keyframe"
                );
                if self.slot_deadline.is_some()
                    && let Some(previous) = &self.tracks
                {
                    ensure!(
                        tracks
                            .iter()
                            .zip(previous)
                            .all(|(track, old)| track.matches(old)),
                        "rollover filler does not match the active copy tracks"
                    );
                }

                self.configure(&tracks)?;

                if self.fallback_enabled && self.slot_deadline.is_none() && self.baseline.is_none()
                {
                    self.baseline = Some(tracks.clone());
                }

                self.tracks = Some(tracks.clone());
                if !self.opened {
                    self.wall_start = Instant::now();
                    self.opened = true;
                }
                source_start = Some(pts);
                offset = self.timeline - pts;
                if let Some(last) = self.last_dts[0] {
                    offset = offset.max(last + 1 - dts);
                }

                source_end = [pts + offset; 2];

                for audio in audio_prefix.drain(..) {
                    if !self.pad_audio_before(
                        &audio,
                        pts,
                        length,
                        offset,
                        silence.as_ref(),
                        &mut source_end,
                    )? || !self.write_packet(audio, 1, pts, length, offset, &mut source_end)?
                    {
                        return Ok(false);
                    }
                }
            }

            let origin = source_start.context("copy clip start is missing")?;
            passed_cut[index] |= if index == 0 {
                pts >= origin + length || pts + packet.duration() > origin + length + 1
            } else {
                dts >= origin + length
            };

            if passed_cut[index] {
                if passed_cut == [true; 2] {
                    break;
                }

                continue;
            }

            let clock = (dts + offset).min(self.timeline + length);
            let pad = if index == 1 {
                // Some demuxers flush a final audio packet after many seconds
                // of video. A packet that overlaps emitted silence cannot be
                // inserted retroactively or trimmed without decoding.
                if pts + offset < silence_end {
                    continue;
                }

                let audio_leads_video = !passed_cut[0] && clock > source_end[0] + 100_000;

                // For local files, a second demuxer can verify a long video
                // tail without holding all intervening audio packets in memory.
                if audio_leads_video
                    && !interleave.has_queued_video()
                    && !interleave.video_exhausted()
                    && !confirmed_video_end
                    && !video_probe_failed
                    && next_video_dts <= last_video_dts
                    && !is_network_url(path)
                {
                    if video_probe.is_none() {
                        let control = self.control.clone();
                        let deadline = self.slot_deadline;

                        video_probe = options
                            .open_packets(path, move || {
                                control.copy_io_interrupted()
                                    || deadline.is_some_and(|deadline| Instant::now() >= deadline)
                            })
                            .ok();
                        video_probe_failed = video_probe.is_none();
                    }

                    if let Some(probe) = &mut video_probe {
                        while !self.interrupted() {
                            let mut candidate = Packet::empty();

                            match candidate.read(probe) {
                                Ok(()) if candidate.stream() == tracks[0].index => {
                                    let Some(dts) = candidate.dts().or_else(|| candidate.pts())
                                    else {
                                        video_probe_failed = true;
                                        break;
                                    };
                                    next_video_dts =
                                        dts.rescale(tracks[0].time_base, rescale::TIME_BASE);

                                    if next_video_dts > last_video_dts {
                                        break;
                                    }
                                }
                                Ok(()) => {}
                                Err(ffmpeg_next::Error::Eof) => {
                                    confirmed_video_end = true;
                                    break;
                                }
                                Err(_) => {
                                    video_probe_failed = true;
                                    break;
                                }
                            }
                        }
                    }
                }

                if audio_leads_video && (interleave.video_exhausted() || confirmed_video_end) {
                    let gap = (clock - source_end[0]) as f64 / 1_000_000.0;

                    if !self
                        .fill_video_until(
                            &tracks[0],
                            &mut video_filler,
                            None,
                            clock,
                            self.timeline + length,
                            &mut source_end,
                        )
                        .map_err(|error| {
                            anyhow::anyhow!(
                                "copy video ended {gap:.3}s before the remaining audio: {error:#}"
                            )
                        })?
                    {
                        self.timeline = self.timeline.max(self.last_end);

                        return Ok(false);
                    }
                }

                self.pad_audio_before(
                    &packet,
                    origin,
                    length,
                    offset,
                    silence.as_ref(),
                    &mut source_end,
                )?
            } else {
                last_video_dts = dts;

                if clock > source_end[1] + 100_000 || missing_audio {
                    let previous_end = source_end[1];
                    let played = self.fill_audio_gap(clock, silence.as_ref(), &mut source_end)?;
                    if source_end[1] > previous_end {
                        silence_end = source_end[1];
                    }
                    played
                } else {
                    true
                }
            };

            if !pad || !self.write_packet(packet, index, origin, length, offset, &mut source_end)? {
                self.timeline = source_end
                    .into_iter()
                    .max()
                    .unwrap_or_default()
                    .max(self.timeline);

                return Ok(false);
            }
        }

        ensure!(
            source_start.is_some(),
            "copy clip contains no independently decodable video start"
        );
        let end = self.timeline + length;

        // A reference picture at or beyond the out-point can precede
        // earlier B-pictures in decode order. Once it is omitted, the
        // decoder holds the last presented picture until the scheduled cut.
        if !passed_cut[0] && source_end[0] < end - 100_000 {
            let gap = (end - source_end[0]) as f64 / 1_000_000.0;

            if !self
                .fill_video_until(
                    &tracks[0],
                    &mut video_filler,
                    silence.as_ref(),
                    end,
                    end,
                    &mut source_end,
                )
                .map_err(|error| {
                    anyhow::anyhow!(
                        "copy input ended {gap:.3}s before the scheduled video cut: {error:#}"
                    )
                })?
            {
                self.timeline = self.timeline.max(self.last_end);

                return Ok(false);
            }
        }

        ensure!(
            source_end[0] > self.timeline && (passed_cut[0] || source_end[0] >= end - 100_000),
            "copy video ends before the scheduled clip boundary; compatible video filler is required"
        );
        let tail = if passed_cut[0] {
            end
        } else {
            source_end[0].min(end)
        };

        if !self.fill_audio_gap(tail, silence.as_ref(), &mut source_end)? {
            self.timeline = source_end[0].max(self.timeline);

            return Ok(false);
        }

        ensure!(
            tail.abs_diff(source_end[1]) <= 100_000,
            "copy audio and video end at different times"
        );
        self.timeline = end.max(source_end[0]);

        Ok(self.wait_until(self.timeline))
    }

    fn fill_video_until(
        &mut self,
        video: &Track,
        filler: &mut Option<VideoFiller>,
        pad_audio: Option<&Silence>,
        until: i64,
        end: i64,
        ends: &mut [i64; 2],
    ) -> Result<bool> {
        match self.write_video_filler(video, filler, pad_audio, until, end, ends) {
            Err(_) if self.interrupted() => Ok(false),
            result => result,
        }
    }

    fn open_video_filler(&self, video: &Track, start: i64) -> Result<VideoFiller> {
        let path = self
            .filler
            .as_deref()
            .context("no pre-encoded video filler file is configured")?;
        let control = self.control.clone();
        let deadline = self.slot_deadline;
        let input = SourceInputOptions::default().open_packets(path, move || {
            control.copy_io_interrupted()
                || deadline.is_some_and(|deadline| Instant::now() >= deadline)
        })?;
        let mut filler = Track::new(
            input
                .streams()
                .find(|stream| stream.parameters().medium() == media::Type::Video)
                .context("copy filler has no video track in the demuxer headers")?,
        );

        let (input, _) = PacketInput::prepare(input, &mut filler, None, 0.0)?;

        ensure!(
            video.matches(&filler),
            "pre-encoded filler video does not match the program track"
        );

        Ok(VideoFiller {
            input,
            track: filler,
            start,
            origin: None,
            pending: None,
        })
    }

    fn write_video_filler(
        &mut self,
        video: &Track,
        filler: &mut Option<VideoFiller>,
        pad_audio: Option<&Silence>,
        until: i64,
        end: i64,
        ends: &mut [i64; 2],
    ) -> Result<bool> {
        if self.interrupted() {
            return Ok(false);
        }

        if filler.is_none() {
            *filler = Some(self.open_video_filler(video, ends[0])?);
        }
        let filler = filler.as_mut().expect("filler initialized");

        while !self.interrupted() {
            let packet = if let Some(packet) = filler.pending.take() {
                packet
            } else {
                let mut packet = Packet::empty();
                if !filler
                    .input
                    .read(&mut packet)
                    .context("reading copy filler")?
                {
                    ensure!(
                        ends[0] >= until - 100_000,
                        "pre-encoded filler video ends early"
                    );
                    return Ok(true);
                }
                if packet.stream() != filler.track.index
                    || (filler.origin.is_none() && !packet.is_key())
                {
                    continue;
                }

                packet.rescale_ts(filler.track.time_base, rescale::TIME_BASE);
                packet
            };

            let pts = packet.pts().context("copy filler packet has no PTS")?;
            let origin = *filler.origin.get_or_insert(pts);
            let offset = filler.start - origin;
            let dts = packet.dts().unwrap_or(pts) + offset;

            if dts > until {
                filler.pending = Some(packet);
                return Ok(true);
            }
            if pts + offset + packet.duration() > end + 1 {
                return Ok(true);
            }

            if let Some(silence) = pad_audio
                && !self.fill_audio_gap(dts.min(end), Some(silence), ends)?
            {
                return Ok(false);
            }
            if !self.write_packet(packet, 0, origin, end - filler.start, offset, ends)? {
                return Ok(false);
            }
        }

        Ok(false)
    }

    fn pad_audio_before(
        &mut self,
        packet: &Packet,
        origin: i64,
        length: i64,
        offset: i64,
        silence: Option<&Silence>,
        ends: &mut [i64; 2],
    ) -> Result<bool> {
        let pts = packet.pts().context("copy packet has no PTS")?;

        if pts < origin {
            return Ok(true);
        }

        self.fill_audio_gap(pts.min(origin + length) + offset, silence, ends)
    }

    fn fill_audio_gap(
        &mut self,
        until: i64,
        silence: Option<&Silence>,
        ends: &mut [i64; 2],
    ) -> Result<bool> {
        let start = ends[1];
        let gap = until - start;

        if gap <= 0 {
            return Ok(true);
        }

        let Some(silence) = silence else {
            ensure!(
                gap <= 100_000,
                "no compatible pre-encoded silence for this audio gap"
            );

            return Ok(true);
        };

        ensure!(
            gap <= 2_000_000,
            "audio gap exceeds the copy muxer's interleave allowance"
        );

        let mut samples = 0i64;
        loop {
            let pts = start + samples.rescale(silence.time_base, rescale::TIME_BASE);
            let audio_end =
                start + (samples + silence.samples).rescale(silence.time_base, rescale::TIME_BASE);

            if audio_end > until {
                break;
            }

            let mut packet = reference_packet(&silence.packet)?;
            packet.set_pts(Some(pts));
            packet.set_dts(Some(pts));
            packet.set_duration(audio_end - pts);

            if !self.write_packet(packet, 1, start, gap, 0, ends)? {
                return Ok(false);
            }

            samples += silence.samples;
        }

        Ok(true)
    }

    fn write_packet(
        &mut self,
        mut packet: Packet,
        index: usize,
        origin: i64,
        length: i64,
        offset: i64,
        ends: &mut [i64],
    ) -> Result<bool> {
        let pts = packet.pts().context("copy packet has no PTS")?;
        let duration = packet.duration();

        if pts < origin || pts >= origin + length || pts + duration > origin + length + 1 {
            return Ok(true);
        }

        ensure!(duration > 0, "copy input packet has no duration");
        let dts = packet.dts().unwrap_or(pts) + offset;

        ensure!(
            self.last_dts[index].is_none_or(|last| dts > last),
            "non-monotonic copy track {index} DTS {dts} after {:?}",
            self.last_dts[index]
        );

        if !self.wait_until(dts) {
            return Ok(false);
        }

        packet.set_stream(index);
        packet.set_position(-1);
        packet.set_pts(Some(pts + offset));
        packet.set_dts(Some(dts));

        let wait_for_capacity = !self.paced;
        let mut active = false;
        let mut targets = self
            .destinations
            .iter_mut()
            .filter(|target| !target.retired)
            .peekable();
        let mut original = Some(packet);

        while let Some(destination) = targets.next() {
            let result = destination
                .worker
                .as_ref()
                .context("copy destination is not open")
                .and_then(|worker| {
                    let packet = if targets.peek().is_some() {
                        reference_packet(
                            original.as_ref().expect("packet before final destination"),
                        )?
                    } else {
                        original.take().expect("final destination owns packet")
                    };

                    worker.send(Message::Packet(packet), wait_for_capacity)
                });

            match result {
                Ok(()) => active = true,
                Err(error) => destination.retire(error),
            }
        }

        ensure!(active, "all copy destinations failed");
        if let Some(started) = self.on_clip_start.take() {
            started(self.encoding_clip);
        }

        self.last_dts[index] = Some(dts);
        ends[index] = ends[index].max(pts + offset + duration);
        self.last_end = self.last_end.max(ends[index]);

        Ok(true)
    }

    fn interrupted(&self) -> bool {
        self.control.restart_or_shutdown_requested()
            || self.control.take_skip_current()
            || self
                .slot_deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
            || self.control.take_navigation()
    }

    fn wait_until(&self, timestamp: i64) -> bool {
        if self.paced && timestamp > 0 {
            let deadline = self.wall_start + Duration::from_micros(timestamp as u64);

            while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
                if self.interrupted() {
                    return false;
                }

                thread::sleep(remaining.min(Duration::from_millis(10)));
            }
        }

        !self.interrupted()
    }

    fn configure(&mut self, tracks: &[Track; 2]) -> Result<()> {
        self.configure_tracks(tracks, false)
    }

    fn configure_tracks(&mut self, tracks: &[Track; 2], transcoding: bool) -> Result<()> {
        let reconnect = self.fallback_enabled
            && self.destinations.len() == 1
            && self.destinations[0].supports_stream_fallback();
        let restart_stream = reconnect && transcoding;
        let previous = self.tracks.as_ref();

        let selection = CopyTracks {
            video_stream_index: tracks[0].index,
            video_codec: tracks[0].parameters.id().name(),
            audio_stream_index: (tracks[1].index != usize::MAX).then_some(tracks[1].index),
            audio_track: self.audio_track + 1,
            audio_codec: tracks[1].parameters.id().name(),
        };

        log::debug!(channel = self.destinations[0].config.channel_id.unwrap_or_default();
            "Stream copy video #{} ({}), audio track {} ({}), source audio stream {:?}",
            selection.video_stream_index, selection.video_codec, selection.audio_track,
            selection.audio_codec, selection.audio_stream_index);

        let matching_parameters = previous.is_some_and(|previous| {
            tracks
                .iter()
                .zip(previous)
                .all(|(track, old)| track.matches(old))
        });

        if self.checking_folder_input {
            // Validate every active output before changing any worker. A bad
            // source must not retire an otherwise healthy destination.
            if !matching_parameters || restart_stream {
                for destination in self.destinations.iter().filter(|target| !target.retired) {
                    if let Some(previous) = previous
                        && !reconnect
                    {
                        destination.validate_change(previous, tracks)?;
                    } else {
                        match &destination.target {
                            CopyTarget::Hls { .. } => {
                                copy_segment_type(&destination.config, tracks)?;
                            }
                            CopyTarget::Stream { muxer, .. } => {
                                validate_muxer_codecs(muxer, tracks)?;
                            }
                        }
                    }
                }
            }

            self.checking_folder_input = false;
        }

        if !restart_stream
            && matching_parameters
            && previous.is_some_and(|previous| {
                tracks
                    .iter()
                    .zip(previous)
                    .all(|(track, old)| track.index == old.index)
            })
        {
            return Ok(());
        }

        let mut last_error = None;
        let wait_for_capacity = !self.paced;

        for destination in &mut self.destinations {
            if destination.retired {
                continue;
            }

            let result = if matching_parameters && !restart_stream {
                destination
                    .worker
                    .as_ref()
                    .context("copy destination is not open")
                    .and_then(|worker| {
                        worker.send(Message::Selection(selection), wait_for_capacity)
                    })
            } else if let Some(previous) = previous {
                let validation = if reconnect {
                    let CopyTarget::Stream { muxer, .. } = &destination.target else {
                        unreachable!("stream reconnect has a stream target");
                    };
                    validate_muxer_codecs(muxer, tracks)
                } else {
                    destination.validate_change(previous, tracks)
                };

                validation.and_then(|()| {
                    destination
                        .worker
                        .as_ref()
                        .context("copy destination is not open")?
                        .send(
                            Message::Configuration(self.timeline, tracks.clone(), selection),
                            wait_for_capacity,
                        )
                })
            } else {
                // Keep one transport clock offset across connections, leaving
                // room for negative initial DTS from reordered video.
                let stream_pts_offset = if reconnect { 1_000_000 } else { 0 };
                CopyWorker::start(
                    destination,
                    tracks.clone(),
                    selection,
                    self.control.clone(),
                    stream_pts_offset,
                )
                .map(|worker| destination.worker = Some(worker))
            };

            if let Err(error) = result {
                destination.retire(&error);
                last_error = Some(error);
            }
        }

        if self
            .destinations
            .iter()
            .all(|destination| destination.retired)
        {
            return Err(
                last_error.unwrap_or_else(|| anyhow::anyhow!("all copy destinations failed"))
            );
        }

        if reconnect && (!matching_parameters || restart_stream) {
            // Every new muxer starts a decode sequence on the same program clock.
            self.last_dts.fill(None);
        }

        Ok(())
    }

    pub fn finish(mut self) -> Result<()> {
        for destination in &mut self.destinations {
            if let Some(worker) = &mut destination.worker {
                worker.close();
            }
        }

        let mut completed = false;
        let mut last_error = None;

        for destination in &mut self.destinations {
            if let Some(worker) = destination.worker.take() {
                match worker.join() {
                    Ok(()) if !destination.retired => completed = true,
                    Ok(()) => {}
                    Err(error) => last_error = Some(error),
                }
            }
        }

        if !completed && let Some(error) = last_error {
            return Err(error);
        }

        Ok(())
    }
}

fn copy_segment_type(config: &OutputConfig, tracks: &[Track; 2]) -> Result<bool> {
    segment_container(
        tracks[0].parameters.id().name(),
        tracks[1].parameters.id().name(),
        config
            .muxer_options
            .get("hls_segment_type")
            .map(String::as_str),
    )
}

impl Destination {
    fn supports_stream_fallback(&self) -> bool {
        let CopyTarget::Stream { path, muxer } = &self.target else {
            return false;
        };

        crate::StreamType::from_network_url(path)
            .is_some_and(|stream_type| stream_type.muxer("") == muxer)
    }

    fn retire(&mut self, error: impl std::fmt::Display) {
        self.retired = true;
        log::warn!(channel = self.config.channel_id.unwrap_or_default(); "Copy output {} stopped: {error}", self.id);
        self.config.output_status.fail(self.id, error);

        if let Some(worker) = &mut self.worker {
            worker.abort();
        }
    }

    fn validate_change(&self, previous: &[Track; 2], tracks: &[Track; 2]) -> Result<()> {
        ensure!(
            matches!(self.target, CopyTarget::Hls { .. }),
            "copy track configuration changed on a stream output"
        );

        let previous_container = copy_segment_type(&self.config, previous)?;
        let codec_change = tracks
            .iter()
            .zip(previous)
            .any(|(track, old)| track.parameters.id() != old.parameters.id());
        let options = &self.config.muxer_options;

        ensure!(
            !codec_change
                || (previous_container
                    && options
                        .get("hls_copy_codec_switch")
                        .is_some_and(|value| value == "1")
                    && options
                        .get("hls_shared_audio")
                        .is_none_or(|value| value != "1")),
            "copy codec-family switches require opt-in with muxed native fMP4 HLS"
        );
        ensure!(
            previous_container == copy_segment_type(&self.config, tracks)?,
            "copy HLS segment container changed"
        );

        Ok(())
    }

    fn open(&self, tracks: &[Track; 2], network: &Arc<NetworkShutdown>) -> Result<Writer> {
        match &self.target {
            CopyTarget::Hls { .. } => {
                self.open_hls(tracks, &[], &self.config, network, false, Vec::new())
            }
            CopyTarget::Stream { path, muxer } => {
                validate_muxer_codecs(muxer, tracks)?;

                let mut output = if is_network_url(path) {
                    // SAFETY: StreamCopy retains the callback state until after each muxer closes.
                    unsafe {
                        open_network_output_with_callback(
                            path,
                            Some(muxer),
                            &self.config.protocol_options,
                            network.callback(),
                        )?
                    }
                } else {
                    format::output_as(path, muxer)?
                };

                add_tracks(&mut output, tracks)?;

                let options: Dictionary<'_> = self
                    .config
                    .muxer_options
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.as_str()))
                    .collect();
                let metadata: Dictionary<'_> = self
                    .config
                    .metadata_options
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.as_str()))
                    .collect();

                output.set_metadata(metadata);

                let unused = output.write_header_with(options)?;

                ensure!(
                    unused.iter().next().is_none(),
                    "unused copy output muxer option"
                );
                drop(unused);

                Ok(Writer::Stream(output))
            }
        }
    }

    fn open_hls(
        &self,
        tracks: &[Track],
        variants: &[crate::HlsVariant],
        config: &OutputConfig,
        network: &Arc<NetworkShutdown>,
        source_bandwidths: bool,
        copy_audio: Vec<CopyAudioRendition>,
    ) -> Result<Writer> {
        let CopyTarget::Hls {
            path,
            segment_seconds,
            list_size,
        } = &self.target
        else {
            anyhow::bail!("copy variant output requires native HLS");
        };
        let shared_audio = config
            .muxer_options
            .get("hls_shared_audio")
            .is_some_and(|v| v == "1");
        let (resources, session) = if is_network_url(path) {
            (Resources::Http(network.clone()), None)
        } else {
            let mut playlists = if variants.is_empty() {
                vec![path.clone()]
            } else {
                variants
                    .iter()
                    .map(|variant| resolved_variant_playlist_path(path, &variant.name))
                    .collect::<Result<Vec<_>>>()?
            };
            let source_variants = config
                .muxer_options
                .get("hls_copy_source_variants")
                .is_some_and(|value| value == "1");
            let master = (shared_audio || !variants.is_empty() || source_variants)
                .then(|| master_playlist_path(path).to_string_lossy().into_owned());

            if shared_audio {
                playlists.push(resolved_variant_playlist_path(
                    path,
                    ff_hls::SHARED_AUDIO_NAME,
                )?);
            }

            let extra_audio = copy_audio
                .iter()
                .skip(1)
                .map(|audio| resolved_variant_playlist_path(path, &audio.name))
                .collect::<Result<Vec<_>>>()?;
            playlists.extend(extra_audio.iter().cloned());
            let session = HlsSession::acquire(&playlists, master.as_deref(), false)?;
            let first_pair = tracks
                .first_chunk::<2>()
                .context("missing initial HLS video/audio tracks")?;
            let fragmented = copy_segment_type(config, first_pair)?;
            let replacement = session
                .requires_audio_group_replacement_with_tracks(
                    Some(fragmented),
                    shared_audio,
                    false,
                    &extra_audio,
                )?
                .then(|| session.replacement(false))
                .transpose()?;

            (Resources::Local(replacement), Some(session))
        };
        let mut template = unopened_output(path, c"hls")?;

        add_tracks(&mut template, tracks)?;

        let mut writer = NativeHls::new_with_copy_audio(
            &template,
            path,
            config,
            variants,
            None,
            (*segment_seconds, *list_size),
            (resources, copy_audio),
        )?;
        writer.enable_stream_copy();
        let shared_bitrate = variants
            .first()
            .filter(|_| shared_audio)
            .map(|base| base.audio_bitrate);
        writer.set_copy_bandwidths(variants.iter().map(|variant| {
            if source_bandwidths {
                variant.video_bitrate
            } else {
                ladder::configured_bandwidth(variant, shared_bitrate)
            }
        }));

        Ok(Writer::Hls {
            output: Box::new(writer),
            _session: session,
        })
    }
}

fn validate_muxer_codecs(muxer: &str, tracks: &[Track; 2]) -> Result<()> {
    let name = std::ffi::CString::new(muxer).context("invalid copy muxer name")?;

    // SAFETY: the name is NUL terminated and the returned format is owned by FFmpeg.
    let format = unsafe { ffi::av_guess_format(name.as_ptr(), std::ptr::null(), std::ptr::null()) };
    ensure!(!format.is_null(), "copy muxer {muxer:?} is unavailable");

    for track in tracks {
        let id = track.parameters.id();
        // SAFETY: format points to a registered muxer.
        let supported =
            unsafe { ffi::avformat_query_codec(format, id.into(), ffi::FF_COMPLIANCE_NORMAL) };

        // Some muxers do not provide a codec query. Their header writer
        // remains the authoritative check before packets are sent.
        ensure!(
            supported != 0,
            "codec {} is not supported by {muxer}",
            id.name()
        );
    }

    Ok(())
}

fn add_tracks(output: &mut format::context::Output, tracks: &[Track]) -> Result<()> {
    for track in tracks {
        let mut stream = output.add_stream(codec::Id::None)?;

        stream.set_parameters(track.parameters.clone());
        stream.set_time_base(rescale::TIME_BASE);
        // SAFETY: this stream owns its copy of the input parameters.
        unsafe { (*stream.parameters().as_mut_ptr()).codec_tag = 0 };
    }

    Ok(())
}
