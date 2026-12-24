//! Local HLS orchestration with a caller-provided container writer.
//! One destination worker owns all renditions and publishes only closed files.
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt::Write,
    fs, mem,
    path::PathBuf,
};

use anyhow::{Context, Result, ensure};
use jiff::{RoundMode, SignedDuration, Timestamp, TimestampRound, Unit};

use crate::{
    SHARED_AUDIO_NAME, SURROUND_AUDIO_NAME,
    manifest::{Playlist, Segment, StagedFile, load_codecs, safe_name},
};

use super::{Config, Cue, MediaPacket, RenditionConfig, SegmentWriter, Subtitle, remote};

const MIN_BUFFER_BYTES: u64 = 64 * 1024 * 1024;
const MAX_BUFFER_BYTES: u64 = 256 * 1024 * 1024;
const MIN_PACKETS: u64 = 32_768;
const MAX_PACKETS: u64 = 262_144;
// Native HLS uses AAC. Allow more than the ordinary 47 AAC packets/s at 48 kHz.
const AUDIO_PACKETS_PER_SECOND: u64 = 96;
const MPEGTS_WRAP: i64 = 1 << 33;

/// HLS rounds EXTINF to the nearest integer when comparing it to TARGETDURATION.
/// The returned duration in microseconds is an exclusive upper bound.
pub fn copy_duration_limit_us(segment_us: i64) -> i64 {
    segment_us.saturating_add(500_000)
}

/// Given ordered keyframe timestamps in microseconds, prefer the usual cut
/// at or just past the target, then try shorter segments, longest first.
pub fn copy_cut_candidates(
    keys: impl DoubleEndedIterator<Item = i64> + Clone,
    start: i64,
    segment_us: i64,
) -> impl Iterator<Item = i64> {
    let target = start.saturating_add(segment_us);
    let limit = start.saturating_add(copy_duration_limit_us(segment_us));

    keys.clone()
        .skip_while(move |&pts| pts < target)
        .take_while(move |&pts| pts < limit)
        .chain(keys.rev().filter(move |&pts| pts > start && pts < target))
}

struct BufferBudget {
    bytes: usize,
    packets: usize,
}

impl BufferBudget {
    fn from_config(config: &Config, additional_audio: usize) -> Self {
        let video_tracks = config.renditions.len() as u64;
        let audio_tracks = if config.shared_audio {
            1 + u64::from(config.surround_audio) + additional_audio as u64
        } else {
            video_tracks
        };
        let bandwidth = config.renditions.iter().fold(0_u64, |total, rendition| {
            total.saturating_add(rendition.bandwidth)
        });
        // Include headroom for bitrate bursts and a delayed common keyframe.
        let seconds = u64::from(config.segment_seconds) * 2;
        let packets_per_second =
            video_tracks * u64::from(config.video_fps) + audio_tracks * AUDIO_PACKETS_PER_SECOND;

        Self {
            bytes: (bandwidth.saturating_mul(seconds).div_ceil(8))
                .clamp(MIN_BUFFER_BYTES, MAX_BUFFER_BYTES) as usize,
            packets: (packets_per_second * seconds).clamp(MIN_PACKETS, MAX_PACKETS) as usize,
        }
    }
}

struct Rendition {
    playlist: Playlist,
    name: String,
    first_key: Option<i64>,
    keyframes: VecDeque<(i64, i64)>,
    latest_video_dts: Option<i64>,
    latest_audio: Option<i64>,
    codecs: String,
    resumed_codecs: Option<String>,
    copy_codecs: Option<VecDeque<(u64, String)>>,
    resumed_last_sequence: Option<u64>,
    width: u32,
    height: u32,
    bandwidth: u64,
    observed_bandwidth: u64,
}

struct SharedAudio {
    playlist: Playlist,
    name: String,
    stream: usize,
    latest_pts: Option<i64>,
}

pub struct Packager<T, W> {
    writer: W,
    renditions: Vec<Rendition>,
    subtitles: Option<(Subtitle, Playlist)>,
    audio: Vec<SharedAudio>,
    master: Option<PathBuf>,
    published_master: Option<String>,
    remote_generation: Option<u64>,
    packets: Vec<MediaPacket<T>>,
    completed: Vec<MediaPacket<T>>,
    bytes: usize,
    buffer_budget: BufferBudget,
    cues: VecDeque<Cue>,
    cue_bytes: usize,
    segment_us: i64,
    copy_limit_us: Option<i64>,
    unpublished_video_dts: Option<(i64, i64)>,
    list_size: usize,
    start: Option<i64>,
    next_target: Option<i64>,
    sequence: u64,
    file_number: u64,
    discontinuity: bool,
    wall_anchor: Option<(i64, Timestamp)>,
    program_date_time: bool,
    finished: bool,
    failed: bool,
    cleanup_failed: bool,
    published: bool,
}

impl<T, W: SegmentWriter<T>> Packager<T, W> {
    pub fn new(config: Config, writer: W) -> Result<Self> {
        Self::open(config, writer, None)
    }

    pub fn new_replacing(
        config: Config,
        writer: W,
        next_sequence: u64,
        discontinuity_sequence: u64,
    ) -> Result<Self> {
        Self::open(
            config,
            writer,
            Some((next_sequence, discontinuity_sequence)),
        )
    }

