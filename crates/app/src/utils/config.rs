use std::{
    collections::{BTreeMap, HashSet},
    fmt,
    path::PathBuf,
    str::FromStr,
};

use ff_engine::{HlsHttpAuth, SourceInputOptions};
use flexi_logger::Level;
use jiff::{civil::Time, tz::TimeZone};
use serde::{Deserialize, Serialize};
use tokio::{fs, io::AsyncReadExt};
use ts_rs::TS;

use crate::db::storage::Pool;
use crate::{
    ARGS,
    db::{handles, models},
    file::norm_abs_path,
    utils::{
        errors::ServiceError, paths::validate_directory_path,
        time_machine::deserialize_channel_timezone, time_to_sec,
    },
};

pub const DUMMY_LEN: f64 = 60.0;
pub(crate) const ENGINE_AUDIO_SAMPLE_RATE: u32 = 48_000;

pub(crate) const MOQ_CANVAS_2D: &str = "moq_canvas_2d";
const HLS_HTTP_URL: &str = "hls_http_url";
const HLS_HTTP_AUTH: &str = "hls_http_auth";

const HLS_COPY_FIXED_PROFILE: &str = "hls_copy_fixed_profile";
pub(crate) const HLS_COPY_SOURCE_VARIANTS: &str = "hls_copy_source_variants";
const STREAM_COPY_TRANSCODE_FALLBACK: &str = "stream_copy_transcode_fallback";
pub(crate) const HLS_COPY_TRANSCODE_FALLBACK: &str = "hls_copy_transcode_fallback";
pub(crate) const HLS_COPY_CODEC_SWITCH: &str = "hls_copy_codec_switch";
const HLS_COPY_AUDIO_RENDITIONS: &str = "hls_copy_audio_renditions";

pub(crate) fn new_hls_muxer_options() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("ffplayout_packager".into(), "native".into()),
        ("hls_flags".into(), "program_date_time".into()),
    ])
}

#[derive(Debug, Clone, Default, Eq, PartialEq, Deserialize, Serialize, TS)]
#[ts(export, export_to = "playout_config.d.ts")]
#[serde(rename_all = "lowercase")]
pub enum OutputMode {
    Desktop,
    #[default]
    HLS,
    Stream,
    Moq,
    Device,
}

impl OutputMode {
    fn new(s: &str) -> Self {
        match s {
            "desktop" => Self::Desktop,
            "stream" => Self::Stream,
            "moq" => Self::Moq,
            "device" => Self::Device,
            _ => Self::HLS,
        }
    }
}

impl FromStr for OutputMode {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        match input {
            "desktop" => Ok(Self::Desktop),
            "hls" => Ok(Self::HLS),
            "stream" => Ok(Self::Stream),
            "moq" => Ok(Self::Moq),
            "device" => Ok(Self::Device),
            _ => Err("Use 'desktop', 'hls', 'stream', 'moq' or 'device'".to_string()),
        }
    }
}

impl fmt::Display for OutputMode {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match *self {
            OutputMode::Desktop => write!(f, "desktop"),
            OutputMode::HLS => write!(f, "hls"),
            OutputMode::Stream => write!(f, "stream"),
            OutputMode::Moq => write!(f, "moq"),
            OutputMode::Device => write!(f, "device"),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, Eq, PartialEq, TS)]
#[ts(export, export_to = "playout_config.d.ts")]
#[serde(rename_all = "lowercase")]
pub enum StreamType {
    #[default]
    Rtmp,
    Srt,
    Udp,
    Custom,
}

impl StreamType {
    fn ffmpeg_target(self) -> Option<ff_engine::FfmpegOutputTarget> {
        match self {
            Self::Rtmp => Some(ff_engine::FfmpegOutputTarget::Rtmp),
            Self::Srt => Some(ff_engine::FfmpegOutputTarget::Srt),
            Self::Udp => Some(ff_engine::FfmpegOutputTarget::Udp),
            Self::Custom => None,
        }
    }

    pub fn engine_stream_type(self) -> ff_engine::StreamType {
        match self {
            Self::Rtmp => ff_engine::StreamType::Rtmp,
            Self::Srt => ff_engine::StreamType::Srt,
            Self::Udp => ff_engine::StreamType::Udp,
            Self::Custom => ff_engine::StreamType::Custom,
        }
    }
}

impl FromStr for StreamType {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        match input {
            "rtmp" => Ok(Self::Rtmp),
            "srt" => Ok(Self::Srt),
            "udp" => Ok(Self::Udp),
            "custom" => Ok(Self::Custom),
            _ => Err("Use 'rtmp', 'srt', 'udp' or 'custom'".to_string()),
        }
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, Eq, PartialEq, TS)]
#[ts(export, export_to = "playout_config.d.ts")]
#[serde(rename_all = "lowercase")]
pub enum ProcessMode {
    Folder,
    #[default]
    Playlist,
}

impl ProcessMode {
    fn new(s: &str) -> Self {
        match s {
            "folder" => Self::Folder,
            _ => Self::Playlist,
        }
    }
}

impl fmt::Display for ProcessMode {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match *self {
            ProcessMode::Folder => write!(f, "folder"),
            ProcessMode::Playlist => write!(f, "playlist"),
        }
    }
}

impl FromStr for ProcessMode {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        match input {
            "folder" => Ok(Self::Folder),
            "playlist" => Ok(Self::Playlist),
            _ => Err("Use 'folder' or 'playlist'".to_string()),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, TS)]
pub struct Template {
    pub sources: Vec<Source>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, TS)]
pub struct Source {
    #[ts(type = "string")]
    pub start: Time,
    #[ts(type = "string")]
    pub duration: Time,
    pub shuffle: bool,
    pub paths: Vec<PathBuf>,
}

/// Channel Config
///
/// This we init ones, when ffplayout is starting and use them globally in the hole program.
#[derive(Debug, Default, Clone, Deserialize, Serialize, TS)]
#[ts(export, export_to = "playout_config.d.ts")]
pub struct PlayoutConfig {
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub channel: Channel,
    pub general: General,
    pub mail: Mail,
    #[serde(default)]
    pub notification: Notification,
    pub logging: Logging,
    pub processing: Processing,
    pub audio: Audio,
    pub ingest: Ingest,
    pub playlist: Playlist,
    #[serde(default)]
    #[ts(
        type = "{ protocol_options: Record<string, string>, demuxer_options: Record<string, string> }"
    )]
    pub source: SourceInputOptions,
    pub storage: Storage,
    pub text: Text,
    pub task: Task,
    pub recording: Recording,
    #[serde(alias = "out")]
    pub output: Output,
    #[serde(default)]
    pub program: Option<ProgramFormat>,
    // Additional configured instances, including disabled ones.
    #[serde(default)]
    pub outputs: Vec<Output>,
}

#[derive(Debug, Clone, Deserialize, Serialize, TS)]
#[ts(export, export_to = "playout_config.d.ts")]
pub struct ProgramFormat {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
}

impl ProgramFormat {
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.width == 0 || self.height == 0 || ff_engine::program_frame_rate(self.fps).is_none()
        {
            return Err("invalid program format".into());
        }

        Ok(())
    }
}

#[derive(Debug, Default, Clone, Copy, Deserialize, Serialize, TS, PartialEq, Eq)]
#[ts(export, export_to = "playout_config.d.ts")]
#[serde(rename_all = "snake_case")]
pub enum EncodingSource {
    HlsVariant,
    #[default]
    Stream,
    Encode,
}

#[derive(Debug, Default, Clone, Deserialize, Serialize, TS)]
#[ts(export, export_to = "playout_config.d.ts")]
pub struct Recording {
    pub enable: bool,
    pub source: EncodingSource,
    pub source_output_id: Option<i32>,
    pub variant: String,
    #[serde(default)]
    pub surround_audio: bool,
    pub path: String,
    pub segment_duration: u32,
    pub retention_days: u32,
    pub minimum_free_space_gb: u32,
    pub width: u32,
    pub height: u32,
    pub video_codec: String,
    pub video_options: BTreeMap<String, String>,
    pub audio_codec: String,
    #[serde(default)]
    pub audio_options: BTreeMap<String, String>,
    pub audio_bitrate: u32,
}

impl Recording {
    fn new(recording: &models::Recording) -> Self {
        Self {
            enable: recording.enabled,
            source: match recording.source.as_str() {
                "hls_variant" => EncodingSource::HlsVariant,
                "encode" => EncodingSource::Encode,
                _ => EncodingSource::Stream,
            },
            source_output_id: recording.source_output_id,
            variant: recording.hls_variant.clone(),
            surround_audio: recording.surround_audio,
            path: recording.path.clone(),
            segment_duration: u32::try_from(recording.segment_duration).unwrap_or(300),
            retention_days: u32::try_from(recording.retention_days).unwrap_or_default(),
            minimum_free_space_gb: u32::try_from(recording.minimum_free_space_gb)
                .unwrap_or_default(),
            width: u32::try_from(recording.width).unwrap_or_default(),
            height: u32::try_from(recording.height).unwrap_or_default(),
            video_codec: recording.video_codec.clone(),
            video_options: serde_json::from_str(&recording.video_options)
                .unwrap_or_else(|_| ff_engine::video_option_defaults(&recording.video_codec)),
            audio_codec: recording.audio_codec.clone(),
            audio_options: serde_json::from_str(&recording.audio_options).unwrap_or_default(),
            audio_bitrate: u32::try_from(recording.audio_bitrate).unwrap_or(128),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.enable {
            return Ok(());
        }
        validate_directory_path("Recording", &self.path)?;
        if !(30..=3600).contains(&self.segment_duration) {
            return Err(
                "recording segment duration must be between 30 and 3600 seconds".to_string(),
            );
        }
        if self.source == EncodingSource::HlsVariant && self.variant.trim().is_empty() {
            return Err("recording HLS variant must not be empty".to_string());
        }
        if self.source != EncodingSource::Encode && self.source_output_id.is_none() {
            return Err("recording source output must be selected".to_string());
        }
        if self.source == EncodingSource::Encode {
            if (self.width == 0) != (self.height == 0) {
                return Err(
                    "recording width and height must both be set or both be zero".to_string(),
                );
            }
            let capabilities = ff_engine::ffmpeg_capabilities();
            if !capabilities
                .video_codecs_for(ff_engine::FfmpegOutputTarget::Matroska)
                .iter()
                .any(|codec| codec.name == self.video_codec)
            {
                return Err("unsupported recording video codec".to_string());
            }
            if !capabilities
                .audio_codecs_for(ff_engine::FfmpegOutputTarget::Matroska)
                .iter()
                .any(|codec| codec.name == self.audio_codec && !codec.hardware)
            {
                return Err("unsupported recording audio codec".to_string());
            }
            ff_engine::validate_video_options(&self.video_codec, &self.video_options)?;
            ff_engine::validate_audio_options(
                &self.audio_codec,
                &self.audio_options,
                ENGINE_AUDIO_SAMPLE_RATE,
                u64::from(self.audio_bitrate) * 1_000,
            )?;
            if ff_engine::audio_codec_uses_bitrate(&self.audio_codec) && self.audio_bitrate == 0 {
                return Err("recording audio bitrate must be greater than zero".to_string());
            }
        }
        Ok(())
    }
}

#[derive(Debug, Default, Clone, Deserialize, Serialize, TS)]
pub struct Channel {
    pub logs: PathBuf,
    pub public: PathBuf,
    pub playlists: PathBuf,
    pub storage: PathBuf,
    pub shared: bool,
    #[ts(type = "string")]
    #[serde(
        default,
        deserialize_with = "deserialize_channel_timezone",
        serialize_with = "jiff::fmt::serde::tz::optional::serialize"
    )]
    pub timezone: Option<TimeZone>,
}

impl Channel {
    pub fn new(config: &models::GlobalSettings, channel: models::Channel) -> Self {
        Self {
            logs: PathBuf::from(config.logs.clone()),
            public: PathBuf::from(channel.public.clone()),
            playlists: PathBuf::from(channel.playlists.clone()),
            storage: PathBuf::from(channel.storage.clone()),
            shared: config.shared,
            timezone: channel.timezone,
        }
    }
}

#[derive(Debug, Default, Clone, Deserialize, Serialize, TS)]
#[ts(export, export_to = "playout_config.d.ts")]
pub struct General {
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub id: i32,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub channel_id: i32,
    pub stop_threshold: f64,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub generate: Option<Vec<String>>,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub ffmpeg_filters: Vec<String>,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub ffmpeg_libs: Vec<String>,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub ffmpeg_options: Vec<String>,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub template: Option<Template>,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub skip_validation: bool,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub validate: bool,
}

impl General {
    fn new(config: &models::Configuration) -> Self {
        Self {
            id: config.id,
            channel_id: config.channel_id,
            stop_threshold: config.general_stop_threshold,
            generate: None,
            ffmpeg_filters: vec![],
            ffmpeg_libs: vec![],
            ffmpeg_options: vec![],
            template: None,
            skip_validation: false,
            validate: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, TS)]
#[ts(export, export_to = "playout_config.d.ts")]
pub struct Mail {
    #[serde(skip_deserializing)]
    pub show: bool,
    pub subject: String,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub smtp_server: String,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub smtp_starttls: bool,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub smtp_user: String,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub smtp_password: String,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub smtp_port: u16,
    pub recipient: String,
    #[ts(type = "string")]
    pub mail_level: Level,
    pub interval: i64,
}

impl Mail {
    fn new(global: &models::GlobalSettings, config: &models::Configuration) -> Self {
        Self {
            show: !global.smtp_password.is_empty() && global.smtp_server != "mail.example.org",
            subject: config.mail_subject.clone(),
            smtp_server: global.smtp_server.clone(),
            smtp_starttls: global.smtp_starttls,
            smtp_user: global.smtp_user.clone(),
            smtp_password: global.smtp_password.clone(),
            smtp_port: global.smtp_port,
            recipient: config.mail_recipient.clone(),
            mail_level: string_to_log_level(config.mail_level.clone()),
            interval: config.mail_interval,
        }
    }
}

impl Default for Mail {
    fn default() -> Self {
        Mail {
            show: false,
            subject: String::default(),
            smtp_server: String::default(),
            smtp_starttls: bool::default(),
            smtp_user: String::default(),
            smtp_password: String::default(),
            smtp_port: 465,
            recipient: String::default(),
            mail_level: Level::Debug,
            interval: i64::default(),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, Deserialize, Serialize, TS, PartialEq, Eq)]
#[ts(export, export_to = "playout_config.d.ts")]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum NotificationLevel {
    Info,
    Warning,
    Error,
    #[default]
    Fatal,
}

impl fmt::Display for NotificationLevel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Info => "INFO",
            Self::Warning => "WARNING",
            Self::Error => "ERROR",
            Self::Fatal => "FATAL",
        })
    }
}

impl NotificationLevel {
    fn new(value: &str) -> Self {
        match value {
            "INFO" => Self::Info,
            "WARNING" => Self::Warning,
            "ERROR" => Self::Error,
            "FATAL" => Self::Fatal,
            invalid => {
                log::warn!(
                    target: "notification",
                    "Unknown notification level {invalid:?}; falling back to FATAL"
                );
                Self::Fatal
            }
        }
    }

    pub fn accepts(self, level: Level, fatal: bool) -> bool {
        match self {
            Self::Fatal => fatal,
            Self::Error => level <= Level::Error,
            Self::Warning => level <= Level::Warn,
            Self::Info => level <= Level::Info,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, TS)]
#[ts(export, export_to = "playout_config.d.ts")]
pub struct Notification {
    #[serde(skip_deserializing)]
    pub show: bool,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub server: String,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub token: String,
    pub topic: String,
    pub level: NotificationLevel,
    pub tags: String,
}

impl Notification {
    fn new(global: &models::GlobalSettings, config: &models::Configuration) -> Self {
        Self {
            show: !global.notification_server.is_empty(),
            server: global.notification_server.clone(),
            token: global.notification_token.clone(),
            topic: config.notification_topic.clone(),
            level: NotificationLevel::new(&config.notification_level),
            tags: config.notification_tags.clone(),
        }
    }
}

impl Default for Notification {
    fn default() -> Self {
        Self {
            show: false,
            server: String::new(),
            token: String::new(),
            topic: String::new(),
            level: NotificationLevel::Fatal,
            tags: String::new(),
        }
    }
}

#[cfg(test)]
mod notification_level_tests {
    use flexi_logger::Level;

    use super::NotificationLevel;

    #[test]
    fn fatal_notifications_only_accept_fatal_records() {
        assert!(NotificationLevel::Fatal.accepts(Level::Error, true));
        assert!(!NotificationLevel::Fatal.accepts(Level::Error, false));
    }

    #[test]
    fn error_notifications_include_fatal_and_regular_errors() {
        assert!(NotificationLevel::Error.accepts(Level::Error, true));
        assert!(NotificationLevel::Error.accepts(Level::Error, false));
        assert!(!NotificationLevel::Error.accepts(Level::Warn, false));
    }

