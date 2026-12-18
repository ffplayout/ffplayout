use std::{
    collections::BTreeMap,
    ffi::CString,
    fmt, ptr,
    str::FromStr,
    sync::{Arc, PoisonError, RwLock},
};

use ffmpeg_next::{
    Rational, codec,
    util::{
        channel_layout::ChannelLayout,
        format::{Sample, sample::Type as SampleType},
        log::Level as FfmpegLevel,
    },
};

use crate::{
    AudioEffectsControl, AudioFrameCallback, AudioLevelCallback, LiveLoudnessConfig,
    LiveLoudnessControl, LoudnessMeterControl,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProgramAudioLayout {
    Mono,
    #[default]
    Stereo,
    Surround51,
}

impl ProgramAudioLayout {
    pub(crate) fn ffmpeg(self) -> ChannelLayout {
        match self {
            Self::Mono => ChannelLayout::MONO,
            Self::Stereo => ChannelLayout::STEREO,
            Self::Surround51 => ChannelLayout::_5POINT1_BACK,
        }
    }

    pub fn channel_names(self) -> &'static [&'static str] {
        match self {
            Self::Mono => &["FC"],
            Self::Stereo => &["FL", "FR"],
            Self::Surround51 => &["FL", "FR", "FC", "LFE", "BL", "BR"],
        }
    }

    pub(crate) fn speakers(self) -> &'static [ff_audio::buffer::Channel] {
        use ff_audio::buffer::Channel::{Center, Left, LowFrequency, RearLeft, RearRight, Right};

        match self {
            Self::Mono => &[Center],
            Self::Stereo => &[Left, Right],
            Self::Surround51 => &[Left, Right, Center, LowFrequency, RearLeft, RearRight],
        }
    }
}