    fn open(config: Config, writer: W, replacement_sequence: Option<(u64, u64)>) -> Result<Self> {
        let remote = writer.is_remote();
        let replacement_sequence = replacement_sequence.or_else(|| {
            remote.then(|| {
                let generation = writer.first_file_number();

                (generation, generation)
            })
        });
        let replace = replacement_sequence.is_some();
        let extension = writer.extension();
        ensure!(
            matches!(extension, "ts" | "m4s"),
            "unsupported native HLS video segment extension"
        );
        ensure!(
            (1..=60).contains(&config.segment_seconds),
            "native HLS segment duration must be 1–60 seconds"
        );
        ensure!(
            (1..=10_000).contains(&config.list_size),
            "native HLS playlist size must be 1–10000"
        );
        ensure!(
            !config.renditions.is_empty() && config.renditions.len() <= 16,
            "native HLS requires 1–16 renditions"
        );

        if let Some(name) = &config.master_playlist {
            ensure!(
                safe_name(name) && name.ends_with(".m3u8"),
                "invalid native HLS master name"
            );
        }

        ensure!(
            (1..=i32::MAX as u32).contains(&config.delete_threshold),
            "native HLS delete threshold must be 1–2147483647"
        );

        ensure!(
            !config.shared_audio || config.master_playlist.is_some(),
            "shared HLS audio requires a master playlist"
        );

        ensure!(
            config.video_fps > 0,
            "native HLS video frame rate must be positive"
        );

        let additional_audio = writer.additional_audio_names().count();
        ensure!(
            additional_audio == 0 || (config.shared_audio && !config.surround_audio),
            "additional HLS audio requires a shared audio group"
        );
        let buffer_budget = BufferBudget::from_config(&config, additional_audio);
        let parent = &config.directory;
        // A master switches all tracks to a new timeline only after every
        // media playlist of that timeline is available.
        let remote_generation = replacement_sequence
            .filter(|_| remote && config.master_playlist.is_some())
            .map(|(sequence, _)| sequence);
        let playlist_uri = |name: &str| remote::playlist_uri(name, remote_generation);
        let mut history = if remote {
            remote::load(&config, &writer)?
        } else {
            None
        };
        let remote_resumed = history.is_some();
        let remote_file_number = history
            .as_ref()
            .map_or(0, |history| history.next_file_number);
        let mut load_playlist = |name: &str| {
            if let Some(history) = &mut history {
                return history
                    .playlists
                    .remove(name)
                    .context("missing remote HLS resume track");
            }

            let path = parent.join(playlist_uri(name));
            if replace {
                Ok(Playlist::empty(path))
            } else {
                Playlist::load(path)
            }
        };
        let local_codecs = config
            .master_playlist
            .as_ref()
            .filter(|_| !remote)
            .map(|name| load_codecs(&parent.join(name)))
            .unwrap_or_default();
        let mut renditions = Vec::new();
        let mut names = HashSet::new();

        for RenditionConfig {
            name,
            width,
            height,
            bandwidth,
            codecs,
        } in config.renditions
        {
            ensure!(
                safe_name(&name) && name != "master" && names.insert(name.clone()),
                "invalid or duplicate native HLS variant name"
            );
            ensure!(
                !codecs.contains(['"', '\r', '\n']),
                "invalid HLS codec declaration"
            );

            let playlist = load_playlist(&name)?;
            let uri = playlist
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .context("HLS playlist filename missing")?;
            let resumed_last_sequence = playlist.segments.back().map(|segment| segment.sequence);

            renditions.push(Rendition {
                resumed_codecs: local_codecs.get(uri).cloned(),
                copy_codecs: None,
                resumed_last_sequence,
                playlist,
                name,
                first_key: None,
                keyframes: VecDeque::new(),
                latest_video_dts: None,
                latest_audio: None,
                codecs,
                width,
                height,
                bandwidth,
                observed_bandwidth: 0,
            });
        }

        ensure!(
            !config
                .master_playlist
                .as_ref()
                .is_some_and(|master| names.iter().any(|name| *master == format!("{name}.m3u8"))),
            "HLS master must not overwrite a media playlist"
        );
        ensure!(
            config.subtitle.is_none() || !names.contains(&format!("{}_vtt", renditions[0].name)),
            "HLS subtitle and rendition playlist names collide"
        );

        if let Some(subtitle) = &config.subtitle {
            ensure!(
                !subtitle.name.contains(['"', '\r', '\n'])
                    && !subtitle.language.contains(['"', '\r', '\n']),
                "invalid native HLS subtitle attributes"
            );
        }

        if !remote_resumed {
            for rendition in &mut renditions {
                rendition.playlist.configure(
                    config.segment_seconds,
                    config.delete_threshold,
                    &format!("{}_", rendition.name),
                    extension,
                    replace,
                )?;
            }
        }

        let mut subtitles = config
            .subtitle
            .map(|subtitle| {
                let playlist = load_playlist(&format!("{}_vtt", renditions[0].name))?;

                Ok::<_, anyhow::Error>((subtitle, playlist))
            })
            .transpose()?;
        if !remote_resumed && let Some((_, playlist)) = &mut subtitles {
            playlist.configure(
                config.segment_seconds,
                config.delete_threshold,
                &renditions[0].name,
                "vtt",
                replace,
            )?;
        }

        ensure!(
            !config.surround_audio || config.shared_audio,
            "surround audio requires shared stereo audio"
        );
        let mut audio = Vec::new();

        let audio_names = [
            (config.shared_audio, SHARED_AUDIO_NAME),
            (config.surround_audio, SURROUND_AUDIO_NAME),
        ]
        .into_iter()
        .filter_map(|(enabled, name)| enabled.then_some(name))
        .chain(writer.additional_audio_names());
        for (index, name) in audio_names.enumerate() {
            let stream = if index == 0 {
                1
            } else {
                renditions.len() * 2 + index - 1
            };
            let filename = format!("{name}.m3u8");
            ensure!(
                safe_name(name)
                    && names.insert(name.to_owned())
                    && config.master_playlist.as_deref() != Some(&filename),
                "HLS audio and video playlist names collide"
            );
            let mut playlist = load_playlist(name)?;
            if !remote_resumed {
                playlist.configure(
                    config.segment_seconds,
                    config.delete_threshold,
                    &format!("{name}_"),
                    extension,
                    replace,
                )?;
            }
            audio.push(SharedAudio {
                playlist,
                name: name.into(),
                stream,
                latest_pts: None,
            });
        }

        if let Some(history) = history {
            for rendition in &mut renditions {
                rendition.resumed_codecs = rendition
                    .playlist
                    .path
                    .file_name()
                    .and_then(|uri| uri.to_str())
                    .and_then(|uri| history.codecs.get(uri))
                    .cloned();
            }
        }

        // Native variants share one file counter. Two manifests assigning
        // different media sequences to that same last set indicate corruption.
        let mut last_files = HashMap::new();
        for rendition in &renditions {
            if let Some(last) = rendition.playlist.segments.back()
                && let Some((_, suffix)) = last.uri.rsplit_once('_')
                && let Some(previous) = last_files.insert(suffix, last.sequence)
            {
                ensure!(
                    previous == last.sequence,
                    "inconsistent native HLS media sequence for the same segment set"
                );
            }
        }
        let histories = renditions
            .iter()
            .map(|r| (&r.playlist, extension))
            .chain(subtitles.iter().map(|(_, playlist)| (playlist, "vtt")))
            .chain(audio.iter().map(|track| (&track.playlist, extension)));
        let mut latest = None;
        let mut missing_resources = false;
        let mut needs_new_history = false;
        let (mut sequence, mut discontinuity_sequence) = replacement_sequence
            .filter(|_| !remote_resumed)
            .unwrap_or_default();
        for (playlist, extension) in histories {
            missing_resources |= playlist.missing_resources;
            needs_new_history |= playlist.needs_larger_target(config.segment_seconds)
                || playlist.segment_format_changed(extension);

            if let Some(last) = playlist.segments.back() {
                latest = Some(latest.unwrap_or(0).max(last.sequence));
                discontinuity_sequence =
                    discontinuity_sequence.max(playlist.last_discontinuity_sequence()?);
            }
        }
        let has_history = latest.is_some();
        if let Some(last) = latest {
            sequence = last.checked_add(1).context("HLS sequence overflow")?;
        }
        let discontinuity = has_history || sequence > 0;
        let range = |playlist: &Playlist| {
            playlist
                .segments
                .front()
                .zip(playlist.segments.back())
                .map(|(first, last)| (first.sequence, last.sequence))
        };
        let incomplete_audio_group = audio.iter().any(|audio| {
            let audio_range = range(&audio.playlist);
            renditions
                .iter()
                .any(|rendition| range(&rendition.playlist) != audio_range)
        });
        // A process may have published only part of the last rendition set.
        // Keep the advanced windows and let lagging tracks rejoin at the next
        // unused sequence. With shared audio, an incomplete group starts fresh
        // so retained video cannot refer to a missing part of the audio window.
        for rendition in &mut renditions {
            let playlist = &mut rendition.playlist;
            if needs_new_history {
                playlist.reset_with_target(discontinuity_sequence, config.segment_seconds);
                rendition.resumed_last_sequence = None;
            } else if missing_resources
                || incomplete_audio_group
                || playlist
                    .segments
                    .back()
                    .is_none_or(|s| Some(s.sequence) != latest)
            {
                playlist.reset_history(discontinuity_sequence);
                rendition.resumed_last_sequence = None;
            }
        }
        for playlist in subtitles
            .iter_mut()
            .map(|(_, playlist)| playlist)
            .chain(audio.iter_mut().map(|track| &mut track.playlist))
        {
            if needs_new_history {
                playlist.reset_with_target(discontinuity_sequence, config.segment_seconds);
            } else if missing_resources
                || incomplete_audio_group
                || playlist
                    .segments
                    .back()
                    .is_none_or(|s| Some(s.sequence) != latest)
            {
                playlist.reset_history(discontinuity_sequence);
            }
        }

        let mut file_number = if remote {
            writer
                .first_file_number()
                .max(sequence)
                .max(remote_file_number)
        } else if has_history {
            sequence
        } else {
            writer.first_file_number().max(sequence)
        };

        if !remote {
            // Orphaned files can remain after a crash, or numbering may differ from
            // MEDIA-SEQUENCE in playlists produced by the FFmpeg backend.
            let prefixes: Vec<_> = renditions
                .iter()
                .map(|rendition| format!("{}_", rendition.name))
                .chain(audio.iter().map(|track| format!("{}_", track.name)))
                .collect();

            for entry in fs::read_dir(parent)? {
                let entry = entry?;
                let name = entry.file_name();
                let name = name.to_string_lossy();

                for prefix in &prefixes {
                    if let Some(number) = name
                        .strip_prefix(prefix)
                        .and_then(|suffix| {
                            suffix
                                .strip_suffix(if extension == "m4s" { ".m4s" } else { ".ts" })
                                .or_else(|| {
                                    (extension == "m4s")
                                        .then(|| suffix.strip_suffix(".init.mp4"))
                                        .flatten()
                                })
                        })
                        .and_then(|number| number.parse::<u64>().ok())
                    {
                        file_number = file_number.max(
                            number
                                .checked_add(1)
                                .context("HLS filename sequence overflow")?,
                        );
                    }
                }
            }

            if subtitles.is_some() {
                for entry in fs::read_dir(parent)? {
                    let name = entry?.file_name();
                    let name = name.to_string_lossy();

                    if let Some(number) = name
                        .strip_prefix(&renditions[0].name)
                        .and_then(|value| value.strip_suffix(".vtt"))
                        .and_then(|value| value.parse::<u64>().ok())
                    {
                        file_number = file_number.max(
                            number
                                .checked_add(1)
                                .context("HLS subtitle filename overflow")?,
                        );
                    }
                }
            }
        }

        Ok(Self {
            writer,
            renditions,
            subtitles,
            audio,
            master: config.master_playlist.map(|name| parent.join(name)),
            published_master: None,
            remote_generation,
            packets: Vec::new(),
            completed: Vec::new(),
            bytes: 0,
            buffer_budget,
            cues: VecDeque::new(),
            cue_bytes: 0,
            segment_us: i64::from(config.segment_seconds) * 1_000_000,
            copy_limit_us: None,
            unpublished_video_dts: None,
            list_size: config.list_size as usize,
            start: None,
            next_target: None,
            sequence,
            file_number,
            discontinuity,
            wall_anchor: None,
            program_date_time: config.program_date_time,
            finished: false,
            failed: false,
            cleanup_failed: false,
            published: false,
        })
    }