    #[test]
    fn info_notifications_exclude_debug_and_trace_records() {
        assert!(NotificationLevel::Info.accepts(Level::Info, false));
        assert!(!NotificationLevel::Info.accepts(Level::Debug, false));
        assert!(!NotificationLevel::Info.accepts(Level::Trace, false));
    }

    #[test]
    fn unknown_notification_level_falls_back_to_fatal() {
        assert_eq!(NotificationLevel::new("INVALID"), NotificationLevel::Fatal);
    }
}

#[derive(Debug, Default, Clone, Deserialize, Serialize, TS)]
#[ts(export, export_to = "playout_config.d.ts")]
pub struct Logging {
    pub ffmpeg_level: String,
    pub ingest_level: String,
    pub detect_silence: bool,
    pub ignore_lines: Vec<String>,
}

impl Logging {
    fn new(config: &models::Configuration) -> Self {
        Self {
            ffmpeg_level: config.logging_ffmpeg_level.clone(),
            ingest_level: config.logging_ingest_level.clone(),
            detect_silence: config.logging_detect_silence,
            ignore_lines: config
                .logging_ignore
                .split(';')
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(String::from)
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, TS)]
#[ts(export, export_to = "playout_config.d.ts")]
pub struct Processing {
    pub mode: ProcessMode,
    #[serde(default)]
    pub stream_copy: bool,
    #[serde(default = "default_copy_audio_track")]
    pub stream_copy_audio_track: u32,
    pub add_logo: bool,
    pub logo: String,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub logo_path: String,
    pub logo_scale: String,
    pub logo_opacity: f64,
    pub logo_position: String,
    #[serde(default = "default_graphics_quality")]
    pub logo_high_quality: bool,
    #[serde(default = "default_graphics_cache_mib")]
    pub graphics_cache_mib: u32,
    #[serde(default)]
    pub vtt_enable: bool,
    #[serde(default)]
    pub vtt_dummy: Option<String>,
    #[serde(default = "default_vtt_name")]
    pub vtt_name: String,
    #[serde(default = "default_vtt_language")]
    pub vtt_language: String,
    #[serde(default)]
    pub vtt_default: bool,
}

impl Default for Processing {
    fn default() -> Self {
        Self {
            mode: ProcessMode::default(),
            stream_copy: false,
            stream_copy_audio_track: default_copy_audio_track(),
            add_logo: false,
            logo: String::new(),
            logo_path: String::new(),
            logo_scale: String::new(),
            logo_opacity: 0.0,
            logo_position: String::new(),
            logo_high_quality: true,
            graphics_cache_mib: 128,
            vtt_enable: false,
            vtt_dummy: None,
            vtt_name: String::new(),
            vtt_language: String::new(),
            vtt_default: false,
        }
    }
}

const fn default_copy_audio_track() -> u32 {
    1
}

fn default_graphics_quality() -> bool {
    true
}

fn default_graphics_cache_mib() -> u32 {
    128
}

fn default_vtt_name() -> String {
    "Subtitles".to_string()
}

fn default_vtt_language() -> String {
    "und".to_string()
}

impl Processing {
    fn new(config: &models::Configuration) -> Self {
        Self {
            mode: ProcessMode::new(&config.processing_mode),
            stream_copy: config.processing_stream_copy,
            stream_copy_audio_track: config.processing_stream_copy_audio_track,
            add_logo: config.processing_add_logo,
            logo: config.processing_logo.clone(),
            logo_path: config.processing_logo.clone(),
            logo_scale: config.processing_logo_scale.clone(),
            logo_opacity: config.processing_logo_opacity,
            logo_position: config.processing_logo_position.clone(),
            logo_high_quality: config.processing_logo_high_quality,
            graphics_cache_mib: config.processing_graphics_cache_mib,
            vtt_enable: config.processing_vtt_enable,
            vtt_dummy: config.processing_vtt_dummy.clone(),
            vtt_name: config.processing_vtt_name.clone(),
            vtt_language: config.processing_vtt_language.clone(),
            vtt_default: config.processing_vtt_default,
        }
    }

    pub fn hls_subtitle(&self) -> Result<Option<ff_engine::HlsSubtitle>, String> {
        if !self.vtt_enable {
            return Ok(None);
        }

        let subtitle = ff_engine::HlsSubtitle {
            name: self.vtt_name.trim().to_string(),
            language: self.vtt_language.trim().to_string(),
            default: self.vtt_default,
        };
        subtitle.validate()?;
        Ok(Some(subtitle))
    }
}

#[derive(Debug, Default, Clone, Deserialize, Serialize, TS)]
#[ts(export, export_to = "playout_config.d.ts")]
pub struct Audio {
    pub volume: f64,
    #[serde(default)]
    #[ts(type = "\"mono\" | \"stereo\" | \"5.1\" | null")]
    pub program_layout: Option<String>,
    #[ts(type = "\"all\" | \"live\" | \"off\"")]
    pub loudness_scope: String,
    pub compressor_ratio: f64,
    pub compressor_attack_ms: f64,
    pub compressor_hold_ms: f64,
    pub compressor_release_ms: f64,
    pub compressor_strong_release_ms: f64,
    pub compressor_knee_db: f64,
    pub pause_hold_ms: f64,
    pub pause_return_delay_ms: f64,
    pub loudness_output_max_correction_db: f64,
    pub loudness_output_gain_up_db_per_second: f64,
    pub loudness_output_gain_down_db_per_second: f64,

    pub compressor_threshold_dbfs: f64,
    pub pause_threshold_dbfs: f64,
    // Derived from loudness_scope.
    pub loudness_enable: bool,
    pub loudness_target_lufs: f64,
    pub loudness_dead_band_lu: f64,
    pub loudness_max_gain_db: f64,
    pub loudness_max_attenuation_db: f64,
    pub loudness_gain_up_db_per_second: f64,
    pub loudness_gain_down_db_per_second: f64,
    pub loudness_silence_gate_lufs: f64,
    pub loudness_true_peak_ceiling_dbtp: f64,
}

impl Audio {
    fn new(config: &models::Configuration) -> Self {
        Self {
            volume: config.processing_volume,
            program_layout: Some(config.processing_program_audio_layout.clone()),
            loudness_scope: config.processing_loudness_scope.clone(),
            compressor_ratio: config.processing_compressor_ratio,
            compressor_attack_ms: config.processing_compressor_attack_ms,
            compressor_hold_ms: config.processing_compressor_hold_ms,
            compressor_release_ms: config.processing_compressor_release_ms,
            compressor_strong_release_ms: config.processing_compressor_strong_release_ms,
            compressor_knee_db: config.processing_compressor_knee_db,
            pause_hold_ms: config.processing_pause_hold_ms,
            pause_return_delay_ms: config.processing_pause_return_delay_ms,
            loudness_output_max_correction_db: config.processing_loudness_output_max_correction_db,
            loudness_output_gain_up_db_per_second: config
                .processing_loudness_output_gain_up_db_per_second,
            loudness_output_gain_down_db_per_second: config
                .processing_loudness_output_gain_down_db_per_second,

            compressor_threshold_dbfs: config.processing_compressor_threshold_dbfs,
            pause_threshold_dbfs: config.processing_pause_threshold_dbfs,
            loudness_enable: config.processing_loudness_scope != "off",
            loudness_target_lufs: config.processing_loudness_target_lufs,
            loudness_dead_band_lu: config.processing_loudness_dead_band_lu,
            loudness_max_gain_db: config.processing_loudness_max_gain_db,
            loudness_max_attenuation_db: config.processing_loudness_max_attenuation_db,
            loudness_gain_up_db_per_second: config.processing_loudness_gain_up_db_per_second,
            loudness_gain_down_db_per_second: config.processing_loudness_gain_down_db_per_second,
            loudness_silence_gate_lufs: config.processing_loudness_silence_gate_lufs,
            loudness_true_peak_ceiling_dbtp: config.processing_loudness_true_peak_ceiling_dbtp,
        }
    }

    pub(crate) fn program_audio_layout(&self) -> Result<ff_engine::ProgramAudioLayout, String> {
        self.program_layout.as_deref().unwrap_or("stereo").parse()
    }
}

#[derive(Debug, Default, Clone, Deserialize, Serialize, TS)]
#[ts(export, export_to = "playout_config.d.ts")]
pub struct Ingest {
    pub listeners: Vec<LiveInput>,
}

fn default_auto_takeover() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, TS)]
#[ts(export, export_to = "playout_config.d.ts")]
pub struct LiveInput {
    #[serde(default = "default_auto_takeover")]
    pub auto_takeover: bool,
    #[serde(default = "default_live_idle_timeout_ms")]
    pub idle_timeout_ms: u32,
    pub id: i32,
    pub priority: i32,
    pub enabled: bool,
    pub name: String,
    pub backend: String,
    pub identifier: String,
    pub options: BTreeMap<String, String>,
    pub demuxer_options: BTreeMap<String, String>,
}

fn default_live_idle_timeout_ms() -> u32 {
    ff_engine::DEFAULT_LIVE_IDLE_TIMEOUT_MS
}

impl Default for LiveInput {
    fn default() -> Self {
        Self {
            auto_takeover: true,
            idle_timeout_ms: default_live_idle_timeout_ms(),
            id: 0,
            priority: 0,
            enabled: false,
            name: String::new(),
            backend: String::new(),
            identifier: String::new(),
            options: BTreeMap::new(),
            demuxer_options: BTreeMap::new(),
        }
    }
}

impl LiveInput {
    pub fn listen_port(&self) -> Result<u16, String> {
        match self.backend.as_str() {
            "rtmp" => parse_rtmp_ingest_port(&self.identifier),
            "srt" => {
                let url = reqwest::Url::parse(&self.identifier)
                    .map_err(|_| "invalid SRT listener URL".to_string())?;

                if url.scheme() != "srt"
                    || url.host_str().is_none()
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || url.query().is_some()
                    || url.fragment().is_some()
                    || !matches!(url.path(), "" | "/")
                {
                    return Err("SRT listener must use srt://host:port".to_string());
                }

                let port = url.port().ok_or("SRT listener must include a port")?;

                if port < MIN_INGEST_PORT {
                    return Err(format!("listener port must be at least {MIN_INGEST_PORT}"));
                }

                Ok(port)
            }
            _ => Err("unsupported live input backend".to_string()),
        }
    }
}

pub const MIN_INGEST_PORT: u16 = 1024;
pub const DEFAULT_INGEST_PORT: u16 = 1936;

/// Extract the explicit listen port from an RTMP ingest URL.
///
/// The RTMP listener must use an unprivileged port so every channel can be
/// started by the regular service user.
pub fn parse_rtmp_ingest_port(url: &str) -> Result<u16, String> {
    let authority_and_path = url
        .strip_prefix("rtmp://")
        .ok_or_else(|| "ingest URL must use the rtmp:// scheme".to_string())?;
    let authority = authority_and_path
        .split_once('/')
        .map(|(authority, _)| authority)
        .ok_or_else(|| "ingest URL must include a stream path".to_string())?;

    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, port) = rest
            .split_once("]:")
            .ok_or_else(|| "ingest URL must include a port".to_string())?;
        (host, port)
    } else {
        authority
            .rsplit_once(':')
            .ok_or_else(|| "ingest URL must include a port".to_string())?
    };

    if host.is_empty() {
        return Err("ingest URL must include a host".to_string());
    }

    let port = port
        .parse::<u16>()
        .map_err(|_| "ingest URL port must be between 1024 and 65535".to_string())?;
    if port < MIN_INGEST_PORT {
        return Err(format!(
            "ingest URL port must be between {MIN_INGEST_PORT} and 65535"
        ));
    }

    Ok(port)
}

#[derive(Debug, Default, Clone, Deserialize, Serialize, TS)]
#[ts(export, export_to = "playout_config.d.ts")]
pub struct Playlist {
    pub day_start: String,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub start_sec: Option<f64>,
    pub length: String,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub length_sec: Option<f64>,
    pub infinit: bool,
    #[serde(default)]
    pub database: bool,
    #[serde(default)]
    pub public_epg: bool,
}

impl Playlist {
    fn new(config: &models::Configuration) -> Self {
        Self {
            day_start: config.playlist_day_start.clone(),
            start_sec: None,
            length: config.playlist_length.clone(),
            length_sec: None,
            infinit: config.playlist_infinit,
            database: config.playlist_database,
            public_epg: config.playlist_public_epg,
        }
    }
}

#[derive(Debug, Default, Clone, Deserialize, Serialize, TS)]
#[ts(export, export_to = "playout_config.d.ts")]
pub struct Storage {
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub path: PathBuf,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub paths: Vec<PathBuf>,
    pub filler: String,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub filler_path: PathBuf,
    pub extensions: Vec<String>,
    pub shuffle: bool,
    #[serde(skip_deserializing)]
    pub shared_storage: bool,
}

impl Storage {
    fn new(config: &models::Configuration, path: PathBuf, shared_storage: bool) -> Self {
        Self {
            path,
            paths: vec![],
            filler: config.storage_filler.clone(),
            filler_path: PathBuf::from(config.storage_filler.clone()),
            extensions: config
                .storage_extensions
                .split(';')
                .map(String::from)
                .collect(),
            shuffle: config.storage_shuffle,
            shared_storage,
        }
    }
}

#[derive(Debug, Default, Clone, Deserialize, Serialize, TS)]
#[ts(export, export_to = "playout_config.d.ts")]
pub struct Text {
    pub preset_id: Option<i32>,
    #[ts(skip)]
    #[serde(skip_serializing, skip_deserializing)]
    pub preset: Option<models::TextPreset>,
}

impl Text {
    fn new(config: &models::Configuration, preset: Option<models::TextPreset>) -> Self {
        Self {
            preset_id: config.text_preset_id,
            preset,
        }
    }
}

#[derive(Debug, Default, Clone, Deserialize, Serialize, TS)]
#[ts(export, export_to = "playout_config.d.ts")]
pub struct Task {
    pub enable: bool,
    pub path: PathBuf,
}

impl Task {
    fn new(config: &models::Configuration) -> Self {
        Self {
            enable: config.task_enable,
            path: PathBuf::from(config.task_path.clone()),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, TS)]
#[ts(export, export_to = "playout_config.d.ts")]
pub struct Output {
    pub id: i32,
    #[serde(default)]
    pub label: String,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    #[serde(default)]
    pub inherit_resolution: bool,
    #[serde(default = "enabled_by_default")]
    pub share_encoding: bool,
    #[serde(default)]
    pub encoding_source_id: Option<i32>,
    #[serde(default)]
    pub forward_listener_id: Option<i32>,
    #[serde(default)]
    #[ts(type = "\"auto\" | \"copy\" | \"transcode\"")]
    pub forward_mode: ff_engine::ForwardMode,
    #[serde(default)]
    pub encoding_variant: String,
    #[serde(default)]
    pub public_moq: bool,
    pub mode: OutputMode,
    #[serde(skip)]
    #[ts(skip)]
    pub discard: bool,
    #[serde(default)]
    pub stream_url: String,
    #[serde(default)]
    pub device_backend: String,
    #[serde(default)]
    pub device_identifier: String,
    #[serde(default)]
    pub device_options: BTreeMap<String, String>,
    #[serde(default)]
    pub stream_type: StreamType,
    #[serde(default)]
    pub stream_format: String,
    #[serde(default = "default_hls_playlist_name")]
    pub hls_playlist_name: String,
    #[serde(default = "default_hls_segment_duration")]
    pub hls_segment_duration: u32,
    #[serde(default = "default_hls_list_size")]
    pub hls_list_size: u32,
    #[serde(default)]
    pub desktop_fullscreen: bool,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    #[serde(default = "default_video_codec")]
    pub video_codec: String,
    #[serde(default)]
    pub video_options: BTreeMap<String, String>,
    /// FFmpeg AVIO/protocol options used while opening a network stream.
    #[serde(default)]
    pub protocol_options: BTreeMap<String, String>,
    /// Muxer options, including `ffplayout_packager` and native HLS `hls_segment_type`.
    #[serde(default)]
    pub muxer_options: BTreeMap<String, String>,
    /// Global container metadata. Availability depends on the output muxer.
    #[serde(default)]
    pub metadata_options: BTreeMap<String, String>,
    #[serde(default = "default_audio_codec")]
    pub audio_codec: String,
    /// FFmpeg AVOptions for the selected audio encoder.
    #[serde(default)]
    pub audio_options: BTreeMap<String, String>,
    #[serde(default = "default_audio_bitrate")]
    pub audio_bitrate: u32,
    /// Adaptive HLS renditions, one per entry, each formatted as
    /// `NAME:WIDTHxHEIGHT:VIDEO_BITRATE[:AUDIO_BITRATE]` (e.g.
    /// `high:1920x1080:5000k:192k`). Only relevant when `mode == HLS`;
    /// entries are added to the base rendition configured directly on this
    /// output.
    #[serde(default)]
    pub hls_variants: Vec<String>,
    #[serde(default)]
    pub audio_mode: Option<OutputAudioMode>,
    #[serde(default)]
    #[ts(
        type = "Partial<Record<'stereo' | '5.1', { title: string; language: string; codec: string | null; bitrate: number | null; encoder_options: Record<string, string> | null; channel_map: Record<string, string> }>> | null"
    )]
    pub audio_tracks: Option<BTreeMap<String, ff_engine::AudioTrackSettings>>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "playout_config.d.ts")]
