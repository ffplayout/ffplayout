//! HLS orchestration independent of codecs and runtimes.
//! Callers supply encoded packets and a container writer. A single packager
//! owns an output's manifests; the caller must enforce exclusive file ownership.
mod durability;
#[cfg(feature = "http")]
pub mod http;
mod manifest;
mod packager;
pub mod retention;

pub const SHARED_AUDIO_NAME: &str = "audio";
pub const SURROUND_AUDIO_MARKER: &str = "# ffplayout-audio: surround";
pub const SURROUND_AUDIO_NAME: &str = "audio_51";
pub const SHARED_AUDIO_MARKER: &str = "# ffplayout-audio: shared";

pub use durability::sync_directory;
pub use packager::{
    Config, Cue, MediaPacket, Packager, RenditionConfig, SegmentWriter, Subtitle,
    copy_cut_candidates, copy_duration_limit_us,
};