    /// Supply codec declarations discovered before the next playlist publication.
    pub fn set_copy_video_size(&mut self, index: usize, width: u32, height: u32) {
        self.renditions[index].width = width;
        self.renditions[index].height = height;
    }

    pub fn set_codecs(&mut self, rendition: usize, codecs: String) -> Result<()> {
        ensure!(
            !codecs.contains(['"', '\r', '\n']),
            "invalid HLS codec declaration"
        );

        let rendition = self
            .renditions
            .get_mut(rendition)
            .context("HLS rendition missing")?;
        rendition.codecs = codecs;

        Ok(())
    }

    pub fn is_remote(&self) -> bool {
        self.writer.is_remote()
    }

    pub fn has_published(&self) -> bool {
        self.published
    }

    /// Two full copy windows have passed without publishing a segment set.
    /// Use media time so this also works during unpaced playout and recovery.
    pub fn copy_stalled(&self) -> bool {
        matches!(
            (self.unpublished_video_dts, self.copy_limit_us),
            (Some((first, latest)), Some(limit)) if latest.saturating_sub(first) >= 2 * limit
        )
    }

    pub fn write_cue(&mut self, cue: Cue) -> Result<()> {
        ensure!(!self.finished, "native HLS output has finished");
        ensure!(
            cue.start_ms >= 0 && cue.end_ms > cue.start_ms,
            "invalid HLS cue times"
        );
        ensure!(
            self.cues.len() < 10_000
                && self.cue_bytes.saturating_add(cue.text.len()) <= 8 * 1024 * 1024,
            "native HLS subtitle queue exceeded capacity"
        );

        self.cue_bytes += cue.text.len();
        self.cues.push_back(cue);

        Ok(())
    }

    fn anchor_program_date_time(&mut self, media_start: i64, date: Timestamp) -> Result<()> {
        let published_date = date.round(
            TimestampRound::new()
                .smallest(Unit::Millisecond)
                .mode(RoundMode::Floor),
        )?;
        let mut overlaps = false;

        for playlist in self.playlists() {
            overlaps |= playlist.overlaps_program_date_time(published_date)?;
        }

        if overlaps {
            self.reset_history()?;
        }

        self.wall_anchor = Some((media_start, date));

        Ok(())
    }

