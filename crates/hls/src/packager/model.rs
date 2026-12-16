use std::path::{Path, PathBuf};

use anyhow::Result;

/// Encoded packet metadata on a common, continuous microsecond clock.
/// Each rendition owns adjacent video/audio stream indices (0/1, 2/3, ...).
/// The payload stays owned by the caller's container implementation.
pub struct MediaPacket<T> {
    pub stream: usize,
    pub pts_us: i64,
    pub dts_us: i64,
    pub duration_us: i64,
    pub keyframe: bool,
    pub bytes: usize,
    pub payload: T,
}

pub trait SegmentWriter<T> {
    fn is_remote(&self) -> bool {
        false
    }

    /// Fetch an existing media or master playlist. None permits a fresh window.
    fn read_playlist(&self, _path: &Path) -> Result<Option<String>> {
        Ok(None)
    }

    /// Publish a complete WebVTT segment or manifest to the remote destination.
    fn publish_resource(&mut self, _path: &Path, _contents: String) -> Result<()> {
        anyhow::bail!("remote HLS publication is unavailable")
    }

    fn extension(&self) -> &'static str {
        "ts"
    }

    fn first_file_number(&self) -> u64 {
        0
    }

    /// Reserve the number shared by all resources of an upcoming cut.
    fn reserve_file_number(&mut self, _number: u64) {}

    fn initialization(&self, _rendition: usize) -> Option<&str> {
        None
    }

    fn initialization_matches(&self, _rendition: usize, _previous: &Path) -> Result<bool> {
        Ok(true)
    }

    fn codecs(&self, _rendition: usize) -> Option<&str> {
        None
    }

    fn audio_channels(&self, track: usize) -> usize {
        if track == 0 { 2 } else { 6 }
    }

    fn audio_labels(&self, _track: usize) -> (&str, &str) {
        ("", "")
    }

    fn additional_audio_names(&self) -> impl Iterator<Item = &str> {
        std::iter::empty()
    }

    fn audio_selection(&self, track: usize) -> (bool, bool) {
        (track == 0, track == 0)
    }

    fn presentation_offset_us(&self) -> i64 {
        0
    }

    /// Called after all resources are ready, before replacing the first manifest.
    fn before_first_publication(&mut self) -> Result<()> {
        Ok(())
    }

    fn after_publication(&mut self) -> Result<()> {
        Ok(())
    }

    /// Write, close, then atomically publish a new segment. Never overwrite an
    /// existing resource. All packets retain their common presentation clock.
    /// With shared audio, the index after the video renditions writes stream 1
    /// as audio-only. The video rendition indices write only their even stream.
    fn write_segment(
        &mut self,
        path: &Path,
        packets: &[MediaPacket<T>],
        rendition: usize,
    ) -> Result<()>;
}

pub struct RenditionConfig {
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// Peak aggregate bitrate in bits per second, including container overhead.
    pub bandwidth: u64,
    /// RFC 6381 codec list; omit when it cannot be determined reliably.
    pub codecs: String,
}

#[derive(Clone)]
pub struct Subtitle {
    pub name: String,
    pub language: String,
    pub default: bool,
}

/// Already mapped to the program timeline by the caller.
pub struct Cue {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
}

pub struct Config {
    pub directory: PathBuf,
    pub renditions: Vec<RenditionConfig>,
    pub subtitle: Option<Subtitle>,
    /// Publish audio from stream 1 once as an external rendition.
    pub shared_audio: bool,
    /// Publish an additional audio-only rendition from stream index 2 * video count.
    pub surround_audio: bool,
    pub master_playlist: Option<String>,
    pub segment_seconds: u32,
    /// Nominal video frames per second per rendition for packet budgeting.
    pub video_fps: u32,
    pub list_size: u32,
    /// Number of unreferenced segments retained per track; normally 1.
    pub delete_threshold: u32,
    pub program_date_time: bool,
}
