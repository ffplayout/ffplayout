use std::{collections::VecDeque, fs::File, io::Read, path::Path, time::Instant};

use anyhow::{Context, Result, ensure};
use ffmpeg_next::{Packet, Rational, format, media, rescale};

use crate::{HlsVariant, SourceInputOptions};

use super::{
    CopyTarget, CopyWorker, Message, StreamCopy, Track,
    input::{Adts, video_parameters},
    is_network_url,
};

const MAX_VARIANTS: usize = 8;
const MAX_MANIFEST_BYTES: u64 = 512 * 1024;
const MAX_PREFIX_PACKETS: usize = 4096;
const MAX_PREFIX_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone)]
pub(super) struct Ladder {
    variants: Vec<HlsVariant>,
    tracks: Vec<Track>,
    shared_audio: bool,
    audio_title: String,
    audio_language: String,
}

struct Variant {
    name: String,
    bandwidth: u64,
    uri: String,
}

#[derive(Default)]
struct Master {
    variants: Vec<Variant>,
    audio: Option<AudioRendition>,
}

struct AudioRendition {
    group: String,
    title: String,
    language: String,
    uri: String,
}

fn attributes(mut text: &str) -> impl Iterator<Item = (&str, &str)> {
    std::iter::from_fn(move || {
        let (key, value) = text.split_once('=')?;
        let (value, rest) = if let Some(quoted) = value.strip_prefix('"') {
            quoted.split_once('"')?
        } else {
            value.split_once(',').unwrap_or((value, ""))
        };
        text = rest.trim_start_matches(',');
        Some((key.trim(), value.trim()))
    })
}

fn master(path: &Path, fixed: bool) -> Result<Master> {
    let mut text = String::new();
    File::open(path)?
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_string(&mut text)?;
    ensure!(
        text.len() as u64 <= MAX_MANIFEST_BYTES && text.starts_with("#EXTM3U"),
        "invalid or oversized HLS master source"
    );

    let mut master = Master::default();
    let mut groups = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next().map(str::trim) {
        if let Some(text) = line.strip_prefix("#EXT-X-MEDIA:") {
            let attrs: std::collections::BTreeMap<_, _> = attributes(text).collect();
            if fixed && attrs.get("TYPE") == Some(&"SUBTITLES") {
                continue;
            }

            ensure!(
                master.audio.is_none()
                    && attrs.get("TYPE") == Some(&"AUDIO")
                    && attrs.contains_key("URI"),
                "HLS source variants support at most one shared alternate audio rendition"
            );
            master.audio = Some(AudioRendition {
                group: attrs
                    .get("GROUP-ID")
                    .context("shared HLS audio has no group ID")?
                    .to_string(),
                title: attrs
                    .get("NAME")
                    .context("shared HLS audio has no name")?
                    .to_string(),
                language: attrs.get("LANGUAGE").unwrap_or(&"").to_string(),
                uri: attrs["URI"].into(),
            });
        }
        let Some(text) = line.strip_prefix("#EXT-X-STREAM-INF:") else {
            continue;
        };
        let attrs: std::collections::BTreeMap<_, _> = attributes(text).collect();
        let bandwidth = attrs
            .get("BANDWIDTH")
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|value| *value > 0 && *value <= 1_000_000_000)
            .context("HLS source variant has no valid bandwidth")?;
        let uri = lines
            .next()
            .map(str::trim)
            .context("missing HLS variant URI")?;
        ensure!(
            master.variants.len() < MAX_VARIANTS,
            "too many HLS source variants"
        );
        let name = if fixed {
            // Fixed outputs use their configured names irrespective of the manifest URI.
            String::new()
        } else {
            let name = Path::new(uri.split_once('?').map_or(uri, |(path, _)| path))
                .file_stem()
                .and_then(|value| value.to_str())
                .filter(|value| {
                    !value.is_empty()
                        && value.len() <= 64
                        && value
                            .bytes()
                            .all(|ch| ch.is_ascii_alphanumeric() || ch == b'_' || ch == b'-')
                })
                .context("HLS source variant requires a safe, unique playlist name")?;
            ensure!(
                !master.variants.iter().any(|v| v.name == name),
                "duplicate HLS source variant name"
            );

            name.to_owned()
        };
        master.variants.push(Variant {
            name,
            bandwidth,
            uri: uri.into(),
        });
        groups.push(attrs.get("AUDIO").copied());
    }

    let group = master.audio.as_ref().map(|audio| audio.group.as_str());
    ensure!(
        groups.into_iter().all(|value| value == group),
        "HLS variants must use the same declared audio group"
    );

    Ok(master)
}