    fn playlists(&self) -> impl Iterator<Item = &Playlist> {
        self.renditions
            .iter()
            .map(|rendition| &rendition.playlist)
            .chain(self.subtitles.iter().map(|(_, playlist)| playlist))
            .chain(self.audio.iter().map(|track| &track.playlist))
    }

    fn reset_history(&mut self) -> Result<()> {
        let mut sequence = 0;

        for playlist in self.playlists() {
            sequence = sequence.max(playlist.last_discontinuity_sequence()?);
        }

        for rendition in &mut self.renditions {
            rendition.playlist.reset_history(sequence);
            rendition.resumed_last_sequence = None;
            if let Some(generation) = self.remote_generation {
                rendition
                    .playlist
                    .path
                    .set_file_name(remote::playlist_uri(&rendition.name, Some(generation)));
            }
        }
        for playlist in self
            .subtitles
            .iter_mut()
            .map(|(_, playlist)| playlist)
            .chain(self.audio.iter_mut().map(|track| &mut track.playlist))
        {
            playlist.reset_history(sequence);
        }
        if let Some(generation) = self.remote_generation {
            for track in &mut self.audio {
                track
                    .playlist
                    .path
                    .set_file_name(remote::playlist_uri(&track.name, Some(generation)));
            }
            if let Some((_, playlist)) = &mut self.subtitles {
                let name = format!("{}_vtt", self.renditions[0].name);

                playlist
                    .path
                    .set_file_name(remote::playlist_uri(&name, Some(generation)));
            }
        }
        self.discontinuity = true;

        Ok(())
    }

    pub fn write(&mut self, packet: MediaPacket<T>) -> Result<()> {
        self.write_with_clock(packet, Timestamp::now)
    }

    pub(super) fn write_with_clock(
        &mut self,
        packet: MediaPacket<T>,
        now: impl FnOnce() -> Timestamp,
    ) -> Result<()> {
        ensure!(!self.finished, "native HLS output has finished");
        ensure!(
            !self.failed,
            "native HLS output must be reopened after an error"
        );
        let result = self.ingest(packet, now);
        self.failed = result.is_err();

        result
    }

    fn ingest(&mut self, packet: MediaPacket<T>, now: impl FnOnce() -> Timestamp) -> Result<()> {
        let stream = packet.stream;
        let pts = packet.pts_us;
        let dts = packet.dts_us;
        let packet_keyframe = packet.keyframe;

        let paired_streams = self.renditions.len() * 2;
        let is_video = |stream: usize| stream < paired_streams && stream.is_multiple_of(2);
        ensure!(
            stream < paired_streams || self.audio.iter().any(|track| track.stream == stream),
            "native HLS packet stream is out of range"
        );
        ensure!(packet.duration_us >= 0, "negative packet duration");

        if self.copy_limit_us.is_some()
            && self.start.is_none()
            && ((is_video(stream) && packet_keyframe)
                || self.bytes.saturating_add(packet.bytes) > self.buffer_budget.bytes
                || self.packets.len() >= self.buffer_budget.packets)
            && let Some(floor) = self.copy_video_progress()
        {
            // All variants have passed these timestamps without a common
            // keyframe. Keep the leading variants' still-matchable GOPs.
            self.discard_copy_before(floor);
        }

        if let Some(track) = self.audio.iter_mut().find(|track| track.stream == stream) {
            track.latest_pts = Some(pts);
        } else if is_video(stream) {
            let rendition = &mut self.renditions[stream / 2];

            if self.copy_limit_us.is_some() {
                rendition.latest_video_dts = Some(dts);

                // Count even packets discarded while awaiting a common keyframe.
                if stream == 0 {
                    let (_, latest) = self.unpublished_video_dts.get_or_insert((dts, dts));

                    *latest = (*latest).max(dts);
                }
            }

            if packet.keyframe {
                rendition.first_key.get_or_insert(pts);
                rendition.keyframes.push_back((pts, dts));
            } else if rendition.first_key.is_none() {
                return Ok(());
            }
        } else if self.audio.is_empty() {
            self.renditions[stream / 2].latest_audio = Some(pts);
        } else {
            return Ok(());
        }

        self.bytes = self.bytes.saturating_add(packet.bytes);
        ensure!(
            self.bytes <= self.buffer_budget.bytes
                && self.packets.len() < self.buffer_budget.packets,
            "native HLS segment buffer exceeded bounded capacity ({} bytes / {} packets)",
            self.buffer_budget.bytes,
            self.buffer_budget.packets
        );
        self.packets.push(packet);

        if self.start.is_none()
            && is_video(stream)
            && packet_keyframe
            && let Some((start, cuts)) = self.first_common_keyframe()
        {
            if self.program_date_time && self.wall_anchor.is_none() {
                self.anchor_program_date_time(start, now())?;
            }

            self.join_at(start, &cuts)?;
        }

        if let Some(limit) = self.copy_limit_us
            && let Some(start) = self.start
            && (!is_video(stream)
                || packet_keyframe
                || dts.saturating_sub(start) >= copy_duration_limit_us(self.segment_us))
            && self
                .next_target
                .is_some_and(|target| pts >= target || dts >= target)
        {
            self.advance_copy(limit, None)?;
        }

        if let Some(start) = self.start {
            ensure!(
                pts.saturating_sub(start)
                    <= (self.segment_us * 3).max(self.copy_limit_us.unwrap_or(0)) + 5_000_000,
                "native HLS could not find aligned segment boundaries"
            );

            // Only keyframes and audio progress can make a boundary ready.
            if self.copy_limit_us.is_none()
                && (!is_video(stream) || packet_keyframe)
                && let Some((end, cuts)) = self.next_boundary(start)
            {
                self.publish_cut(end, &cuts)?;
            }
        }

        Ok(())
    }

    fn common_cut(&self, pts: i64) -> Option<Vec<i64>> {
        self.renditions
            .iter()
            .map(|rendition| {
                rendition
                    .keyframes
                    .iter()
                    .find(|(key, _)| *key == pts)
                    .map(|(_, dts)| *dts)
            })
            .collect()
    }

    fn first_common_keyframe(&self) -> Option<(i64, Vec<i64>)> {
        self.renditions[0]
            .keyframes
            .iter()
            .find_map(|&(pts, _)| self.common_cut(pts).map(|cuts| (pts, cuts)))
    }

    // Reconnects may first encounter different scene-cut keyframes.
    // Join the first common keyframe and discard preceding media.
    fn join_at(&mut self, start: i64, cuts: &[i64]) -> Result<()> {
        let next_target = self.target_after(start)?;

        self.packets.retain(|packet| {
            if packet.stream < cuts.len() * 2 && packet.stream.is_multiple_of(2) {
                packet.dts_us >= cuts[packet.stream / 2]
            } else {
                packet.pts_us >= start
            }
        });
        self.bytes = self.packets.iter().map(|packet| packet.bytes).sum();
        self.start = Some(start);
        self.next_target = Some(next_target);

        Ok(())
    }