pub enum OutputAudioMode {
    #[default]
    Stereo,
    Surround,
    StereoAndSurround,
}

impl OutputAudioMode {
    pub(crate) fn from_layouts(layouts: &str) -> Option<Self> {
        match layouts {
            "stereo" => Some(Self::Stereo),
            "5.1" => Some(Self::Surround),
            "stereo,5.1" => Some(Self::StereoAndSurround),
            _ => None,
        }
    }

    pub(crate) fn layouts(self) -> &'static [&'static str] {
        match self {
            Self::Stereo => &["stereo"],
            Self::Surround => &["5.1"],
            Self::StereoAndSurround => &["stereo", "5.1"],
        }
    }

    pub(crate) fn engine(self) -> ff_engine::AudioOutputMode {
        use ff_engine::{AudioOutputMode as Mode, ProgramAudioLayout};

        match self {
            Self::Stereo => Mode::default(),
            Self::Surround => Mode::Single(ProgramAudioLayout::Surround51),
            Self::StereoAndSurround => Mode::StereoAndSurround51,
        }
    }
}

const fn enabled_by_default() -> bool {
    true
}

fn default_hls_playlist_name() -> String {
    "stream".to_string()
}

const fn default_hls_segment_duration() -> u32 {
    6
}

const fn default_hls_list_size() -> u32 {
    600
}

fn default_video_codec() -> String {
    "libx264".to_string()
}

fn default_audio_codec() -> String {
    "aac".to_string()
}

const fn default_audio_bitrate() -> u32 {
    128
}

impl Default for Output {
    fn default() -> Self {
        Self::from_record(models::Output::new(0, OutputMode::default()))
    }
}

impl Output {
    fn audio_track_target(&self) -> Option<ff_engine::FfmpegOutputTarget> {
        use ff_engine::FfmpegOutputTarget;

        if self.encoding_source_id.is_some() || self.forward_listener_id.is_some() {
            return None;
        }

        match self.mode {
            OutputMode::Stream if self.stream_type == StreamType::Srt => {
                Some(FfmpegOutputTarget::Srt)
            }
            OutputMode::HLS
                if self
                    .muxer_options
                    .get("ffplayout_packager")
                    .is_some_and(|value| value == "native") =>
            {
                Some(FfmpegOutputTarget::HlsNative)
            }
            _ => None,
        }
    }

    pub(crate) fn audio_track(&self, layout: &str) -> ff_engine::AudioTrackSettings {
        if self.audio_track_target().is_none() {
            return Default::default();
        }

        self.audio_tracks
            .as_ref()
            .and_then(|tracks| tracks.get(layout))
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) fn program_audio_mode(&self) -> OutputAudioMode {
        self.audio_mode.unwrap_or_default()
    }

    pub(crate) fn apply_creation_defaults(&mut self) {
        if self.id == 0
            && self.mode == OutputMode::HLS
            && !self.muxer_options.contains_key("ffplayout_packager")
        {
            for (name, value) in new_hls_muxer_options() {
                self.muxer_options.entry(name).or_insert(value);
            }
        }
    }

    fn encoder_video_options(&self) -> BTreeMap<String, String> {
        let mut options = self.video_options.clone();
        if self.mode == OutputMode::Moq && self.video_codec == "libx264" {
            options.insert("tune".into(), "zerolatency".into());
        }

        options
    }

    /// Resolve the CLI-only sink without exposing it to config serialization or the DB.
    pub(crate) fn for_playout(&self) -> Self {
        let mut output = self.clone();
        if output.discard {
            output.mode = OutputMode::Stream;
            output.stream_type = StreamType::Custom;
            output.stream_format = "null".into();
            output.stream_url = if cfg!(windows) { "NUL" } else { "/dev/null" }.into();
            output.protocol_options.clear();
            output.muxer_options.clear();
        }

        output
    }

    fn new(config: &models::Configuration, outputs: Vec<models::Output>) -> Self {
        let output = outputs
            .iter()
            .find(|output| output.id == config.output_id)
            .cloned()
            .unwrap_or_default();
        Self::from_record(output)
    }