impl Ladder {
    fn new(input: &format::context::Input, master: &Master, prefix: &str) -> Result<Self> {
        let mut tracks: Vec<Track> = Vec::new();
        let mut output = Vec::new();

        // SAFETY: the live demuxer owns all AVPrograms and stream indexes.
        unsafe {
            let context = &*input.as_ptr();
            ensure!(
                input.format().name() == "hls"
                    && context.nb_programs as usize == master.variants.len(),
                "HLS source programs do not match the master playlist"
            );

            for (index, variant) in master.variants.iter().enumerate() {
                let program = context
                    .programs
                    .add(index)
                    .read()
                    .as_ref()
                    .context("missing HLS source program")?;
                ensure!(
                    program.nb_stream_indexes == 2,
                    "each HLS source variant requires one video and one audio stream"
                );
                let indexes = std::slice::from_raw_parts(program.stream_index, 2);
                let mut streams = indexes.iter().map(|&id| {
                    input
                        .stream(id as usize)
                        .context("invalid HLS program stream")
                });
                let first = streams.next().unwrap()?;
                let second = streams.next().unwrap()?;
                let (video, audio) = if first.parameters().medium() == media::Type::Video {
                    (first, second)
                } else {
                    (second, first)
                };

                ensure!(
                    video.parameters().medium() == media::Type::Video
                        && audio.parameters().medium() == media::Type::Audio
                        && !tracks
                            .iter()
                            .step_by(2)
                            .any(|track| track.index == video.index()),
                    "invalid or duplicate HLS source video/audio pair"
                );

                ensure!(
                    matches!(
                        video.parameters().id(),
                        ffmpeg_next::codec::Id::H264
                            | ffmpeg_next::codec::Id::HEVC
                            | ffmpeg_next::codec::Id::AV1
                    ) && matches!(
                        audio.parameters().id(),
                        ffmpeg_next::codec::Id::AAC | ffmpeg_next::codec::Id::OPUS
                    ),
                    "unsupported HLS source variant codecs"
                );
                output.push(HlsVariant {
                    name: format!("{prefix}_{}", variant.name),
                    width: 0,
                    height: 0,
                    video_bitrate: variant.bandwidth,
                    audio_bitrate: 0,
                });
                tracks.extend([Track::new(video), Track::new(audio)]);
            }
        }

        let shared_audio = master.audio.is_some()
            && tracks
                .as_chunks::<2>()
                .0
                .iter()
                .all(|pair| pair[1].index == tracks[1].index);
        let mut indexes: Vec<_> = tracks
            .iter()
            .skip(1)
            .step_by(2)
            .map(|track| track.index)
            .collect();
        indexes.sort_unstable();
        indexes.dedup();

        ensure!(
            shared_audio || indexes.len() == output.len(),
            "HLS source has unsupported overlapping audio groups"
        );

        ensure!(
            master.audio.is_none() || shared_audio,
            "declared HLS audio group did not resolve to one shared stream"
        );

        let (audio_title, audio_language) = master.audio.as_ref().map_or_else(
            || (String::new(), String::new()),
            |audio| (audio.title.clone(), audio.language.clone()),
        );

        Ok(Self {
            variants: output,
            tracks,
            shared_audio,
            audio_title,
            audio_language,
        })
    }