impl FromStr for ProgramAudioLayout {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "mono" => Ok(Self::Mono),
            "stereo" => Ok(Self::Stereo),
            "5.1" => Ok(Self::Surround51),
            _ => Err(format!("unsupported program audio layout {value:?}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioOutputMode {
    Single(ProgramAudioLayout),
    StereoAndSurround51,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AudioTrackSettings {
    pub title: String,
    pub language: String,
    pub codec: Option<String>,
    /// Bits per second. An unset value inherits the output's audio bitrate.
    pub bitrate: Option<u64>,
    pub encoder_options: Option<AudioOptions>,
    /// Explicit output-to-program speaker routing. Omitted speakers are silent.
    pub channel_map: BTreeMap<String, String>,
}

impl AudioTrackSettings {
    pub fn encoder_options_for<'a>(
        &'a self,
        base_codec: &str,
        base_options: &'a AudioOptions,
    ) -> &'a AudioOptions {
        static EMPTY: AudioOptions = BTreeMap::new();

        match (&self.encoder_options, self.codec.as_deref()) {
            (Some(options), _) => options,
            (None, Some(codec)) if codec != base_codec => &EMPTY,
            (None, _) => base_options,
        }
    }

    pub fn validate_channel_map(
        &self,
        program: ProgramAudioLayout,
        output: ProgramAudioLayout,
    ) -> Result<(), String> {
        for (destination, source) in &self.channel_map {
            if !output.channel_names().contains(&destination.as_str()) {
                return Err(format!("invalid output speaker {destination:?}"));
            }
            if !program.channel_names().contains(&source.as_str()) {
                return Err(format!("invalid program speaker {source:?}"));
            }
        }

        Ok(())
    }
}

impl Default for AudioOutputMode {
    fn default() -> Self {
        Self::Single(ProgramAudioLayout::Stereo)
    }
}

impl AudioOutputMode {
    pub(crate) fn layouts(self) -> impl Iterator<Item = ProgramAudioLayout> {
        let (first, second) = match self {
            Self::Single(layout) => (layout, None),
            Self::StereoAndSurround51 => (
                ProgramAudioLayout::Stereo,
                Some(ProgramAudioLayout::Surround51),
            ),
        };

        std::iter::once(first).chain(second)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlsVariant {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub video_bitrate: u64,
    pub audio_bitrate: u64,
    pub format: HlsVariantFormat,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HlsCopyAudioTrack {
    pub source_track: u32,
    pub title: String,
    #[serde(default)]
    pub language: String,
}

impl HlsCopyAudioTrack {
    /// Zero-based index among the additional tracks, after the primary audio.
    pub fn playlist_name(index: usize) -> String {
        format!("audio_{}", index + 2)
    }

    pub fn validate_group(tracks: &[Self], primary: u32) -> Result<(), String> {
        let mut ordinals = std::collections::BTreeSet::from([primary]);
        let mut titles = std::collections::BTreeSet::from(["Program audio"]);

        if tracks.len() > 7
            || tracks.iter().any(|track| {
                !(1..=64).contains(&track.source_track)
                    || !ordinals.insert(track.source_track)
                    || track.title.trim().is_empty()
                    || track.title.len() > 128
                    || track.title.contains(['"', '\r', '\n'])
                    || !titles.insert(track.title.as_str())
                    || track.language.len() > 35
                    || !track
                        .language
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
        {
            return Err("HLS copy supports up to seven additional audio tracks with unique source ordinals and titles and valid language tags".into());
        }

        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HlsVariantFormat {
    pub frame_rate: Option<Rational>,
    pub sample_rate: Option<u32>,
    pub audio_layout: Option<ProgramAudioLayout>,
}

impl HlsVariantFormat {
    pub fn validate(
        self,
        program_rate: Rational,
        segment_seconds: u32,
        shared_audio: bool,
    ) -> Result<(), String> {
        if shared_audio && (self.sample_rate.is_some() || self.audio_layout.is_some()) {
            return Err("shared HLS audio uses one common sample rate and layout".into());
        }

        if self
            .sample_rate
            .is_some_and(|rate| !matches!(rate, 32_000 | 44_100 | 48_000))
        {
            return Err("variant sample rate must be 32000, 44100 or 48000 Hz".into());
        }

        if let Some(rate) = self.frame_rate
            && (!(10.0..=60.0).contains(&f64::from(rate))
                || program_rate.denominator() <= 0
                || rate.denominator() <= 0
                || f64::from(rate) > f64::from(program_rate)
                || [program_rate, rate].iter().any(|r| {
                    (i64::from(segment_seconds) * i64::from(r.numerator()))
                        % i64::from(r.denominator())
                        != 0
                }) && rate != program_rate)
        {
            return Err("HLS variant frame rate must be at most the program rate and share its keyframe grid at each segment boundary".into());
        }

        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlsSubtitle {
    pub name: String,
    pub language: String,
    pub default: bool,
}

impl HlsSubtitle {
    pub fn validate(&self) -> Result<(), String> {
        validate_stream_map_value("subtitle name", &self.name)?;
        validate_stream_map_value("subtitle language", &self.language)
    }
}

fn validate_stream_map_value(label: &str, value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{label} must not be empty"));
    }

    if value.chars().any(|ch| ch.is_whitespace() || ch == ',') {
        return Err(format!("{label} must not contain whitespace or ','"));
    }

    Ok(())
}

impl FromStr for HlsVariant {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let mut parts = value.split(':');
        let name = parts
            .next()
            .filter(|part| !part.is_empty())
            .ok_or_else(|| "missing variant name".to_string())?;
        if !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
        {
            return Err(
                "variant name may only contain ASCII letters, numbers, '_' and '-'".to_string(),
            );
        }

        let resolution = parts
            .next()
            .ok_or_else(|| "missing variant resolution".to_string())?;
        let video_bitrate = parts
            .next()
            .ok_or_else(|| "missing variant video bitrate".to_string())?;
        let audio_bitrate = parts
            .next()
            .filter(|part| !part.is_empty())
            .unwrap_or("128k");
        let frame_rate = parts
            .next()
            .filter(|part| !part.is_empty())
            .map(|part| {
                part.parse::<f64>()
                    .ok()
                    .filter(|fps| (10.0..=60.0).contains(fps))
                    .and_then(program_frame_rate)
                    .ok_or("variant frame rate must be between 10 and 60 fps")
            })
            .transpose()?;
        let sample_rate = parts
            .next()
            .filter(|part| !part.is_empty())
            .map(|part| {
                part.parse::<u32>()
                    .ok()
                    .filter(|rate| matches!(rate, 32_000 | 44_100 | 48_000))
                    .ok_or("variant sample rate must be 32000, 44100 or 48000 Hz")
            })
            .transpose()?;
        let audio_layout = parts
            .next()
            .filter(|part| !part.is_empty())
            .map(str::parse)
            .transpose()?;

        if parts.next().is_some() {
            return Err("expected NAME:WIDTHxHEIGHT:VIDEO_BITRATE[:AUDIO_BITRATE[:FPS[:SAMPLE_RATE[:AUDIO_LAYOUT]]]]".to_string());
        }

        let (width, height) = resolution
            .split_once('x')
            .ok_or_else(|| "resolution must use WIDTHxHEIGHT".to_string())?;
        let width = width
            .parse::<u32>()
            .map_err(|_| "width must be a positive integer".to_string())?;
        let height = height
            .parse::<u32>()
            .map_err(|_| "height must be a positive integer".to_string())?;
        if width == 0 || height == 0 {
            return Err("width and height must be greater than zero".to_string());
        }

        Ok(Self {
            name: name.to_string(),
            width,
            height,
            video_bitrate: parse_bitrate(video_bitrate)?,
            audio_bitrate: parse_bitrate(audio_bitrate)?,
            format: HlsVariantFormat {
                frame_rate,
                sample_rate,
                audio_layout,
            },
        })
    }
}

/// Validate untrusted global container tags before they reach libavformat.
/// Tag names are intentionally not format-specific: muxers decide which tags
/// they can represent.
pub fn validate_output_metadata(metadata: &BTreeMap<String, String>) -> Result<(), String> {
    if metadata.len() > 64 {
        return Err("output metadata must contain at most 64 entries".to_string());
    }

    let mut total_bytes = 0usize;

    for (key, value) in metadata {
        if key.trim().is_empty() || key.len() > 128 || key.chars().any(char::is_control) {
            return Err(format!("invalid output metadata key {key:?}"));
        }

        if value.is_empty() || value.len() > 4096 || value.chars().any(char::is_control) {
            return Err(format!("invalid output metadata value for {key:?}"));
        }

        total_bytes += key.len() + value.len();

        if total_bytes > 16_384 {
            return Err("output metadata exceeds 16 KiB".to_string());
        }
    }

    Ok(())
}

#[cfg(test)]
mod output_metadata_tests {
    use super::*;

    #[test]
    fn accepts_generic_container_tags() {
        let tags = BTreeMap::from([
            ("copyright".to_string(), "© 2026 Example".to_string()),
            ("service_name".to_string(), "Channel One".to_string()),
            ("WM/Year".to_string(), "2026".to_string()),
        ]);
        assert!(validate_output_metadata(&tags).is_ok());
        assert!(validate_output_metadata(&BTreeMap::new()).is_ok());
    }

    #[test]
    fn rejects_unsafe_or_excessive_tags() {
        for (key, value) in [
            ("", "value"),
            ("bad\nkey", "value"),
            ("title", ""),
            ("title", "line\nbreak"),
            ("title", "nul\0byte"),
        ] {
            assert!(
                validate_output_metadata(&BTreeMap::from([(key.into(), value.into())])).is_err()
            );
        }
        assert!(
            validate_output_metadata(&BTreeMap::from([("title".into(), "x".repeat(4097))]))
                .is_err()
        );
    }
}

fn parse_bitrate(value: &str) -> Result<u64, String> {
    let value = value.trim();

    if value.is_empty() {
        return Err("bitrate must not be empty".to_string());
    }

    let (number, multiplier) = match value.as_bytes().last().copied() {
        Some(b'k') | Some(b'K') => (&value[..value.len() - 1], 1_000),
        Some(b'm') | Some(b'M') => (&value[..value.len() - 1], 1_000_000),
        _ => (value, 1),
    };
    let number = number
        .parse::<u64>()
        .map_err(|_| format!("invalid bitrate {value:?}"))?;
    if number == 0 {
        return Err("bitrate must be greater than zero".to_string());
    }

    Ok(number * multiplier)
}

#[cfg(test)]
mod hls_subtitle_tests {
    use super::HlsSubtitle;

    #[test]
    fn accepts_stream_map_safe_metadata() {
        assert!(
            HlsSubtitle {
                name: "Deutsch".to_string(),
                language: "de-DE".to_string(),
                default: false,
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn rejects_values_that_break_stream_map() {
        for name in ["", "Deutsch SD", "Deutsch,SD"] {
            assert!(
                HlsSubtitle {
                    name: name.to_string(),
                    language: "de-DE".to_string(),
                    default: false,
                }
                .validate()
                .is_err()
            );
        }
    }
}

#[cfg(test)]
mod log_level_tests {
    use super::LogLevel;

    #[test]
    fn parses_ui_log_levels() {
        assert_eq!("INFO".parse::<LogLevel>(), Ok(LogLevel::Info));
        assert_eq!("WARNING".parse::<LogLevel>(), Ok(LogLevel::Warning));
        assert_eq!("ERROR".parse::<LogLevel>(), Ok(LogLevel::Error));
    }

    #[test]
    fn rejects_unknown_log_levels() {
        assert!("everything".parse::<LogLevel>().is_err());
    }
}

#[derive(Debug, Clone)]
pub struct OutputConfig {
    /// Host-provided authentication for the HLS HTTP destination.
    pub hls_http_auth: Result<Option<crate::HlsHttpAuth>, String>,
    /// Independent destinations consuming the same processed program.
    pub destinations: Vec<crate::OutputDestination>,
    pub forward_listener: Option<i32>,
    pub forward_mode: crate::ForwardMode,
    pub forward_resize: bool,
    /// An encoder can remain available while its own destination is disabled.
    pub delivery_enabled: bool,
    /// Application-provided stable revisions for independent live updates.
    pub encoding_revision: String,
    pub destination_revision: String,
    pub stream_endpoint: Option<std::sync::Arc<dyn crate::OutputEndpoint>>,
    pub output_status: crate::OutputStatus,
    /// Resolved owning output and rendition index for compressed packet reuse.
    pub encoding_source: Option<(i32, usize)>,
    /// Use program audio with a dedicated encoder when borrowing compressed video.
    pub encode_destination_audio: bool,
    /// Source frame size when an output encodes a different resolution.
    pub input_size: Option<(u32, u32)>,
    /// Collect optional primary video timing measurements when Trace is enabled.
    pub output_timing_diagnostics: bool,
    pub width: u32,
    pub height: u32,
    pub desktop_window_size: Option<(u32, u32)>,
    pub desktop_fullscreen: bool,
    pub sample_rate: u32,
    pub(crate) program_audio_layout: ProgramAudioLayout,
    pub video_time_base: Rational,
    pub audio_time_base: Rational,
    pub audio_effects: AudioEffectsControl,
    /// Live-ingest-only EBU R128 gain rider and ceiling limiter settings.
    pub loudness_scope: crate::LoudnessScope,
    pub live_loudness: LiveLoudnessConfig,
    pub live_loudness_control: LiveLoudnessControl,
    pub audio_level_callback: Option<AudioLevelCallback>,
    pub audio_frame_callback: Option<AudioFrameCallback>,
    pub loudness_meter_control: LoudnessMeterControl,
    pub logo: Option<LogoConfig>,
    pub logo_control: crate::LogoControl,
    pub text: Option<TextConfig>,
    pub text_overlay_state: TextOverlayState,
    pub manual_graphics: crate::ManualGraphics,
    /// Channel-owned bounded graphics preparation and pixel leases.
    pub graphics_preparation: ff_graphics::preparation::PreparationService,
    pub stream_type: StreamType,
    pub stream_format: String,
    pub video_codec: String,
    pub video_options: VideoOptions,
    /// Validated AVIO/protocol options used only while opening network output.
    pub protocol_options: BTreeMap<String, String>,
    /// Container options, including the application-owned `ffplayout_packager` selector.
    pub muxer_options: BTreeMap<String, String>,
    pub metadata_options: BTreeMap<String, String>,
    pub audio_codec: String,
    pub audio_options: AudioOptions,
    pub audio_bitrate: u64,
    pub(crate) audio_output_mode: AudioOutputMode,
    pub(crate) audio_track_settings: [AudioTrackSettings; 2],
    pub ffmpeg_log_level: LogLevel,
    pub ingest_log_level: LogLevel,
    pub ffmpeg_ignore_lines: Vec<String>,
    pub channel_id: Option<i32>,
    pub desktop_control_callback: Option<DesktopControlCallback>,
    pub recording: Option<RecordingConfig>,
}

/// Settings for a segmented Matroska recording derived from an encoded output.
/// `video_stream_index` selects the HLS rendition to copy; ordinary stream
/// outputs always use index zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingConfig {
    pub path: String,
    pub segment_duration: u32,
    pub retention_days: u32,
    pub minimum_free_space_gb: u32,
    pub video_stream_index: usize,
    pub surround_audio: bool,
    pub encode: Option<EncodingConfig>,
    pub channel_id: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodingConfig {
    pub width: u32,
    pub height: u32,
    pub video_codec: String,
    pub video_options: VideoOptions,
    pub audio_codec: String,
    pub audio_options: AudioOptions,
    pub audio_bitrate: u64,
}

/// Compatibility name for callers configuring a recording encoding profile.
pub type RecordingEncodeConfig = EncodingConfig;

impl RecordingConfig {
    pub fn new(path: impl Into<String>, segment_duration: u32) -> Self {
        Self {
            path: path.into(),
            segment_duration,
            retention_days: 0,
            minimum_free_space_gb: 0,
            video_stream_index: 0,
            surround_audio: false,
            encode: None,
            channel_id: None,
        }
    }

    pub fn with_surround_audio(mut self, surround_audio: bool) -> Self {
        self.surround_audio = surround_audio;

        self
    }

    pub fn with_video_stream_index(mut self, video_stream_index: usize) -> Self {
        self.video_stream_index = video_stream_index;
        self
    }

    pub fn with_retention_days(mut self, retention_days: u32) -> Self {
        self.retention_days = retention_days;
        self
    }

    pub fn with_minimum_free_space_gb(mut self, minimum_free_space_gb: u32) -> Self {
        self.minimum_free_space_gb = minimum_free_space_gb;
        self
    }

    pub fn with_encode(mut self, encode: EncodingConfig) -> Self {
        self.encode = Some(encode);
        self
    }

    pub fn with_channel_id(mut self, channel_id: Option<i32>) -> Self {
        self.channel_id = channel_id;
        self
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopControlCommand {
    Back,
    Next,
    Reset,
}

#[derive(Clone)]
pub struct DesktopControlCallback(Arc<dyn Fn(DesktopControlCommand) + Send + Sync>);

impl fmt::Debug for DesktopControlCallback {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("DesktopControlCallback(..)")
    }
}

impl DesktopControlCallback {
    pub fn new(callback: impl Fn(DesktopControlCommand) + Send + Sync + 'static) -> Self {
        Self(Arc::new(callback))
    }

    pub fn invoke(&self, command: DesktopControlCommand) {
        (self.0)(command);
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum StreamType {
    #[default]
    Rtmp,
    Srt,
    Udp,
    Custom,
}

impl StreamType {
    /// Returns the built-in stream type for a supported transport URL.
    pub fn from_network_url(url: &str) -> Option<Self> {
        let (scheme, endpoint) = url.trim().split_once("://")?;

        if endpoint.is_empty() {
            return None;
        }

        match scheme {
            "rtmp" | "rtmps" => Some(Self::Rtmp),
            "srt" => Some(Self::Srt),
            "udp" => Some(Self::Udp),
            _ => None,
        }
    }

    pub fn muxer(self, custom_format: &str) -> &str {
        match self {
            Self::Rtmp => "flv",
            Self::Srt | Self::Udp => "mpegts",
            Self::Custom => custom_format,
        }
    }
}
pub use super::protocol::{
    validate_input_protocol_options, validate_live_demuxer_options,
    validate_output_protocol_options,
};

pub type VideoOptions = BTreeMap<String, String>;
pub type AudioOptions = BTreeMap<String, String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoOptionKind {
    Select,
    Number,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoOptionChoice {
    pub value: &'static str,
    pub label: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoOptionVisibility {
    pub key: &'static str,
    pub value: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoOptionSpec {
    pub key: &'static str,
    pub label: &'static str,
    pub kind: VideoOptionKind,
    pub default: &'static str,
    pub choices: &'static [VideoOptionChoice],
    pub minimum: Option<f64>,
    pub maximum: Option<f64>,
    pub visible_when: Option<VideoOptionVisibility>,
}

const X264_PRESETS: &[VideoOptionChoice] = &[
    VideoOptionChoice {
        value: "ultrafast",
        label: "ultrafast",
    },
    VideoOptionChoice {
        value: "superfast",
        label: "superfast",
    },
    VideoOptionChoice {
        value: "veryfast",
        label: "veryfast",
    },
    VideoOptionChoice {
        value: "faster",
        label: "faster",
    },
    VideoOptionChoice {
        value: "fast",
        label: "fast",
    },
    VideoOptionChoice {
        value: "medium",
        label: "medium",
    },
    VideoOptionChoice {
        value: "slow",
        label: "slow",
    },
    VideoOptionChoice {
        value: "slower",
        label: "slower",
    },
    VideoOptionChoice {
        value: "veryslow",
        label: "veryslow",
    },
    VideoOptionChoice {
        value: "placebo",
        label: "placebo",
    },
];
const NVENC_PRESETS: &[VideoOptionChoice] = &[
    VideoOptionChoice {
        value: "p1",
        label: "P1 (fastest)",
    },
    VideoOptionChoice {
        value: "p2",
        label: "P2",
    },
    VideoOptionChoice {
        value: "p3",
        label: "P3",
    },
    VideoOptionChoice {
        value: "p4",
        label: "P4 (default)",
    },
    VideoOptionChoice {
        value: "p5",
        label: "P5",
    },
    VideoOptionChoice {
        value: "p6",
        label: "P6",
    },
    VideoOptionChoice {
        value: "p7",
        label: "P7 (best quality)",
    },
];
const QSV_PRESETS: &[VideoOptionChoice] = &[
    VideoOptionChoice {
        value: "veryfast",
        label: "veryfast",
    },
    VideoOptionChoice {
        value: "faster",
        label: "faster",
    },
    VideoOptionChoice {
        value: "fast",
        label: "fast",
    },
    VideoOptionChoice {
        value: "medium",
        label: "medium",
    },
    VideoOptionChoice {
        value: "slow",
        label: "slow",
    },
    VideoOptionChoice {
        value: "slower",
        label: "slower",
    },
    VideoOptionChoice {
        value: "veryslow",
        label: "veryslow",
    },
];
const VP9_DEADLINES: &[VideoOptionChoice] = &[
    VideoOptionChoice {
        value: "good",
        label: "Good quality",
    },
    VideoOptionChoice {
        value: "realtime",
        label: "Realtime",
    },
];
const ROW_MT: &[VideoOptionChoice] = &[
    VideoOptionChoice {
        value: "auto",
        label: "Automatic",
    },
    VideoOptionChoice {
        value: "1",
        label: "Enabled",
    },
    VideoOptionChoice {
        value: "0",
        label: "Disabled",
    },
];
const X264_RATE_CONTROLS: &[VideoOptionChoice] = &[
    VideoOptionChoice {
        value: "crf",
        label: "CRF",
    },
    VideoOptionChoice {
        value: "cbr",
        label: "CBR",
    },
];
const VBR_CBR: &[VideoOptionChoice] = &[
    VideoOptionChoice {
        value: "vbr",
        label: "VBR",
    },
    VideoOptionChoice {
        value: "cbr",
        label: "CBR",
    },
];
const QSV_RATE_CONTROLS: &[VideoOptionChoice] = &[
    VideoOptionChoice {
        value: "vbr",
        label: "VBR",
    },
    VideoOptionChoice {
        value: "cbr",
        label: "CBR",
    },
    VideoOptionChoice {
        value: "icq",
        label: "ICQ",
    },
];
const VAAPI_RATE_CONTROLS: &[VideoOptionChoice] = &[
    VideoOptionChoice {
        value: "vbr",
        label: "VBR",
    },
    VideoOptionChoice {
        value: "cbr",
        label: "CBR",
    },
    VideoOptionChoice {
        value: "cqp",
        label: "CQP",
    },
];

const MAXRATE: VideoOptionSpec = VideoOptionSpec {
    key: "maxrate",
    label: "Maximum bitrate (kbit/s)",
    kind: VideoOptionKind::Number,
    default: "2400",
    choices: &[],
    minimum: Some(1.0),
    maximum: None,
    visible_when: None,
};
const X264_SETTINGS: &[VideoOptionSpec] = &[
    VideoOptionSpec {
        key: "tune",
        label: "Tune",
        kind: VideoOptionKind::Select,
        default: "zerolatency",
        choices: &[
            VideoOptionChoice {
                value: "zerolatency",
                label: "zerolatency",
            },
            VideoOptionChoice {
                value: "none",
                label: "Disabled",
            },
            VideoOptionChoice {
                value: "animation",
                label: "animation",
            },
            VideoOptionChoice {
                value: "grain",
                label: "grain",
            },
            VideoOptionChoice {
                value: "fastdecode",
                label: "fastdecode",
            },
        ],
        minimum: None,
        maximum: None,
        visible_when: None,
    },
    VideoOptionSpec {
        key: "preset",
        label: "Preset",
        kind: VideoOptionKind::Select,
        default: "faster",
        choices: X264_PRESETS,
        minimum: None,
        maximum: None,
        visible_when: None,
    },
    VideoOptionSpec {
        key: "rate_control",
        label: "Rate control",
        kind: VideoOptionKind::Select,
        default: "crf",
        choices: X264_RATE_CONTROLS,
        minimum: None,
        maximum: None,
        visible_when: None,
    },
    VideoOptionSpec {
        key: "quality",
        label: "Quality",
        kind: VideoOptionKind::Number,
        default: "23",
        choices: &[],
        minimum: Some(0.0),
        maximum: Some(51.0),
        visible_when: Some(VideoOptionVisibility {
            key: "rate_control",
            value: "crf",
        }),
    },
    MAXRATE,
];
const NVENC_SETTINGS: &[VideoOptionSpec] = &[
    VideoOptionSpec {
        key: "preset",
        label: "Preset",
        kind: VideoOptionKind::Select,
        default: "p4",
        choices: NVENC_PRESETS,
        minimum: None,
        maximum: None,
        visible_when: None,
    },
    VideoOptionSpec {
        key: "rate_control",
        label: "Rate control",
        kind: VideoOptionKind::Select,
        default: "vbr",
        choices: VBR_CBR,
        minimum: None,
        maximum: None,
        visible_when: None,
    },
    VideoOptionSpec {
        key: "quality",
        label: "Constant quality",
        kind: VideoOptionKind::Number,
        default: "23",
        choices: &[],
        minimum: Some(0.0),
        maximum: Some(51.0),
        visible_when: Some(VideoOptionVisibility {
            key: "rate_control",
            value: "vbr",
        }),
    },
    MAXRATE,
];
const QSV_SETTINGS: &[VideoOptionSpec] = &[
    VideoOptionSpec {
        key: "preset",
        label: "Preset",
        kind: VideoOptionKind::Select,
        default: "faster",
        choices: QSV_PRESETS,
        minimum: None,
        maximum: None,
        visible_when: None,
    },
    VideoOptionSpec {
        key: "rate_control",
        label: "Rate control",
        kind: VideoOptionKind::Select,
        default: "vbr",
        choices: QSV_RATE_CONTROLS,
        minimum: None,
        maximum: None,
        visible_when: None,
    },
    VideoOptionSpec {
        key: "global_quality",
        label: "Global quality",
        kind: VideoOptionKind::Number,
        default: "23",
        choices: &[],
        minimum: Some(1.0),
        maximum: Some(51.0),
        visible_when: Some(VideoOptionVisibility {
            key: "rate_control",
            value: "icq",
        }),
    },
    MAXRATE,
];
const VAAPI_SETTINGS: &[VideoOptionSpec] = &[
    VideoOptionSpec {
        key: "rate_control",
        label: "Rate control",
        kind: VideoOptionKind::Select,
        default: "vbr",
        choices: VAAPI_RATE_CONTROLS,
        minimum: None,
        maximum: None,
        visible_when: None,
    },
    VideoOptionSpec {
        key: "quality",
        label: "Constant QP",
        kind: VideoOptionKind::Number,
        default: "23",
        choices: &[],
        minimum: Some(0.0),
        maximum: Some(52.0),
        visible_when: Some(VideoOptionVisibility {
            key: "rate_control",
            value: "cqp",
        }),
    },
    VideoOptionSpec {
        key: "maxrate",
        label: "Maximum bitrate (kbit/s)",
        kind: VideoOptionKind::Number,
        default: "2400",
        choices: &[],
        minimum: Some(1.0),
        maximum: None,
        // CBR and VBR use this value. It remains visible for CQP as well so
        // switching rate-control modes does not discard the user's value.
        visible_when: None,
    },
];
const VP9_SETTINGS: &[VideoOptionSpec] = &[
    VideoOptionSpec {
        key: "rate_control",
        label: "Rate control",
        kind: VideoOptionKind::Select,
        default: "crf",
        choices: X264_RATE_CONTROLS,
        minimum: None,
        maximum: None,
        visible_when: None,
    },
    VideoOptionSpec {
        key: "quality",
        label: "Quality",
        kind: VideoOptionKind::Number,
        default: "31",
        choices: &[],
        minimum: Some(0.0),
        maximum: Some(63.0),
        visible_when: Some(VideoOptionVisibility {
            key: "rate_control",
            value: "crf",
        }),
    },
    VideoOptionSpec {
        key: "deadline",
        label: "Encoding mode",
        kind: VideoOptionKind::Select,
        default: "good",
        choices: VP9_DEADLINES,
        minimum: None,
        maximum: None,
        visible_when: None,
    },
    VideoOptionSpec {
        key: "cpu-used",
        label: "Speed",
        kind: VideoOptionKind::Number,
        default: "4",
        choices: &[],
        minimum: Some(0.0),
        maximum: Some(8.0),
        visible_when: None,
    },
    VideoOptionSpec {
        key: "row-mt",
        label: "Row multithreading",
        kind: VideoOptionKind::Select,
        default: "auto",
        choices: ROW_MT,
        minimum: None,
        maximum: None,
        visible_when: None,
    },
    MAXRATE,
];
const SVT_AV1_PRESETS: &[VideoOptionChoice] = &[
    VideoOptionChoice {
        value: "0",
        label: "0 (slowest)",
    },
    VideoOptionChoice {
        value: "1",
        label: "1",
    },
    VideoOptionChoice {
        value: "2",
        label: "2",
    },
    VideoOptionChoice {
        value: "3",
        label: "3",
    },
    VideoOptionChoice {
        value: "4",
        label: "4",
    },
    VideoOptionChoice {
        value: "5",
        label: "5",
    },
    VideoOptionChoice {
        value: "6",
        label: "6",
    },
    VideoOptionChoice {
        value: "7",
        label: "7",
    },
    VideoOptionChoice {
        value: "8",
        label: "8 (default)",
    },
    VideoOptionChoice {
        value: "9",
        label: "9",
    },
    VideoOptionChoice {
        value: "10",
        label: "10",
    },
    VideoOptionChoice {
        value: "11",
        label: "11",
    },
    VideoOptionChoice {
        value: "12",
        label: "12 (requires real-time mode)",
    },
    VideoOptionChoice {
        value: "13",
        label: "13 (requires real-time mode)",
    },
];
const SVT_AV1_SETTINGS: &[VideoOptionSpec] = &[
    VideoOptionSpec {
        key: "rtc",
        label: "Real-time mode",
        kind: VideoOptionKind::Select,
        default: "0",
        choices: &[
            VideoOptionChoice {
                value: "0",
                label: "Disabled",
            },
            VideoOptionChoice {
                value: "1",
                label: "Enabled",
            },
        ],
        minimum: None,
        maximum: None,
        visible_when: None,
    },
    VideoOptionSpec {
        key: "preset",
        label: "Preset",
        kind: VideoOptionKind::Select,
        default: "8",
        choices: SVT_AV1_PRESETS,
        minimum: None,
        maximum: None,
        visible_when: None,
    },
    VideoOptionSpec {
        key: "quality",
        label: "Quality",
        kind: VideoOptionKind::Number,
        default: "30",
        choices: &[],
        minimum: Some(0.0),
        maximum: Some(63.0),
        visible_when: None,
    },
    MAXRATE,
];
const UNCOMPRESSED_VIDEO_SETTINGS: &[VideoOptionSpec] = &[];
const GENERIC_SETTINGS: &[VideoOptionSpec] = &[MAXRATE];

pub fn video_option_specs(codec: &str) -> &'static [VideoOptionSpec] {
    if !video_codec_uses_bitrate(codec) {
        UNCOMPRESSED_VIDEO_SETTINGS
    } else if codec.contains("x264") || codec.contains("x265") {
        X264_SETTINGS
    } else if codec.ends_with("_nvenc") {
        NVENC_SETTINGS
    } else if codec.ends_with("_qsv") {
        QSV_SETTINGS
    } else if codec.ends_with("_vaapi") {
        VAAPI_SETTINGS
    } else if codec == "libvpx-vp9" {
        VP9_SETTINGS
    } else if codec == "libsvtav1" {
        SVT_AV1_SETTINGS
    } else {
        GENERIC_SETTINGS
    }
}

pub fn video_codec_uses_bitrate(codec: &str) -> bool {
    !matches!(
        codec,
        "rawvideo" | "v210" | "r210" | "v308" | "v408" | "v410"
    )
}

pub fn audio_codec_uses_bitrate(codec: &str) -> bool {
    !codec.starts_with("pcm_") && !matches!(codec, "alac" | "flac" | "truehd")
}

const MANAGED_AUDIO_OPTIONS: &[&str] = &[
    "ab",
    "ac",
    "ar",
    "b",
    "channel_layout",
    "ch_layout",
    "flags",
    "request_sample_fmt",
    "sample_fmt",
    "time_base",
];

/// Applies FFmpeg AVOptions directly to an audio encoder context.
/// Setting options this way makes it impossible for an unrecognised entry to
/// be silently left behind in a dictionary by `avcodec_open2`.
pub(crate) fn apply_audio_encoder_options(
    context: &mut codec::encoder::audio::Audio,
    codec: codec::codec::Codec,
    options: &AudioOptions,
) -> Result<(), String> {
    for (key, value) in options {
        if key.trim().is_empty() || value.trim().is_empty() {
            return Err("audio option names and values must not be empty".to_string());
        }

        if MANAGED_AUDIO_OPTIONS.contains(&key.as_str()) {
            return Err(format!(
                "audio option {key:?} is managed by ffplayout and cannot be overridden"
            ));
        }

        let key_c = CString::new(key.as_str())
            .map_err(|_| format!("audio option name {key:?} contains a NUL byte"))?;
        let value_c = CString::new(value.as_str())
            .map_err(|_| format!("audio option {key:?} contains a NUL byte"))?;

        let result = unsafe {
            let context_ptr = context.as_mut_ptr().cast();
            let option_flags = ffmpeg_next::ffi::AV_OPT_FLAG_ENCODING_PARAM
                | ffmpeg_next::ffi::AV_OPT_FLAG_AUDIO_PARAM;
            if ffmpeg_next::ffi::av_opt_find(
                context_ptr,
                key_c.as_ptr(),
                ptr::null(),
                option_flags,
                ffmpeg_next::ffi::AV_OPT_SEARCH_CHILDREN,
            )
            .is_null()
            {
                return Err(format!(
                    "unsupported audio option {key:?} for codec {:?}",
                    codec.name()
                ));
            }
            ffmpeg_next::ffi::av_opt_set(
                context_ptr,
                key_c.as_ptr(),
                value_c.as_ptr(),
                ffmpeg_next::ffi::AV_OPT_SEARCH_CHILDREN,
            )
        };

        if result < 0 {
            return Err(format!(
                "invalid value {value:?} for audio option {key:?}: {}",
                ffmpeg_next::Error::from(result)
            ));
        }
    }

    Ok(())
}

pub fn validate_audio_options(
    codec_name: &str,
    options: &AudioOptions,
    sample_rate: u32,
    bit_rate: u64,
) -> Result<(), String> {
    if options.is_empty() {
        return Ok(());
    }

    validate_audio_options_for_layout(
        codec_name,
        options,
        sample_rate,
        bit_rate,
        ProgramAudioLayout::Stereo,
    )
}

pub fn validate_audio_options_for_layout(
    codec_name: &str,
    options: &AudioOptions,
    sample_rate: u32,
    bit_rate: u64,
    layout: ProgramAudioLayout,
) -> Result<(), String> {
    let codec = codec::encoder::find_by_name(codec_name)
        .ok_or_else(|| format!("audio encoder {codec_name:?} not found"))?;
    if codec.medium() != ffmpeg_next::media::Type::Audio {
        return Err(format!("encoder {codec_name:?} is not an audio encoder"));
    }

    let context = audio_encoder_context(
        codec,
        options,
        sample_rate,
        bit_rate,
        Rational(1, sample_rate as i32),
        layout.ffmpeg(),
        false,
    )?;
    context
        .open_as(codec)
        .map_err(|error| format!("invalid audio encoder options for {codec_name:?}: {error}"))?;
    Ok(())
}

/// Shared by validation and output creation, including sample-format selection.
pub(crate) fn audio_encoder_context(
    codec: codec::codec::Codec,
    options: &AudioOptions,
    sample_rate: u32,
    bit_rate: u64,
    time_base: Rational,
    channel_layout: ChannelLayout,
    global_header: bool,
) -> Result<codec::encoder::audio::Audio, String> {
    if sample_rate == 0 || sample_rate > i32::MAX as u32 {
        return Err("audio sample rate must be a positive FFmpeg sample rate".to_string());
    }

    let mut context = codec::context::Context::new_with_codec(codec)
        .encoder()
        .audio()
        .map_err(|error| error.to_string())?;
    let input_format = engine_audio_sample_format();
    let sample_format = match codec.audio().map_err(|error| error.to_string())?.formats() {
        Some(formats) => {
            let formats: Vec<_> = formats.collect();
            formats
                .iter()
                .copied()
                .find(|format| *format == input_format)
                .or_else(|| formats.first().copied())
                .ok_or_else(|| {
                    format!("audio encoder {:?} reports no sample formats", codec.name())
                })?
        }
        None => input_format,
    };
    context.set_rate(sample_rate as i32);
    context.set_channel_layout(channel_layout);
    context.set_format(sample_format);
    context.set_time_base(time_base);

    if audio_codec_uses_bitrate(codec.name()) {
        context.set_bit_rate(
            usize::try_from(bit_rate)
                .map_err(|_| "audio bitrate exceeds platform limits".to_string())?,
        );
    }

    if global_header {
        context.set_flags(codec::flag::Flags::GLOBAL_HEADER);
    }
    apply_audio_encoder_options(&mut context, codec, options)?;

    Ok(context)
}

pub(crate) fn engine_audio_sample_format() -> Sample {
    Sample::F32(SampleType::Planar)
}

pub fn video_option_defaults(codec: &str) -> VideoOptions {
    video_option_specs(codec)
        .iter()
        .map(|setting| (setting.key.to_string(), setting.default.to_string()))
        .collect()
}

pub fn validate_video_options(codec: &str, options: &VideoOptions) -> Result<(), String> {
    let specs = video_option_specs(codec);

    for (key, value) in options {
        let Some(spec) = specs.iter().find(|spec| spec.key == key) else {
            return Err(format!(
                "unsupported video option {key:?} for codec {codec:?}"
            ));
        };

        if !video_option_is_visible(spec, options) {
            continue;
        }

        if spec.kind == VideoOptionKind::Select
            && !spec.choices.iter().any(|choice| choice.value == value)
        {
            return Err(format!(
                "unsupported value {value:?} for video option {key:?}"
            ));
        }

        if spec.kind == VideoOptionKind::Number {
            let number = value
                .parse::<f64>()
                .map_err(|_| format!("video option {key:?} must be a number"))?;
            if !number.is_finite()
                || spec.minimum.is_some_and(|minimum| number < minimum)
                || spec.maximum.is_some_and(|maximum| number > maximum)
            {
                return Err(format!("video option {key:?} is outside its allowed range"));
            }
        }
    }

    for spec in specs {
        // Older profiles omit these settings and use the encoder defaults.
        if matches!(spec.key, "tune" | "rtc") {
            continue;
        }
        if video_option_is_visible(spec, options) && !options.contains_key(spec.key) {
            return Err(format!(
                "missing video option {:?} for codec {codec:?}",
                spec.key
            ));
        }
    }

    if codec == "libsvtav1"
        && options.get("rtc").is_some_and(|value| value == "1")
        && options
            .get("preset")
            .and_then(|value| value.parse::<u8>().ok())
            .is_some_and(|preset| preset < 7)
    {
        return Err("SVT-AV1 real-time mode requires a preset from 7 to 13".into());
    }

    Ok(())
}

fn video_option_is_visible(spec: &VideoOptionSpec, options: &VideoOptions) -> bool {
    spec.visible_when.is_none_or(|condition| {
        options
            .get(condition.key)
            .is_some_and(|value| value == condition.value)
    })
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Quiet,
    Panic,
    Fatal,
    Error,
    #[default]
    Warning,
    Info,
    Verbose,
    Debug,
    Trace,
}

impl LogLevel {
    pub(crate) fn as_ffmpeg_level(self) -> FfmpegLevel {
        match self {
            Self::Quiet => FfmpegLevel::Quiet,
            Self::Panic => FfmpegLevel::Panic,
            Self::Fatal => FfmpegLevel::Fatal,
            Self::Error => FfmpegLevel::Error,
            Self::Warning => FfmpegLevel::Warning,
            Self::Info => FfmpegLevel::Info,
            Self::Verbose => FfmpegLevel::Verbose,
            Self::Debug => FfmpegLevel::Debug,
            Self::Trace => FfmpegLevel::Trace,
        }
    }
}

impl FromStr for LogLevel {
    type Err = String;

    fn from_str(level: &str) -> Result<Self, Self::Err> {
        match level.to_ascii_lowercase().as_str() {
            "quiet" | "off" => Ok(Self::Quiet),
            "panic" => Ok(Self::Panic),
            "fatal" => Ok(Self::Fatal),
            "error" => Ok(Self::Error),
            "warn" | "warning" => Ok(Self::Warning),
            "info" => Ok(Self::Info),
            "verbose" => Ok(Self::Verbose),
            "debug" => Ok(Self::Debug),
            "trace" => Ok(Self::Trace),
            _ => Err(format!("unsupported log level {level:?}")),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LogoConfig {
    pub high_quality: bool,
    pub cache_mib: u32,
    pub path: String,
    pub scale: Option<String>,
    pub opacity: f64,
    pub position: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextConfig {
    pub text: Option<String>,
    pub use_filename: bool,
    pub filename_regex: Option<String>,
    pub font_family: Option<String>,
    pub font_weight: TextWeight,
    pub font_size: f32,
    pub line_spacing: f32,
    pub text_color: RgbaColor,
    pub opacity: f64,
    pub position_x: TextPosition,
    pub position_y: TextPosition,
    pub background: Option<TextBackgroundConfig>,
    pub scroll: TextScroll,
    pub scroll_repeat: i32,
    pub fade_in_seconds: f64,
    pub fade_out_seconds: f64,
}

impl Default for TextConfig {
    fn default() -> Self {
        Self {
            text: None,
            use_filename: false,
            filename_regex: None,
            font_family: None,
            font_weight: TextWeight::Normal,
            font_size: 48.0,
            line_spacing: 0.0,
            text_color: RgbaColor::opaque(255, 255, 255),
            opacity: 1.0,
            position_x: TextPosition::Pixels(32),
            position_y: TextPosition::Pixels(32),
            background: None,
            scroll: TextScroll::None,
            scroll_repeat: -1,
            fade_in_seconds: 0.0,
            fade_out_seconds: 0.0,
        }
    }
}

pub use ff_graphics::style::{
    RgbaColor, TextBackgroundConfig, TextPosition, TextScroll, TextWeight,
};

#[derive(Debug, Clone, Default)]
pub struct TextOverlayState {
    inner: Arc<RwLock<TextOverlayStateInner>>,
}

#[derive(Debug, Clone, Default)]
struct TextOverlayStateInner {
    revision: u64,
    config: Option<TextConfig>,
    start_pts: Option<i64>,
}

impl TextOverlayState {
    pub fn set(&self, config: Option<TextConfig>) {
        let mut inner = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        inner.revision = inner.revision.wrapping_add(1);
        inner.config = config;
        inner.start_pts = None;
    }

    pub fn clear(&self) {
        self.set(None);
    }

    pub(crate) fn snapshot_at(&self, pts: i64) -> TextOverlaySnapshot {
        // Fast path with a read lock: this is called once per rendered frame,
        // the write lock is only needed right after a new config was set.
        {
            let inner = self.inner.read().unwrap_or_else(PoisonError::into_inner);

            if inner.config.is_none() || inner.start_pts.is_some() {
                return TextOverlaySnapshot {
                    revision: inner.revision,
                    config: inner.config.clone(),
                    start_pts: inner.start_pts,
                };
            }
        }

        let mut inner = self.inner.write().unwrap_or_else(PoisonError::into_inner);

        if inner.config.is_some() && inner.start_pts.is_none() {
            inner.start_pts = Some(pts);
        }
        TextOverlaySnapshot {
            revision: inner.revision,
            config: inner.config.clone(),
            start_pts: inner.start_pts,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct TextOverlaySnapshot {
    pub revision: u64,
    pub config: Option<TextConfig>,
    pub start_pts: Option<i64>,
}

/// Accept the conventional decimal names for broadcast rates at the API boundary.
pub fn program_frame_rate(fps: f64) -> Option<Rational> {
    if !(1.0..=f64::from(i32::MAX)).contains(&fps) {
        return None;
    }

    for (nominal, label) in [(24, 23.976), (30, 29.97), (48, 47.952), (60, 59.94)] {
        let rate = Rational(nominal * 1000, 1001);
        if (fps - label).abs() < 1e-9
            || (fps - f64::from(rate)).abs() < 1e-9
            || (nominal == 24 && (fps - 23.98).abs() < 1e-9)
        {
            return Some(rate);
        }
    }

    Some(Rational::from(fps))
}

impl OutputConfig {
    pub fn frame_rate(&self) -> Rational {
        self.video_time_base.invert()
    }

    pub fn new(width: u32, height: u32, fps: u32, sample_rate: u32) -> Self {
        Self::with_frame_rate(width, height, Rational(fps as i32, 1), sample_rate)
    }

    pub fn with_frame_rate(
        width: u32,
        height: u32,
        frame_rate: Rational,
        sample_rate: u32,
    ) -> Self {
        Self {
            destinations: Vec::new(),
            forward_listener: None,
            forward_mode: crate::ForwardMode::Auto,
            forward_resize: false,
            delivery_enabled: true,
            encoding_revision: String::new(),
            destination_revision: String::new(),
            stream_endpoint: None,
            output_status: crate::OutputStatus::default(),
            encoding_source: None,
            encode_destination_audio: false,
            input_size: None,
            width,
            height,
            desktop_window_size: None,
            desktop_fullscreen: false,
            output_timing_diagnostics: false,
            sample_rate,
            program_audio_layout: ProgramAudioLayout::default(),
            video_time_base: frame_rate.invert(),
            audio_time_base: Rational(1, sample_rate as i32),
            audio_effects: AudioEffectsControl::default(),
            loudness_scope: crate::LoudnessScope::Off,
            live_loudness: LiveLoudnessConfig::default(),
            live_loudness_control: LiveLoudnessControl::new(false, LiveLoudnessConfig::default()),
            audio_level_callback: None,
            audio_frame_callback: None,
            loudness_meter_control: LoudnessMeterControl::default(),
            logo: None,
            logo_control: crate::LogoControl::default(),
            text: None,
            text_overlay_state: TextOverlayState::default(),
            manual_graphics: crate::ManualGraphics::default(),
            graphics_preparation: Default::default(),
            stream_type: StreamType::Rtmp,
            stream_format: String::new(),
            video_codec: "libx264".to_string(),
            video_options: video_option_defaults("libx264"),
            protocol_options: BTreeMap::new(),
            hls_http_auth: Ok(None),
            muxer_options: BTreeMap::new(),
            metadata_options: BTreeMap::new(),
            audio_codec: "aac".to_string(),
            audio_options: AudioOptions::new(),
            audio_bitrate: 128_000,
            audio_output_mode: AudioOutputMode::default(),
            audio_track_settings: Default::default(),
            ffmpeg_log_level: LogLevel::Warning,
            ingest_log_level: LogLevel::Warning,
            ffmpeg_ignore_lines: Vec::new(),
            channel_id: None,
            desktop_control_callback: None,
            recording: None,
        }
    }

    pub fn with_volume(mut self, volume: f64) -> anyhow::Result<Self> {
        self.audio_effects = AudioEffectsControl::new(volume)?;

        Ok(self)
    }

    pub fn with_audio_effects(mut self, audio_effects: AudioEffectsControl) -> Self {
        self.audio_effects = audio_effects;
        self
    }

    pub fn with_program_audio_layout(mut self, layout: ProgramAudioLayout) -> Self {
        self.program_audio_layout = layout;

        self
    }

    pub fn with_audio_output_mode(mut self, mode: AudioOutputMode) -> Self {
        self.audio_output_mode = mode;

        self
    }

    pub fn with_audio_track_settings(
        mut self,
        stereo: AudioTrackSettings,
        surround: AudioTrackSettings,
    ) -> Self {
        self.audio_track_settings = [stereo, surround];

        self
    }

    pub(crate) fn audio_track(&self, layout: ProgramAudioLayout) -> &AudioTrackSettings {
        &self.audio_track_settings[usize::from(layout == ProgramAudioLayout::Surround51)]
    }

    pub fn with_loudness_scope(mut self, scope: crate::LoudnessScope) -> Self {
        self.loudness_scope = scope;

        self
    }

    pub fn with_live_loudness(mut self, live_loudness: LiveLoudnessConfig) -> Self {
        self.live_loudness = live_loudness;
        self
    }

    pub fn with_live_loudness_control(mut self, control: LiveLoudnessControl) -> Self {
        self.live_loudness_control = control;
        self
    }

    pub fn with_audio_level_callback(mut self, callback: Option<AudioLevelCallback>) -> Self {
        self.audio_level_callback = callback;
        self
    }

    pub fn with_audio_frame_callback(mut self, callback: Option<AudioFrameCallback>) -> Self {
        self.audio_frame_callback = callback;
        self
    }

    pub fn with_loudness_meter_control(mut self, control: LoudnessMeterControl) -> Self {
        self.loudness_meter_control = control;
        self
    }

    pub fn with_desktop_fullscreen(mut self, fullscreen: bool) -> Self {
        self.desktop_fullscreen = fullscreen;
        self
    }

    pub fn with_desktop_control_callback(mut self, callback: DesktopControlCallback) -> Self {
        self.desktop_control_callback = Some(callback);
        self
    }

    pub fn with_logo(mut self, logo: Option<LogoConfig>) -> Self {
        self.logo = logo;
        self
    }

    pub fn with_text(mut self, text: Option<TextConfig>) -> Self {
        self.text = text;
        self
    }

    pub fn with_text_overlay_state(mut self, text_overlay_state: TextOverlayState) -> Self {
        self.text_overlay_state = text_overlay_state;
        self
    }

    pub fn with_stream_type(mut self, stream_type: StreamType) -> Self {
        self.stream_type = stream_type;
        self
    }

    pub fn with_stream_format(mut self, stream_format: String) -> Self {
        self.stream_format = stream_format;
        self
    }

    pub fn with_encoding(
        mut self,
        video_codec: String,
        video_options: VideoOptions,
        audio_codec: String,
        audio_options: AudioOptions,
        audio_bitrate: u64,
    ) -> Self {
        self.video_codec = video_codec;
        self.video_options = video_options;
        self.audio_codec = audio_codec;
        self.audio_options = audio_options;
        self.audio_bitrate = audio_bitrate;
        self
    }

    pub fn with_muxer_options(mut self, muxer_options: BTreeMap<String, String>) -> Self {
        self.muxer_options = muxer_options;
        self
    }

    pub fn with_metadata_options(mut self, metadata_options: BTreeMap<String, String>) -> Self {
        self.metadata_options = metadata_options;
        self
    }

    pub fn with_protocol_options(mut self, protocol_options: BTreeMap<String, String>) -> Self {
        self.protocol_options = protocol_options;
        self
    }

    pub fn with_recording(mut self, recording: Option<RecordingConfig>) -> Self {
        self.recording = recording;
        self
    }

    pub fn video_option(&self, key: &str) -> Option<&str> {
        self.video_options.get(key).map(String::as_str)
    }

    pub fn video_maxrate(&self) -> u64 {
        self.video_option("maxrate")
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(2_400)
            .saturating_mul(1_000)
    }

    pub fn with_logging(mut self, ffmpeg_log_level: LogLevel, ingest_log_level: LogLevel) -> Self {
        self.ffmpeg_log_level = ffmpeg_log_level;
        self.ingest_log_level = ingest_log_level;
        self
    }

    pub fn with_ffmpeg_ignore_lines(mut self, ignore_lines: Vec<String>) -> Self {
        self.ffmpeg_ignore_lines = ignore_lines;
        self
    }

    pub fn with_channel_id(mut self, channel_id: i32) -> Self {
        self.channel_id = Some(channel_id);
        self
    }
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self::new(1024, 576, 25, 48_000)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputSize {
    pub width: u32,
    pub height: u32,
}

impl FromStr for OutputSize {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (width, height) = value
            .split_once(':')
            .or_else(|| value.split_once('x'))
            .ok_or_else(|| "size must use WIDTH:HEIGHT or WIDTHxHEIGHT".to_string())?;
        let width = width
            .parse::<u32>()
            .map_err(|_| "width must be a positive integer".to_string())?;
        let height = height
            .parse::<u32>()
            .map_err(|_| "height must be a positive integer".to_string())?;
        if width == 0 || height == 0 {
            return Err("width and height must be greater than zero".to_string());
        }

        if width % 2 != 0 || height % 2 != 0 {
            return Err("width and height must be even for YUV420 output".to_string());
        }

        Ok(Self { width, height })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use ffmpeg_next::Rational;

    use super::{
        OutputSize, StreamType, audio_codec_uses_bitrate, program_frame_rate,
        validate_audio_options, validate_output_protocol_options, validate_video_options,
        video_codec_uses_bitrate, video_option_defaults,
    };

    #[test]
    fn fractional_program_rates_use_exact_broadcast_ratios() {
        assert_eq!(program_frame_rate(23.976), Some(Rational(24_000, 1001)));
        assert_eq!(program_frame_rate(23.98), Some(Rational(24_000, 1001)));
        assert_eq!(program_frame_rate(29.97), Some(Rational(30_000, 1001)));
        assert_eq!(program_frame_rate(59.94), Some(Rational(60_000, 1001)));
        assert_eq!(program_frame_rate(25.0), Some(Rational(25, 1)));
        assert_eq!(program_frame_rate(60.0), Some(Rational(60, 1)));
        assert_eq!(program_frame_rate(f64::from(i32::MAX) + 1.0), None);
        assert_eq!(program_frame_rate(f64::NAN), None);
    }

    #[test]
    fn validates_srt_latency_and_udp_packet_size() {
        assert!(
            validate_output_protocol_options(
                StreamType::Srt,
                "srt://example.invalid:9000",
                &BTreeMap::from([("latency".to_string(), "2000000".to_string())]),
            )
            .is_ok()
        );
        assert!(
            validate_output_protocol_options(
                StreamType::Udp,
                "udp://239.0.0.1:1234",
                &BTreeMap::from([("pkt_size".to_string(), "1316".to_string())]),
            )
            .is_ok()
        );
    }

    #[test]
    fn validates_srt_passphrase_without_logging_or_transforming_it() {
        assert!(
            validate_output_protocol_options(
                StreamType::Srt,
                "srt://example.invalid:9000",
                &BTreeMap::from([(
                    "passphrase".to_string(),
                    "a sufficiently long secret".to_string(),
                )]),
            )
            .is_ok()
        );
    }

    #[test]
    fn rejects_unknown_mismatched_and_managed_protocol_options() {
        let option =
            |name: &str, value: &str| BTreeMap::from([(name.to_string(), value.to_string())]);
        assert!(
            validate_output_protocol_options(
                StreamType::Srt,
                "srt://example.invalid:9000",
                &option("latnecy", "2000000"),
            )
            .is_err()
        );
        assert!(
            validate_output_protocol_options(
                StreamType::Udp,
                "srt://example.invalid:9000",
                &option("pkt_size", "1316"),
            )
            .is_err()
        );
        assert!(
            validate_output_protocol_options(
                StreamType::Rtmp,
                "rtmp://example.invalid/live",
                &option("rw_timeout", "0"),
            )
            .is_err()
        );
        assert!(
            validate_output_protocol_options(
                StreamType::Srt,
                "srt://example.invalid:9000",
                &option("mode", "listener"),
            )
            .is_err()
        );
    }

    #[test]
    fn custom_outputs_use_the_transport_from_the_url() {
        assert!(
            validate_output_protocol_options(
                StreamType::Custom,
                "udp://239.0.0.1:1234",
                &BTreeMap::from([("pkt_size".to_string(), "1316".to_string())]),
            )
            .is_ok()
        );
        assert!(
            validate_output_protocol_options(
                StreamType::Custom,
                "rist://example.invalid:9000",
                &BTreeMap::from([("buffer_size".to_string(), "65536".to_string())]),
            )
            .is_err()
        );
    }

    #[test]
    fn parses_output_size_with_colon() {
        let size = "1280:720".parse::<OutputSize>().unwrap();
        assert_eq!(size.width, 1280);
        assert_eq!(size.height, 720);
    }

    #[test]
    fn parses_output_size_with_x() {
        let size = "1920x1080".parse::<OutputSize>().unwrap();
        assert_eq!(size.width, 1920);
        assert_eq!(size.height, 1080);
    }

    #[test]
    fn rejects_odd_output_size() {
        assert!("1023:576".parse::<OutputSize>().is_err());
        assert!("1024:575".parse::<OutputSize>().is_err());
    }

    #[test]
    fn vp9_options_include_realtime_controls() {
        let options = video_option_defaults("libvpx-vp9");

        assert_eq!(options.get("rate_control").map(String::as_str), Some("crf"));
        assert_eq!(options.get("deadline").map(String::as_str), Some("good"));
        assert_eq!(options.get("cpu-used").map(String::as_str), Some("4"));
        assert_eq!(options.get("row-mt").map(String::as_str), Some("auto"));
        assert!(validate_video_options("libvpx-vp9", &options).is_ok());
    }

    #[test]
    fn svt_av1_realtime_setting_is_optional_and_validated() {
        let mut options = video_option_defaults("libsvtav1");

        assert_eq!(options.get("preset").map(String::as_str), Some("8"));
        assert_eq!(options.get("quality").map(String::as_str), Some("30"));
        assert!(validate_video_options("libsvtav1", &options).is_ok());
        assert_eq!(options.get("rtc").map(String::as_str), Some("0"));

        options.remove("rtc");
        options.insert("preset".into(), "12".into());
        assert!(validate_video_options("libsvtav1", &options).is_ok());

        options.insert("rtc".into(), "1".into());
        assert!(validate_video_options("libsvtav1", &options).is_ok());

        options.insert("preset".into(), "6".into());
        assert!(validate_video_options("libsvtav1", &options).is_err());

        options.insert("preset".into(), "7".into());
        assert!(validate_video_options("libsvtav1", &options).is_ok());

        options.insert("rtc".into(), "2".into());
        assert!(validate_video_options("libsvtav1", &options).is_err());
    }

    #[test]
    fn uncompressed_codecs_do_not_use_bitrate_settings() {
        assert!(video_option_defaults("rawvideo").is_empty());
        assert!(!video_codec_uses_bitrate("rawvideo"));
        assert!(!audio_codec_uses_bitrate("pcm_s16le"));
        assert!(!audio_codec_uses_bitrate("flac"));
        assert!(audio_codec_uses_bitrate("aac"));
    }

    #[test]
    fn audio_validation_uses_actual_sample_rate_and_bitrate() {
        let options = [("cutoff".to_string(), "0".to_string())]
            .into_iter()
            .collect();
        assert!(validate_audio_options("adpcm_swf", &options, 44_100, 128_000).is_ok());
        assert!(validate_audio_options("adpcm_swf", &options, 48_000, 128_000).is_err());
        assert!(validate_audio_options("mp2", &options, 48_000, 128_000).is_ok());
        assert!(validate_audio_options("mp2", &options, 48_000, 129_000).is_err());
    }

    #[test]
    fn aac_encoder_opens_with_the_requested_mono_or_surround_layout() {
        ffmpeg_next::init().unwrap();

        let codec = ffmpeg_next::codec::encoder::find(ffmpeg_next::codec::Id::AAC).unwrap();
        let options = super::AudioOptions::default();

        for layout in [
            ffmpeg_next::ChannelLayout::MONO,
            ffmpeg_next::ChannelLayout::_5POINT1_BACK,
        ] {
            let encoder = super::audio_encoder_context(
                codec,
                &options,
                48_000,
                192_000,
                ffmpeg_next::Rational(1, 48_000),
                layout,
                true,
            )
            .unwrap()
            .open_as(codec)
            .unwrap();

            assert_eq!(encoder.channel_layout(), layout);
        }
    }

    #[test]
    fn audio_context_prefers_the_engine_sample_format() {
        let codec = ffmpeg_next::codec::encoder::find_by_name("libmp3lame").unwrap();
        let context = super::audio_encoder_context(
            codec,
            &Default::default(),
            44_100,
            192_000,
            ffmpeg_next::Rational(1, 44_100),
            ffmpeg_next::ChannelLayout::STEREO,
            true,
        )
        .unwrap();
        assert_eq!(context.format(), super::engine_audio_sample_format());
        assert_eq!(context.rate(), 44_100);
        assert_eq!(unsafe { (*context.as_ptr()).bit_rate }, 192_000);
        assert_eq!(context.time_base(), ffmpeg_next::Rational(1, 44_100));
        assert_ne!(
            unsafe { (*context.as_ptr()).flags }
                & ffmpeg_next::codec::flag::Flags::GLOBAL_HEADER.bits() as i32,
            0
        );
    }

    #[test]
    fn accepts_valid_aac_audio_options() {
        ffmpeg_next::init().ok();
        let options = [
            ("aac_coder".to_string(), "fast".to_string()),
            ("cutoff".to_string(), "18000".to_string()),
        ]
        .into_iter()
        .collect();

        assert!(validate_audio_options("aac", &options, 48_000, 128_000).is_ok());
    }

    #[test]
    fn accepts_valid_libopus_audio_options_when_available() {
        ffmpeg_next::init().ok();

        if ffmpeg_next::codec::encoder::find_by_name("libopus").is_none() {
            return;
        }

        let options = [("application".to_string(), "lowdelay".to_string())]
            .into_iter()
            .collect();

        assert!(validate_audio_options("libopus", &options, 48_000, 128_000).is_ok());
    }

    #[test]
    fn rejects_audio_options_managed_by_ffplayout() {
        ffmpeg_next::init().ok();
        let options = [("ar".to_string(), "44100".to_string())]
            .into_iter()
            .collect();

        assert!(
            validate_audio_options("aac", &options, 48_000, 128_000)
                .unwrap_err()
                .contains("managed by ffplayout")
        );
    }

    #[test]
    fn rejects_unknown_and_invalid_audio_encoder_options() {
        ffmpeg_next::init().ok();

        assert!(
            validate_audio_options(
                "aac",
                &[("aac_codre".to_string(), "fast".to_string())]
                    .into_iter()
                    .collect(),
                48_000,
                128_000,
            )
            .unwrap_err()
            .contains("unsupported audio option")
        );
        assert!(
            validate_audio_options(
                "aac",
                &[("aac_coder".to_string(), "not-a-coder".to_string())]
                    .into_iter()
                    .collect(),
                48_000,
                128_000,
            )
            .is_err()
        );
    }

    #[test]
    fn qsv_icq_uses_global_quality() {
        let mut options = video_option_defaults("h264_qsv");
        options.insert("rate_control".to_string(), "icq".to_string());

        assert_eq!(
            options.get("global_quality").map(String::as_str),
            Some("23")
        );
        assert!(validate_video_options("h264_qsv", &options).is_ok());
    }

    #[test]
    fn vaapi_cqp_uses_constant_qp() {
        let mut options = video_option_defaults("h264_vaapi");
        options.insert("rate_control".to_string(), "cqp".to_string());

        assert_eq!(options.get("quality").map(String::as_str), Some("23"));
        assert!(validate_video_options("h264_vaapi", &options).is_ok());
    }
}

#[cfg(test)]
mod tune_compatibility_tests {
    use super::*;

    #[test]
    fn existing_profiles_keep_default_tune_and_new_values_are_validated() {
        let mut options = video_option_defaults("libx264");
        options.remove("tune");
        assert!(validate_video_options("libx264", &options).is_ok());
        options.insert("tune".into(), "grain".into());
        assert!(validate_video_options("libx264", &options).is_ok());
        options.insert("tune".into(), "invalid".into());
        assert!(validate_video_options("libx264", &options).is_err());
    }
}