    pub(crate) fn from_record(output: models::Output) -> Self {
        let mode = OutputMode::new(&output.name);
        let video_codec = output.video_codec.unwrap_or_else(default_video_codec);
        let video_options = serde_json::from_str(&output.video_options)
            .unwrap_or_else(|_| ff_engine::video_option_defaults(&video_codec));
        // The former MoQ TCP bridge stored protocol options. Native publishing
        // has no FFmpeg network transport, so retire those settings on load.
        let protocol_options = if mode == OutputMode::Moq {
            BTreeMap::new()
        } else {
            serde_json::from_str(&output.protocol_options).unwrap_or_default()
        };
        let muxer_options = serde_json::from_str(&output.muxer_options).unwrap_or_default();
        let metadata_options = serde_json::from_str(&output.metadata_options).unwrap_or_default();
        let audio_options = serde_json::from_str(&output.audio_options).unwrap_or_default();
        let audio_mode = output
            .audio_layouts
            .as_deref()
            .and_then(OutputAudioMode::from_layouts);

        Self {
            id: output.id,
            label: output.label,
            enabled: output.active || !output.configured,
            inherit_resolution: output.inherit_resolution,
            share_encoding: output.share_encoding,
            encoding_source_id: if output.share_encoding {
                output.encoding_source_id
            } else {
                None
            },
            encoding_variant: output.encoding_variant,
            forward_listener_id: output.forward_listener_id,
            forward_mode: output.forward_mode.parse().unwrap_or_default(),
            public_moq: output.public_moq,
            mode,
            discard: false,
            audio_mode,
            audio_tracks: serde_json::from_str(&output.audio_tracks).ok(),
            stream_url: output.stream_url,
            device_backend: output.device_backend,
            device_identifier: output.device_identifier,
            device_options: serde_json::from_str(&output.device_options).unwrap_or_default(),
            stream_type: output
                .stream_type
                .as_deref()
                .unwrap_or("rtmp")
                .parse()
                .unwrap_or_default(),
            stream_format: output.stream_format.unwrap_or_default(),
            hls_playlist_name: output
                .hls_playlist_name
                .unwrap_or_else(default_hls_playlist_name),
            hls_segment_duration: output
                .hls_segment_duration
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or_else(default_hls_segment_duration),
            hls_list_size: output
                .hls_list_size
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or_else(default_hls_list_size),
            desktop_fullscreen: output.desktop_fullscreen,
            width: u32::try_from(output.width).unwrap_or(1280),
            height: u32::try_from(output.height).unwrap_or(720),
            fps: output.fps,
            video_codec,
            video_options,
            protocol_options,
            muxer_options,
            metadata_options,
            audio_codec: output.audio_codec.unwrap_or_else(default_audio_codec),
            audio_options,
            audio_bitrate: output
                .audio_bitrate
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or_else(default_audio_bitrate),
            hls_variants: output
                .hls_variants
                .split(';')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_string)
                .collect(),
        }
    }

    /// Parses `hls_variants` into engine-ready [`ff_engine::HlsVariant`]s,
    /// returning a descriptive error for the offending entry on failure.
    pub fn parsed_hls_variants(&self) -> Result<Vec<ff_engine::HlsVariant>, String> {
        let shared_audio = self.hls_shared_audio();

        self.hls_variants
            .iter()
            .map(|spec| {
                let sanitized;
                let active_spec = if shared_audio {
                    // Skip the inherited audio bitrate while preserving the FPS field.
                    let mut fields = spec.split(':').collect::<Vec<_>>();
                    if let Some(bitrate) = fields.get_mut(3) {
                        *bitrate = "";
                    }
                    sanitized = fields.join(":");
                    sanitized.as_str()
                } else {
                    spec.as_str()
                };
                let mut variant = active_spec
                    .parse::<ff_engine::HlsVariant>()
                    .map_err(|e| format!("invalid HLS variant \"{spec}\": {e}"))?;

                if shared_audio {
                    variant.audio_bitrate = u64::from(self.audio_bitrate) * 1_000;
                }

                Ok(variant)
            })
            .collect()
    }

    pub(crate) fn hls_shared_audio(&self) -> bool {
        self.program_audio_mode() == OutputAudioMode::StereoAndSurround
            || self
                .muxer_options
                .get("hls_shared_audio")
                .is_some_and(|value| value == "1")
    }

    pub(crate) fn has_configured_copy_ladder(&self) -> bool {
        self.mode == OutputMode::HLS
            && self.copy_transcode_fallback()
            && [HLS_COPY_SOURCE_VARIANTS, HLS_COPY_FIXED_PROFILE]
                .iter()
                .any(|key| {
                    self.muxer_options
                        .get(*key)
                        .is_some_and(|value| value == "1")
                })
    }

    /// Returns all HLS renditions, with the configured base output first and
    /// additional variants appended.
    pub fn hls_streams(&self) -> Result<Vec<ff_engine::HlsVariant>, String> {
        let base = ff_engine::HlsVariant {
            name: self.hls_playlist_name.trim().to_string(),
            width: self.width,
            height: self.height,
            video_bitrate: self.video_maxrate(),
            audio_bitrate: u64::from(self.audio_bitrate) * 1_000,
            format: Default::default(),
        };
        validate_hls_name(&base.name)?;

        let additional = if self.encoding_source_id.is_some() {
            Vec::new()
        } else {
            self.parsed_hls_variants()?
        };
        let mut names = HashSet::new();

        names.insert(base.name.as_str());
        for stream in &additional {
            validate_hls_name(&stream.name)?;
            if !names.insert(stream.name.as_str()) {
                return Err(format!("duplicate HLS stream name {:?}", stream.name));
            }
        }

        let mut streams = Vec::with_capacity(additional.len() + 1);
        streams.push(base);
        streams.extend(additional);
        Ok(streams)
    }

    fn validate_hls_audio_options(&self, copy_ladder: bool) -> Result<(), String> {
        let program_rate =
            ff_engine::program_frame_rate(self.fps).ok_or("invalid output frame rate")?;
        for variant in self.hls_streams()?.iter().skip(1) {
            if !copy_ladder && variant.format != Default::default() {
                return Err("variant frame rate, sample rate and audio layout require a fixed HLS copy ladder".into());
            }
            variant
                .format
                .validate(
                    program_rate,
                    self.hls_segment_duration,
                    self.hls_shared_audio(),
                )
                .map_err(|error| format!("HLS variant {:?}: {error}", variant.name))?;
            ff_engine::validate_audio_options_for_layout(
                &self.audio_codec,
                &self.audio_options,
                variant
                    .format
                    .sample_rate
                    .unwrap_or(ENGINE_AUDIO_SAMPLE_RATE),
                variant.audio_bitrate,
                variant
                    .format
                    .audio_layout
                    .unwrap_or(ff_engine::ProgramAudioLayout::Stereo),
            )
            .map_err(|error| format!("HLS variant {:?}: {error}", variant.name))?;
        }
        Ok(())
    }

    fn validate_audio_tracks(&self) -> Result<(), String> {
        let mode = self.program_audio_mode();
        let track_target = self.audio_track_target();

        if let Some(tracks) = &self.audio_tracks {
            for (name, track) in tracks {
                let layout = match name.as_str() {
                    "stereo" => ff_engine::ProgramAudioLayout::Stereo,
                    "5.1" => ff_engine::ProgramAudioLayout::Surround51,
                    _ => return Err(format!("unknown audio track layout {name:?}")),
                };
                if track.title.len() > 128
                    || track.title.chars().any(|ch| ch == '"' || ch.is_control())
                    || !valid_audio_language(&track.language)
                    || track
                        .bitrate
                        .is_some_and(|bitrate| bitrate == 0 || bitrate > i32::MAX as u64)
                    || track.codec.as_ref().is_some_and(|codec| {
                        codec.is_empty()
                            || !codec
                                .bytes()
                                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                    })
                {
                    return Err(format!("invalid audio track settings for {name}"));
                }
                let Some(target) = track_target else {
                    continue;
                };
                if !mode.layouts().contains(&name.as_str())
                    || track == &ff_engine::AudioTrackSettings::default()
                {
                    continue;
                }

                if target == ff_engine::FfmpegOutputTarget::Srt
                    && !track.language.is_empty()
                    && (track.language.len() != 3
                        || !track.language.bytes().all(|byte| byte.is_ascii_lowercase()))
                {
                    return Err("SRT track language must be a three-letter ISO 639 code".into());
                }
                let encoder = track.codec.as_deref().unwrap_or(&self.audio_codec);
                if !ff_engine::ffmpeg_capabilities()
                    .audio_codecs_for(target)
                    .iter()
                    .any(|codec| !codec.hardware && codec.name == encoder)
                {
                    return Err(format!(
                        "audio track {name}: encoder {encoder:?} is unsupported for this output"
                    ));
                }
                ff_engine::validate_audio_options_for_layout(
                    encoder,
                    track.encoder_options_for(&self.audio_codec, &self.audio_options),
                    ENGINE_AUDIO_SAMPLE_RATE,
                    track
                        .bitrate
                        .unwrap_or(u64::from(self.audio_bitrate) * 1000),
                    layout,
                )?;
            }
        }

        if mode != OutputAudioMode::Stereo {
            let supported = match track_target {
                Some(ff_engine::FfmpegOutputTarget::Srt) => true,
                Some(ff_engine::FfmpegOutputTarget::HlsNative) => {
                    mode == OutputAudioMode::StereoAndSurround
                }
                _ => false,
            };
            if !supported {
                return Err("5.1 requires independent SRT or native HLS with stereo".into());
            }

            if self.audio_track("5.1") == ff_engine::AudioTrackSettings::default() {
                ff_engine::validate_audio_options_for_layout(
                    &self.audio_codec,
                    &self.audio_options,
                    ENGINE_AUDIO_SAMPLE_RATE,
                    u64::from(self.audio_bitrate) * 1000,
                    ff_engine::ProgramAudioLayout::Surround51,
                )?;
            }
        }

        Ok(())
    }

    pub(crate) fn ndi_source_name(&self) -> Option<&str> {
        (self.enabled && self.mode == OutputMode::Device && self.device_backend == "ndi")
            .then(|| self.device_identifier.trim())
    }

    pub(crate) fn device_backend(&self) -> Result<ff_engine::DeviceBackend, String> {
        match self.device_backend.as_str() {
            "ndi" => Ok(ff_engine::DeviceBackend::Ndi),
            "decklink" => Ok(ff_engine::DeviceBackend::DeckLink),
            backend => Err(format!("unknown device output backend {backend:?}")),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        self.validate_with_native_hls_target(ff_engine::FfmpegOutputTarget::HlsNative)
    }

    fn validate_with_native_hls_target(
        &self,
        native_hls: ff_engine::FfmpegOutputTarget,
    ) -> Result<(), String> {
        if self.muxer_options.contains_key(HLS_COPY_AUDIO_RENDITIONS)
            && native_hls != ff_engine::FfmpegOutputTarget::HlsNativeCopy
        {
            return Err(
                "additional HLS audio requires a fixed copy ladder with shared audio".into(),
            );
        }
        self.validate_audio_tracks()?;

        if self.mode == OutputMode::Device {
            let backend = self.device_backend()?;
            let name = self.device_identifier.trim();

            if name.is_empty() || name.contains('\0') {
                return Err("device identifier must be nonempty and contain no NUL".into());
            }

            match backend {
                ff_engine::DeviceBackend::Ndi => {
                    if self.width == 0 || !self.width.is_multiple_of(2) || self.height == 0 {
                        return Err("NDI requires a positive size and even width".into());
                    }
                }
                ff_engine::DeviceBackend::DeckLink => {
                    if (self.width, self.height) != (1920, 1080)
                        || !ff_engine::program_frame_rate(self.fps)
                            .is_some_and(ff_engine::decklink_supports_rate)
                    {
                        return Err(
                            "DeckLink requires a supported progressive 1920x1080 frame rate".into(),
                        );
                    }
                    if self.program_audio_mode() != OutputAudioMode::Stereo {
                        return Err("DeckLink requires a stereo output".into());
                    }
                }
            }

            if !self.device_options.is_empty() {
                return Err("this device backend does not expose additional options".into());
            }

            if self.encoding_source_id.is_some() {
                return Err("device outputs require raw program media".into());
            }
        }

        if self.mode == OutputMode::Moq {
            let capabilities = ff_engine::ffmpeg_capabilities();
            let video = capabilities
                .encoders
                .iter()
                .find(|codec| codec.name == self.video_codec);
            let audio = capabilities
                .encoders
                .iter()
                .find(|codec| codec.name == self.audio_codec);
            if !video.is_some_and(|codec| super::moq_codecs::supports_video(&codec.codec_id))
                || !audio.is_some_and(super::moq_codecs::supports_audio_encoder)
            {
                return Err(format!(
                    "MoQ does not support video encoder {:?} with audio encoder {:?}",
                    self.video_codec, self.audio_codec
                ));
            }
        }
        if self.width == 0 || self.height == 0 {
            return Err("output size must be greater than zero".to_string());
        }
        if ff_engine::program_frame_rate(self.fps).is_none() {
            return Err("invalid output frame rate".to_string());
        }
        if self
            .muxer_options
            .iter()
            .any(|(key, value)| key.trim().is_empty() || value.trim().is_empty())
        {
            return Err("muxer option names and values must not be empty".to_string());
        }
        self.parse_hls_http_auth(self.hls_http_url()?.as_ref())?;
        // Also tolerate stale API payloads from before native MoQ publishing.
        if !matches!(self.mode, OutputMode::Stream | OutputMode::Moq)
            && !self.protocol_options.is_empty()
        {
            return Err(
                "protocol options can only be used with network stream outputs".to_string(),
            );
        }
        ff_engine::validate_output_metadata(&self.metadata_options)?;
        if matches!(self.mode, OutputMode::Desktop | OutputMode::Device)
            && !self.metadata_options.is_empty()
        {
            return Err("container metadata is unavailable for raw outputs".to_string());
        }

        if matches!(self.mode, OutputMode::HLS | OutputMode::Stream) {
            let target = match self.mode {
                OutputMode::HLS
                    if self
                        .muxer_options
                        .get("ffplayout_packager")
                        .is_some_and(|value| value == "native") =>
                {
                    native_hls
                }
                OutputMode::HLS => ff_engine::FfmpegOutputTarget::Hls,
                OutputMode::Stream => self
                    .stream_type
                    .ffmpeg_target()
                    .unwrap_or(ff_engine::FfmpegOutputTarget::Rtmp),
                OutputMode::Desktop | OutputMode::Moq | OutputMode::Device => {
                    unreachable!("nonstandard output is handled separately")
                }
            };
            let capabilities = ff_engine::ffmpeg_capabilities();
            let custom_format = self.stream_format.trim();
            self.validate_custom_muxer()?;
            let muxer_name = match self.mode {
                OutputMode::HLS => "hls",
                OutputMode::Stream => match self.stream_type {
                    StreamType::Rtmp => "flv",
                    StreamType::Srt | StreamType::Udp => "mpegts",
                    StreamType::Custom => custom_format,
                },
                OutputMode::Desktop | OutputMode::Moq | OutputMode::Device => {
                    unreachable!("nonstandard output is handled separately")
                }
            };
            ff_engine::validate_muxer_options(muxer_name, &self.engine_muxer_options())?;
            if self.mode == OutputMode::Stream {
                ff_engine::validate_output_protocol_options(
                    self.stream_type.engine_stream_type(),
                    &self.stream_url,
                    &self.protocol_options,
                )?;
            }
            let video_codecs =
                if self.mode == OutputMode::Stream && self.stream_type == StreamType::Custom {
                    capabilities.usable_codecs(ff_engine::FfmpegMediaType::Video)
                } else {
                    capabilities.video_codecs_for(target)
                };
            if self.forward_listener_id.is_some()
                && self.forward_mode == ff_engine::ForwardMode::Copy
            {
                return Ok(());
            }
            if !video_codecs
                .iter()
                .any(|codec| codec.name == self.video_codec)
            {
                return Err(format!(
                    "unsupported video codec {:?} for {} output",
                    self.video_codec, self.mode
                ));
            }
            let audio_codecs =
                if self.mode == OutputMode::Stream && self.stream_type == StreamType::Custom {
                    capabilities.usable_codecs(ff_engine::FfmpegMediaType::Audio)
                } else {
                    capabilities.audio_codecs_for(target)
                };
            if !audio_codecs
                .iter()
                .filter(|codec| !codec.hardware)
                .any(|codec| codec.name == self.audio_codec)
            {
                return Err(format!(
                    "unsupported audio codec {:?} for {} output",
                    self.audio_codec, self.mode
                ));
            }
        }

        if matches!(
            self.mode,
            OutputMode::HLS | OutputMode::Stream | OutputMode::Moq
        ) {
            ff_engine::validate_video_options(&self.video_codec, &self.video_options)?;
            ff_engine::validate_audio_options(
                &self.audio_codec,
                &self.audio_options,
                ENGINE_AUDIO_SAMPLE_RATE,
                u64::from(self.audio_bitrate) * 1_000,
            )?;
            if ff_engine::audio_codec_uses_bitrate(&self.audio_codec) && self.audio_bitrate == 0 {
                return Err("audio bitrate must be greater than zero".to_string());
            }
        }

        match self.mode {
            OutputMode::HLS => {
                if self.hls_segment_duration == 0 {
                    return Err("HLS segment duration must be greater than zero".to_string());
                }
                self.validate_hls_audio_options(
                    native_hls == ff_engine::FfmpegOutputTarget::HlsNativeCopy,
                )?;
                self.validate_hls_packager(native_hls)?;
            }
            OutputMode::Stream if self.stream_url.trim().is_empty() => {
                return Err("stream output URL must not be empty".to_string());
            }
            _ => {}
        }

        Ok(())
    }

    pub(crate) fn hls_http_url(&self) -> Result<Option<url::Url>, String> {
        let Some(value) = self.muxer_options.get(HLS_HTTP_URL) else {
            return Ok(None);
        };
        if self.mode != OutputMode::HLS {
            return Err("HLS HTTP target requires an HLS output".into());
        }

        if self
            .muxer_options
            .get("ffplayout_packager")
            .map(String::as_str)
            != Some("native")
        {
            return Err("HTTP upload requires the native HLS packager".into());
        }

        let url = ff_engine::parse_hls_http_directory(value).map_err(|error| error.to_string())?;

        if self.muxer_options.contains_key("hls_base_url") {
            return Err("HLS HTTP upload requires relative playlist references".into());
        }

        Ok(Some(url))
    }

    fn parse_hls_http_auth(&self, url: Option<&url::Url>) -> Result<Option<HlsHttpAuth>, String> {
        let Some(value) = self.muxer_options.get(HLS_HTTP_AUTH) else {
            return Ok(None);
        };

        if !url.is_some_and(|url| url.scheme() == "https") {
            return Err("HLS HTTP authentication requires an HTTPS upload URL".into());
        }

        let auth: HlsHttpAuth =
            serde_json::from_str(value).map_err(|_| "invalid HLS HTTP authentication settings")?;

        auth.validate().map_err(|error| error.to_string())?;

        Ok(Some(auth))
    }

    pub(crate) fn hls_http_auth(&self, channel_id: i32) -> Result<Option<HlsHttpAuth>, String> {
        let Some(auth) = self.parse_hls_http_auth(self.hls_http_url()?.as_ref())? else {
            return Ok(None);
        };
        let prefix = format!("FFPLAYOUT_HLS_{channel_id}_");
        let check = |name: &str| {
            if channel_id > 0
                && name
                    .strip_prefix(&prefix)
                    .is_some_and(|suffix| !suffix.is_empty())
            {
                Ok(())
            } else {
                Err(format!(
                    "HLS credential variable names must start with {prefix}"
                ))
            }
        };

        match &auth {
            HlsHttpAuth::Basic { password_env, .. } => check(password_env)?,
            HlsHttpAuth::Bearer { token_env } => check(token_env)?,
            HlsHttpAuth::Headers { headers } => {
                for variable in headers.values() {
                    check(variable)?;
                }
            }
            HlsHttpAuth::AwsSigv4 {
                access_key_id_env,
                secret_access_key_env,
                session_token_env,
                ..
            } => {
                check(access_key_id_env)?;
                check(secret_access_key_env)?;

                if let Some(variable) = session_token_env {
                    check(variable)?;
                }
            }
        }

        Ok(Some(auth))
    }

    pub(crate) fn copy_transcode_fallback(&self) -> bool {
        let option = match self.mode {
            OutputMode::HLS => HLS_COPY_TRANSCODE_FALLBACK,
            OutputMode::Stream => STREAM_COPY_TRANSCODE_FALLBACK,
            _ => return false,
        };

        self.muxer_options
            .get(option)
            .is_some_and(|value| value == "1")
    }

    pub(crate) fn moq_own_audio(&self) -> bool {
        self.mode == OutputMode::Moq
            && self.encoding_source_id.is_some()
            && self
                .muxer_options
                .get("moq_own_audio")
                .is_some_and(|value| value == "1")
    }

    pub(crate) fn engine_muxer_options(&self) -> BTreeMap<String, String> {
        let mut options = self.muxer_options.clone();

        options.remove(HLS_HTTP_URL);
        options.remove(HLS_HTTP_AUTH);
        options.remove(HLS_COPY_CODEC_SWITCH);
        options.remove(HLS_COPY_TRANSCODE_FALLBACK);
        options.remove(STREAM_COPY_TRANSCODE_FALLBACK);
        options.remove(HLS_COPY_SOURCE_VARIANTS);
        options.remove(HLS_COPY_FIXED_PROFILE);
        options.remove(HLS_COPY_AUDIO_RENDITIONS);
        options.remove("moq_own_audio");
        options.remove(MOQ_CANVAS_2D);
        options
    }

    pub(crate) fn hls_copy_audio(
        &self,
        primary: u32,
    ) -> Result<Vec<ff_engine::HlsCopyAudioTrack>, String> {
        let Some(value) = self.muxer_options.get(HLS_COPY_AUDIO_RENDITIONS) else {
            return Ok(Vec::new());
        };
        if !self.has_configured_copy_ladder() || !self.hls_shared_audio() {
            return Err(
                "additional HLS audio requires a fixed copy ladder with shared audio".into(),
            );
        }
        if value.len() > 4096 {
            return Err("additional HLS audio settings are too large".into());
        }
        let tracks: Vec<_> = serde_json::from_str(value)
            .map_err(|error| format!("invalid additional HLS audio settings: {error}"))?;

        ff_engine::HlsCopyAudioTrack::validate_group(&tracks, primary)?;

        let variants = self.hls_streams()?;

        for index in 0..tracks.len() {
            let name = ff_engine::HlsCopyAudioTrack::playlist_name(index);

            if variants.iter().any(|variant| variant.name == name) {
                return Err(format!(
                    "HLS variant name {name:?} is reserved for shared audio"
                ));
            }
        }

        Ok(tracks)
    }

    fn validate_hls_packager(&self, target: ff_engine::FfmpegOutputTarget) -> Result<(), String> {
        if !self
            .muxer_options
            .get("ffplayout_packager")
            .is_some_and(|value| value == "native")
        {
            return Ok(());
        }

        if !(1..=60).contains(&self.hls_segment_duration)
            || !(1..=10_000).contains(&self.hls_list_size)
        {
            return Err(
                "native HLS requires 1–60 second segments and a playlist size of 1–10000".into(),
            );
        }

        if !self.metadata_options.is_empty() {
            return Err("native HLS does not yet support custom container metadata".into());
        }

        let capabilities = ff_engine::ffmpeg_capabilities();
        let video = capabilities
            .video_codecs_for(target)
            .into_iter()
            .find(|codec| codec.name == self.video_codec)
            .ok_or("native HLS video encoder is unavailable")?;
        let audio_codecs = capabilities.audio_codecs_for(target);
        let uses_fmp4 = if target == ff_engine::FfmpegOutputTarget::HlsNativeCopy {
            ff_engine::native_hls_copy_uses_fmp4
        } else {
            ff_engine::native_hls_uses_fmp4
        };
        let mut segment_type = self
            .muxer_options
            .get("hls_segment_type")
            .map(String::as_str);

        for layout in self.program_audio_mode().layouts() {
            let track = self.audio_track(layout);
            let encoder = track.codec.as_deref().unwrap_or(&self.audio_codec);
            let audio = audio_codecs
                .iter()
                .find(|codec| codec.name == encoder)
                .ok_or_else(|| {
                    format!("native HLS audio encoder {encoder:?} is unavailable for {layout}")
                })?;
            let fragmented = uses_fmp4(&video.codec_id, &audio.codec_id, segment_type)
                .map_err(|error| format!("audio track {layout}: {error}"))?;

            segment_type = Some(if fragmented { "fmp4" } else { "mpegts" });
        }

        self.validate_native_hls_names()
    }

    fn validate_native_hls_names(&self) -> Result<(), String> {
        if self.hls_shared_audio() {
            let variants = self.hls_streams()?;
            if variants.iter().any(|variant| {
                variant.name == ff_engine::HLS_SHARED_AUDIO_NAME
                    || (self.program_audio_mode() == OutputAudioMode::StereoAndSurround
                        && variant.name == ff_engine::HLS_SURROUND_AUDIO_NAME)
            }) {
                return Err("HLS variant name is reserved for shared audio".into());
            }
        }

        Ok(())
    }

    pub(crate) fn copy_stream_muxer(&self) -> &str {
        self.stream_type
            .engine_stream_type()
            .muxer(self.stream_format.trim())
    }

    fn validate_custom_muxer(&self) -> Result<(), String> {
        if self.mode != OutputMode::Stream || self.stream_type != StreamType::Custom {
            return Ok(());
        }

        let format = self.stream_format.trim();

        if format.is_empty() {
            return Err("custom stream format must not be empty".into());
        }
        if !ff_engine::ffmpeg_capabilities().has_muxer_named(format) {
            return Err(format!("FFmpeg output format {format:?} is not available"));
        }

        Ok(())
    }

    fn video_maxrate(&self) -> u64 {
        self.video_options
            .get("maxrate")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(2_400)
            .saturating_mul(1_000)
    }
}

fn valid_audio_language(language: &str) -> bool {
    if language.is_empty() {
        return true;
    }

    let mut subtags = language.split('-');

    language.len() <= 63
        && subtags.next().is_some_and(|tag| {
            (1..=8).contains(&tag.len()) && tag.bytes().all(|byte| byte.is_ascii_alphabetic())
        })
        && subtags.all(|tag| {
            (1..=8).contains(&tag.len()) && tag.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
}

fn validate_hls_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("HLS stream name must not be empty".to_string());
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        return Err(
            "HLS stream name may only contain ASCII letters, numbers, '_' and '-'".to_string(),
        );
    }
    if name == "master" {
        return Err("HLS stream name \"master\" is reserved".to_string());
    }
    Ok(())
}

pub fn string_to_log_level(l: String) -> Level {
    match l.to_lowercase().as_str() {
        "error" => Level::Error,
        "info" => Level::Info,
        "trace" => Level::Trace,
        "warning" => Level::Warn,
        _ => Level::Debug,
    }
}

impl PlayoutConfig {
    pub(crate) fn uses_database_playlist(&self) -> bool {
        self.processing.mode == ProcessMode::Playlist && self.playlist.database
    }

    pub fn active_outputs(&self) -> impl Iterator<Item = &Output> {
        std::iter::once(&self.output)
            .chain(self.outputs.iter())
            .filter(|output| output.enabled)
    }

    pub fn output_source(&self, id: Option<i32>) -> Option<&Output> {
        std::iter::once(&self.output)
            .chain(self.outputs.iter())
            .find(|output| Some(output.id) == id)
    }

    pub(crate) fn required_program_outputs(&self) -> Result<Vec<&Output>, String> {
        let recording_source = if !self.recording.enable {
            None
        } else if self.recording.source == EncodingSource::Encode {
            (!self
                .active_outputs()
                .any(|output| output.mode == OutputMode::Desktop))
            .then_some(&self.output)
        } else {
            self.output_source(self.recording.source_output_id)
        };
        if self.recording.source != EncodingSource::Encode
            && recording_source.is_some_and(Output::moq_own_audio)
        {
            return Err(
                "recording from a MoQ output with separately encoded audio is unsupported".into(),
            );
        }

        let mut required: Vec<_> = self.active_outputs().collect();

        if let Some(output) = recording_source
            && !required.iter().any(|active| std::ptr::eq(*active, output))
        {
            required.push(output);
        }

        for index in 0..required.len() {
            let output = required[index];
            if output.encoding_source_id.is_some() {
                let (owner, _) = self.encoding_source(output)?;

                if !required.iter().any(|active| std::ptr::eq(*active, owner)) {
                    required.push(owner);
                }
            }
        }

        Ok(required)
    }