    pub(super) fn configured(copy: &StreamCopy, tracks: Vec<Track>) -> Self {
        let config = &copy.destinations[0].config;
        Self {
            variants: copy.fixed_variants.clone(),
            tracks,
            shared_audio: configured_shared_audio(config),
            audio_title: config.audio_track_settings[0].title.clone(),
            audio_language: config.audio_track_settings[0].language.clone(),
        }
    }

    fn fits_configuration(&self, copy: &StreamCopy) -> bool {
        let config = &copy.destinations[0].config;
        let video_id = ffmpeg_next::codec::encoder::find_by_name(&config.video_codec)
            .map(|encoder| encoder.id());
        let audio_id = ffmpeg_next::codec::encoder::find_by_name(&config.audio_codec)
            .map(|encoder| encoder.id());
        self.shared_audio == configured_shared_audio(config)
            && self.variants.len() == copy.fixed_variants.len()
            && self
                .variants
                .iter()
                .zip(self.tracks.as_chunks::<2>().0)
                .zip(&copy.fixed_variants)
                .all(|((source, [video, audio]), target)| {
                    // SAFETY: the track owns these parameters.
                    let parameters = unsafe { &*audio.parameters.as_ptr() };
                    let shared_bitrate = self
                        .shared_audio
                        .then(|| copy.fixed_variants[0].audio_bitrate);
                    let bandwidth = configured_bandwidth(target, shared_bitrate);
                    let layout = ffmpeg_next::ChannelLayout::from(parameters.ch_layout);
                    let stereo = layout == ffmpeg_next::ChannelLayout::STEREO
                        || (layout.is_empty() && layout.channels() == 2);
                    source.width == target.width
                        && source.height == target.height
                        && source.video_bitrate <= bandwidth
                        && video_id == Some(video.parameters.id())
                        && video.frame_rate == config.frame_rate()
                        && audio_id == Some(audio.parameters.id())
                        && parameters.sample_rate == config.sample_rate as i32
                        && stereo
                })
    }

    fn accepts(&self, next: &Self) -> bool {
        self.shared_audio == next.shared_audio
            && self.audio_title == next.audio_title
            && self.audio_language == next.audio_language
            && self
                .variants
                .iter()
                .map(|v| (&v.name, v.video_bitrate))
                .eq(next.variants.iter().map(|v| (&v.name, v.video_bitrate)))
            && self
                .tracks
                .iter()
                .zip(&next.tracks)
                .all(|(a, b)| a.matches(b))
    }
}

struct LadderInput {
    input: format::context::Input,
    indices: Vec<usize>,
    prefix: VecDeque<(usize, Packet)>,
    adts: Vec<Option<Adts>>,
}

