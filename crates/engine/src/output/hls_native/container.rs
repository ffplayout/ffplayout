use std::{
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::SystemTime,
};

use anyhow::{Context, Result, ensure};
use ff_hls::{MediaPacket, SegmentWriter, http::HttpTarget};
use ffmpeg_next::{Dictionary, Packet, Rational, Rescale, codec, ffi, format, rescale};

use crate::output::hls::HlsReplacement;
use crate::{
    AudioTrackSettings,
    utils::ffmpeg::{monotonic_mux_dts, reference_packet},
};

use super::{CopyAudioRendition, fmp4, memory::MemoryOutput};

static LAST_REMOTE_FILE: AtomicU64 = AtomicU64::new(0);

fn reserve_remote_generation(last_file: &AtomicU64, now: u64) -> u64 {
    // Leave room for the previous window's initial discontinuity after it
    // slides past the first segment.
    let next = |last: u64| now.max(last + 2);
    let previous = last_file
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
            Some(next(last))
        })
        .expect("generation is always updated");

    next(previous)
}

pub(super) struct Track {
    pub parameters: codec::Parameters,
    pub time_base: Rational,
}

pub(super) struct ContainerWriter {
    tracks: Vec<[Track; 2]>,
    fragments: Option<Vec<fmp4::Initialization>>,
    offset_us: Option<i64>,
    shared_audio: bool,
    additional_audio: Vec<Track>,
    copy_audio: Vec<CopyAudioRendition>,
    audio_settings: [AudioTrackSettings; 2],
    additional_codecs: Vec<Option<String>>,
    replacement: Option<HlsReplacement>,
    http: Option<HttpTarget>,
    remote_generation: Option<u64>,
}

impl ContainerWriter {
    pub fn new(
        tracks: Vec<[Track; 2]>,
        fragmented: bool,
        shared_audio: bool,
        (additional_audio, copy_audio): (Vec<Track>, Vec<CopyAudioRendition>),
        audio_settings: [AudioTrackSettings; 2],
        replacement: Option<HlsReplacement>,
        http: Option<HttpTarget>,
    ) -> Self {
        let fragments = fragmented.then(|| {
            (0..tracks.len() + usize::from(shared_audio) + additional_audio.len())
                .map(|_| fmp4::Initialization::default())
                .collect()
        });
        let additional_codecs = additional_audio
            .iter()
            .map(|track| super::codecs::aac_codec(&track.parameters))
            .collect();

        let remote_generation = http.as_ref().map(|_| {
            let now = u64::try_from(jiff::Timestamp::now().as_microsecond()).unwrap_or_default();

            reserve_remote_generation(&LAST_REMOTE_FILE, now)
        });

        Self {
            tracks,
            fragments,
            offset_us: None,
            shared_audio,
            additional_audio,
            copy_audio,
            audio_settings,
            additional_codecs,
            replacement,
            http,
            remote_generation,
        }
    }

    pub(super) fn set_copy_tracks(
        &mut self,
        tracks: Vec<[Track; 2]>,
        additional_audio: Vec<Track>,
    ) {
        self.tracks = tracks;
        if !self.copy_audio.is_empty() {
            self.additional_codecs = additional_audio
                .iter()
                .map(|track| super::codecs::aac_codec(&track.parameters))
                .collect();
            self.additional_audio = additional_audio;
        }

        if let Some(fragments) = &mut self.fragments {
            for initialization in fragments {
                *initialization = fmp4::Initialization::default();
            }
        }
    }
}

impl SegmentWriter<Packet> for ContainerWriter {
    fn is_remote(&self) -> bool {
        self.http.is_some()
    }

    fn read_playlist(&self, path: &Path) -> Result<Option<String>> {
        let http = self
            .http
            .as_ref()
            .context("missing native HLS HTTP destination")?;

        let Some(contents) = http.get(path, 4 * 1024 * 1024)? else {
            return Ok(None);
        };

        match String::from_utf8(contents) {
            Ok(playlist) => Ok(Some(playlist)),
            Err(_) => {
                log::warn!(
                    "Ignoring HLS resume playlist {}: invalid UTF-8",
                    path.display()
                );

                Ok(None)
            }
        }
    }

    fn publish_resource(&mut self, path: &Path, contents: String) -> Result<()> {
        self.http
            .as_ref()
            .context("missing native HLS HTTP destination")?
            .put(path, contents.into())
    }

    fn first_file_number(&self) -> u64 {
        // A fresh fMP4 playlist can replace an earlier codec or configuration
        // at the same URL. Keep its init and fragments distinct in caches.
        self.remote_generation.unwrap_or_else(|| {
            if self.fragments.is_some() {
                u64::try_from(jiff::Timestamp::now().as_microsecond()).unwrap_or(0)
            } else {
                0
            }
        })
    }

