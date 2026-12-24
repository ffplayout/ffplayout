use std::{
    collections::VecDeque,
    fs::File,
    io::Read,
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use ffmpeg_next::{Packet, Rational, format, media, rescale};

use crate::{HlsVariant, SourceInputOptions, output::hls_native::CopyAudioRendition};

use super::{
    CopyTarget, CopyWorker, Message, StreamCopy, Track,
    input::{Adts, video_parameters},
    is_network_url,
};

const MAX_VARIANTS: usize = 8;
const MAX_MANIFEST_BYTES: u64 = 512 * 1024;
const MAX_PREFIX_PACKETS: usize = 4096;
const MAX_PREFIX_BYTES: usize = 32 * 1024 * 1024;
const MAX_SINGLE_CLIP_PROBE_PACKETS: usize = 1_000_000;
const SINGLE_CLIP_PROBE_TIME: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub(super) struct Ladder {
    variants: Vec<HlsVariant>,
    tracks: Vec<Track>,
    shared_audio: bool,
    audio_title: String,
    audio_language: String,
    copy_audio: Vec<CopyAudioRendition>,
}

struct Variant {
    name: String,
    bandwidth: u64,
    uri: String,
    audio_group: Option<String>,
}

#[derive(Default)]
struct Master {
    variants: Vec<Variant>,
    audio: Vec<AudioRendition>,
}

struct AudioRendition {
    group: String,
    title: String,
    language: String,
    uri: Option<String>,
    default: bool,
    autoselect: bool,
}

impl Master {
    fn rendition_uris(&self) -> impl Iterator<Item = &str> {
        self.variants
            .iter()
            .map(|variant| variant.uri.as_str())
            .chain(self.audio.iter().filter_map(|audio| audio.uri.as_deref()))
    }

    fn check_local_destination(&self, source: &Path, output: &Path) -> Result<()> {
        let parent = |path: &Path| {
            path.parent()
                .filter(|dir| !dir.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
                .to_owned()
        };
        let output_dir = match parent(output).canonicalize() {
            Ok(dir) => dir,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let source_dir = parent(source);
        let playlists = std::iter::once(source.to_owned()).chain(
            self.rendition_uris()
                .filter(|uri| !is_network_url(uri))
                .map(|uri| source_dir.join(uri)),
        );

        for playlist in playlists {
            ensure!(
                parent(&playlist).canonicalize().ok().as_ref() != Some(&output_dir)
                    && !playlist
                        .canonicalize()
                        .is_ok_and(|path| path.parent() == Some(&output_dir)),
                "HLS source playlists must use separate directories from the destination"
            );
        }

        Ok(())
    }

    fn check_remote_destination(&self, base: &url::Url, output: &url::Url) -> Result<()> {
        let output_dir = output.join(".")?;

        for uri in std::iter::once(base.as_str()).chain(self.rendition_uris()) {
            let source_dir = base.join(uri)?.join(".")?;

            ensure!(
                source_dir.origin() != output_dir.origin()
                    || source_dir.path() != output_dir.path(),
                "HLS source master and renditions must use separate directories from the destination"
            );
        }

        Ok(())
    }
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

fn read_local_master(path: &Path) -> Result<String> {
    let mut text = String::new();
    File::open(path)?
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_string(&mut text)?;

    Ok(text)
}

fn master(text: &str, fixed: bool) -> Result<Master> {
    ensure!(
        text.len() as u64 <= MAX_MANIFEST_BYTES && text.starts_with("#EXTM3U"),
        "invalid or oversized HLS master source"
    );

    let mut master = Master::default();
    let mut lines = text.lines();
    while let Some(line) = lines.next().map(str::trim) {
        if let Some(text) = line.strip_prefix("#EXT-X-MEDIA:") {
            let attrs: std::collections::BTreeMap<_, _> = attributes(text).collect();
            if fixed
                && matches!(
                    attrs.get("TYPE").copied(),
                    Some("SUBTITLES" | "CLOSED-CAPTIONS")
                )
            {
                continue;
            }

            ensure!(
                master.audio.len() < MAX_VARIANTS
                    && attrs.get("TYPE") == Some(&"AUDIO")
                    && (fixed || attrs.contains_key("URI")),
                "unsupported HLS media tag or more than eight audio renditions"
            );
            master.audio.push(AudioRendition {
                group: attrs
                    .get("GROUP-ID")
                    .context("shared HLS audio has no group ID")?
                    .to_string(),
                title: attrs
                    .get("NAME")
                    .context("shared HLS audio has no name")?
                    .to_string(),
                language: attrs.get("LANGUAGE").unwrap_or(&"").to_string(),
                uri: attrs.get("URI").map(ToString::to_string),
                default: attrs.get("DEFAULT") == Some(&"YES"),
                autoselect: attrs.get("AUTOSELECT") == Some(&"YES")
                    || attrs.get("DEFAULT") == Some(&"YES"),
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
            audio_group: attrs.get("AUDIO").map(ToString::to_string),
        });
    }

    for variant in &master.variants {
        if let Some(group) = &variant.audio_group {
            ensure!(
                master.audio.iter().any(|audio| &audio.group == group),
                "HLS source has an undeclared audio group"
            );
        }
    }

    Ok(master)
}

impl Ladder {
    fn new(input: &format::context::Input, master: &Master, prefix: &str) -> Result<Self> {
        let audio = master.audio.first();
        ensure!(
            master.variants.iter().all(|variant| {
                variant.audio_group.as_deref() == audio.map(|audio| audio.group.as_str())
            }) && master.audio.iter().all(|rendition| {
                Some(rendition.group.as_str()) == audio.map(|audio| audio.group.as_str())
                    && (master.audio.len() == 1 || rendition.uri.is_some())
            }),
            "HLS variant copy requires one common audio group or muxed audio"
        );

        let mut tracks: Vec<Track> = Vec::new();
        let mut output = Vec::new();
        let audio_count = master.audio.len().max(1);
        let mut first_audio = Vec::new();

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
                    program.nb_stream_indexes as usize == audio_count + 1,
                    "HLS source programs must contain a video and every declared audio stream"
                );
                let indexes = std::slice::from_raw_parts(program.stream_index, audio_count + 1);
                let mut video = None;
                let mut audio = Vec::with_capacity(audio_count);

                for &id in indexes {
                    let stream = input
                        .stream(id as usize)
                        .context("invalid HLS program stream")?;
                    let parameters = stream.parameters();
                    match parameters.medium() {
                        media::Type::Video
                            if video.is_none()
                                && matches!(
                                    parameters.id(),
                                    ffmpeg_next::codec::Id::H264
                                        | ffmpeg_next::codec::Id::HEVC
                                        | ffmpeg_next::codec::Id::AV1
                                ) =>
                        {
                            video = Some(stream);
                        }
                        media::Type::Audio
                            if matches!(
                                parameters.id(),
                                ffmpeg_next::codec::Id::AAC | ffmpeg_next::codec::Id::OPUS
                            ) =>
                        {
                            audio.push(stream);
                        }
                        _ => anyhow::bail!("unsupported HLS source variant tracks"),
                    }
                }

                let video = video.context("HLS source variant has no video")?;
                ensure!(
                    audio.len() == audio_count
                        && tracks
                            .iter()
                            .step_by(2)
                            .all(|track| track.index != video.index()),
                    "invalid or duplicate HLS source video/audio pair"
                );
                if audio_count > 1 {
                    for (index, rendition) in master.audio.iter().enumerate() {
                        if let Some(position) = audio.iter().position(|stream| {
                            stream.metadata().get("comment") == Some(&rendition.title)
                        }) {
                            audio.swap(index, position);
                        }
                    }
                    if first_audio.is_empty() {
                        first_audio = audio
                            .iter()
                            .map(|stream| {
                                Track::new(input.stream(stream.index()).expect("validated stream"))
                            })
                            .collect();
                    } else {
                        ensure!(
                            audio
                                .iter()
                                .map(ffmpeg_next::Stream::index)
                                .eq(first_audio.iter().map(|track| track.index)),
                            "HLS source variants do not share the same audio streams"
                        );
                    }
                }
                output.push(HlsVariant {
                    name: format!("{prefix}_{}", variant.name),
                    width: 0,
                    height: 0,
                    video_bitrate: variant.bandwidth,
                    audio_bitrate: 0,
                    format: Default::default(),
                });
                tracks.extend([Track::new(video), Track::new(audio.remove(0))]);
            }
        }

        let external_audio = audio.is_some_and(|audio| audio.uri.is_some());
        let shared_audio = external_audio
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
            !external_audio || shared_audio,
            "declared HLS audio group did not resolve to one shared stream"
        );

        let (audio_title, audio_language) = audio.map_or_else(
            || (String::new(), String::new()),
            |audio| (audio.title.clone(), audio.language.clone()),
        );

        let mut copy_audio = Vec::new();
        if audio_count > 1 {
            let mut titles = std::collections::BTreeSet::new();
            for (index, audio) in master.audio.iter().enumerate() {
                ensure!(
                    !audio.title.contains(['"', '\r', '\n'])
                        && !audio.language.contains(['"', '\r', '\n'])
                        && titles.insert(audio.title.as_str()),
                    "invalid or duplicate HLS audio label"
                );
                copy_audio.push(CopyAudioRendition {
                    name: if index == 0 {
                        ff_hls::SHARED_AUDIO_NAME.into()
                    } else {
                        crate::HlsCopyAudioTrack::playlist_name(index - 1)
                    },
                    title: audio.title.clone(),
                    language: audio.language.clone(),
                    default: audio.default,
                    autoselect: audio.autoselect,
                });
            }
            ensure!(
                copy_audio.iter().filter(|audio| audio.default).count() <= 1,
                "more than one default HLS audio rendition"
            );
            tracks.extend(first_audio.into_iter().skip(1));
        }

        Ok(Self {
            variants: output,
            tracks,
            shared_audio,
            audio_title,
            audio_language,
            copy_audio,
        })
    }

    pub(super) fn configured(copy: &StreamCopy, tracks: Vec<Track>) -> Self {
        let config = &copy.destinations[0].config;
        let mut copy_audio = Vec::new();
        if !copy.fixed_audio.is_empty() {
            copy_audio.push(CopyAudioRendition {
                name: ff_hls::SHARED_AUDIO_NAME.into(),
                title: "Program audio".into(),
                language: String::new(),
                default: true,
                autoselect: true,
            });
            copy_audio.extend(copy.fixed_audio.iter().enumerate().map(|(index, audio)| {
                CopyAudioRendition {
                    name: crate::HlsCopyAudioTrack::playlist_name(index),
                    title: audio.title.clone(),
                    language: audio.language.clone(),
                    default: false,
                    autoselect: false,
                }
            }));
        }

        Self {
            variants: copy.fixed_variants.clone(),
            tracks,
            shared_audio: configured_shared_audio(config),
            audio_title: config.audio_track_settings[0].title.clone(),
            audio_language: config.audio_track_settings[0].language.clone(),
            copy_audio,
        }
    }

    fn fits_configuration(&self, copy: &StreamCopy, check_source_bandwidth: bool) -> bool {
        let config = &copy.destinations[0].config;
        let video_id = ffmpeg_next::codec::encoder::find_by_name(&config.video_codec)
            .map(|encoder| encoder.id());
        let audio_id = ffmpeg_next::codec::encoder::find_by_name(&config.audio_codec)
            .map(|encoder| encoder.id());
        let extras_match = if copy.fixed_audio.is_empty() {
            self.copy_audio.is_empty()
        } else {
            self.copy_audio.len() == copy.fixed_audio.len() + 1
                && copy
                    .fixed_audio
                    .iter()
                    .enumerate()
                    .all(|(index, track)| track.source_track as usize == index + 2)
                && self
                    .tracks
                    .iter()
                    .skip(self.variants.len() * 2)
                    .all(|track| {
                        // SAFETY: the source track owns its parameters.
                        let parameters = unsafe { &*track.parameters.as_ptr() };
                        audio_id == Some(track.parameters.id())
                            && parameters.sample_rate == config.sample_rate as i32
                            && ffmpeg_next::ChannelLayout::from(parameters.ch_layout)
                                == ffmpeg_next::ChannelLayout::STEREO
                    })
        };
        extras_match
            && self.shared_audio == configured_shared_audio(config)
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
                    let expected_layout = target
                        .format
                        .audio_layout
                        .unwrap_or(crate::ProgramAudioLayout::Stereo)
                        .ffmpeg();
                    let compatible_layout = layout == expected_layout
                        || (layout.is_empty() && layout.channels() == expected_layout.channels());
                    source.width == target.width
                        && source.height == target.height
                        && (!check_source_bandwidth || source.video_bitrate <= bandwidth)
                        && video_id == Some(video.parameters.id())
                        && video.frame_rate
                            == target
                                .format
                                .frame_rate
                                .unwrap_or_else(|| config.frame_rate())
                        && audio_id == Some(audio.parameters.id())
                        && parameters.sample_rate
                            == target.format.sample_rate.unwrap_or(config.sample_rate) as i32
                        && compatible_layout
                })
    }

    fn is_video(&self, index: usize) -> bool {
        index < self.variants.len() * 2 && index.is_multiple_of(2)
    }

    fn active(&self, index: usize) -> bool {
        !self.shared_audio || index <= 1 || index >= self.variants.len() * 2 || self.is_video(index)
    }

    fn accepts(&self, next: &Self) -> bool {
        self.shared_audio == next.shared_audio
            && self.copy_audio == next.copy_audio
            && self.tracks.len() == next.tracks.len()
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
            pending[index] = if ladder.is_video(index) {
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
                let is_video = ladder.is_video(index);
                let track = &mut ladder.tracks[index];
                let ready = if is_video {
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
            let pairs = ladder.variants.len() * 2;
            for track in ladder.tracks[..pairs].iter_mut().skip(3).step_by(2) {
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

    fn seek_probe(&mut self, timestamp: i64) -> Result<()> {
        self.prefix.clear();
        self.input
            .seek(timestamp, ..timestamp)
            .context("seeking HLS copy probe")
    }

    fn verify_cut(
        &mut self,
        ladder: &Ladder,
        origin: i64,
        sample: i64,
        segment_us: i64,
    ) -> Result<()> {
        let limit = ff_hls::copy_duration_limit_us(segment_us);
        // aligned_prefix already proved the in-point. A later sample must
        // establish its own preceding common keyframe in decode order.
        let mut previous = (sample == origin).then_some(origin);
        let mut keys = vec![std::collections::BTreeSet::new(); ladder.variants.len()];
        let mut bytes = 0usize;

        for _ in 0..MAX_PREFIX_PACKETS {
            let Some((index, packet)) = self.read(ladder)? else {
                break;
            };

            bytes = bytes.saturating_add(packet.size());
            ensure!(
                bytes <= MAX_PREFIX_BYTES,
                "HLS cut exceeds packet probe budget"
            );

            if !ladder.is_video(index) || !packet.is_key() {
                continue;
            }

            let pts = packet.pts().context("missing HLS keyframe timestamp")?;

            if pts < origin {
                continue;
            }

            keys[index / 2].insert(pts);

            if !keys.iter().all(|variant| variant.contains(&pts)) {
                continue;
            }

            // At a keyframe exactly on the sample, check both adjacent GOPs.
            if pts >= sample && pts > origin {
                let start = previous.context("no common keyframe before the HLS probe point")?;

                ensure!(
                    pts.saturating_sub(start) < limit,
                    "HLS source keyframe is too late"
                );

                if pts > sample {
                    return Ok(());
                }
            }

            previous = Some(pts);
        }

        anyhow::bail!("no aligned HLS keyframe in probe window")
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
        audio_track: None,
        additional_audio: None,
        seek,
        duration,
    };
    let remote = is_network_url(path);
    let remote_url = remote
        .then(|| url::Url::parse(path))
        .transpose()
        .ok()
        .flatten();
    let remote_master = remote_url.as_ref().is_some_and(|url| {
        matches!(url.scheme(), "http" | "https") && has_playlist_extension(Path::new(url.path()))
    });
    if fixed && remote && !remote_master {
        return super::fallback::transcode_fixed(copy, source);
    }
    ensure!(
        !remote || remote_master,
        "HLS source variants require a local or HTTP(S) playlist"
    );

    let path_on_disk = Path::new(path);
    let (source_variants, remote_base) = if remote_master {
        let control = copy.control.for_copy_input(copy.slot_deadline);
        let (text, effective_url) =
            options.read_http_playlist(path, MAX_MANIFEST_BYTES as usize, move || {
                control.playback_input_interrupted()
            })?;

        (master(&text, fixed)?, Some(effective_url))
    } else if has_playlist_extension(path_on_disk) {
        (master(&read_local_master(path_on_disk)?, fixed)?, None)
    } else {
        (Master::default(), None)
    };
    if let Some(base) = &remote_base
        && let CopyTarget::Hls {
            path: output_path, ..
        } = &copy.destinations[0].target
        && is_network_url(output_path)
    {
        source_variants.check_remote_destination(base, &url::Url::parse(output_path)?)?;
    }

    let destination = &copy.destinations[0];
    let CopyTarget::Hls {
        path: output_path,
        segment_seconds,
        ..
    } = &destination.target
    else {
        anyhow::bail!("HLS source variants require native HLS");
    };
    if !remote && has_playlist_extension(path_on_disk) && !is_network_url(output_path) {
        source_variants.check_local_destination(path_on_disk, Path::new(output_path))?;
    }

    if source_variants.variants.is_empty() {
        if fixed {
            if !remote
                && copy.fixed_variants.len() == 1
                && copy.fixed_audio.is_empty()
                && copy.slot_deadline.is_none()
            {
                let segment_us = i64::from(*segment_seconds) * 1_000_000;

                match probe_single_clip(copy, &source, segment_us) {
                    Ok(ProbedClip {
                        ladder,
                        input,
                        origin,
                        prefix,
                        length,
                    }) => {
                        prepare_output(copy, &ladder)?;

                        let result = play_packets(copy, &ladder, input, prefix, origin, length);
                        copy.ladder = Some(ladder);

                        return result;
                    }
                    Err(_) if copy.interrupted() => return Ok(false),
                    Err(error) => {
                        log::debug!(channel = copy.destinations[0].config.channel_id.unwrap_or_default();
                            "Transcoding clip for configured HLS profile: {error:#}");
                    }
                }
            }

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
    let segment_us = i64::from(*segment_seconds) * 1_000_000;
    let output_path = Path::new(output_path);
    let output_stem = output_path
        .file_stem()
        .and_then(|name| name.to_str())
        .context("HLS output has no name")?;

    // The fixed ladder's encoders produce one audio track per rendition or
    // one shared track. Select from the first variant when transcoding.
    if fixed
        && (!copy.ladder_mode
            || copy.audio_track != 0
            || copy.slot_deadline.is_some()
            || (source_variants.audio.len() > 1 && copy.fixed_audio.is_empty()))
    {
        return transcode_master(copy, &source_variants, remote_base.as_ref(), source);
    }

    let control = copy.control.for_copy_input(copy.slot_deadline);
    let prepared = options
        .open_packets(path, move || control.playback_input_interrupted())
        .and_then(|input| {
            ensure!(
                !remote || input.duration() > 0,
                "remote HLS variant copy requires a finite source playlist"
            );
            let mut ladder = Ladder::new(&input, &source_variants, output_stem)?;
            let reader = LadderInput::prepare(input, &mut ladder, fixed)?;

            Ok((ladder, reader))
        });
    let baseline = copy.ladder.as_ref();
    let (ladder, mut input) = match prepared {
        Ok((ladder, reader))
            if if fixed {
                ladder.fits_configuration(copy, true)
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

            return transcode_master(copy, &source_variants, remote_base.as_ref(), source);
        }
    };
    let aligned = aligned_prefix(&mut input, &ladder, &copy.control, seek);
    let (origin, prefix) = match aligned {
        Ok(aligned) => aligned,
        Err(_) if fixed && !copy.control.copy_io_interrupted() => {
            drop(input);
            return transcode_master(copy, &source_variants, remote_base.as_ref(), source);
        }
        Err(error) => return Err(error),
    };
    let length = (duration * 1_000_000.0).round() as i64;

    let control = copy.control.for_copy_input(copy.slot_deadline);
    let checked = options
        .open_packets(path, move || control.playback_input_interrupted())
        .and_then(|probe| {
            verify_copy_interval(
                Ladder::new(&probe, &source_variants, output_stem).map(|ladder| (probe, ladder))?,
                origin,
                length,
                fixed.then_some(segment_us),
                seek > 0.0,
                None,
            )
        });
    if let Err(error) = checked {
        if fixed && !copy.control.copy_io_interrupted() {
            drop(input);
            return transcode_master(copy, &source_variants, remote_base.as_ref(), source);
        }

        return Err(error);
    }

    prepare_output(copy, &ladder)?;

    let result = play_packets(copy, &ladder, input, prefix, origin, length);
    copy.ladder = Some(ladder);

    result
}

struct ProbedClip {
    ladder: Ladder,
    input: LadderInput,
    origin: i64,
    prefix: VecDeque<(usize, Packet)>,
    length: i64,
}

fn probe_single_clip(
    copy: &StreamCopy,
    source: &super::fallback::Source<'_>,
    segment_us: i64,
) -> Result<ProbedClip> {
    let open = || {
        let control = copy.control.for_copy_input(copy.slot_deadline);

        source
            .options
            .open_packets(source.path, move || control.playback_input_interrupted())
    };
    let input = open()?;
    let mut videos = input
        .streams()
        .filter(|stream| stream.parameters().medium() == media::Type::Video);
    let video = Track::new(videos.next().context("missing video track")?);

    ensure!(videos.next().is_none(), "multiple video tracks");

    let audio = Track::new(
        input
            .streams()
            .filter(|stream| stream.parameters().medium() == media::Type::Audio)
            .nth(copy.audio_track)
            .context("missing selected audio track")?,
    );
    let mut ladder = Ladder::configured(copy, vec![video, audio]);
    let mut reader = LadderInput::prepare(input, &mut ladder, true)?;

    ensure!(
        ladder.fits_configuration(copy, false),
        "clip tracks differ from the configured HLS profile"
    );

    let (origin, prefix) = aligned_prefix(&mut reader, &ladder, &copy.control, source.seek)?;
    let deadline = Instant::now() + SINGLE_CLIP_PROBE_TIME;
    let control = copy.control.for_copy_input(copy.slot_deadline);
    let probe = source.options.open_packets(source.path, move || {
        control.playback_input_interrupted() || Instant::now() >= deadline
    })?;
    let length = (source.duration * 1_000_000.0).round() as i64;

    let length = verify_copy_interval(
        (probe, ladder.clone()),
        origin,
        length,
        Some(segment_us),
        source.seek > 0.0,
        Some(deadline),
    )?;

    Ok(ProbedClip {
        ladder: Ladder::configured(copy, ladder.tracks),
        input: reader,
        origin,
        prefix,
        length,
    })
}

fn play_packets(
    copy: &mut StreamCopy,
    ladder: &Ladder,
    mut input: LadderInput,
    mut prefix: VecDeque<(usize, Packet)>,
    origin: i64,
    length: i64,
) -> Result<bool> {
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
        } else if let Some(item) = input.read(ladder)? {
            item
        } else {
            break;
        };
        let pts = packet.pts().context("HLS source packet has no PTS")?;
        if ladder.is_video(index) && !video_started[index / 2] {
            if pts != origin || !packet.is_key() {
                continue;
            }
            video_started[index / 2] = true;
        }
        if pts.saturating_add(packet.duration()) > origin + length + 1 {
            done[index] = true;
        }

        if done[index] {
            if done
                .iter()
                .enumerate()
                .all(|(index, done)| *done || !ladder.active(index))
            {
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
        ends.iter()
            .enumerate()
            .all(|(index, actual)| { actual.abs_diff(end) <= 100_000 || !ladder.active(index) }),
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
        if ladder.is_video(index) && packet.is_key() {
            let first_key = requested.is_none();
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

            // Establish the absolute target from the first keyframe, including
            // the transport timestamp offset, before seeking near the cut.
            if first_key && offset > 4_000_000 {
                input.seek_probe(timestamp.saturating_sub(1_000_000))?;
                prefix.clear();
                bytes = 0;
                continue;
            }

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
    (input, mut ladder): (format::context::Input, Ladder),
    origin: i64,
    length: i64,
    segment_us: Option<i64>,
    seeked: bool,
    full_probe_deadline: Option<Instant>,
) -> Result<i64> {
    let end = origin.saturating_add(length);
    let full_interval = full_probe_deadline.is_some();
    // Keep the entire check for short clips. For long VODs inspect the
    // first and a middle cut, then verify the actual packet tail in decode
    // order. The packager still checks every common boundary during playout.
    let mut reader = LadderInput::prepare(input, &mut ladder, false)?;
    let mut window_start = origin;
    let short_interval = segment_us.map_or(length <= 4_000_000, |segment| {
        length <= segment * 3 + 1_000_000
    });

    if full_interval || short_interval {
        if seeked {
            reader.seek_probe(origin.saturating_sub(500_000))?;
        }
    } else if let Some(segment) = segment_us {
        if seeked {
            reader.seek_probe(origin.saturating_sub(500_000))?;
        }

        reader.verify_cut(&ladder, origin, origin, segment)?;

        let middle = origin + length / 2;
        let lookback = ff_hls::copy_duration_limit_us(segment);

        reader.seek_probe(middle.saturating_sub(lookback).max(origin))?;
        reader.verify_cut(&ladder, origin, middle, segment)?;

        window_start = end - 2 * segment;
        reader.seek_probe(window_start)?;
    } else {
        reader.seek_probe(end.saturating_sub(2_000_000))?;
    }

    let origin = window_start;
    let tail = origin.max(end.saturating_sub(500_000));
    let mut spans = vec![Vec::new(); ladder.tracks.len()];
    let mut keys = vec![std::collections::BTreeSet::new(); ladder.variants.len()];
    let mut audio_pts = vec![
        Vec::new();
        if ladder.shared_audio {
            ladder.copy_audio.len().max(1)
        } else {
            ladder.variants.len()
        }
    ];
    let mut done = (0..spans.len())
        .map(|index| !ladder.active(index))
        .collect::<Vec<_>>();
    let mut bytes = 0usize;

    for _ in 0..if full_interval {
        MAX_SINGLE_CLIP_PROBE_PACKETS
    } else {
        MAX_PREFIX_PACKETS
    } {
        ensure!(
            full_probe_deadline.is_none_or(|deadline| Instant::now() < deadline),
            "HLS copy interval exceeds the probe time limit"
        );

        let Some((index, packet)) = reader.read(&ladder)? else {
            break;
        };
        if !full_interval {
            bytes = bytes.saturating_add(packet.size());
        }
        ensure!(
            full_interval || bytes <= MAX_PREFIX_BYTES,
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
                if segment_us.is_some() {
                    if ladder.is_video(index) {
                        if packet.is_key() {
                            keys[index / 2].insert(pts);
                        }
                    } else {
                        let audio_index = if ladder.shared_audio && index > 1 {
                            index - ladder.variants.len() * 2 + 1
                        } else {
                            index / 2
                        };
                        audio_pts[audio_index].push((pts, packet_end));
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

    let mut cut_end = end;
    for (index, spans) in spans.iter_mut().enumerate() {
        if ladder.active(index) {
            spans.sort_unstable();
        }
    }

    if full_interval && ladder.variants.len() == 1 {
        let frame_rate = ladder.tracks[0].frame_rate;
        let frame_us = (1_000_000_u64 * frame_rate.denominator() as u64)
            .div_ceil(frame_rate.numerator() as u64) as i64;
        let mut covered = tail;

        for &(start, stop) in &spans[0] {
            if start > covered.saturating_add(2) {
                break;
            }
            covered = covered.max(stop);
        }

        if !spans[0].is_empty() && covered > origin && (3..=frame_us).contains(&(end - covered)) {
            cut_end = covered;
        }
    }

    for (index, spans) in spans.iter().enumerate() {
        if !ladder.active(index) {
            continue;
        }

        let tolerance = if ladder.is_video(index) { 2 } else { 100_000 };
        let mut covered = tail;
        for &(start, stop) in spans
            .iter()
            .filter(|(_, stop)| *stop <= cut_end.saturating_add(1))
        {
            if start > covered.saturating_add(tolerance) {
                break;
            }
            covered = covered.max(stop);
        }
        ensure!(
            !spans.is_empty() && covered >= cut_end.saturating_sub(tolerance),
            "HLS source track {index} covers the out-point only through {covered} µs, expected {cut_end} µs in decode order"
        );
    }

    let Some(segment_us) = segment_us else {
        return Ok(cut_end - origin);
    };

    for track in &mut audio_pts {
        // The writer stops a track at its first packet crossing the cut.
        if let Some(excluded) = track
            .iter()
            .position(|&(_, end)| end > cut_end.saturating_add(1))
        {
            track.truncate(excluded);
        }
        track.sort_unstable();
    }

    let mut start = origin;
    let limit = ff_hls::copy_duration_limit_us(segment_us);

    while cut_end - start >= limit {
        let candidates = ff_hls::copy_cut_candidates(
            keys[0].range(start..start + limit).copied(),
            start,
            segment_us,
        );
        let mut candidates =
            candidates.filter(|pts| keys[1..].iter().all(|variant| variant.contains(pts)));

        start = candidates
            .find(|&pts| {
                audio_pts.iter().all(|track| {
                    let first = track.partition_point(|&(audio, _)| audio < start);
                    let next = track.partition_point(|&(audio, _)| audio < pts);

                    first < next
                        && next < track.len()
                        && (!ladder.shared_audio || track[next - 1].1 - track[first].0 < limit)
                })
            })
            .context("HLS source has no common keyframe within the configured target duration")?;
    }

    Ok(cut_end - origin)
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
    copy.checking_folder_input = false;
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
            0,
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
                    topology.copy_audio,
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

    Ok(())
}

fn has_playlist_extension(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("m3u8"))
}

fn transcode_master(
    copy: &mut StreamCopy,
    master: &Master,
    remote_base: Option<&url::Url>,
    source: super::fallback::Source<'_>,
) -> Result<bool> {
    let parent = Path::new(source.path)
        .parent()
        .unwrap_or_else(|| Path::new("."));
    let resolve = |uri: &str| -> Result<String> {
        if let Some(base) = remote_base {
            let url = base.join(uri)?;
            ensure!(
                matches!(url.scheme(), "http" | "https"),
                "invalid remote HLS rendition protocol"
            );

            return Ok(url.into());
        }

        ensure!(
            !uri.contains("://"),
            "local ladder fallback requires local rendition playlists"
        );
        parent
            .join(uri)
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid HLS rendition path"))
    };
    let variant = &master.variants[0];
    let video = resolve(&variant.uri)?;
    let alternate: Vec<_> = master
        .audio
        .iter()
        .filter(|track| Some(track.group.as_str()) == variant.audio_group.as_deref())
        .collect();
    // A URI-less rendition has no stream identifier. Manifest order alone
    // cannot tell which embedded stream carries each language.
    ensure!(
        alternate.iter().filter(|audio| audio.uri.is_none()).count() <= 1,
        "ambiguous HLS audio group: multiple embedded renditions without a URI"
    );

    let locate_audio = |ordinal: usize| -> Result<Option<(String, usize)>> {
        if alternate.len() > 1 {
            alternate
                .get(ordinal)
                .map(|audio| -> Result<_> {
                    Ok((
                        audio
                            .uri
                            .as_deref()
                            .map(resolve)
                            .transpose()?
                            .unwrap_or_else(|| video.clone()),
                        0,
                    ))
                })
                .transpose()
        } else {
            let path = alternate
                .first()
                .and_then(|track| track.uri.as_deref())
                .map(resolve)
                .transpose()?;

            Ok(Some((path.unwrap_or_else(|| video.clone()), ordinal)))
        }
    };
    let primary = locate_audio(copy.audio_track)?;
    if primary.is_none() && copy.fixed_audio.is_empty() {
        anyhow::bail!("selected HLS alternate audio rendition is unavailable");
    }
    let additional = copy
        .fixed_audio
        .iter()
        .map(|track| locate_audio((track.source_track - 1) as usize))
        .collect::<Result<Vec<_>>>()?;
    let additional = additional
        .iter()
        .map(|source| source.as_ref().map(|(path, index)| (path.as_str(), *index)))
        .collect::<Vec<_>>();

    super::fallback::transcode_fixed(
        copy,
        super::fallback::Source {
            path: &video,
            external_audio: primary
                .as_ref()
                .map(|(path, _)| path.as_str())
                .filter(|path| *path != video),
            audio_track: Some(primary.as_ref().map_or(usize::MAX, |(_, ordinal)| *ordinal)),
            additional_audio: Some(&additional),
            ..source
        },
    )
}

#[cfg(test)]
mod tests {
    use url::Url;

    use super::*;

    #[test]
    fn remote_destination_checks_audio_uris_regardless_of_credentials() {
        let source = master(
            concat!(
                "#EXTM3U\n",
                "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"main\",NAME=\"Main\",URI=\"../publish/audio.m3u8\"\n",
                "#EXT-X-STREAM-INF:BANDWIDTH=400000,AUDIO=\"main\"\n",
                "video.m3u8\n"
            ),
            true,
        )
        .unwrap();
        let base = Url::parse("https://cdn.example/archive/master.m3u8?token=read").unwrap();
        let overlapping = Url::parse("https://writer@cdn.example/publish/primary.m3u8").unwrap();
        let separate = Url::parse("https://cdn.example/output/primary.m3u8").unwrap();

        assert!(
            source
                .check_remote_destination(&base, &overlapping)
                .is_err()
        );
        assert!(source.check_remote_destination(&base, &separate).is_ok());
    }
}