impl LadderInput {
    fn prepare(
        input: format::context::Input,
        ladder: &mut Ladder,
        need_frame_rate: bool,
    ) -> Result<Self> {
        let mut reader = Self {
            indices: vec![usize::MAX; input.nb_streams() as usize],
            prefix: VecDeque::new(),
            adts: (0..ladder.tracks.len()).map(|_| None).collect(),
            input,
        };
        let mut pending = vec![false; ladder.tracks.len()];

        for (index, track) in ladder.tracks.iter().enumerate() {
            if reader.indices[track.index] != usize::MAX {
                continue;
            }

            reader.indices[track.index] = index;
            // SAFETY: the track owns these parameters.
            let parameters = unsafe { &*track.parameters.as_ptr() };
            pending[index] = if index.is_multiple_of(2) {
                parameters.width <= 0
                    || parameters.height <= 0
                    || parameters.extradata_size == 0
                    || (need_frame_rate && track.frame_rate.numerator() <= 0)
            } else {
                parameters.sample_rate <= 0 || parameters.extradata_size == 0
            };
        }

        let mut remaining = pending.iter().filter(|&&value| value).count();
        let mut bytes = 0usize;
        while remaining != 0 {
            let (index, packet) = reader
                .read_raw()?
                .context("HLS source ended before all variant headers were found")?;
            bytes = bytes.saturating_add(packet.size());
            ensure!(
                reader.prefix.len() < MAX_PREFIX_PACKETS && bytes <= MAX_PREFIX_BYTES,
                "HLS source variant parameters exceed the packet probe budget"
            );

            if pending[index] {
                let track = &mut ladder.tracks[index];
                let ready = if index.is_multiple_of(2) {
                    if need_frame_rate
                        && track.frame_rate.numerator() <= 0
                        && let Ok(duration) = i32::try_from(packet.duration())
                        && let Some(ticks) = track.time_base.numerator().checked_mul(duration)
                        && ticks > 0
                    {
                        track.frame_rate = Rational(track.time_base.denominator(), ticks).reduce();
                    }
                    // SAFETY: the track owns these parameters.
                    let raw = unsafe { &*track.parameters.as_ptr() };
                    let needs_headers =
                        raw.width <= 0 || raw.height <= 0 || raw.extradata_size == 0;
                    (!needs_headers || (packet.is_key() && video_parameters(track, &packet)?))
                        && (!need_frame_rate || track.frame_rate.numerator() > 0)
                } else {
                    ensure!(
                        track.parameters.id() == ffmpeg_next::codec::Id::AAC,
                        "HLS source Opus requires an initialized track"
                    );
                    reader.adts[index] = Some(Adts::from_packet(track, &packet)?);
                    true
                };
                if ready {
                    pending[index] = false;
                    remaining -= 1;
                }
            }

            reader.prefix.push_back((index, packet));
        }

        if ladder.shared_audio {
            let audio = ladder.tracks[1].clone();
            for track in ladder.tracks.iter_mut().skip(3).step_by(2) {
                *track = audio.clone();
            }
        }

        for (variant, video) in ladder
            .variants
            .iter_mut()
            .zip(ladder.tracks.iter().step_by(2))
        {
            // SAFETY: the track owns these parameters.
            let parameters = unsafe { &*video.parameters.as_ptr() };
            variant.width = parameters.width as u32;
            variant.height = parameters.height as u32;
        }

        Ok(reader)
    }

    fn read_raw(&mut self) -> Result<Option<(usize, Packet)>> {
        loop {
            let mut packet = Packet::empty();
            match packet.read(&mut self.input) {
                Ok(()) => {}
                Err(ffmpeg_next::Error::Eof) => return Ok(None),
                Err(error) => return Err(error.into()),
            }

            if let Some(&index) = self
                .indices
                .get(packet.stream())
                .filter(|&&index| index != usize::MAX)
            {
                return Ok(Some((index, packet)));
            }
        }
    }

    fn read(&mut self, ladder: &Ladder) -> Result<Option<(usize, Packet)>> {
        let item = match self.prefix.pop_front() {
            Some(item) => Some(item),
            None => self.read_raw()?,
        };
        let Some((index, mut packet)) = item else {
            return Ok(None);
        };
        let time_base = ladder.tracks[index].time_base;
        ensure!(
            time_base.numerator() > 0 && time_base.denominator() > 0,
            "invalid HLS source time base"
        );
        if let Some(adts) = &mut self.adts[index] {
            adts.normalize(&mut packet)?;
        }

        packet.rescale_ts(time_base, rescale::TIME_BASE);

        Ok(Some((index, packet)))
    }
}

pub(super) fn play(
    copy: &mut StreamCopy,
    path: &str,
    options: &SourceInputOptions,
    seek: f64,
    duration: f64,
) -> Result<bool> {
    let result = play_inner(copy, path, options, seek, duration);
    if result.is_err() && copy.interrupted() {
        copy.timeline = copy.timeline.max(copy.last_end);
        return Ok(false);
    }

    result
}

