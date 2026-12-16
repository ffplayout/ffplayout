use std::collections::HashMap;

use anyhow::{Context, Result, ensure};

use crate::{
    SHARED_AUDIO_NAME, SURROUND_AUDIO_NAME,
    manifest::{Playlist, parse_codecs, safe_name},
};

use super::{Config, SegmentWriter};

pub(super) struct History {
    pub playlists: HashMap<String, Playlist>,
    pub codecs: HashMap<String, String>,
    pub next_file_number: u64,
}

pub(super) fn playlist_uri(name: &str, generation: Option<u64>) -> String {
    match generation {
        Some(generation) => format!("{name}-{generation}.m3u8"),
        None => format!("{name}.m3u8"),
    }
}

pub(super) fn load<T>(config: &Config, writer: &impl SegmentWriter<T>) -> Result<Option<History>> {
    let dir = &config.directory;
    let master = match &config.master_playlist {
        Some(name) => {
            let Some(text) = writer.read_playlist(&dir.join(name))? else {
                return Ok(None);
            };
            if !text.starts_with("#EXTM3U") {
                return Ok(None);
            }

            Some(text)
        }
        None => None,
    };
    let refs = master.as_deref().map(master_references).unwrap_or_default();
    let mut tracks: Vec<(String, String, &str)> = config
        .renditions
        .iter()
        .map(|r| (r.name.clone(), format!("{}_", r.name), writer.extension()))
        .collect();
    if config.subtitle.is_some() {
        let base = &config.renditions[0].name;

        tracks.push((format!("{base}_vtt"), base.clone(), "vtt"));
    }
    let audio_names = [
        (config.shared_audio, SHARED_AUDIO_NAME),
        (config.surround_audio, SURROUND_AUDIO_NAME),
    ]
    .into_iter()
    .filter_map(|(enabled, name)| enabled.then_some(name))
    .chain(writer.additional_audio_names());

    for name in audio_names {
        tracks.push((name.into(), format!("{name}_"), writer.extension()));
    }

    if master.is_some() && tracks.len() != refs.len() {
        return Ok(None);
    }

    let mut history = History {
        playlists: HashMap::new(),
        codecs: master.as_deref().map(parse_codecs).unwrap_or_default(),
        next_file_number: 0,
    };
    let mut common = None;
    let mut common_cuts = None;
    for (name, family, extension) in tracks {
        if !safe_name(&name) {
            return Ok(None);
        }

        let default_uri = playlist_uri(&name, None);
        let uri = if master.is_some() {
            let mut matching = refs.iter().copied().filter(|uri| {
                *uri == default_uri
                    || uri
                        .strip_prefix(&name)
                        .and_then(|tail| tail.strip_prefix('-'))
                        .and_then(|tail| tail.strip_suffix(".m3u8"))
                        .is_some_and(|generation| generation.parse::<u64>().is_ok())
            });
            let Some(uri) = matching.next().filter(|_| matching.next().is_none()) else {
                return Ok(None);
            };

            uri
        } else {
            &default_uri
        };
        let path = dir.join(uri);
        let Some(text) = writer.read_playlist(&path)? else {
            return Ok(None);
        };
        let accepted = (|| {
            ensure!(
                text.lines()
                    .any(|line| line == "# ffplayout-packager: native"),
                "unknown HLS playlist format"
            );
            let mut playlist = Playlist::parse(path, &text, false)?;

            playlist.configure(
                config.segment_seconds,
                config.delete_threshold,
                &family,
                extension,
                true,
            )?;

            let first = playlist
                .segments
                .front()
                .context("empty HLS resume window")?
                .sequence;
            let last = playlist
                .segments
                .back()
                .context("empty HLS resume window")?
                .sequence;
            let range = (first, last, playlist.last_discontinuity_sequence()?);

            ensure!(
                common.is_none_or(|previous| previous == range),
                "remote HLS playlists have different windows"
            );
            let mut cuts = Vec::with_capacity(playlist.segments.len());

            for segment in &playlist.segments {
                ensure!(
                    segment
                        .date
                        .as_deref()
                        .is_none_or(|date| date.parse::<jiff::Timestamp>().is_ok()),
                    "invalid remote HLS program date"
                );
                let number = segment
                    .uri
                    .strip_prefix(&family)
                    .and_then(|value| value.rsplit_once('.'))
                    .and_then(|(number, _)| number.parse::<u64>().ok())
                    .context("HLS segment filename belongs to another rendition")?;

                history.next_file_number = history.next_file_number.max(
                    number
                        .checked_add(1)
                        .context("HLS filename sequence overflow")?,
                );
                cuts.push((number, segment.discontinuity));
            }
            ensure!(
                common_cuts
                    .as_ref()
                    .is_none_or(|previous| *previous == cuts),
                "remote HLS playlists do not reference the same segment cuts"
            );
            common = Some(range);
            common_cuts.get_or_insert(cuts);

            Ok::<_, anyhow::Error>(playlist)
        })();

        match accepted {
            Ok(playlist) => {
                history.playlists.insert(name, playlist);
            }
            Err(error) => {
                log::warn!("Replacing incompatible remote HLS history: {error:#}");

                return Ok(None);
            }
        }
    }

    Ok(Some(history))
}

fn master_references(master: &str) -> Vec<&str> {
    let mut lines = master.lines();
    let mut uris = Vec::new();

    while let Some(line) = lines.next() {
        let uri = if line.starts_with("#EXT-X-STREAM-INF:") {
            lines.next()
        } else if line.starts_with("#EXT-X-MEDIA:") {
            line.split_once(",URI=\"")
                .and_then(|(_, value)| value.split_once('"'))
                .map(|(uri, _)| uri)
        } else {
            None
        };
        if let Some(uri) = uri.filter(|uri| safe_name(uri) && uri.ends_with(".m3u8")) {
            uris.push(uri);
        }
    }

    uris
}