    fn reserve_file_number(&mut self, number: u64) {
        if self.is_remote() {
            LAST_REMOTE_FILE.fetch_max(number, Ordering::Relaxed);
        }
    }

    fn extension(&self) -> &'static str {
        if self.fragments.is_some() {
            "m4s"
        } else {
            "ts"
        }
    }

    fn initialization(&self, rendition: usize) -> Option<&str> {
        self.fragments.as_ref()?.get(rendition)?.uri()
    }

    fn initialization_matches(&self, rendition: usize, previous: &Path) -> Result<bool> {
        let initialization = &self
            .fragments
            .as_ref()
            .context("missing native HLS initialization")?[rendition];

        if let Some(http) = &self.http {
            return Ok(http
                .get(previous, 1024 * 1024)?
                .is_some_and(|bytes| initialization.matches_bytes(&bytes)));
        }

        initialization.matches(previous)
    }

    fn codecs(&self, rendition: usize) -> Option<&str> {
        if let Some(fragments) = &self.fragments {
            return fragments.get(rendition)?.codecs();
        }

        self.additional_codecs
            .get(rendition.checked_sub(self.tracks.len() + 1)?)?
            .as_deref()
    }

    fn audio_channels(&self, track: usize) -> usize {
        let audio = if track == 0 {
            &self.tracks[0][1]
        } else if let Some(audio) = self.additional_audio.get(track - 1) {
            audio
        } else {
            return 0;
        };
        // SAFETY: the writer owns the current track parameters.
        unsafe { (*audio.parameters.as_ptr()).ch_layout.nb_channels.max(0) as usize }
    }

    fn audio_labels(&self, track: usize) -> (&str, &str) {
        if let Some(audio) = self.copy_audio.get(track) {
            return (&audio.title, &audio.language);
        }
        let settings = &self.audio_settings[track];

        (&settings.title, &settings.language)
    }

    fn additional_audio_names(&self) -> impl Iterator<Item = &str> {
        self.copy_audio
            .iter()
            .skip(1)
            .map(|audio| audio.name.as_str())
    }

    fn audio_selection(&self, track: usize) -> (bool, bool) {
        self.copy_audio
            .get(track)
            .map_or((track == 0, track == 0), |audio| {
                (audio.default, audio.autoselect)
            })
    }

    fn presentation_offset_us(&self) -> i64 {
        self.offset_us.unwrap_or_default()
    }

    fn before_first_publication(&mut self) -> Result<()> {
        if let Some(replacement) = &self.replacement {
            replacement.protect(SystemTime::now())?;
        }
        Ok(())
    }

    fn after_publication(&mut self) -> Result<()> {
        if let Some(replacement) = &mut self.replacement
            && replacement.retire(SystemTime::now())?
        {
            self.replacement = None;
        }
        Ok(())
    }

    fn write_segment(
        &mut self,
        path: &Path,
        packets: &[MediaPacket<Packet>],
        rendition: usize,
    ) -> Result<()> {
        let fragmented = self.fragments.is_some();
        let offset_us = if fragmented {
            *self.offset_us.get_or_insert_with(|| {
                let earliest = packets
                    .iter()
                    .map(|packet| packet.dts_us)
                    .min()
                    .unwrap_or_default();
                // tfdt is unsigned. If an encoder emits negative DTS, move
                // every track by the same offset, rounded up to a millisecond
                // so the WebVTT mapping can describe it on the same clock.
                if earliest < 0 {
                    earliest
                        .saturating_neg()
                        .div_euclid(1000)
                        .saturating_add(1)
                        .saturating_mul(1000)
                } else {
                    0
                }
            })
        } else {
            0
        };
        let audio_only = self.shared_audio && rendition >= self.tracks.len();
        let audio_index = audio_only.then(|| rendition - self.tracks.len());
        let tracks = if let Some(index) = audio_index {
            let track = if index == 0 {
                &self.tracks[0][1]
            } else {
                self.additional_audio
                    .get(index - 1)
                    .context("missing additional HLS audio track")?
            };
            std::slice::from_ref(track)
        } else if self.shared_audio {
            &self.tracks[rendition][..1]
        } else {
            &self.tracks[rendition][..]
        };
        let mut segment = if self.is_remote() {
            SegmentOutput::Memory(MemoryOutput::new(if fragmented {
                c"mp4"
            } else {
                c"mpegts"
            })?)
        } else {
            ensure!(
                !path.exists(),
                "refusing to overwrite HLS segment {}",
                path.display()
            );
            let temp = fmp4::temporary_media(path)?;
            let output = format::output_as(temp.path(), if fragmented { "mp4" } else { "mpegts" })?;

            SegmentOutput::File(output, temp)
        };
        {
            let output = segment.context();

            // Preserve the shared presentation clock exactly, including the 33-bit
            // wrap in PES headers. WebVTT maps to this same clock, without muxdelay.
            // SAFETY: this exclusively owned context has not written its header yet.
            unsafe {
                (*output.as_mut_ptr()).avoid_negative_ts = 0;
                (*output.as_mut_ptr()).max_interleave_delta = 100_000;
                (*output.as_mut_ptr()).max_delay = 0;
            }

            for track in tracks {
                let mut stream = output.add_stream(codec::Id::None)?;

                let mut parameters = track.parameters.clone();
                if fragmented {
                    // SAFETY: parameters is an exclusively owned clone.
                    unsafe {
                        (*parameters.as_mut_ptr()).codec_tag = if parameters.id() == codec::Id::HEVC
                        {
                            u32::from_le_bytes(*b"hvc1")
                        } else {
                            0
                        };
                    }
                }
                stream.set_parameters(parameters);
                stream.set_time_base(track.time_base);
            }

            let mut options = Dictionary::new();

            if fragmented {
                options.set(
                    "movflags",
                    "delay_moov+default_base_moof+frag_custom+frag_discont+skip_trailer",
                );
                options.set("use_editlist", "0");
            } else {
                options.set("mpegts_copyts", "1");
                options.set("mpegts_flags", "resend_headers+initial_discontinuity");
            }

            let unused = output.write_header_with(options)?;

            ensure!(
                unused.iter().next().is_none(),
                "unused native HLS container options"
            );
            drop(unused);

            let mut last_dts = [None; 2];

            for packet in packets.iter().filter(|packet| {
                if let Some(index) = audio_index {
                    packet.stream
                        == if index == 0 {
                            1
                        } else {
                            self.tracks.len() * 2 + index - 1
                        }
                } else {
                    packet.stream / 2 == rendition
                        && (!self.shared_audio || packet.stream.is_multiple_of(2))
                }
            }) {
                let index = if self.shared_audio {
                    0
                } else {
                    packet.stream % 2
                };
                let mut packet = reference_packet(&packet.payload)?;
                let time_base = output
                    .stream(index)
                    .context("HLS container stream missing")?
                    .time_base();

                packet.set_stream(index);
                packet.set_position(-1);
                packet.rescale_ts(tracks[index].time_base, time_base);
                if fragmented {
                    let offset = offset_us.rescale(rescale::TIME_BASE, time_base);
                    packet.set_pts(packet.pts().map(|pts| pts.saturating_add(offset)));
                    packet.set_dts(packet.dts().map(|dts| dts.saturating_add(offset)));
                }
                if let Some(dts) = packet.dts() {
                    let adjusted = monotonic_mux_dts(dts, last_dts[index])?;

                    if adjusted != dts {
                        packet.set_dts(Some(adjusted));
                        packet.set_pts(packet.pts().map(|pts| pts.max(adjusted)));
                    }

                    last_dts[index] = Some(adjusted);
                }

                packet.write_interleaved(output)?;
            }

            output.write_trailer()?;
        }

        let audio = if audio_only {
            Some(&tracks[0].parameters)
        } else {
            tracks.get(1).map(|track| &track.parameters)
        };

        match segment {
            SegmentOutput::Memory(memory) => {
                let data = memory.finish()?;
                let http = self
                    .http
                    .as_ref()
                    .context("missing native HLS HTTP destination")?;

                if let Some(initializations) = &mut self.fragments {
                    initializations[rendition].publish_bytes(
                        data,
                        path,
                        !audio_only,
                        audio,
                        http,
                    )?;
                } else {
                    http.put(path, data)?;
                }
            }
            SegmentOutput::File(mut output, temp) => {
                // SAFETY: this writer owns the context. avio_closep clears pb.
                let closed = unsafe { ffi::avio_closep(&mut (*output.as_mut_ptr()).pb) };

                if closed < 0 {
                    return Err(ffmpeg_next::Error::from(closed))
                        .context("closing native HLS segment");
                }

                drop(output);
                if let Some(initializations) = &mut self.fragments {
                    initializations[rendition].publish(temp.path(), path, !audio_only, audio)?;
                } else {
                    fmp4::publish_media(temp, path)?;
                }
            }
        }

        Ok(())
    }
}

enum SegmentOutput {
    File(format::context::Output, tempfile::NamedTempFile),
    Memory(MemoryOutput),
}

impl SegmentOutput {
    fn context(&mut self) -> &mut format::context::Output {
        match self {
            Self::File(output, _) => output,
            Self::Memory(output) => &mut output.output,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_generation_clears_the_last_reserved_cut_after_a_clock_rollback() {
        let last_file = AtomicU64::default();
        let start = reserve_remote_generation(&last_file, 1_000);

        assert_eq!(start, 1_000);
        last_file.fetch_max(start + 40, Ordering::Relaxed);

        assert_eq!(reserve_remote_generation(&last_file, 900), 1_042);
        assert_eq!(reserve_remote_generation(&last_file, 901), 1_044);
        assert_eq!(reserve_remote_generation(&last_file, 2_000), 2_000);
    }
}