fn play_inner(
    copy: &mut StreamCopy,
    path: &str,
    options: &SourceInputOptions,
    seek: f64,
    duration: f64,
) -> Result<bool> {
    let fixed = !copy.fixed_variants.is_empty();
    let source = super::fallback::Source {
        path,
        options,
        external_audio: None,
        seek,
        duration,
    };
    if fixed && is_network_url(path) {
        return super::fallback::transcode_fixed(copy, source);
    }
    ensure!(
        !is_network_url(path) && !path.is_empty(),
        "HLS source variants require a local master playlist"
    );
    let path_on_disk = Path::new(path);
    let source_variants = if path_on_disk
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("m3u8"))
    {
        master(path_on_disk, fixed)?
    } else {
        Master::default()
    };
    if source_variants.variants.is_empty() {
        if fixed {
            return super::fallback::transcode_fixed(copy, source);
        }
        ensure!(
            copy.ladder.is_none(),
            "HLS source changed from a master to a single rendition"
        );

        copy.ladder_mode = false;
        let result = copy.play_clip(path, options, seek, duration);
        copy.ladder_mode = true;
        return result;
    }

    ensure!(
        copy.tracks.is_none(),
        "HLS source changed from a single rendition to a master"
    );
    let destination = &copy.destinations[0];
    let CopyTarget::Hls {
        path: output_path,
        segment_seconds,
        ..
    } = &destination.target
    else {
        anyhow::bail!("HLS source variants require native HLS");
    };
    let segment_us = i64::from(*segment_seconds) * 1_000_000;
    let output_path = Path::new(output_path);
    let output_stem = output_path
        .file_stem()
        .and_then(|name| name.to_str())
        .context("HLS output has no name")?;
    if !is_network_url(output_path.to_str().context("invalid HLS output path")?) {
        let output_dir = output_path.parent().unwrap_or_else(|| Path::new("."));
        let source_dir = path_on_disk.parent().unwrap_or_else(|| Path::new("."));
        ensure!(
            !(output_dir
                .canonicalize()
                .ok()
                .zip(source_dir.canonicalize().ok())
                .is_some_and(|(a, b)| a == b)),
            "HLS source and destination must use separate directories"
        );
    }

    if fixed && copy.slot_deadline.is_some() {
        return transcode_master(copy, &source_variants, path_on_disk, source);
    }

    let control = copy.control.for_copy_input(copy.slot_deadline);
    let prepared = options
        .open_packets(path, move || control.playback_input_interrupted())
        .and_then(|input| {
            let mut ladder = Ladder::new(&input, &source_variants, output_stem)?;
            let reader = LadderInput::prepare(input, &mut ladder, fixed)?;

            Ok((ladder, reader))
        });
    let baseline = copy.ladder.as_ref();
    let (ladder, mut input) = match prepared {
        Ok((ladder, reader))
            if if fixed {
                ladder.fits_configuration(copy)
            } else {
                baseline.is_none_or(|previous| previous.accepts(&ladder))
            } =>
        {
            if fixed {
                (Ladder::configured(copy, ladder.tracks), reader)
            } else {
                (ladder, reader)
            }
        }
        prepared => {
            let error = match prepared {
                Ok(_) => anyhow::anyhow!("HLS source variant ladder changed"),
                Err(error) => error,
            };
            if !fixed || copy.control.copy_io_interrupted() {
                return Err(error);
            }

            return transcode_master(copy, &source_variants, path_on_disk, source);
        }
    };
    let aligned = aligned_prefix(&mut input, &ladder, &copy.control, seek);
    let (origin, mut prefix) = match aligned {
        Ok(aligned) => aligned,
        Err(_) if fixed && !copy.control.copy_io_interrupted() => {
            drop(input);
            return transcode_master(copy, &source_variants, path_on_disk, source);
        }
        Err(error) => return Err(error),
    };
    let length = (duration * 1_000_000.0).round() as i64;

    let control = copy.control.for_copy_input(copy.slot_deadline);
    let checked = options
        .open_packets(path, move || control.playback_input_interrupted())
        .and_then(|probe| {
            verify_copy_interval(
                probe,
                &source_variants,
                output_stem,
                origin,
                length,
                fixed.then_some((copy.timeline, segment_us)),
            )
        });
    if let Err(error) = checked {
        if fixed && !copy.control.copy_io_interrupted() {
            drop(input);
            return transcode_master(copy, &source_variants, path_on_disk, source);
        }

        return Err(error);
    }

    prepare_output(copy, &ladder)?;

    let mut ends = vec![copy.timeline; ladder.tracks.len()];
    let mut video_started = vec![false; ladder.variants.len()];
    let mut done = vec![false; ladder.tracks.len()];
    let program_offset = copy.timeline - origin;
    loop {
        if copy.interrupted() {
            copy.timeline = copy.timeline.max(copy.last_end);
            return Ok(false);
        }

        let (index, packet) = if let Some(item) = prefix.pop_front() {
            item
        } else if let Some(item) = input.read(&ladder)? {
            item
        } else {
            break;
        };
        let pts = packet.pts().context("HLS source packet has no PTS")?;
        if index.is_multiple_of(2) && !video_started[index / 2] {
            if pts != origin || !packet.is_key() {
                continue;
            }
            video_started[index / 2] = true;
        }
        if pts.saturating_add(packet.duration()) > origin + length + 1 {
            done[index] = true;
        }

        if done[index] {
            if done.iter().enumerate().all(|(index, done)| {
                *done || (ladder.shared_audio && index > 1 && !index.is_multiple_of(2))
            }) {
                break;
            }
            continue;
        }

        if !copy.write_packet(packet, index, origin, length, program_offset, &mut ends)? {
            copy.timeline = copy.timeline.max(copy.last_end);
            return Ok(false);
        }
    }

    if copy.interrupted() || copy.control.restart_or_shutdown_requested() {
        copy.timeline = copy.timeline.max(copy.last_end);
        return Ok(false);
    }

    let end = origin + program_offset + length;
    ensure!(
        ends.iter().enumerate().all(|(index, actual)| {
            actual.abs_diff(end) <= 100_000
                || (ladder.shared_audio && index > 1 && !index.is_multiple_of(2))
        }),
        "HLS source variants do not cover the same scheduled A/V interval"
    );
    copy.timeline = end;

    Ok(copy.wait_until(end))
}