    /// Resolve a selected output/variant to the owning encoder, rejecting dependency cycles.
    pub fn encoding_source<'a>(
        &'a self,
        output: &'a Output,
    ) -> Result<(&'a Output, usize), String> {
        let mut current = output;
        let mut rendition = 0;
        let mut visited = HashSet::new();
        visited.insert(output.id);
        while let Some(id) = current.encoding_source_id {
            if id <= 0 || !visited.insert(id) {
                return Err(
                    "encoding sources must not contain a cycle or reference an unsaved output"
                        .into(),
                );
            }
            let source = std::iter::once(&self.output)
                .chain(self.outputs.iter())
                .find(|source| source.id == id)
                .ok_or("encoding source must be a configured output")?;
            if source.moq_own_audio() {
                return Err("select the output that owns the video encoder instead".into());
            }

            if source.forward_listener_id.is_some() {
                return Err("live forwarding destinations do not own a program encoder".into());
            }
            if !output.moq_own_audio() && source.program_audio_mode() == OutputAudioMode::Surround {
                return Err("borrowed encodings require a stereo primary audio track".into());
            }
            if matches!(source.mode, OutputMode::Desktop | OutputMode::Device)
                || matches!(current.mode, OutputMode::Desktop | OutputMode::Device)
            {
                return Err("raw outputs cannot provide or reuse encoded packets".into());
            }
            if source.mode == OutputMode::HLS {
                let names = if source.encoding_source_id.is_some() {
                    vec![source.hls_playlist_name.clone()]
                } else {
                    source
                        .hls_streams()?
                        .into_iter()
                        .map(|variant| variant.name)
                        .collect()
                };
                rendition = names
                    .iter()
                    .position(|name| *name == current.encoding_variant)
                    .ok_or("encoding source HLS variant is unavailable")?;
            } else if !current.encoding_variant.is_empty() {
                return Err("only HLS encoding sources have variants".into());
            }
            current = source;
        }

        Ok((current, rendition))
    }

    /// Apply inherited encoder settings while retaining the destination's transport and muxer.
    pub fn effective_output(&self, output: &Output) -> Result<Output, String> {
        if output.encoding_source_id.is_none() {
            let mut effective = output.clone();
            effective.video_options = output.encoder_video_options();

            return Ok(effective);
        }
        let (source, index) = self.encoding_source(output)?;
        let inherit_audio = !output.moq_own_audio();
        let stereo = source.audio_track("stereo");
        let mut effective = output.clone();
        effective.width = source.width;
        effective.height = source.height;
        effective.inherit_resolution = source.inherit_resolution;
        effective.video_codec = source.video_codec.clone();
        effective.video_options = source.encoder_video_options();
        effective.hls_variants.clear();

        if inherit_audio {
            effective.audio_codec = stereo
                .codec
                .clone()
                .unwrap_or_else(|| source.audio_codec.clone());
            effective.audio_options = stereo
                .encoder_options_for(&source.audio_codec, &source.audio_options)
                .clone();
            effective.audio_bitrate = source.audio_bitrate;
        }

        if source.mode == OutputMode::HLS {
            let variants = source.hls_streams()?;
            let variant = variants
                .get(index)
                .ok_or("encoding rendition is unavailable")?;
            effective.width = variant.width;
            effective.height = variant.height;
            effective.inherit_resolution = false;
            effective
                .video_options
                .insert("maxrate".into(), (variant.video_bitrate / 1000).to_string());

            if inherit_audio {
                effective.audio_bitrate = u32::try_from(variant.audio_bitrate / 1000)
                    .map_err(|_| "encoding source audio bitrate is out of range")?;
            }
        }
        if inherit_audio && let Some(bitrate) = stereo.bitrate {
            effective.audio_bitrate = u32::try_from(bitrate.div_ceil(1000))
                .map_err(|_| "encoding source audio bitrate is out of range")?;
        }

        Ok(effective)
    }

    pub(crate) fn configured_copy_output(&self, output: &Output) -> Output {
        let mut output = output.clone();
        if let Some(program) = &self.program {
            output.fps = program.fps;
            if output.inherit_resolution {
                output.width = program.width;
                output.height = program.height;
            }
        }

        let mut video_options = ff_engine::video_option_defaults(&output.video_codec);
        video_options.append(&mut output.video_options);
        output.video_options = video_options;
        output
    }

    fn validate_stream_copy(&self) -> Result<(), String> {
        if !(1..=64).contains(&self.processing.stream_copy_audio_track) {
            return Err("stream copy audio track must be between 1 and 64".into());
        }

        if self.processing.add_logo || self.processing.vtt_enable || self.text.preset_id.is_some() {
            return Err("stream copy cannot use logo, text or WebVTT overlays".into());
        }

        if self.audio.volume != 1.0
            || self.audio.loudness_scope != "off"
            || self
                .audio
                .program_layout
                .as_deref()
                .is_some_and(|layout| layout != "stereo")
        {
            return Err("stream copy requires unmodified program audio".into());
        }

        if self.recording.enable
            || self
                .ingest
                .listeners
                .iter()
                .any(|listener| listener.enabled)
        {
            return Err("stream copy cannot use recording or live takeover".into());
        }

        if self.active_outputs().next().is_none() {
            return Err("stream copy requires an enabled output".into());
        }

        if std::iter::once(&self.output)
            .chain(&self.outputs)
            .any(|output| {
                output.mode == OutputMode::HLS
                    && !output.hls_variants.is_empty()
                    && !output.has_configured_copy_ladder()
            })
        {
            return Err("stream copy supports exactly one video variant per HLS output".into());
        }

        for output in self.active_outputs() {
            let configured_ladder = output.has_configured_copy_ladder();
            if output.encoding_source_id.is_some()
                || output.forward_listener_id.is_some()
                || (!configured_ladder
                    && (!output.video_options.is_empty() || !output.audio_options.is_empty()))
                || output
                    .audio_mode
                    .is_some_and(|mode| mode != OutputAudioMode::Stereo)
                || output.audio_tracks.as_ref().is_some_and(|tracks| {
                    tracks.iter().any(|(layout, track)| {
                        layout != "stereo" || track != &ff_engine::AudioTrackSettings::default()
                    })
                })
            {
                return Err(
                    "stream copy cannot use encoder options or audio track processing".into(),
                );
            }

            match output.mode {
                OutputMode::HLS => {
                    if output
                        .muxer_options
                        .get("ffplayout_packager")
                        .map(String::as_str)
                        != Some("native")
                        || !output.metadata_options.is_empty()
                    {
                        return Err(
                            "stream copy requires native HLS and does not support custom HLS metadata".into()
                        );
                    }

                    if !(1..=60).contains(&output.hls_segment_duration)
                        || !(1..=10_000).contains(&output.hls_list_size)
                    {
                        return Err("native HLS requires 1–60 second segments and a playlist size of 1–10000".into());
                    }

                    validate_hls_name(output.hls_playlist_name.trim())?;
                    output.validate_native_hls_names()?;

                    let url = output.hls_http_url()?;
                    output.parse_hls_http_auth(url.as_ref())?;
                    let options = output.engine_muxer_options();
                    output.hls_copy_audio(self.processing.stream_copy_audio_track)?;

                    if let Some(value) = output.muxer_options.get(HLS_COPY_CODEC_SWITCH)
                        && (value != "1"
                            || options.get("hls_segment_type").map(String::as_str) != Some("fmp4")
                            || output.hls_shared_audio())
                    {
                        return Err(
                            "codec-family switches require native fMP4 HLS with muxed audio".into(),
                        );
                    }

                    if let Some(value) = output.muxer_options.get(HLS_COPY_TRANSCODE_FALLBACK)
                        && (value != "1" || self.active_outputs().count() != 1)
                    {
                        return Err("copy transcode fallback requires one native HLS output".into());
                    }

                    if let Some(value) = output.muxer_options.get(HLS_COPY_SOURCE_VARIANTS)
                        && (value != "1"
                            || self.active_outputs().count() != 1
                            || (!configured_ladder && self.processing.stream_copy_audio_track != 1)
                            || output.muxer_options.contains_key(HLS_COPY_CODEC_SWITCH)
                            || (!configured_ladder && output.hls_shared_audio()))
                    {
                        return Err("HLS source variants require one native HLS output and cannot use codec switching. Enable transcode fallback to select a different source audio track or configure shared audio.".into());
                    }

                    if let Some(value) = output.muxer_options.get(HLS_COPY_FIXED_PROFILE)
                        && (value != "1"
                            || !configured_ladder
                            || output.muxer_options.contains_key(HLS_COPY_CODEC_SWITCH))
                    {
                        return Err("a fixed HLS copy profile requires transcode fallback and disables codec switching".into());
                    }

                    if configured_ladder {
                        let output = self.configured_copy_output(output);
                        output.validate_with_native_hls_target(
                            ff_engine::FfmpegOutputTarget::HlsNativeCopy,
                        )?;
                        if output.hls_streams()?.len() > 8 {
                            return Err("configured HLS copy supports up to eight variants".into());
                        }
                    } else {
                        ff_engine::validate_muxer_options("hls", &options)?;
                    }
                }
                OutputMode::Stream => {
                    output.validate_custom_muxer()?;
                    let muxer = output.copy_stream_muxer();

                    if output.stream_url.trim().is_empty() || muxer.trim().is_empty() {
                        return Err("stream copy requires a stream URL and output format".into());
                    }

                    ff_engine::validate_output_protocol_options(
                        output.stream_type.engine_stream_type(),
                        &output.stream_url,
                        &output.protocol_options,
                    )?;
                    if let Some(value) = output.muxer_options.get(STREAM_COPY_TRANSCODE_FALLBACK)
                        && (value != "1"
                            || self.active_outputs().count() != 1
                            || ff_engine::StreamType::from_network_url(&output.stream_url)
                                != Some(output.stream_type.engine_stream_type()))
                    {
                        return Err(
                            "stream copy transcode fallback requires one RTMP, SRT or UDP output"
                                .into(),
                        );
                    }
                    let mut muxer_options = output.muxer_options.clone();
                    muxer_options.remove(STREAM_COPY_TRANSCODE_FALLBACK);
                    ff_engine::validate_muxer_options(muxer, &muxer_options)?;
                    ff_engine::validate_output_metadata(&output.metadata_options)?;
                }
                _ => return Err("stream copy supports native HLS and muxed stream outputs".into()),
            }
        }

        Ok(())
    }

    pub fn validate_outputs(&self) -> Result<(), String> {
        if self.outputs.len() >= 8 {
            return Err("at most eight outputs are supported".into());
        }
        if let Some(program) = &self.program {
            program.validate()?;
        }

        if self.processing.stream_copy {
            self.validate_stream_copy()?;
        }

        let mut ids = HashSet::new();
        let mut hls_outputs = 0;
        let mut desktops = 0;
        let mut moq = 0;
        let required = self.required_program_outputs()?;
        let mut device_names = HashSet::new();

        for output in std::iter::once(&self.output).chain(self.outputs.iter()) {
            if output.label.chars().count() > 128 {
                return Err("output name is too long".into());
            }
            if output.id < 0 || (output.id != 0 && !ids.insert(output.id)) {
                return Err("duplicate or invalid output ID".into());
            }
            if let Some(listener) = output.forward_listener_id {
                if !self
                    .ingest
                    .listeners
                    .iter()
                    .any(|input| input.id > 0 && input.id == listener)
                {
                    return Err(
                        "remove the forwarding destination before removing its live input".into(),
                    );
                }
                if self.ingest.listeners.iter().any(|input| {
                    input.id == listener && matches!(input.backend.as_str(), "ndi" | "decklink")
                }) {
                    return Err("device capture is available through program outputs only".into());
                }
                if output.mode != OutputMode::Stream
                    || output.stream_type == StreamType::Custom
                    || output.encoding_source_id.is_some()
                {
                    return Err(
                        "live ingest forwarding requires an independent RTMP, SRT or UDP output"
                            .into(),
                    );
                }
                if self.recording.enable
                    && (self.recording.source_output_id == Some(output.id)
                        || (self.recording.source == EncodingSource::Encode
                            && output.id == self.output.id))
                {
                    return Err("program recording cannot use a live forwarding destination".into());
                }
            }
            let program_fps = self
                .program
                .as_ref()
                .map_or(self.output.fps, |program| program.fps);

            if !self.processing.stream_copy
                && ff_engine::program_frame_rate(output.fps)
                    != ff_engine::program_frame_rate(program_fps)
            {
                return Err("parallel outputs must use the same frame rate".into());
            }
            if !output.enabled {
                if required
                    .iter()
                    .any(|required| std::ptr::eq(*required, output))
                {
                    output.validate_audio_tracks()?;
                }

                continue;
            }
            if !self.processing.stream_copy {
                self.effective_output(output)?.validate()?;
            }

            if let Some(name) = output.ndi_source_name()
                && !device_names.insert(name.to_ascii_lowercase())
            {
                return Err("device output names must be unique within a channel".into());
            }

            if output.mode == OutputMode::HLS {
                hls_outputs += 1;
                if hls_outputs > 1 {
                    return Err("only one HLS output is supported per channel".into());
                }
            }
            desktops += usize::from(output.mode == OutputMode::Desktop);
            moq += usize::from(output.mode == OutputMode::Moq);
        }
        if desktops > 1 || moq > 1 {
            return Err("at most one desktop and one MoQ output per channel are supported".into());
        }

        Ok(())
    }

    pub async fn new(
        pool: &Pool,
        channel_id: i32,
        output_id: Option<i32>,
    ) -> Result<Self, ServiceError> {
        let global = handles::select_global(pool).await?;
        let channel = handles::select_channel(pool, &channel_id).await?;
        let mut config = handles::select_configuration(pool, channel_id).await?;
        let recording_config = handles::select_recording(pool, channel_id).await?;
        let outputs = handles::select_outputs(pool, channel_id).await?;

        if let Some(id) = output_id {
            config.output_id = id;
        }

        let channel = Channel::new(&global, channel);
        let text_preset = match config.text_preset_id {
            Some(id) => Some(handles::select_preset(pool, channel_id, id).await?),
            None => None,
        };
        let general = General::new(&config);
        let mail = Mail::new(&global, &config);
        let notification = Notification::new(&global, &config);
        let logging = Logging::new(&config);
        let mut processing = Processing::new(&config);
        let audio = Audio::new(&config);
        let listeners = handles::select_live_inputs(pool, config.id).await?;
        let ingest = Ingest { listeners };
        let mut playlist = Playlist::new(&config);
        let source = handles::source::select_source(pool, config.id).await?;
        let text = Text::new(&config, text_preset);
        let task = Task::new(&config);
        let recording = Recording::new(&recording_config);
        let additional_outputs = if output_id.is_some() {
            Vec::new()
        } else {
            outputs
                .iter()
                .filter(|output| {
                    (output.active || output.configured) && output.id != config.output_id
                })
                .cloned()
                .map(Output::from_record)
                .collect()
        };
        let output = Output::new(&config, outputs);
        let program = handles::output::select_program_format(pool, config.id).await?;
        let mut storage = Storage::new(&config, channel.storage.clone(), channel.shared);

        if !channel.playlists.is_dir() {
            fs::create_dir_all(&channel.playlists).await?;
        }

        if !channel.logs.is_dir() {
            fs::create_dir_all(&channel.logs).await?;
        }

        let (filler_path, _, filler) = norm_abs_path(&channel.storage, &config.storage_filler)?;

        storage.filler = filler;
        storage.filler_path = filler_path;

        playlist.start_sec = Some(time_to_sec(&playlist.day_start, &channel.timezone));

        if playlist.length.contains(':') {
            playlist.length_sec = Some(time_to_sec(&playlist.length, &channel.timezone));
        } else {
            playlist.length_sec = Some(86400.0);
        }

        let (logo_path, _, logo) = norm_abs_path(&channel.storage, &processing.logo)?;

        if processing.add_logo && !logo_path.is_file() {
            processing.add_logo = false;
        }

        processing.logo = logo;
        processing.logo_path = logo_path.to_string_lossy().to_string();

        Ok(Self {
            channel,
            general,
            mail,
            notification,
            logging,
            processing,
            audio,
            ingest,
            playlist,
            source,
            storage,
            text,
            task,
            recording,
            output,
            outputs: additional_outputs,
            program,
        })
    }
}

/// Read command line arguments, and override the config with them.
pub async fn get_config(pool: &Pool, channel_id: i32) -> Result<PlayoutConfig, ServiceError> {
    get_config_with_args(pool, channel_id, ARGS.clone()).await
}