    fn publish_cut(&mut self, end: i64, cuts: &[i64]) -> Result<()> {
        let next_target = self.target_after(end)?;

        self.publish(end, Some(cuts))?;
        self.start = Some(end);
        self.next_target = Some(next_target);

        for rendition in &mut self.renditions {
            rendition.keyframes.retain(|(pts, _)| *pts >= end);
        }

        Ok(())
    }

    fn target_after(&self, pts: i64) -> Result<i64> {
        if self.copy_limit_us.is_some() {
            return pts
                .checked_add(self.segment_us)
                .context("HLS target timestamp overflow");
        }

        pts.div_euclid(self.segment_us)
            .checked_add(1)
            .and_then(|slot| slot.checked_mul(self.segment_us))
            .context("HLS target timestamp overflow")
    }

    // A reordered PTS can cross the limit before a valid keyframe arrives.
    // Use the slowest decode timestamp, waiting until every variant has one.
    fn copy_video_progress(&self) -> Option<i64> {
        self.renditions
            .iter()
            .map(|rendition| rendition.latest_video_dts)
            .min()
            .flatten()
    }

    fn advance_copy(&mut self, duration_limit: i64, tail: Option<i64>) -> Result<()> {
        while let (Some(start), Some(target)) = (self.start, self.next_target) {
            let limit = start.saturating_add(duration_limit);
            let preferred_limit = start.saturating_add(copy_duration_limit_us(self.segment_us));
            let tail_fits =
                tail.is_some_and(|end| end < limit && self.copy_audio_fits(start, None));

            if tail_fits && tail.is_some_and(|end| end < preferred_limit) {
                break;
            }

            let progress = self.copy_video_progress();
            let try_shorter = tail.is_some() || progress.is_some_and(|dts| dts >= preferred_limit);
            let exhausted = match tail {
                Some(_) => !tail_fits,
                None => progress.is_some_and(|dts| dts >= limit),
            };
            let keys = self.renditions[0].keyframes.iter().map(|&(pts, _)| pts);

            // On resume an older window may allow a longer GOP. Use that
            // headroom only after trying the configured cadence.
            let longer = (try_shorter && preferred_limit < limit)
                .then(|| keys.clone())
                .into_iter()
                .flatten()
                .filter(|&pts| (preferred_limit..limit).contains(&pts));
            let mut selected = None;

            for pts in copy_cut_candidates(keys, start, self.segment_us).chain(longer) {
                if !try_shorter && (pts < target || !self.audio_reached(pts)) {
                    return Ok(());
                }

                let Some(cuts) = self.common_cut(pts) else {
                    continue;
                };

                if try_shorter && tail.is_none() && !self.audio_reached(pts) {
                    return Ok(());
                }

                if self.copy_audio_fits(start, Some(pts)) {
                    selected = Some((pts, cuts));
                    break;
                }
            }

            if let Some((end, cuts)) = selected {
                self.publish_cut(end, &cuts)?;
            } else if exhausted {
                self.skip_copy_gap(start, limit)?;
            } else {
                break;
            }
        }

        Ok(())
    }

    fn audio_reached(&self, pts: i64) -> bool {
        if self.audio.is_empty() {
            return self
                .renditions
                .iter()
                .all(|rendition| rendition.latest_audio.is_some_and(|audio| audio >= pts));
        }

        self.audio
            .iter()
            .all(|track| track.latest_pts.is_some_and(|audio| audio >= pts))
    }

    // Audio-only playlists use the actual sample interval. The last AAC or
    // Opus packet may extend past an otherwise valid video boundary.
    fn copy_audio_fits(&self, start: i64, cut: Option<i64>) -> bool {
        self.audio.iter().all(|track| {
            let mut packets = self.packets.iter().filter(|packet| {
                packet.stream == track.stream
                    && packet.pts_us >= start
                    && cut.is_none_or(|end| packet.pts_us < end)
            });
            let Some(first) = packets.next() else {
                // publish_tail skips a final video sliver without an audio sample.
                return cut.is_none();
            };
            let last = packets.next_back().unwrap_or(first);
            let end = last.pts_us.saturating_add(last.duration_us);

            end.saturating_sub(first.pts_us)
                < copy_duration_limit_us(track.playlist.target_duration_us())
        })
    }

    fn skip_copy_gap(&mut self, start: i64, limit: i64) -> Result<()> {
        log::warn!(
            "Native HLS stream copy has no usable common cut after {start} µs within the target duration, resuming at the next common keyframe"
        );
        self.discontinuity = true;

        for rendition in &mut self.renditions {
            rendition.keyframes.retain(|(pts, _)| *pts > start);
        }

        if let Some((pts, cuts)) = self.first_common_keyframe() {
            return self.join_at(pts, &cuts);
        }

        // Release the oversized GOP now. A faster rendition may already
        // have delivered the start of the next one.
        self.start = None;
        self.next_target = None;
        self.discard_copy_before(limit);

        Ok(())
    }

    fn discard_copy_before(&mut self, floor: i64) {
        for rendition in &mut self.renditions {
            rendition.keyframes.retain(|(pts, _)| *pts >= floor);
            rendition.first_key = rendition.keyframes.front().map(|&(pts, _)| pts);
        }

        self.packets.retain(|packet| {
            if packet.stream < self.renditions.len() * 2 && packet.stream.is_multiple_of(2) {
                self.renditions[packet.stream / 2]
                    .keyframes
                    .front()
                    .is_some_and(|&(_, dts)| packet.dts_us >= dts)
            } else {
                packet.pts_us >= floor
            }
        });
        self.bytes = self.packets.iter().map(|packet| packet.bytes).sum();
    }

    fn next_boundary(&self, start: i64) -> Option<(i64, Vec<i64>)> {
        let target = self.next_target?;

        for &(pts, _) in &self.renditions[0].keyframes {
            // Keep cuts on the shared program grid. A late cut must not
            // move every following target further out.
            if pts < target || pts <= start {
                continue;
            }

            // Both sides of the cut must contain audio in every track.
            if !self.audio_reached(pts)
                || !self.audio.iter().all(|track| {
                    self.packets.iter().any(|packet| {
                        packet.stream == track.stream && (start..pts).contains(&packet.pts_us)
                    })
                })
            {
                continue;
            }

            if let Some(cuts) = self.common_cut(pts) {
                return Some((pts, cuts));
            }
        }

        None
    }