fn aligned_prefix(
    input: &mut LadderInput,
    ladder: &Ladder,
    control: &crate::PlaybackControl,
    seek: f64,
) -> Result<(i64, VecDeque<(usize, Packet)>)> {
    let offset = (seek * 1_000_000.0).round() as i64;
    let mut prefix = VecDeque::new();
    let mut bytes = 0usize;
    let mut keys = vec![None; ladder.variants.len()];
    let mut requested = None;
    let origin = loop {
        ensure!(
            !control.copy_io_interrupted(),
            "HLS source navigation interrupted"
        );
        let (index, packet) = input
            .read(ladder)?
            .context("HLS source has no common keyframe for the selected in-point")?;
        let pts = packet
            .pts()
            .with_context(|| format!("HLS track {index} has no PTS at the in-point"))?;
        if index.is_multiple_of(2) && packet.is_key() {
            let timestamp = *requested.get_or_insert_with(|| {
                let timestamp = pts.saturating_add(offset);
                prefix.retain(|(_, packet): &(usize, Packet)| {
                    packet
                        .pts()
                        .is_some_and(|time| time >= timestamp.saturating_sub(1))
                });
                bytes = prefix.iter().map(|(_, packet)| packet.size()).sum();

                timestamp
            });
            ensure!(
                pts <= timestamp.saturating_add(1),
                "HLS source in-point is between keyframes"
            );
            if pts.abs_diff(timestamp) <= 1 {
                keys[index / 2] = Some(pts);
            }
        }

        if requested.is_none_or(|target| pts >= target.saturating_sub(1)) {
            bytes = bytes.saturating_add(packet.size());
            prefix.push_back((index, packet));
        }

        if let Some(pts) = keys[0]
            && keys.iter().all(|key| *key == Some(pts))
        {
            prefix.retain(|(_, packet)| packet.pts().is_some_and(|time| time >= pts));
            break pts;
        }

        ensure!(
            prefix.len() < MAX_PREFIX_PACKETS && bytes <= MAX_PREFIX_BYTES,
            "HLS source variants did not find an aligned keyframe within the input buffer"
        );
    };

    Ok((origin, prefix))
}