async fn get_config_with_args(
    pool: &Pool,
    channel_id: i32,
    args: super::args_parse::Args,
) -> Result<PlayoutConfig, ServiceError> {
    // Keep the full source graph until a CLI selection's effective encoding
    // has been resolved. The override changes this run, never persisted rows.
    let mut config = PlayoutConfig::new(pool, channel_id, None).await?;

    if let Some(selection) = args.output {
        let selected = if selection == super::args_parse::CliOutput::Null {
            config.output.clone()
        } else {
            let outputs = handles::select_outputs(pool, channel_id).await?;
            let mode = selection.mode().to_string();
            let matching = || {
                outputs
                    .iter()
                    .filter(|output| output.name == mode && output.forward_listener_id.is_none())
            };
            let record = matching()
                .find(|output| output.active)
                .or_else(|| matching().find(|output| output.configured))
                .or_else(|| matching().next());

            record
                .cloned()
                .map(Output::from_record)
                .unwrap_or_else(|| config.output.clone())
        };
        let mut output = config
            .effective_output(&selected)
            .map_err(ServiceError::Conflict)?;
        output.enabled = true;

        if let Some(program) = &config.program {
            output.fps = program.fps;

            if output.inherit_resolution {
                output.width = program.width;
                output.height = program.height;
            }
        }

        output.encoding_source_id = None;
        output.forward_listener_id = None;
        output.encoding_variant.clear();
        output.share_encoding = false;
        output.mode = selection.mode();
        output.discard = selection == super::args_parse::CliOutput::Null;
        config.output = output;
        config.outputs.clear();
    }

    config.general.generate = args.generate;
    config.general.validate = args.validate;
    config.general.skip_validation = args.skip_validation;

    if let Some(template_file) = args.template {
        let mut f = fs::File::options()
            .read(true)
            .write(false)
            .open(template_file)
            .await?;
        let mut buffer = Vec::new();
        f.read_to_end(&mut buffer).await?;

        let mut template: Template = serde_json::from_slice(&buffer)?;

        template.sources.sort_by_key(|d1| d1.start);

        config.general.template = Some(template);
    }

    if let Some(paths) = args.paths {
        config.storage.paths = paths;
    }

    if let Some(storage) = args.storage {
        config.channel.storage = PathBuf::from(&storage);
        config.storage.path = PathBuf::from(&storage);
    }

    if let Some(log) = args.logs {
        config.channel.logs = PathBuf::from(&log);
    }

    if let Some(playlist) = args.playlists {
        config.channel.playlists = PathBuf::from(&playlist);
    }

    if let Some(public) = args.public {
        config.channel.public = PathBuf::from(&public);
    }

    if let Some(folder) = args.folder {
        config.channel.storage = folder;
        config.processing.mode = ProcessMode::Folder;
    }

    if let Some(start) = args.start {
        config.playlist.day_start.clone_from(&start);
        config.playlist.start_sec = Some(time_to_sec(&start, &config.channel.timezone));
    }

    if let Some(volume) = args.volume {
        config.audio.volume = volume;
    }

    if let Some(smtp_server) = args.smtp_server {
        config.mail.smtp_server = smtp_server;
    }

    if let Some(smtp_user) = args.smtp_user {
        config.mail.smtp_user = smtp_user;
    }

    if let Some(smtp_password) = args.smtp_password {
        config.mail.smtp_password = smtp_password;
    }

    if args.smtp_starttls.is_some_and(|v| &v == "true") {
        config.mail.smtp_starttls = true;
    }

    if let Some(smtp_port) = args.smtp_port {
        config.mail.smtp_port = smtp_port;
    }

    Ok(config)
}

#[cfg(test)]
mod output_tests {
    use crate::db::storage;
    use std::collections::BTreeMap;

    use crate::utils::args_parse::{Args, CliOutput};

    use super::{Output, OutputMode, PlayoutConfig, ProcessMode, StreamType};

    #[test]
    fn stream_copy_accepts_folder_mode() {
        let mut config = PlayoutConfig::default();
        config.processing.mode = ProcessMode::Folder;
        config.processing.stream_copy = true;
        config.audio.volume = 1.0;
        config.audio.loudness_scope = "off".into();
        config.output = output(OutputMode::HLS);
        config.output.video_options.clear();
        config.output.audio_options.clear();
        config
            .output
            .muxer_options
            .insert("ffplayout_packager".into(), "native".into());

        config.validate_outputs().unwrap();
    }

    #[test]
    fn stream_copy_rejects_hls_variants_and_encoder_options() {
        let mut config = PlayoutConfig::default();
        config.processing.stream_copy = true;
        config.audio.volume = 1.0;
        config.audio.loudness_scope = "off".into();
        config.output = output(OutputMode::HLS);
        config.output.video_options.clear();
        config.output.audio_options.clear();
        config
            .output
            .muxer_options
            .insert("ffplayout_packager".into(), "native".into());

        config.validate_outputs().unwrap();

        config.output.audio_tracks = Some([("stereo".into(), Default::default())].into());
        config.validate_outputs().unwrap();
        config
            .output
            .audio_tracks
            .as_mut()
            .unwrap()
            .get_mut("stereo")
            .unwrap()
            .bitrate = Some(192_000);
        assert!(
            config
                .validate_outputs()
                .unwrap_err()
                .contains("audio track processing")
        );
        config.output.audio_tracks = None;

        config.output.hls_variants.push("small:320x180:400k".into());
        assert!(
            config
                .validate_outputs()
                .unwrap_err()
                .contains("exactly one video variant")
        );
        config.output.hls_variants.clear();
        config
            .output
            .video_options
            .insert("preset".into(), "ultrafast".into());
        assert!(
            config
                .validate_outputs()
                .unwrap_err()
                .contains("encoder options")
        );
    }

    #[test]
    fn stream_copy_rejects_unavailable_muxers_and_reserved_hls_names() {
        let mut config = PlayoutConfig::default();
        config.processing.stream_copy = true;
        config.audio.volume = 1.0;
        config.audio.loudness_scope = "off".into();
        config.output = output(OutputMode::HLS);
        config.output.video_options.clear();
        config.output.audio_options.clear();
        config.output.muxer_options = super::new_hls_muxer_options();

        for name in ["master", "a b", ff_engine::HLS_SHARED_AUDIO_NAME] {
            config.output.hls_playlist_name = name.into();
            config
                .output
                .muxer_options
                .insert("hls_shared_audio".into(), "1".into());
            let error = config.validate_outputs().unwrap_err();
            assert!(error.contains("name"), "{error}");
        }

        config.output = output(OutputMode::Stream);
        config.output.video_options.clear();
        config.output.audio_options.clear();
        config.output.stream_type = StreamType::Custom;
        config.output.stream_format = " mp4 ".into();
        config.output.muxer_options.clear();
        config
            .output
            .muxer_options
            .insert("movflags".into(), "faststart".into());
        config.validate_outputs().unwrap();

        config.output.stream_format = "unknown-test-muxer".into();
        config.output.muxer_options.clear();
        assert!(
            config
                .validate_outputs()
                .unwrap_err()
                .contains("not available")
        );
    }

    #[test]
    fn stream_copy_transcode_fallback_requires_a_single_supported_stream() {
        let mut config = PlayoutConfig::default();
        config.processing.stream_copy = true;
        config.audio.volume = 1.0;
        config.audio.loudness_scope = "off".into();
        config.output = output(OutputMode::Stream);
        config.output.video_options.clear();
        config.output.audio_options.clear();
        config.output.muxer_options =
            [(super::STREAM_COPY_TRANSCODE_FALLBACK.into(), "1".into())].into();

        for (stream_type, url) in [
            (StreamType::Rtmp, "rtmp://localhost/live/test"),
            (StreamType::Rtmp, "rtmps://localhost/live/test"),
            (StreamType::Srt, "srt://localhost:9000"),
            (StreamType::Udp, "udp://localhost:9000"),
        ] {
            config.output.stream_type = stream_type;
            config.output.stream_url = url.into();
            config.validate_outputs().unwrap();
            assert!(config.output.copy_transcode_fallback());
            assert!(config.output.engine_muxer_options().is_empty());
        }

        config.output.stream_type = StreamType::Srt;
        assert!(
            config
                .validate_outputs()
                .unwrap_err()
                .contains("requires one RTMP, SRT or UDP output")
        );
        config.output.stream_type = StreamType::Udp;

        let mut second = config.output.clone();
        second.id = 1;
        second.muxer_options.clear();
        config.outputs.push(second);
        assert!(
            config
                .validate_outputs()
                .unwrap_err()
                .contains("requires one RTMP, SRT or UDP output")
        );
        config.outputs.clear();

        config.output.stream_type = StreamType::Custom;
        config.output.stream_format = "mpegts".into();
        assert!(
            config
                .validate_outputs()
                .unwrap_err()
                .contains("requires one RTMP, SRT or UDP output")
        );
    }

    #[test]
    fn copy_extensions_can_share_one_hls_destination() {
        let mut config = PlayoutConfig::default();
        config.processing.stream_copy = true;
        config.audio.volume = 1.0;
        config.audio.loudness_scope = "off".into();
        config.output = output(OutputMode::HLS);
        config.output.video_options.clear();
        config.output.muxer_options = super::new_hls_muxer_options();

        config
            .output
            .muxer_options
            .insert(super::HLS_COPY_TRANSCODE_FALLBACK.into(), "1".into());
        config.validate_outputs().unwrap();

        config
            .output
            .muxer_options
            .insert(super::HLS_COPY_SOURCE_VARIANTS.into(), "1".into());

        config.validate_outputs().unwrap();
        config.output.hls_variants.push("small:320x180:400k".into());
        config
            .output
            .video_options
            .insert("preset".into(), "ultrafast".into());
        config
            .output
            .muxer_options
            .insert("hls_shared_audio".into(), "1".into());
        config.validate_outputs().unwrap();

        config.output.hls_variants[0] = "small:320x180:400k::15".into();
        config.validate_outputs().unwrap();
        config.output.muxer_options.insert(
            super::HLS_COPY_AUDIO_RENDITIONS.into(),
            r#"[{"source_track":2,"title":"Deutsch","language":"de"}]"#.into(),
        );
        config.validate_outputs().unwrap();
        assert_eq!(config.output.hls_copy_audio(1).unwrap()[0].source_track, 2);
        assert!(config.output.hls_copy_audio(2).is_err());

        config.output.hls_variants[0] = "audio_2:320x180:400k".into();
        assert!(config.validate_outputs().unwrap_err().contains("audio_2"));

        config.output.hls_variants[0] = "audio_3:320x180:400k".into();
        config.validate_outputs().unwrap();

        let original = std::mem::replace(&mut config.output.hls_playlist_name, "audio_2".into());

        assert!(config.validate_outputs().unwrap_err().contains("audio_2"));
        config.output.hls_playlist_name = original;
        assert!(
            !config
                .output
                .engine_muxer_options()
                .contains_key(super::HLS_COPY_AUDIO_RENDITIONS)
        );
        config
            .output
            .muxer_options
            .remove(super::HLS_COPY_AUDIO_RENDITIONS);
        config.output.hls_variants[0] = "small:320x180:400k::15:44100:mono".into();
        assert!(
            config
                .validate_outputs()
                .unwrap_err()
                .contains("shared HLS audio")
        );
        config.output.muxer_options.remove("hls_shared_audio");
        config.validate_outputs().unwrap();
        config.output.hls_variants[0] = "small:320x180:400k::23.976".into();
        assert!(
            config
                .validate_outputs()
                .unwrap_err()
                .contains("keyframe grid")
        );
        config.output.hls_variants[0] = "small:320x180:400k".into();

        config.output.video_codec = "missing-encoder".into();
        assert!(
            config
                .validate_outputs()
                .unwrap_err()
                .contains("unsupported video codec")
        );
        config.output.video_codec = "libx264".into();
        config.processing.stream_copy_audio_track = 2;
        config.validate_outputs().unwrap();

        config.output.hls_variants.clear();
        config.output.video_options.clear();
        config.output.muxer_options.remove("hls_shared_audio");
        config
            .output
            .muxer_options
            .remove(super::HLS_COPY_TRANSCODE_FALLBACK);
        assert!(
            config
                .validate_outputs()
                .unwrap_err()
                .contains("select a different source audio track")
        );

        config
            .output
            .muxer_options
            .remove(super::HLS_COPY_SOURCE_VARIANTS);
        config
            .output
            .muxer_options
            .insert(super::HLS_COPY_TRANSCODE_FALLBACK.into(), "1".into());
        config.validate_outputs().unwrap();
    }

    fn output(mode: OutputMode) -> Output {
        Output {
            id: 1,
            audio_mode: None,
            audio_tracks: None,
            label: String::new(),
            enabled: true,
            inherit_resolution: false,
            share_encoding: true,
            encoding_source_id: None,
            forward_listener_id: None,
            forward_mode: ff_engine::ForwardMode::Auto,
            encoding_variant: String::new(),
            public_moq: false,
            mode,
            discard: false,
            stream_url: "rtmp://localhost/live/test".to_string(),
            device_backend: String::new(),
            device_identifier: String::new(),
            device_options: BTreeMap::new(),
            stream_type: StreamType::Rtmp,
            stream_format: String::new(),
            hls_playlist_name: "stream".to_string(),
            hls_segment_duration: 6,
            hls_list_size: 600,
            desktop_fullscreen: false,
            width: 1280,
            height: 720,
            fps: 25.0,
            video_codec: "libx264".to_string(),
            video_options: ff_engine::video_option_defaults("libx264"),
            protocol_options: BTreeMap::new(),
            muxer_options: BTreeMap::new(),
            metadata_options: BTreeMap::new(),
            audio_codec: "aac".to_string(),
            audio_options: BTreeMap::new(),
            audio_bitrate: 128,
            hls_variants: Vec::new(),
        }
    }

    async fn cli_pool() -> storage::Pool {
        let pool = storage::PoolOptions::new()
            .max_connections(1)
            .connect(":memory:")
            .await
            .unwrap();
        crate::db::handles::db_migrate(&pool).await.unwrap();
        let dir =
            std::env::temp_dir().join(format!("ffplayout-cli-config-{}", uuid::Uuid::new_v4()));
        storage::query("UPDATE config_global SET public=?1, logs=?1, playlists=?1, storage=?1")
            .bind(dir.to_string_lossy())
            .execute(&pool)
            .await
            .unwrap();
        storage::query("UPDATE channels SET public=?1, playlists=?1, storage=?1")
            .bind(dir.to_string_lossy())
            .execute(&pool)
            .await
            .unwrap();
        storage::query("UPDATE config_storage SET filler=''")
            .execute(&pool)
            .await
            .unwrap();

        pool
    }

    async fn cli_config(pool: &storage::Pool, selection: CliOutput) -> PlayoutConfig {
        super::get_config_with_args(
            pool,
            1,
            Args {
                output: Some(selection),
                ..Default::default()
            },
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn cli_activates_a_disabled_configured_output_without_writing_it() {
        let pool = cli_pool().await;
        storage::raw_sql("UPDATE config_output SET active=(name='hls'), configured=1; UPDATE config_output SET width=640,height=360,inherit_resolution=1 WHERE name='stream'; UPDATE config SET program_format='{\"width\":1920,\"height\":1080,\"fps\":30.0}';")
            .execute(&pool).await.unwrap();
        let before =
            serde_json::to_value(crate::db::handles::select_outputs(&pool, 1).await.unwrap())
                .unwrap();
        let runtime = cli_config(&pool, CliOutput::Stream).await;
        runtime.validate_outputs().unwrap();
        assert!(runtime.output.enabled);
        assert!(runtime.outputs.is_empty());
        assert_eq!(
            (
                runtime.output.width,
                runtime.output.height,
                runtime.output.fps
            ),
            (1920, 1080, 30.0)
        );
        assert_eq!(
            before,
            serde_json::to_value(crate::db::handles::select_outputs(&pool, 1).await.unwrap())
                .unwrap()
        );
    }

    #[tokio::test]
    async fn cli_resolves_shared_hls_variant_chains_before_removing_other_outputs() {
        let pool = cli_pool().await;
        let records = crate::db::handles::select_outputs(&pool, 1).await.unwrap();
        let hls = records
            .iter()
            .find(|output| output.name == "hls")
            .unwrap()
            .id;
        let stream = records
            .iter()
            .find(|output| output.name == "stream")
            .unwrap()
            .id;
        storage::query("UPDATE config_output SET active=1,configured=1,share_encoding=0, video_codec='libx264',audio_codec='aac' WHERE id IN (?1,?2)")
            .bind(hls).bind(stream).execute(&pool).await.unwrap();
        storage::query("UPDATE config_output SET hls_playlist_name='base',hls_variants='small:320x180:450k:64k' WHERE id=?1")
            .bind(hls).execute(&pool).await.unwrap();
        // A derived HLS output forwards the original small rendition under its own name.
        let mut derived = records
            .iter()
            .find(|output| output.name == "hls")
            .unwrap()
            .clone();
        derived.hls_playlist_name = Some("derived".into());
        let derived_id = crate::db::handles::insert_output(&pool, 1, &derived, true)
            .await
            .unwrap();
        storage::query("UPDATE config_output SET configured=1,share_encoding=1,encoding_source_id=?1,encoding_variant='small' WHERE id=?2")
            .bind(hls).bind(derived_id).execute(&pool).await.unwrap();
        storage::query("UPDATE config_output SET priority=0,share_encoding=1,encoding_source_id=?1,encoding_variant='derived' WHERE id=?2")
            .bind(derived_id).bind(stream).execute(&pool).await.unwrap();
        storage::query("UPDATE config_output SET priority=1 WHERE id!=?1")
            .bind(stream)
            .execute(&pool)
            .await
            .unwrap();
        let before =
            serde_json::to_value(crate::db::handles::select_outputs(&pool, 1).await.unwrap())
                .unwrap();
        for selection in [CliOutput::Stream, CliOutput::Null] {
            let runtime = cli_config(&pool, selection).await;
            assert_eq!(runtime.output.id, stream);
            assert!(runtime.outputs.is_empty());
            assert_eq!((runtime.output.width, runtime.output.height), (320, 180));
            assert_eq!(runtime.output.audio_bitrate, 64);
            assert_eq!(runtime.output.video_options["maxrate"], "450");
            assert!(!runtime.output.share_encoding);
            assert_eq!(runtime.output.encoding_source_id, None);
            assert!(runtime.output.encoding_variant.is_empty());
            assert!(runtime.output.hls_variants.is_empty());
            if selection == CliOutput::Null {
                runtime.output.for_playout().validate().unwrap();
            } else {
                runtime.validate_outputs().unwrap();
            }
        }
        assert_eq!(
            before,
            serde_json::to_value(crate::db::handles::select_outputs(&pool, 1).await.unwrap())
                .unwrap()
        );
    }

    #[tokio::test]
    async fn cli_prefers_active_then_configured_outputs_over_legacy_presets() {
        let pool = cli_pool().await;
        let preset = crate::db::handles::select_outputs(&pool, 1)
            .await
            .unwrap()
            .into_iter()
            .find(|output| output.name == "stream")
            .unwrap();
        let configured = crate::db::handles::insert_output(&pool, 1, &preset, false)
            .await
            .unwrap();
        let active = crate::db::handles::insert_output(&pool, 1, &preset, true)
            .await
            .unwrap();
        storage::query("UPDATE config_output SET configured=1 WHERE id IN (?1,?2)")
            .bind(configured)
            .bind(active)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(cli_config(&pool, CliOutput::Stream).await.output.id, active);
        storage::query("UPDATE config_output SET active=0 WHERE id=?1")
            .bind(active)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            cli_config(&pool, CliOutput::Stream).await.output.id,
            configured
        );
        storage::query("UPDATE config_output SET configured=0 WHERE id IN (?1,?2)")
            .bind(configured)
            .bind(active)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            cli_config(&pool, CliOutput::Stream).await.output.id,
            preset.id
        );
    }