    fn publish(&mut self, end: i64, cuts: Option<&[i64]>) -> Result<()> {
        let start = self.start.context("native HLS segment start missing")?;

        ensure!(end > start, "native HLS segment duration must be positive");

        let duration = (end - start) as f64 / 1_000_000.0;

        // Reject an out-of-bound cut before writing any media or manifests.
        for playlist in self.playlists() {
            playlist.validate_duration(duration)?;
        }

        let date = self.program_date(start)?;

        // Keep the completed segment in its existing storage. Move only
        // the packets beyond the cut into the buffer for the next segment.
        mem::swap(&mut self.packets, &mut self.completed);
        let paired_streams = self.renditions.len() * 2;
        let is_video = |stream: usize| stream < paired_streams && stream.is_multiple_of(2);
        let pending = self.completed.extract_if(.., |packet| {
            let before_cut = cuts.is_none_or(|cuts| {
                if is_video(packet.stream) {
                    packet.dts_us < cuts[packet.stream / 2]
                } else {
                    packet.pts_us < end
                }
            });

            !before_cut || (!is_video(packet.stream) && packet.pts_us < start)
        });

        self.packets
            .extend(pending.filter(|packet| is_video(packet.stream) || packet.pts_us >= end));
        self.completed.sort_by_key(|packet| packet.dts_us);
        self.bytes = self.packets.iter().map(|packet| packet.bytes).sum();

        let mut audio_timing = Vec::with_capacity(self.audio.len());

        for track in &self.audio {
            let mut packets = self
                .completed
                .iter()
                .filter(|packet| packet.stream == track.stream);
            let first = packets
                .next()
                .context("native HLS segment has no shared audio")?;
            let last = packets.last().unwrap_or(first);
            let audio_end = last.pts_us.saturating_add(last.duration_us);
            let duration = (i128::from(audio_end) - i128::from(first.pts_us)) as f64 / 1_000_000.0;

            track.playlist.validate_duration(duration)?;
            audio_timing.push((duration, self.program_date(first.pts_us)?));
        }

        // A failed cut can already have uploaded some resources under this number.
        self.writer.reserve_file_number(self.file_number);

        // All media resources are complete before any playlist can expose them.
        let media_result = self
            .renditions
            .iter()
            .enumerate()
            .try_for_each(|(index, rendition)| {
                let uri = format!(
                    "{}_{}.{}",
                    rendition.name,
                    self.file_number,
                    self.writer.extension()
                );

                self.writer.write_segment(
                    &rendition.playlist.parent().join(&uri),
                    &self.completed,
                    index,
                )
            });

        media_result?;
        for (index, track) in self.audio.iter().enumerate() {
            let uri = format!(
                "{}_{}.{}",
                track.name,
                self.file_number,
                self.writer.extension()
            );

            self.writer.write_segment(
                &track.playlist.parent().join(uri),
                &self.completed,
                self.renditions.len() + index,
            )?;
        }
        if self.master.is_some() {
            let mut bytes_by_stream = vec![0_u64; self.renditions.len() * 2 + self.audio.len()];
            for packet in &self.completed {
                bytes_by_stream[packet.stream] += packet.bytes as u64;
            }

            let shared_bytes: u64 = self
                .audio
                .iter()
                .map(|track| bytes_by_stream[track.stream])
                .sum();
            for (index, rendition) in self.renditions.iter_mut().enumerate() {
                let muxed_bytes = if self.audio.is_empty() {
                    bytes_by_stream[index * 2 + 1]
                } else {
                    shared_bytes
                };
                let bytes = bytes_by_stream[index * 2] + muxed_bytes;
                let rate = (bytes as f64 * 8.0 / duration).ceil() as u64;

                rendition.observed_bandwidth = rendition.observed_bandwidth.max(rate);
            }
        }
        self.completed.clear();

        if let Some((_, playlist)) = &self.subtitles {
            let uri = format!("{}{}.vtt", self.renditions[0].name, self.file_number);
            let mapping = (start.saturating_add(self.writer.presentation_offset_us()) / 1000 * 90)
                .rem_euclid(MPEGTS_WRAP);
            let mut text = format!(
                "WEBVTT\nX-TIMESTAMP-MAP=LOCAL:{},MPEGTS:{mapping}\n\n",
                timestamp(start / 1000)
            );

            for cue in self
                .cues
                .iter()
                .filter(|cue| cue.start_ms < (end + 999) / 1000 && cue.end_ms > start / 1000)
            {
                write!(
                    text,
                    "{} --> {}\n{}\n\n",
                    timestamp(cue.start_ms),
                    timestamp(cue.end_ms),
                    cue_payload(&cue.text)
                )?;
            }

            let path = playlist.parent().join(uri);

            if self.writer.is_remote() {
                self.writer.publish_resource(&path, text)?;
            } else {
                StagedFile::new(&path, text.as_bytes())?.publish(false)?;
            }
        }

        if !self.published {
            self.writer.before_first_publication()?;
            let mut replace = false;
            for (index, playlist) in self
                .renditions
                .iter()
                .map(|r| &r.playlist)
                .chain(self.audio.iter().map(|track| &track.playlist))
                .enumerate()
            {
                if let Some(uri) = playlist
                    .segments
                    .back()
                    .and_then(|segment| segment.initialization.as_ref())
                {
                    let previous = playlist.parent().join(uri);
                    replace |= !self.writer.initialization_matches(index, &previous)?;
                }
            }

            if replace {
                self.reset_history()?;
            }
        }

        for (index, rendition) in self.renditions.iter_mut().enumerate() {
            if let Some(codecs) = self.writer.codecs(index)
                && rendition.codecs != codecs
            {
                rendition.codecs = codecs.to_owned();
            }
            rendition.playlist.append(Segment {
                sequence: self.sequence,
                uri: format!(
                    "{}_{}.{}",
                    rendition.name,
                    self.file_number,
                    self.writer.extension()
                ),
                initialization: self.writer.initialization(index).map(str::to_owned),
                duration,
                discontinuity: self.discontinuity,
                date: date.clone(),
            })?;
        }

        for (index, (track, (duration, date))) in
            self.audio.iter_mut().zip(audio_timing).enumerate()
        {
            track.playlist.append(Segment {
                sequence: self.sequence,
                uri: format!(
                    "{}_{}.{}",
                    track.name,
                    self.file_number,
                    self.writer.extension()
                ),
                initialization: self
                    .writer
                    .initialization(self.renditions.len() + index)
                    .map(str::to_owned),
                duration,
                discontinuity: self.discontinuity,
                date,
            })?;
        }

        if let Some((_, playlist)) = &mut self.subtitles {
            playlist.append(Segment {
                sequence: self.sequence,
                uri: format!("{}{}.vtt", self.renditions[0].name, self.file_number),
                initialization: None,
                duration,
                discontinuity: self.discontinuity,
                date,
            })?;
        }

        // AAC frame boundaries can make the audio window slightly longer or
        // shorter. Keep every track from the earliest required media sequence.
        let list_size = self.list_size;
        let shared_audio = !self.audio.is_empty();
        let surround_audio = self
            .audio
            .get(1)
            .is_some_and(|track| track.name == SURROUND_AUDIO_NAME);
        let common_start = if shared_audio {
            self.playlists()
                .filter_map(|playlist| playlist.trim_start(list_size))
                .min()
        } else {
            None
        };
        let remote = self.writer.is_remote();
        let mut manifests = Vec::new();

        for playlist in self
            .audio
            .iter_mut()
            .map(|track| &mut track.playlist)
            .chain(self.subtitles.iter_mut().map(|(_, playlist)| playlist))
            .chain(
                self.renditions
                    .iter_mut()
                    .map(|rendition| &mut rendition.playlist),
            )
        {
            if let Some(first) = common_start.or_else(|| playlist.trim_start(list_size)) {
                playlist.trim_before(first, !remote);
            }
            if remote {
                let text = playlist.render(shared_audio, surround_audio)?;
                self.writer.publish_resource(&playlist.path, text)?;
            } else {
                manifests.push(playlist.stage(shared_audio, surround_audio)?);
            }
        }

        self.record_copy_codecs();
        let master_update = self
            .render_master()?
            .filter(|(_, text)| self.published_master.as_ref() != Some(text));

        if let Some((path, text)) = &master_update {
            if remote {
                self.writer.publish_resource(path, text.clone())?;
            } else {
                manifests.push(StagedFile::new(path, text.as_bytes())?);
            }
        }

        for manifest in manifests {
            manifest.publish(true)?;
        }

        if let Some((_, text)) = master_update {
            self.published_master = Some(text);
        }

        self.published = true;
        self.unpublished_video_dts = None;
        self.cues.retain(|cue| cue.end_ms > end / 1000);
        self.cue_bytes = self.cues.iter().map(|cue| cue.text.len()).sum();
        self.sequence = self
            .sequence
            .checked_add(1)
            .context("native HLS sequence overflow")?;
        self.file_number = self
            .file_number
            .checked_add(1)
            .context("native HLS filename overflow")?;
        self.discontinuity = false;

        let cleanup = self.writer.after_publication();

        if let Err(error) = &cleanup
            && !self.cleanup_failed
        {
            log::warn!("Could not clean up replaced HLS resources: {error:#}");
        }

        self.cleanup_failed = cleanup.is_err();

        for playlist in self
            .renditions
            .iter_mut()
            .map(|rendition| &mut rendition.playlist)
            .chain(self.subtitles.iter_mut().map(|(_, playlist)| playlist))
            .chain(self.audio.iter_mut().map(|track| &mut track.playlist))
        {
            playlist.committed();

            if !remote {
                playlist.retire();
            }
        }

        Ok(())
    }