/// Check the packets the copy path can send before the first excluded
/// packet in decode order. A reference picture past the cut can precede
/// B-frames that still belong to the requested presentation interval.
fn verify_copy_interval(
    mut input: format::context::Input,
    master: &Master,
    output_stem: &str,
    origin: i64,
    length: i64,
    program_grid: Option<(i64, i64)>,
) -> Result<()> {
    let end = origin.saturating_add(length);
    let tail = origin.max(end.saturating_sub(500_000));
    if program_grid.is_none() && length > 4_000_000 {
        let seek = end.saturating_sub(2_000_000);
        input
            .seek(seek, ..seek)
            .context("seeking HLS copy out-point")?;
    }

    // Derive ADTS detection and timestamps from this demuxer. The playback
    // tracks may already have synthesized AudioSpecificConfig headers.
    let mut ladder = Ladder::new(&input, master, output_stem)?;
    let mut reader = LadderInput::prepare(input, &mut ladder, false)?;
    let mut spans = vec![Vec::new(); ladder.tracks.len()];
    let mut keys = vec![std::collections::BTreeSet::new(); ladder.variants.len()];
    let mut audio_pts = vec![
        Vec::new();
        if ladder.shared_audio {
            1
        } else {
            ladder.variants.len()
        }
    ];
    let mut done = (0..spans.len())
        .map(|index| ladder.shared_audio && index > 1 && !index.is_multiple_of(2))
        .collect::<Vec<_>>();
    let mut bytes = 0usize;

    for _ in 0..MAX_PREFIX_PACKETS {
        let Some((index, packet)) = reader.read(&ladder)? else {
            break;
        };
        bytes = bytes.saturating_add(packet.size());
        ensure!(
            bytes <= MAX_PREFIX_BYTES,
            "HLS copy interval exceeds packet probe budget"
        );

        if !done[index] {
            let pts = packet.pts().with_context(|| {
                format!(
                    "HLS track {index} has no PTS in the out-point probe (DTS {:?})",
                    packet.dts()
                )
            })?;
            let packet_end = pts.saturating_add(packet.duration());
            if packet_end > end.saturating_add(1) {
                done[index] = true;
            } else if pts >= origin {
                ensure!(packet.duration() > 0, "HLS source packet has no duration");
                if program_grid.is_some() {
                    if index.is_multiple_of(2) {
                        if packet.is_key() {
                            keys[index / 2].insert(pts);
                        }
                    } else {
                        audio_pts[index / 2].push(pts);
                    }
                }
                if packet_end >= tail {
                    spans[index].push((pts, packet_end));
                }
            }
        }
        if done.iter().all(|done| *done) {
            break;
        }
    }

    for (index, spans) in spans.iter_mut().enumerate() {
        if ladder.shared_audio && index > 1 && !index.is_multiple_of(2) {
            continue;
        }

        spans.sort_unstable();
        let tolerance = if index.is_multiple_of(2) { 2 } else { 100_000 };
        let mut covered = tail;
        for &(start, stop) in spans.iter() {
            if start > covered.saturating_add(tolerance) {
                break;
            }
            covered = covered.max(stop);
        }
        ensure!(
            !spans.is_empty() && covered >= end.saturating_sub(tolerance),
            "HLS source track {index} covers the out-point only through {covered} µs, expected {end} µs in decode order"
        );
    }

    let Some((program_start, segment_us)) = program_grid else {
        return Ok(());
    };

    // Match the native packager's program grid and its rounded target-duration limit.
    for track in &mut audio_pts {
        track.sort_unstable();
    }

    let mut start = program_start;
    for &pts in &keys[0] {
        let cut = program_start + (pts - origin);
        let target = (start.div_euclid(segment_us) + 1) * segment_us;
        let source_start = origin + (start - program_start);
        if cut < target
            || !keys[1..].iter().all(|variant| variant.contains(&pts))
            || !audio_pts.iter().all(|track| {
                let index = track.partition_point(|&audio| audio < pts);
                index < track.len() && index > 0 && track[index - 1] >= source_start
            })
        {
            continue;
        }

        ensure!(
            cut - start < segment_us + 500_000,
            "HLS source has no common keyframe within the configured target duration"
        );
        start = cut;
    }
    ensure!(
        program_start + length - start < segment_us + 500_000,
        "HLS source tail exceeds the configured target duration"
    );

    Ok(())
}