    #[tokio::test]
    async fn null_override_does_not_persist_or_replace_the_stored_output() {
        use crate::db::handles;
        let pool = storage::PoolOptions::new()
            .max_connections(1)
            .connect(":memory:")
            .await
            .unwrap();
        handles::db_migrate(&pool).await.unwrap();
        let dir =
            std::env::temp_dir().join(format!("ffplayout-null-config-{}", std::process::id()));
        let storage = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage")
            .canonicalize()
            .unwrap();
        storage::query("UPDATE config_global SET public=?1, logs=?1, playlists=?1, storage=?2")
            .bind(dir.to_string_lossy())
            .bind(storage.to_string_lossy())
            .execute(&pool)
            .await
            .unwrap();
        storage::query("UPDATE channels SET public=?1, playlists=?1, storage=?2")
            .bind(dir.to_string_lossy())
            .bind(storage.to_string_lossy())
            .execute(&pool)
            .await
            .unwrap();
        storage::query("UPDATE config_output SET active=(name IN ('hls', 'stream'))")
            .execute(&pool)
            .await
            .unwrap();
        let before = super::get_config_with_args(&pool, 1, Args::default())
            .await
            .unwrap();
        let runtime = super::get_config_with_args(
            &pool,
            1,
            Args {
                output: Some(CliOutput::Null),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(!before.outputs.is_empty());
        assert!(runtime.outputs.is_empty());
        assert!(runtime.output.discard);
        assert_eq!(runtime.output.mode, OutputMode::Stream);
        assert_eq!(runtime.output.stream_type, StreamType::Rtmp);
        assert_eq!(runtime.output.for_playout().stream_format, "null");
        runtime.output.for_playout().validate().unwrap();
        assert!(
            serde_json::to_value(&runtime.output)
                .unwrap()
                .get("discard")
                .is_none()
        );
        let after = super::get_config_with_args(&pool, 1, Args::default())
            .await
            .unwrap();
        assert_eq!(before.outputs.len(), after.outputs.len());
        assert!(!after.output.discard);
        assert_eq!(after.output.mode, OutputMode::HLS);
        assert_eq!(
            serde_json::to_value(&before.output).unwrap(),
            serde_json::to_value(&after.output).unwrap()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn moq_reuses_a_named_hls_variant_and_rejects_unavailable_sources() {
        let mut hls = output(OutputMode::HLS);
        hls.id = 42;
        hls.hls_variants = vec!["small:640x360:800k:96k".into()];
        let mut moq = output(OutputMode::Moq);
        moq.id = 43;
        moq.encoding_source_id = Some(42);
        moq.encoding_variant = "small".into();
        let mut config = PlayoutConfig {
            output: hls,
            outputs: vec![moq],
            ..Default::default()
        };
        assert!(config.validate_outputs().is_ok());
        assert_eq!(config.encoding_source(&config.outputs[0]).unwrap().1, 1);
        config.outputs[0].encoding_variant = "missing".into();
        assert!(config.validate_outputs().is_err());
        config.outputs[0].encoding_variant = "small".into();
        config.output.audio_codec = "mp3".into();

        assert!(config.validate_outputs().is_err());

        config.output.audio_codec = "aac".into();
        config.output.enabled = false;
        assert!(config.encoding_source(&config.outputs[0]).is_ok());
    }

    #[test]
    fn encoding_sources_preserve_disabled_owners_and_reject_cycles_and_desktop() {
        let mut root = output(OutputMode::HLS);
        root.id = 11;
        root.hls_variants = vec!["small:640x360:800k:96k".into()];
        let mut stream = output(OutputMode::Stream);
        stream.id = 12;
        stream.encoding_source_id = Some(11);
        stream.encoding_variant = "small".into();
        let mut hls = output(OutputMode::Stream);
        hls.id = 13;
        hls.encoding_source_id = Some(12);
        let mut config = PlayoutConfig {
            output: root,
            outputs: vec![stream, hls],
            ..Default::default()
        };
        assert!(config.validate_outputs().is_ok());
        let (owner, index) = config.encoding_source(&config.outputs[1]).unwrap();
        assert_eq!((owner.id, index), (11, 1));
        let effective = config.effective_output(&config.outputs[1]).unwrap();
        assert_eq!(
            (effective.width, effective.height, effective.audio_bitrate),
            (640, 360, 96)
        );
        config.output.encoding_source_id = Some(13);
        config.output.encoding_variant = "small".into();
        assert!(config.validate_outputs().is_err());
        config.output.encoding_source_id = None;
        config.outputs[0].enabled = false;
        assert!(config.validate_outputs().is_ok());
        config.outputs[0].enabled = true;
        config.output.mode = OutputMode::Desktop;
        assert!(config.validate_outputs().is_err());
        config.output.mode = OutputMode::HLS;
        config.outputs[0].encoding_source_id = Some(12);
        assert!(config.validate_outputs().is_err());
    }

    #[test]
    fn standalone_moq_requires_compatible_codecs() {
        let mut config = PlayoutConfig {
            output: output(OutputMode::Moq),
            ..Default::default()
        };
        assert!(config.validate_outputs().is_ok());
        if ff_engine::ffmpeg_capabilities()
            .usable_codecs(ff_engine::FfmpegMediaType::Video)
            .iter()
            .any(|codec| codec.name == "libsvtav1")
        {
            config.output.video_codec = "libsvtav1".into();
            config.output.video_options = ff_engine::video_option_defaults("libsvtav1");
            assert!(config.validate_outputs().is_ok());
        }

        if ff_engine::ffmpeg_capabilities()
            .encoders
            .iter()
            .any(|codec| codec.name == "libopus")
        {
            config.output.audio_codec = "libopus".into();

            assert!(config.validate_outputs().is_ok());
        }

        config.output.audio_codec = "mp3".into();

        assert!(config.validate_outputs().is_err());
    }

    #[test]
    fn moq_can_keep_its_audio_encoder_while_reusing_hls_video() {
        let mut hls = output(OutputMode::HLS);
        hls.id = 42;
        hls.hls_variants = vec!["small:640x360:800k:96k".into()];
        let mut moq = output(OutputMode::Moq);
        moq.id = 43;
        moq.encoding_source_id = Some(42);
        moq.encoding_variant = "small".into();
        moq.audio_codec = "libopus".into();
        moq.audio_bitrate = 64;
        let config = PlayoutConfig {
            output: hls,
            ..Default::default()
        };
        let inherited = config.effective_output(&moq).unwrap();

        assert_eq!(inherited.audio_codec, "aac");
        assert_eq!(inherited.audio_bitrate, 96);

        moq.muxer_options.insert("moq_own_audio".into(), "1".into());

        let own_audio = config.effective_output(&moq).unwrap();

        assert_eq!((own_audio.width, own_audio.height), (640, 360));
        assert_eq!(own_audio.audio_codec, "libopus");
        assert_eq!(own_audio.audio_bitrate, 64);
        assert!(own_audio.moq_own_audio());
        assert!(
            !own_audio
                .engine_muxer_options()
                .contains_key("moq_own_audio")
        );
    }

    #[test]
    fn parallel_outputs_validate_ids_frame_rates_and_destination_collisions() {
        let mut config = PlayoutConfig {
            output: output(OutputMode::Stream),
            ..Default::default()
        };
        config.output.id = 1;
        let mut additional = output(OutputMode::Stream);
        additional.id = 2;
        config.outputs.push(additional);
        assert!(config.validate_outputs().is_ok());
        config.outputs[0].id = 1;
        assert!(config.validate_outputs().is_err());
        config.outputs[0].id = 2;
        config.outputs[0].fps = 30.0;
        assert!(config.validate_outputs().is_err());
        config.outputs[0].fps = config.output.fps;
        config.output.mode = OutputMode::Desktop;
        config.outputs[0].mode = OutputMode::Desktop;
        assert!(config.validate_outputs().is_err());
    }

    #[test]
    fn only_one_enabled_hls_output_is_allowed() {
        let mut config = PlayoutConfig {
            output: output(OutputMode::HLS),
            ..Default::default()
        };
        let mut additional = output(OutputMode::HLS);
        additional.id = 2;
        additional.hls_playlist_name = "secondary".into();
        config.outputs.push(additional);
        assert!(config.validate_outputs().is_err());

        config.outputs[0].enabled = false;
        assert!(config.validate_outputs().is_ok());
    }

    #[test]
    fn validates_structured_output_settings() {
        assert!(output(OutputMode::HLS).validate().is_ok());
        assert!(output(OutputMode::Stream).validate().is_ok());
    }

    #[test]
    fn stereo_track_encoder_must_match_the_output_container() {
        let mut source = output(OutputMode::Stream);
        source.stream_type = StreamType::Srt;
        source.stream_url = "srt://localhost:9000".into();
        source.audio_tracks = Some(
            [(
                "stereo".into(),
                ff_engine::AudioTrackSettings {
                    codec: Some("flac".into()),
                    ..Default::default()
                },
            )]
            .into(),
        );

        assert!(
            source
                .validate()
                .unwrap_err()
                .contains("audio track stereo")
        );

        source
            .audio_tracks
            .as_mut()
            .unwrap()
            .get_mut("stereo")
            .unwrap()
            .codec = Some("mp2".into());

        assert!(source.validate().is_ok());

        let mut destination = output(OutputMode::Stream);
        destination.id = 2;
        destination.encoding_source_id = Some(source.id);
        let config = PlayoutConfig {
            output: source.clone(),
            outputs: vec![destination],
            ..Default::default()
        };

        assert!(
            config
                .validate_outputs()
                .unwrap_err()
                .contains("unsupported audio codec \"mp2\"")
        );

        source.stream_type = StreamType::Rtmp;
        source.stream_url = "rtmp://localhost/live/test".into();

        assert!(source.validate().is_ok());
        assert_eq!(
            source.audio_track("stereo"),
            ff_engine::AudioTrackSettings::default()
        );
        assert_eq!(
            source.audio_tracks.unwrap()["stereo"].codec.as_deref(),
            Some("mp2")
        );
    }

    #[test]
    fn decklink_requires_the_supported_sdi_format() {
        let mut output = output(OutputMode::Device);
        output.device_backend = "decklink".into();
        output.device_identifier = "id:123".into();

        assert!(output.validate().unwrap_err().contains("1920x1080"));

        output.width = 1920;
        output.height = 1080;

        assert_eq!(
            output.device_backend().unwrap(),
            ff_engine::DeviceBackend::DeckLink
        );
        assert!(output.validate().is_ok());

        for fps in [23.976, 24.0, 29.97, 30.0, 50.0, 59.94, 60.0] {
            output.fps = fps;

            assert!(output.validate().is_ok(), "{fps}");
        }

        output.fps = 47.952;

        assert!(
            output
                .validate()
                .unwrap_err()
                .contains("progressive 1920x1080")
        );
    }

    #[test]
    fn output_metadata_roundtrips_and_is_rejected_for_raw_outputs() {
        let mut output = output(OutputMode::Stream);
        output
            .metadata_options
            .insert("copyright".into(), "© Example".into());
        assert!(output.validate().is_ok());

        let decoded: Output =
            serde_json::from_value(serde_json::to_value(&output).unwrap()).unwrap();

        assert_eq!(decoded.metadata_options, output.metadata_options);

        output.device_backend = "ndi".into();
        output.device_identifier = "Test NDI".into();

        for mode in [OutputMode::Desktop, OutputMode::Device] {
            output.mode = mode;

            assert_eq!(
                output.validate().unwrap_err(),
                "container metadata is unavailable for raw outputs"
            );
        }
    }

    #[test]
    fn validates_output_protocol_options_before_saving() {
        let mut output = output(OutputMode::Stream);
        output.stream_type = StreamType::Srt;
        output.stream_url = "srt://localhost:9000".to_string();
        output
            .protocol_options
            .insert("latency".to_string(), "2000000".to_string());
        assert!(output.validate().is_ok());

        output
            .protocol_options
            .insert("rw_timeout".to_string(), "0".to_string());
        assert!(
            output
                .validate()
                .unwrap_err()
                .contains("managed by ffplayout")
        );
        output.protocol_options.remove("rw_timeout");
        output.stream_url = "srt://localhost:9000?latency=20000".to_string();
        assert!(
            output
                .validate()
                .unwrap_err()
                .contains("conflicts with the output URL")
        );
        output.stream_url = "srt://localhost:9000?latency=2000000".to_string();
        assert!(output.validate().is_ok());
    }

    #[test]
    fn protocol_options_roundtrip_through_the_configuration_api_shape() {
        let mut output = output(OutputMode::Stream);
        output.stream_type = StreamType::Srt;
        output.stream_url = "srt://localhost:9000".to_string();
        output.protocol_options = BTreeMap::from([
            ("latency".to_string(), "2000000".to_string()),
            (
                "passphrase".to_string(),
                "a sufficiently long secret".to_string(),
            ),
        ]);

        let json = serde_json::to_value(&output).unwrap();
        let decoded: Output = serde_json::from_value(json).unwrap();

        assert_eq!(decoded.protocol_options, output.protocol_options);
    }

    #[test]
    fn rejects_protocol_options_for_non_stream_outputs() {
        for mode in [OutputMode::HLS, OutputMode::Desktop] {
            let mut output = output(mode);
            output
                .protocol_options
                .insert("pkt_size".to_string(), "1316".to_string());
            assert!(
                output
                    .validate()
                    .unwrap_err()
                    .contains("only be used with network stream outputs")
            );
        }
    }

    #[test]
    fn legacy_moq_protocol_options_are_retired_without_blocking_validation() {
        let mut record = crate::db::models::Output::new(1, OutputMode::Moq);
        record.protocol_options = r#"{"tcp_nodelay":"1"}"#.into();
        let mut output = Output::from_record(record);
        assert!(output.protocol_options.is_empty());
        assert!(output.validate().is_ok());

        // A client that still holds the old configuration can save it as well.
        output
            .protocol_options
            .insert("tcp_nodelay".into(), "1".into());
        assert!(output.validate().is_ok());
        output.width = 0;
        assert!(output.validate().is_err());
    }

    #[test]
    fn moq_owns_low_latency_tuning_and_shared_outputs_keep_the_owner_settings() {
        let mut moq = output(OutputMode::Moq);
        moq.id = 1;
        moq.video_options.insert("tune".into(), "none".into());
        let mut hls = output(OutputMode::HLS);
        hls.id = 2;
        hls.video_options.insert("tune".into(), "none".into());
        let mut config = PlayoutConfig {
            output: moq.clone(),
            outputs: vec![hls.clone()],
            ..Default::default()
        };
        assert_eq!(
            config.effective_output(&moq).unwrap().video_options["tune"],
            "zerolatency"
        );
        moq.encoding_source_id = Some(2);
        moq.encoding_variant = hls.hls_playlist_name.clone();
        assert_eq!(
            config.effective_output(&moq).unwrap().video_options["tune"],
            "none"
        );
        hls.encoding_source_id = Some(1);
        config.outputs = vec![hls.clone()];
        assert_eq!(
            config.effective_output(&hls).unwrap().video_options["tune"],
            "zerolatency"
        );
    }

    #[test]
    fn audio_validation_checks_output_and_hls_variant_bitrates() {
        let mut output = output(OutputMode::Stream);
        output.stream_type = StreamType::Srt;
        output.stream_url = "srt://localhost:9000".to_string();
        output.audio_codec = "mp2".to_string();
        output
            .audio_options
            .insert("cutoff".to_string(), "0".to_string());
        output.validate().unwrap();
        output.audio_bitrate = 129;
        assert!(
            output
                .validate()
                .unwrap_err()
                .contains("audio encoder options")
        );
        output.audio_bitrate = 128;
        // Exercise rendition validation directly: FFmpeg builds differ in
        // whether the HLS muxer advertises MP2 support.
        output.mode = OutputMode::HLS;
        output.hls_variants = vec!["low:640x360:1000k:129k".to_string()];
        assert!(
            output
                .validate_hls_audio_options(false)
                .unwrap_err()
                .contains("HLS variant")
        );
        output.hls_variants = vec!["low:640x360:1000k:96k".to_string()];
        assert!(output.validate_hls_audio_options(false).is_ok());
    }

    #[test]
    fn validates_audio_encoder_options_before_saving() {
        let mut output = output(OutputMode::HLS);
        output
            .audio_options
            .insert("aac_coder".to_string(), "fast".to_string());
        assert!(output.validate().is_ok());

        output
            .audio_options
            .insert("aac_codre".to_string(), "fast".to_string());
        assert!(
            output
                .validate()
                .unwrap_err()
                .contains("unsupported audio option")
        );
    }

    #[test]
    fn custom_stream_requires_an_output_format() {
        let mut output = output(OutputMode::Stream);
        output.stream_type = StreamType::Custom;

        assert_eq!(
            output.validate(),
            Err("custom stream format must not be empty".to_string())
        );
    }

    #[test]
    fn custom_stream_accepts_an_available_muxer() {
        let mut output = output(OutputMode::Stream);
        output.stream_type = StreamType::Custom;
        output.stream_format = "matroska".to_string();

        assert!(output.validate().is_ok());
    }

    #[test]
    fn custom_pcm_output_does_not_require_an_audio_bitrate() {
        let mut output = output(OutputMode::Stream);
        output.stream_type = StreamType::Custom;
        output.stream_format = "matroska".to_string();
        output.audio_codec = "pcm_s16le".to_string();
        output.audio_bitrate = 0;

        assert!(output.validate().is_ok());
    }

    #[test]
    fn shared_hls_audio_requires_native_and_uses_the_base_audio_bitrate() {
        let mut output = output(OutputMode::HLS);
        output.audio_bitrate = 96;
        output
            .muxer_options
            .insert("hls_shared_audio".into(), "1".into());

        assert!(output.validate().is_err());
        output
            .muxer_options
            .insert("ffplayout_packager".into(), "native".into());
        assert!(output.validate().is_ok());

        output
            .muxer_options
            .insert("hls_segment_type".into(), "fmp4".into());
        assert!(output.validate().is_ok());

        output.hls_variants = vec![
            "small:320x180:600k:64k".into(),
            "mid:640x360:1200k".into(),
            "high:1280x720:2200k:abc".into(),
        ];

        assert!(output.validate().is_ok());
        assert!(
            output
                .hls_streams()
                .unwrap()
                .iter()
                .all(|stream| stream.audio_bitrate == 96_000)
        );

        output.audio_bitrate = 160;

        assert!(
            output
                .hls_streams()
                .unwrap()
                .iter()
                .all(|stream| stream.audio_bitrate == 160_000)
        );

        output.muxer_options.remove("hls_shared_audio");

        assert!(output.validate().unwrap_err().contains("abc"));

        output.hls_variants.pop();

        assert_eq!(output.hls_streams().unwrap()[1].audio_bitrate, 64_000);
    }

    #[test]
    fn native_hls_selection_survives_serialization_and_rejects_unsupported_settings() {
        let mut output = output(OutputMode::HLS);

        output
            .muxer_options
            .insert("ffplayout_packager".into(), "native".into());
        assert!(output.validate().is_ok());
        output
            .muxer_options
            .insert("hls_segment_type".into(), "fmp4".into());
        assert!(output.validate().is_ok());

        let capabilities = ff_engine::ffmpeg_capabilities();
        for name in ["libx265", "libsvtav1"] {
            if capabilities
                .encoders
                .iter()
                .any(|encoder| encoder.name == name)
            {
                let mut alternate = output.clone();
                alternate.video_codec = name.into();
                alternate.video_options = ff_engine::video_option_defaults(name);
                assert!(
                    alternate.validate().is_ok(),
                    "{name}: {:?}",
                    alternate.validate()
                );
                alternate
                    .muxer_options
                    .insert("hls_segment_type".into(), "mpegts".into());
                assert!(alternate.validate().unwrap_err().contains("requires fMP4"));
            }
        }

        let json = serde_json::to_string(&output).unwrap();
        let restored: Output = serde_json::from_str(&json).unwrap();

        assert_eq!(
            restored.muxer_options.get("ffplayout_packager").unwrap(),
            "native"
        );

        output.hls_list_size = 0;
        assert!(output.validate().unwrap_err().contains("native HLS"));
        output.hls_list_size = 3;
        output
            .muxer_options
            .insert("hls_init_time".into(), "1".into());
        assert!(output.validate().unwrap_err().contains("native HLS"));
        output.muxer_options.remove("hls_init_time");
        output
            .metadata_options
            .insert("title".into(), "Example".into());
        assert!(output.validate().unwrap_err().contains("native HLS"));
    }

    #[test]
    fn rejects_zero_hls_segment_duration() {
        let mut output = output(OutputMode::HLS);
        output.hls_segment_duration = 0;
        assert_eq!(
            output.validate().unwrap_err(),
            "HLS segment duration must be greater than zero"
        );
    }

    #[test]
    fn rejects_hls_options_that_conflict_with_segment_management() {
        let mut config = output(OutputMode::HLS);
        config
            .muxer_options
            .insert("hls_time".to_string(), "30".to_string());

        assert!(config.validate().is_err());
    }

    #[test]
    fn hls_http_target_validates_directory_urls_and_stays_out_of_engine_options() {
        use super::HLS_HTTP_URL;

        let mut hls = output(OutputMode::HLS);

        hls.muxer_options
            .insert("ffplayout_packager".into(), "native".into());

        for value in [
            "ftp://host/live/",
            "https://host/live",
            "https://host/live/#fragment",
            "https://host/live/?token=upload",
            "https://host/live%20hd/",
        ] {
            hls.muxer_options.insert(HLS_HTTP_URL.into(), value.into());

            assert!(hls.hls_http_url().is_err());
        }

        let target = "https://host/live/";
        hls.muxer_options.insert(HLS_HTTP_URL.into(), target.into());

        assert_eq!(hls.hls_http_url().unwrap().unwrap().as_str(), target);
        assert!(hls.validate().is_ok());
        assert!(!hls.engine_muxer_options().contains_key(HLS_HTTP_URL));

        for packager in [None, Some("ffmpeg")] {
            hls.muxer_options.remove("ffplayout_packager");
            if let Some(packager) = packager {
                hls.muxer_options
                    .insert("ffplayout_packager".into(), packager.into());
            }

            assert_eq!(
                hls.validate().unwrap_err(),
                "HTTP upload requires the native HLS packager"
            );
        }
        hls.mode = OutputMode::Stream;
        assert!(hls.hls_http_url().is_err());
    }

    #[test]
    fn hls_http_output_auth_requires_https_and_channel_scoped_variables() {
        use super::{HLS_HTTP_AUTH, HLS_HTTP_URL};

        let mut hls = output(OutputMode::HLS);
        hls.muxer_options.extend([
            ("ffplayout_packager".into(), "native".into()),
            (HLS_HTTP_URL.into(), "https://origin.example/live/".into()),
            (
                HLS_HTTP_AUTH.into(),
                r#"{"type":"headers","headers":{"AccessKey":"FFPLAYOUT_HLS_4_BUNNY_KEY"}}"#.into(),
            ),
        ]);

        assert!(hls.validate().is_ok());
        assert!(hls.hls_http_auth(4).unwrap().is_some());
        assert!(hls.hls_http_auth(40).is_err());
        assert!(!hls.engine_muxer_options().contains_key(HLS_HTTP_AUTH));

        hls.muxer_options
            .insert(HLS_HTTP_URL.into(), "http://origin.example/live/".into());

        assert!(hls.validate().unwrap_err().contains("HTTPS"));
        assert!(hls.hls_http_auth(4).is_err());

        hls.muxer_options.remove(HLS_HTTP_URL);

        assert!(hls.validate().is_err());
    }

    #[test]
    fn rejects_unknown_muxer_options_before_saving() {
        let mut config = output(OutputMode::HLS);
        config
            .muxer_options
            .insert("hls_flgs".to_string(), "program_date_time".to_string());

        assert!(config.validate().is_err());
    }

    #[test]
    fn accepts_compatible_hls_flags() {
        let mut config = output(OutputMode::HLS);
        config.muxer_options.insert(
            "hls_flags".to_string(),
            "program_date_time+independent_segments".to_string(),
        );

        assert!(config.validate().is_ok());
    }

    #[test]
    fn rejects_invalid_hls_variant() {
        let mut output = output(OutputMode::HLS);
        output.hls_variants = vec!["invalid".to_string()];
        assert!(
            output
                .validate()
                .unwrap_err()
                .contains("invalid HLS variant")
        );
    }

    #[test]
    fn hls_variants_are_added_after_base_output() {
        let mut output = output(OutputMode::HLS);
        output.hls_variants = vec!["low:640x360:800k:96k".to_string()];
        let streams = output.hls_streams().unwrap();

        assert_eq!(streams.len(), 2);
        assert_eq!(streams[0].name, "stream");
        assert_eq!(streams[0].width, 1280);
        assert_eq!(streams[1].name, "low");
    }

    #[test]
    fn standalone_hls_output_uses_base_stream() {
        let output = output(OutputMode::HLS);
        let streams = output.hls_streams().unwrap();

        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].name, "stream");
        assert_eq!(streams[0].width, 1280);
    }

    #[test]
    fn rejects_variant_with_same_name_as_base_output() {
        let mut output = output(OutputMode::HLS);
        output.hls_variants = vec!["stream:640x360:800k".to_string()];
        assert!(
            output
                .validate()
                .unwrap_err()
                .contains("duplicate HLS stream name")
        );
    }

    #[test]
    fn rejects_invalid_quality_for_visible_setting() {
        let mut output = output(OutputMode::Stream);
        output
            .video_options
            .insert("quality".to_string(), "52".to_string());
        assert!(output.validate().unwrap_err().contains("quality"));
    }

    #[test]
    fn cbr_does_not_validate_unused_quality() {
        let mut output = output(OutputMode::Stream);
        output
            .video_options
            .insert("rate_control".to_string(), "cbr".to_string());
        output
            .video_options
            .insert("quality".to_string(), "52".to_string());
        assert!(output.validate().is_ok());
    }
}

#[cfg(test)]
mod ingest_tests {
    use super::{Ingest, LiveInput, MIN_INGEST_PORT, parse_rtmp_ingest_port};

    #[test]
    fn ingest_api_uses_only_the_listener_list() {
        let json = serde_json::to_value(Ingest::default()).unwrap();

        assert_eq!(json, serde_json::json!({ "listeners": [] }));
        assert!(
            serde_json::from_value::<Ingest>(serde_json::json!({
                "enable": true,
                "ingest_url": "rtmp://127.0.0.1:1936/live/stream"
            }))
            .is_err()
        );
    }

    fn srt_input(url: &str) -> LiveInput {
        LiveInput {
            backend: "srt".to_string(),
            identifier: url.to_string(),
            ..LiveInput::default()
        }
    }

    #[test]
    fn validates_srt_listener_addresses_without_url_options() {
        assert_eq!(srt_input("srt://127.0.0.1:9000").listen_port(), Ok(9000));
        assert_eq!(srt_input("srt://[::1]:9001").listen_port(), Ok(9001));

        for url in [
            "srt://127.0.0.1:80",
            "srt://127.0.0.1",
            "srt://127.0.0.1:9000?mode=caller",
            "srt://127.0.0.1:9000/live",
            "srt://user@127.0.0.1:9000",
            "http://127.0.0.1:9000",
        ] {
            assert!(srt_input(url).listen_port().is_err(), "accepted {url}");
        }
    }

    #[test]
    fn parses_unprivileged_rtmp_ingest_ports() {
        assert_eq!(
            parse_rtmp_ingest_port("rtmp://127.0.0.1:1936/live/stream"),
            Ok(1936)
        );
        assert_eq!(
            parse_rtmp_ingest_port("rtmp://[::1]:1940/live/stream"),
            Ok(1940)
        );
    }

    #[test]
    fn rejects_privileged_or_invalid_rtmp_ingest_urls() {
        assert!(parse_rtmp_ingest_port("rtmp://127.0.0.1:1023/live/stream").is_err());
        assert!(parse_rtmp_ingest_port("rtmp://127.0.0.1/live/stream").is_err());
        assert!(parse_rtmp_ingest_port("http://127.0.0.1:1936/live/stream").is_err());
        assert!(parse_rtmp_ingest_port("rtmp://:1936/live/stream").is_err());
        const { assert!(MIN_INGEST_PORT > 0) };
    }
}

#[cfg(test)]
mod recording_tests {
    use std::collections::BTreeMap;

    use super::{EncodingSource, Recording};

    #[test]
    fn recording_requires_a_path_and_valid_segment_duration() {
        let mut recording = Recording {
            enable: true,
            path: String::new(),
            ..Default::default()
        };
        assert!(recording.validate().is_err());

        recording.path = "/var/lib/ffplayout/recordings/1".to_string();
        recording.segment_duration = 29;
        assert!(recording.validate().is_err());

        recording.segment_duration = 300;
        recording.source_output_id = Some(1);
        assert!(recording.validate().is_ok());
    }

    #[test]
    fn recording_rejects_a_relative_or_system_path() {
        let mut recording = Recording {
            enable: true,
            path: "recordings".to_string(),
            segment_duration: 300,
            source_output_id: Some(1),
            ..Default::default()
        };
        assert!(recording.validate().is_err());

        recording.path = "/etc".to_string();
        assert!(recording.validate().is_err());
    }

    #[test]
    fn hls_variant_recording_requires_a_variant_name() {
        let recording = Recording {
            enable: true,
            source: EncodingSource::HlsVariant,
            source_output_id: Some(1),
            path: "/var/lib/ffplayout/recordings/1".to_string(),
            segment_duration: 300,
            ..Recording::default()
        };
        assert!(recording.validate().is_err());
    }

    #[test]
    fn recording_audio_validation_uses_recording_bitrate() {
        let mut recording = Recording {
            enable: true,
            source: EncodingSource::Encode,
            path: "/var/lib/ffplayout/recordings/1".to_string(),
            segment_duration: 300,
            video_codec: "libx264".to_string(),
            video_options: ff_engine::video_option_defaults("libx264"),
            audio_codec: "mp2".to_string(),
            audio_bitrate: 128,
            audio_options: BTreeMap::from([("cutoff".to_string(), "0".to_string())]),
            ..Recording::default()
        };
        assert!(recording.validate().is_ok());
        recording.audio_bitrate = 129;
        assert!(
            recording
                .validate()
                .unwrap_err()
                .contains("audio encoder options")
        );
    }

    #[test]
    fn recording_rejects_invalid_audio_encoder_options() {
        let recording = Recording {
            surround_audio: false,
            enable: true,
            source: EncodingSource::Encode,
            source_output_id: None,
            variant: String::new(),
            path: "/var/lib/ffplayout/recordings/1".to_string(),
            segment_duration: 300,
            retention_days: 0,
            minimum_free_space_gb: 0,
            width: 0,
            height: 0,
            video_codec: "libx264".to_string(),
            video_options: ff_engine::video_option_defaults("libx264"),
            audio_codec: "aac".to_string(),
            audio_options: BTreeMap::from([("aac_codre".to_string(), "fast".to_string())]),
            audio_bitrate: 128,
        };

        assert!(
            recording
                .validate()
                .unwrap_err()
                .contains("unsupported audio option")
        );
    }
}