    fn program_date(&self, pts: i64) -> Result<Option<String>> {
        let Some((anchor, date)) = self.wall_anchor else {
            return Ok(None);
        };
        let offset = SignedDuration::from_micros_i128(i128::from(pts) - i128::from(anchor));
        let date = date.checked_add(offset)?;

        Ok(Some(date.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()))
    }

    pub fn set_copy_bandwidths(&mut self, bandwidths: impl IntoIterator<Item = u64>) {
        for (rendition, bandwidth) in self.renditions.iter_mut().zip(bandwidths) {
            rendition.bandwidth = bandwidth;
        }
    }

    /// Copied packets have source-defined GOPs, independent of the program grid.
    pub fn enable_stream_copy(&mut self) {
        // All playlists validate the common video interval before publication.
        self.copy_limit_us = self
            .playlists()
            .map(Playlist::target_duration_us)
            .min()
            .map(copy_duration_limit_us);
        self.track_copy_codecs();
    }

    pub fn track_copy_codecs(&mut self) {
        for rendition in &mut self.renditions {
            rendition.copy_codecs.get_or_insert_with(VecDeque::new);
        }
    }

    fn record_copy_codecs(&mut self) {
        if self.master.is_none() || self.renditions.iter().all(|r| r.copy_codecs.is_none()) {
            return;
        }

        let audio: Vec<_> = (0..self.audio.len())
            .filter_map(|index| self.writer.codecs(self.renditions.len() + index))
            .collect();
        let audio_known = self.writer.extension() == "ts" || audio.len() == self.audio.len();

        for rendition in &mut self.renditions {
            let Some(history) = &mut rendition.copy_codecs else {
                continue;
            };

            let mut declaration = String::new();
            if audio_known && !rendition.codecs.is_empty() {
                declaration.clone_from(&rendition.codecs);
                for codec in &audio {
                    if !declaration.split(',').any(|value| value == *codec) {
                        declaration.push(',');
                        declaration.push_str(codec);
                    }
                }
            }

            // Store only transitions. Keep the epoch covering the first
            // segment, plus any later epochs still present in the window.
            if history
                .back()
                .is_none_or(|(_, previous)| *previous != declaration)
            {
                history.push_back((self.sequence, declaration));
            }
            if let Some(first) = rendition.playlist.segments.front() {
                while history
                    .get(1)
                    .is_some_and(|(sequence, _)| *sequence <= first.sequence)
                {
                    history.pop_front();
                }
            }
        }
    }