pub(super) fn configured_bandwidth(variant: &HlsVariant, shared_bitrate: Option<u64>) -> u64 {
    variant
        .video_bitrate
        .saturating_add(shared_bitrate.unwrap_or(variant.audio_bitrate))
        .max(128_000)
        .saturating_mul(12)
        / 10
}

pub(super) fn configured_shared_audio(config: &crate::OutputConfig) -> bool {
    config
        .muxer_options
        .get("hls_shared_audio")
        .is_some_and(|value| value == "1")
}

pub(super) fn prepare_output(copy: &mut StreamCopy, ladder: &Ladder) -> Result<()> {
    let source_bandwidths = copy.fixed_variants.is_empty();
    let destination = &mut copy.destinations[0];
    if let Some(worker) = &destination.worker {
        let message = if copy.ladder_transcoded
            || copy
                .ladder
                .as_ref()
                .is_some_and(|previous| !previous.accepts(ladder))
        {
            Message::LadderConfiguration(copy.timeline, ladder.tracks.clone())
        } else {
            Message::Boundary(copy.timeline)
        };

        worker.send(message, !copy.paced)?;
        copy.ladder_transcoded = false;
    } else {
        let topology = ladder.clone();
        let worker = CopyWorker::start_with(
            destination,
            None,
            copy.control.clone(),
            move |target, network| {
                let mut config = target.config.clone();
                config.muxer_options.insert(
                    "hls_shared_audio".into(),
                    if topology.shared_audio { "1" } else { "0" }.into(),
                );
                config.audio_track_settings[0].title = topology.audio_title;
                config.audio_track_settings[0].language = topology.audio_language;
                target.open_hls(
                    &topology.tracks,
                    &topology.variants,
                    &config,
                    network,
                    source_bandwidths,
                )
            },
        )?;
        destination.worker = Some(worker);
        copy.last_dts.resize(ladder.tracks.len(), None);
        copy.wall_start = Instant::now();
        copy.opened = true;
    }

    if !source_bandwidths {
        // A native HLS discontinuity starts a fresh decode sequence. Keep
        // presentation time continuous even when B-frames change DTS order.
        copy.last_dts.fill(None);
    }
    copy.ladder = Some(ladder.clone());

    Ok(())
}

fn transcode_master(
    copy: &mut StreamCopy,
    master: &Master,
    path: &Path,
    source: super::fallback::Source<'_>,
) -> Result<bool> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let resolve = |uri: &str| -> Result<_> {
        ensure!(
            !uri.contains("://"),
            "ladder fallback requires local rendition playlists"
        );
        Ok(parent.join(uri))
    };
    let video = resolve(&master.variants[0].uri)?;
    let audio = master
        .audio
        .as_ref()
        .map(|track| resolve(&track.uri))
        .transpose()?;
    let audio = audio
        .as_deref()
        .map(|path| path.to_str().context("invalid audio rendition path"))
        .transpose()?;

    let video = video.to_str().context("invalid video rendition path")?;
    super::fallback::transcode_fixed(
        copy,
        super::fallback::Source {
            path: video,
            external_audio: audio,
            ..source
        },
    )
}