    fn render_master(&self) -> Result<Option<(PathBuf, String)>> {
        let Some(path) = &self.master else {
            return Ok(None);
        };
        let mut text = "#EXTM3U\n#EXT-X-VERSION:3\n".to_owned();

        if let Some((subtitle, playlist)) = &self.subtitles {
            ensure!(
                !subtitle.name.contains(['"', '\r', '\n'])
                    && !subtitle.language.contains(['"', '\r', '\n']),
                "invalid native HLS subtitle attributes"
            );

            writeln!(
                text,
                "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"{}\",LANGUAGE=\"{}\",DEFAULT={},AUTOSELECT=YES,URI=\"{}\"",
                subtitle.name,
                subtitle.language,
                if subtitle.default { "YES" } else { "NO" },
                playlist
                    .path
                    .file_name()
                    .context("subtitle playlist filename missing")?
                    .to_string_lossy()
            )?;
        }

        let mut primary_title = None;
        for (index, track) in self.audio.iter().enumerate() {
            let channels = self.writer.audio_channels(index);
            let (default, autoselect) = self.writer.audio_selection(index);
            let title = match (index, self.audio.len()) {
                (0, 1) => "Program audio",
                (0, _) => "Stereo",
                _ => "5.1",
            };

            let (configured_title, language) = self.writer.audio_labels(index);
            let title = if configured_title.is_empty() {
                title
            } else {
                configured_title
            };

            ensure!(
                !title.contains(['"', '\r', '\n']) && !language.contains(['"', '\r', '\n']),
                "invalid HLS audio label"
            );
            let title = if index == 0 {
                primary_title = Some(title);
                std::borrow::Cow::Borrowed(title)
            } else if primary_title == Some(title) {
                std::borrow::Cow::Owned(format!("{title} (5.1)"))
            } else {
                std::borrow::Cow::Borrowed(title)
            };
            write!(
                text,
                "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"program-audio\",NAME=\"{title}\",DEFAULT={},AUTOSELECT={}",
                if default { "YES" } else { "NO" },
                if autoselect { "YES" } else { "NO" }
            )?;
            if channels > 0 {
                write!(text, ",CHANNELS=\"{channels}\"")?;
            }
            if !language.is_empty() {
                write!(text, ",LANGUAGE=\"{language}\"")?;
            }
            let name = track
                .playlist
                .path
                .file_name()
                .context("audio playlist filename missing")?;

            writeln!(text, ",URI=\"{}\"", name.to_string_lossy())?;
        }

        let audio_codecs: Vec<_> = (0..self.audio.len())
            .filter_map(|index| self.writer.codecs(self.renditions.len() + index))
            .collect();
        let audio_codecs_known =
            self.writer.extension() == "ts" || audio_codecs.len() == self.audio.len();

        for rendition in &self.renditions {
            write!(
                text,
                "#EXT-X-STREAM-INF:BANDWIDTH={},RESOLUTION={}x{}",
                rendition.bandwidth.max(rendition.observed_bandwidth),
                rendition.width,
                rendition.height
            )?;

            // A discontinuity preserves old media, which may require a different
            // codec. Advertise the new declaration only once it describes the
            // entire window, including after delayed header discovery.
            let retained_history = rendition.resumed_last_sequence.is_some_and(|last| {
                rendition
                    .playlist
                    .segments
                    .front()
                    .is_some_and(|segment| segment.sequence <= last)
            });
            let mut codecs = rendition.codecs.clone();

            for audio in &audio_codecs {
                if !codecs.split(',').any(|codec| codec == *audio) {
                    codecs.push(',');
                    codecs.push_str(audio);
                }
            }

            let compatible_history = rendition.resumed_codecs.as_deref() == Some(codecs.as_str());

            // The MPEG-TS adapter supplies the combined video/AAC declaration.
            // The fMP4 writer reports the codecs from each separate init file.
            if let Some(history) = &rendition.copy_codecs {
                // A resumed master records only an aggregate list, not the
                // codecs belonging to individual retained segments. Omit the
                // attribute until every segment can be attributed precisely.
                if !retained_history
                    && !history.is_empty()
                    && history.iter().all(|(_, codecs)| !codecs.is_empty())
                {
                    let codecs: std::collections::BTreeSet<_> = history
                        .iter()
                        .flat_map(|(_, codecs)| codecs.split(','))
                        .filter(|codec| !codec.is_empty())
                        .collect();

                    write!(
                        text,
                        ",CODECS=\"{}\"",
                        codecs.into_iter().collect::<Vec<_>>().join(",")
                    )?;
                }
            } else if !rendition.codecs.is_empty()
                && audio_codecs_known
                && (!retained_history || compatible_history)
            {
                write!(text, ",CODECS=\"{codecs}\"")?;
            }
            if !self.audio.is_empty() {
                text.push_str(",AUDIO=\"program-audio\"");
            }

            if self.subtitles.is_some() {
                text.push_str(",SUBTITLES=\"subs\"");
            }

            let name = rendition
                .playlist
                .path
                .file_name()
                .context("video playlist filename missing")?;

            write!(text, "\n{}\n", name.to_string_lossy())?;
        }

        Ok(Some((path.clone(), text)))
    }

    pub fn finish(&mut self) -> Result<()> {
        if self.finished || self.failed {
            return Ok(());
        }

        self.publish_tail(None)?;
        self.finished = true;

        Ok(())
    }

    /// End the current segment before replacing the container track parameters.
    /// Keep published media and the shared presentation clock intact.
    pub fn change_configuration(
        &mut self,
        boundary_us: i64,
        update: impl FnOnce(&mut W),
    ) -> Result<()> {
        ensure!(
            !self.finished && !self.failed,
            "native HLS output is not active"
        );

        self.publish_tail(Some(boundary_us))?;
        self.packets.clear();
        self.bytes = 0;
        self.start = None;
        self.next_target = None;
        self.discontinuity = true;

        for rendition in &mut self.renditions {
            if rendition.copy_codecs.is_none() {
                rendition.resumed_last_sequence = rendition
                    .playlist
                    .segments
                    .back()
                    .map(|segment| segment.sequence);
                rendition.resumed_codecs = None;
            }
            rendition.first_key = None;
            rendition.keyframes.clear();
            rendition.latest_video_dts = None;
            rendition.latest_audio = None;
        }

        for audio in &mut self.audio {
            audio.latest_pts = None;
        }

        update(&mut self.writer);

        Ok(())
    }

    fn publish_tail(&mut self, boundary_us: Option<i64>) -> Result<()> {
        if let Some(start) = self.start {
            let end = self
                .packets
                .iter()
                .filter(|packet| {
                    packet.stream < self.renditions.len() * 2 && packet.stream.is_multiple_of(2)
                })
                .map(|packet| packet.pts_us.saturating_add(packet.duration_us))
                .max()
                .unwrap_or(start);
            let end = if end > start {
                boundary_us.map_or(end, |boundary| end.max(boundary))
            } else {
                end
            };

            if let Some(limit) = self.copy_limit_us {
                let result = self.advance_copy(limit, Some(end));
                self.failed = result.is_err();
                result?;
            }

            let Some(start) = self.start else {
                return Ok(());
            };

            // At shutdown a final sub-AAC-frame video tail can have no new
            // audio samples. Keep the last complete set in the live window.
            let has_audio = self.audio.iter().all(|track| {
                self.packets.iter().any(|packet| {
                    packet.stream == track.stream && (start..end).contains(&packet.pts_us)
                })
            });
            if end > start && has_audio {
                let result = self.publish(end, None);
                self.failed = result.is_err();
                result?;
            }
        }

        Ok(())
    }
}

// A blank line ends a cue. Its payload may still use standard WebVTT markup.
fn cue_payload(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.replace("-->", "--&gt;"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn timestamp(milliseconds: i64) -> String {
    let milliseconds = milliseconds.max(0);

    format!(
        "{:02}:{:02}:{:02}.{:03}",
        milliseconds / 3_600_000,
        milliseconds / 60_000 % 60,
        milliseconds / 1000 % 60,
        milliseconds % 1000
    )
}
