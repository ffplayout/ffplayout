use std::{error::Error, fmt, str::FromStr};

use jiff::{
    civil::{Date, Time},
    tz::TimeZone,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{AnyPool, FromRow, Row, any::AnyRow, types::Json};

mod config_dump;

use crate::{
    db::handles,
    db::values::{DbBool, DbFloat},
    utils::{
        config::{OutputMode, PlayoutConfig, new_hls_muxer_options},
        time_machine::{
            default_channel_timezone, deserialize_channel_timezone, parse_channel_timezone,
        },
    },
};

pub use config_dump::{ConfigDump, SettingsRow};

/// Desired manual graphics state; playback clocks and prepared pixels stay in the engine.
#[derive(Clone, Debug, Serialize, Deserialize, FromRow)]
pub struct GraphicLayer {
    pub layer_id: i64,
    pub name: String,
    pub settings: Json<Value>,
    pub running: bool,
    pub visible: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphicAppointment {
    pub enabled: bool,
    pub start_time: Time,
    pub end_time: Option<Time>,
    pub duration_seconds: Option<u32>,
    pub date: Option<Date>,
    #[serde(default)]
    pub weekdays: Vec<i8>,
    pub start_date: Option<Date>,
    pub end_date: Option<Date>,
}

impl GraphicAppointment {
    pub(crate) fn is_valid(&self) -> bool {
        let timing = match (self.duration_seconds, self.end_time) {
            (Some(seconds), None) => seconds > 0,
            (None, Some(end)) => end != self.start_time,
            _ => false,
        };
        let recurrence = if self.date.is_some() {
            self.weekdays.is_empty() && self.start_date.is_none() && self.end_date.is_none()
        } else {
            !self.weekdays.is_empty()
                && self.weekdays.iter().all(|day| (1..=7).contains(day))
                && self
                    .start_date
                    .zip(self.end_date)
                    .is_none_or(|(start, end)| start <= end)
        };

        timing && recurrence
    }
}

#[derive(Clone, Default, Debug, Deserialize, Serialize, sqlx::FromRow)]
pub struct GlobalSettings {
    pub id: i32,
    pub secret: Option<String>,
    pub logs: String,
    pub playlists: String,
    pub public: String,
    pub storage: String,
    #[sqlx(try_from = "DbBool")]
    pub shared: bool,
    pub smtp_server: String,
    pub smtp_user: String,
    pub smtp_password: String,
    #[sqlx(try_from = "DbBool")]
    pub smtp_starttls: bool,
    #[sqlx(try_from = "i64")]
    pub smtp_port: u16,
    pub notification_server: String,
    pub notification_token: String,
    #[sqlx(try_from = "DbBool")]
    pub setup_completed: bool,
}

impl GlobalSettings {
    pub async fn new(conn: &AnyPool) -> Self {
        let global_settings = handles::select_global(conn);

        match global_settings.await {
            Ok(g) => g,
            Err(_) => Self {
                id: 0,
                secret: None,
                logs: String::new(),
                playlists: String::new(),
                public: String::new(),
                storage: String::new(),
                shared: false,
                smtp_server: String::new(),
                smtp_user: String::new(),
                smtp_password: String::new(),
                smtp_starttls: false,
                smtp_port: 465,
                notification_server: String::new(),
                notification_token: String::new(),
                setup_completed: true,
            },
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Channel {
    #[serde(default = "default_id", skip_deserializing)]
    pub id: i32,
    pub name: String,
    pub preview_url: String,
    pub extra_extensions: String,
    pub active: bool,
    pub public: String,
    pub playlists: String,
    pub storage: String,
    pub last_date: Option<String>,
    pub time_shift: f64,
    #[serde(
        default,
        deserialize_with = "deserialize_channel_timezone",
        serialize_with = "jiff::fmt::serde::tz::optional::serialize"
    )]
    pub timezone: Option<TimeZone>,
}

impl FromRow<'_, AnyRow> for Channel {
    fn from_row(row: &AnyRow) -> sqlx::Result<Self> {
        let timezone = row
            .try_get::<String, _>("timezone")
            .ok()
            .and_then(|name| parse_channel_timezone(&name))
            .unwrap_or_else(default_channel_timezone);

        Ok(Self {
            id: row.try_get("id").unwrap_or_default(),
            name: row.try_get("name").unwrap_or_default(),
            preview_url: row.try_get("preview_url").unwrap_or_default(),
            extra_extensions: row.try_get("extra_extensions").unwrap_or_default(),
            active: row.try_get::<DbBool, _>("active").is_ok_and(bool::from),
            public: row.try_get("public").unwrap_or_default(),
            playlists: row.try_get("playlists").unwrap_or_default(),
            storage: row.try_get("storage").unwrap_or_default(),
            last_date: row.try_get("last_date").unwrap_or_default(),
            time_shift: row.try_get("time_shift").unwrap_or_default(),
            timezone: Some(timezone),
        })
    }
}

fn default_id() -> i32 {
    1
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct User {
    #[serde(skip_deserializing)]
    pub id: i32,
    #[serde(skip)]
    pub access_version: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mail: Option<String>,
    pub username: String,
    #[serde(skip_serializing, default = "String::new")]
    pub password: String,
    pub role_id: Option<i32>,
    pub channel_ids: Option<Vec<i32>>,
    #[serde(default = "default_true")]
    pub two_factor: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

impl FromRow<'_, AnyRow> for User {
    fn from_row(row: &AnyRow) -> sqlx::Result<Self> {
        Ok(Self {
            id: row.try_get("id").unwrap_or_default(),
            access_version: row.try_get("access_version").unwrap_or_default(),
            mail: row.try_get("mail").ok(),
            username: row.try_get("username").unwrap_or_default(),
            password: row.try_get("password").unwrap_or_default(),
            role_id: row.try_get("role_id").ok(),
            channel_ids: Some(
                row.try_get::<String, &str>("channel_ids")
                    .unwrap_or_default()
                    .split(',')
                    .map(|i| i.parse::<i32>().unwrap_or_default())
                    .collect(),
            ),
            two_factor: row
                .try_get::<DbBool, _>("two_factor")
                .map_or(true, bool::from),
            token: None,
        })
    }
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct UserMeta {
    pub id: i32,
    pub channels: Vec<i32>,
}

impl UserMeta {
    pub fn new(id: i32, channels: Vec<i32>) -> Self {
        Self { id, channels }
    }
}

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    GlobalAdmin,
    ChannelAdmin,
    User,
    #[default]
    Guest,
}

impl FromStr for Role {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        match input {
            "global_admin" => Ok(Self::GlobalAdmin),
            "channel_admin" => Ok(Self::ChannelAdmin),
            "user" => Ok(Self::User),
            _ => Ok(Self::Guest),
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match *self {
            Self::GlobalAdmin => write!(f, "global_admin"),
            Self::ChannelAdmin => write!(f, "channel_admin"),
            Self::User => write!(f, "user"),
            Self::Guest => write!(f, "guest"),
        }
    }
}

impl<'r> sqlx::decode::Decode<'r, ::sqlx::Any> for Role
where
    &'r str: sqlx::decode::Decode<'r, sqlx::Any>,
{
    fn decode(
        value: sqlx::any::AnyValueRef<'r>,
    ) -> Result<Self, Box<dyn Error + 'static + Send + Sync>> {
        let value = <&str as sqlx::decode::Decode<sqlx::Any>>::decode(value)?;

        Ok(value.parse()?)
    }
}

impl FromRow<'_, AnyRow> for Role {
    fn from_row(row: &AnyRow) -> sqlx::Result<Self> {
        match row.get("name") {
            "global_admin" => Ok(Self::GlobalAdmin),
            "channel_admin" => Ok(Self::ChannelAdmin),
            "user" => Ok(Self::User),
            _ => Ok(Self::Guest),
        }
    }
}

#[derive(Debug, Deserialize, Serialize, Clone, sqlx::FromRow)]
#[serde(default)]
pub struct TextPreset {
    #[sqlx(default)]
    #[serde(default)]
    pub id: i32,
    pub channel_id: i32,
    #[sqlx(default)]
    #[serde(default)]
    #[sqlx(try_from = "DbBool")]
    pub persistent: bool,
    pub name: String,
    pub text: String,
    #[sqlx(try_from = "DbBool")]
    pub use_filename: bool,
    pub font_family: String,
    pub font_weight: String,
    pub filename_regex: String,
    pub position_x: String,
    pub position_y: String,
    #[sqlx(try_from = "DbFloat")]
    pub font_size: f32,
    #[sqlx(try_from = "DbFloat")]
    pub line_spacing: f32,
    pub text_color: String,
    pub text_opacity: f64,
    #[sqlx(try_from = "DbBool")]
    pub background_enabled: bool,
    pub background_color: String,
    pub background_opacity: f64,
    #[sqlx(try_from = "i64")]
    pub background_padding: u32,
    pub opacity: f64,
    pub scroll_direction: String,
    #[sqlx(try_from = "i64")]
    pub scroll_speed: u32,
    pub scroll_repeat: i32,
    pub fade_in_seconds: f64,
    pub fade_out_seconds: f64,
}

impl Default for TextPreset {
    fn default() -> Self {
        Self {
            id: 0,
            channel_id: 1,
            persistent: false,
            name: String::new(),
            text: String::new(),
            use_filename: false,
            font_family: "DejaVu Sans".to_string(),
            font_weight: "normal".to_string(),
            filename_regex: r"^.+[/\\](.*)(.mp4|.mkv|.webm)$".to_string(),
            position_x: "center".to_string(),
            position_y: "end:72".to_string(),
            font_size: 24.0,
            line_spacing: 4.0,
            text_color: "#ffffff".to_string(),
            text_opacity: 1.0,
            background_enabled: false,
            background_color: "#000000".to_string(),
            background_opacity: 0.8,
            background_padding: 4,
            opacity: 1.0,
            scroll_direction: "none".to_string(),
            scroll_speed: 100,
            scroll_repeat: -1,
            fade_in_seconds: 0.0,
            fade_out_seconds: 0.0,
        }
    }
}

/// Minimum length of a new account password.
pub const MIN_PASSWORD_LENGTH: usize = 8;

/// Validate a password that is about to be stored for an account.
pub fn validate_new_password(password: &str) -> Result<(), String> {
    if password.chars().count() < MIN_PASSWORD_LENGTH {
        return Err(format!(
            "Password must have at least {MIN_PASSWORD_LENGTH} characters"
        ));
    }

    Ok(())
}

impl TextPreset {
    pub fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("text preset name must not be empty".to_string());
        }
        if !self.font_size.is_finite() || self.font_size <= 0.0 {
            return Err("text font size must be a positive number".to_string());
        }
        if self.font_family.trim().is_empty() {
            return Err("text font family must not be empty".to_string());
        }
        if !matches!(self.font_weight.as_str(), "normal" | "semibold" | "bold") {
            return Err("invalid text font weight".to_string());
        }
        if !self.line_spacing.is_finite() || self.line_spacing < 0.0 {
            return Err("text line spacing must not be negative".to_string());
        }
        for (name, value) in [
            ("text opacity", self.text_opacity),
            ("background opacity", self.background_opacity),
            ("opacity", self.opacity),
        ] {
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                return Err(format!("{name} must be between 0 and 1"));
            }
        }
        if !self.fade_in_seconds.is_finite() || self.fade_in_seconds < 0.0 {
            return Err("fade-in duration must not be negative".to_string());
        }
        if !self.fade_out_seconds.is_finite() || self.fade_out_seconds < 0.0 {
            return Err("fade-out duration must not be negative".to_string());
        }
        if !matches!(
            self.scroll_direction.as_str(),
            "none" | "left_to_right" | "right_to_left"
        ) {
            return Err("invalid text scroll direction".to_string());
        }
        if self.scroll_direction != "none" && self.scroll_speed == 0 {
            return Err("text scroll speed must be greater than zero".to_string());
        }
        if self.scroll_repeat < -1 {
            return Err("text scroll repeat must be -1 or greater".to_string());
        }
        if self.use_filename {
            Regex::new(&self.filename_regex)
                .map_err(|error| format!("invalid filename regex: {error}"))?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, sqlx::FromRow)]
/// Flattened read model assembled from the thematic `config_*` tables.
///
/// Keeping this projection separate from persistence lets the runtime build a
/// `PlayoutConfig` in one query without coupling writes to one wide table.
pub struct Configuration {
    pub id: i32,
    pub channel_id: i32,
    pub general_stop_threshold: f64,

    pub mail_subject: String,
    pub mail_recipient: String,
    pub mail_level: String,
    pub mail_interval: i64,

    pub notification_topic: String,
    pub notification_level: String,
    pub notification_tags: String,

    pub logging_ffmpeg_level: String,
    pub logging_ingest_level: String,
    #[sqlx(try_from = "DbBool")]
    pub logging_detect_silence: bool,
    #[serde(default)]
    pub logging_ignore: String,

    pub processing_mode: String,
    #[sqlx(try_from = "DbBool")]
    pub processing_stream_copy: bool,
    #[sqlx(try_from = "i64")]
    pub processing_stream_copy_audio_track: u32,
    #[sqlx(try_from = "DbBool")]
    pub processing_add_logo: bool,
    pub processing_logo: String,
    pub processing_logo_scale: String,
    pub processing_logo_opacity: f64,
    pub processing_logo_position: String,
    #[sqlx(try_from = "DbBool")]
    pub processing_logo_high_quality: bool,
    #[sqlx(try_from = "i64")]
    pub processing_graphics_cache_mib: u32,
    pub processing_volume: f64,
    pub processing_program_audio_layout: String,
    pub processing_loudness_scope: String,
    pub processing_compressor_ratio: f64,
    pub processing_compressor_attack_ms: f64,
    pub processing_compressor_hold_ms: f64,
    pub processing_compressor_release_ms: f64,
    pub processing_compressor_strong_release_ms: f64,
    pub processing_compressor_knee_db: f64,
    pub processing_pause_hold_ms: f64,
    pub processing_pause_return_delay_ms: f64,
    pub processing_loudness_output_max_correction_db: f64,
    pub processing_loudness_output_gain_up_db_per_second: f64,
    pub processing_loudness_output_gain_down_db_per_second: f64,

    pub processing_compressor_threshold_dbfs: f64,
    pub processing_pause_threshold_dbfs: f64,
    #[sqlx(try_from = "DbBool")]
    pub processing_loudness_enable: bool,
    pub processing_loudness_target_lufs: f64,
    pub processing_loudness_dead_band_lu: f64,
    pub processing_loudness_max_gain_db: f64,
    pub processing_loudness_max_attenuation_db: f64,
    pub processing_loudness_gain_up_db_per_second: f64,
    pub processing_loudness_gain_down_db_per_second: f64,
    pub processing_loudness_silence_gate_lufs: f64,
    pub processing_loudness_true_peak_ceiling_dbtp: f64,
    #[serde(default)]
    #[sqlx(try_from = "DbBool")]
    pub processing_vtt_enable: bool,
    #[serde(default)]
    pub processing_vtt_dummy: Option<String>,
    #[serde(default = "default_vtt_name")]
    pub processing_vtt_name: String,
    #[serde(default = "default_vtt_language")]
    pub processing_vtt_language: String,
    #[serde(default)]
    #[sqlx(try_from = "DbBool")]
    pub processing_vtt_default: bool,

    pub playlist_day_start: String,
    pub playlist_length: String,
    #[sqlx(try_from = "DbBool")]
    pub playlist_infinit: bool,

    pub storage_filler: String,
    pub storage_extensions: String,
    #[sqlx(try_from = "DbBool")]
    pub storage_shuffle: bool,

    pub text_preset_id: Option<i32>,

    #[sqlx(try_from = "DbBool")]
    pub task_enable: bool,
    pub task_path: String,

    pub output_id: i32,
}

impl Configuration {
    pub fn from(id: i32, channel_id: i32, config: PlayoutConfig) -> Self {
        Self {
            id,
            channel_id,
            general_stop_threshold: config.general.stop_threshold,
            mail_subject: config.mail.subject,
            mail_recipient: config.mail.recipient,
            mail_level: config.mail.mail_level.to_string(),
            mail_interval: config.mail.interval,
            notification_topic: config.notification.topic,
            notification_level: config.notification.level.to_string(),
            notification_tags: config.notification.tags,
            logging_ffmpeg_level: config.logging.ffmpeg_level,
            logging_ingest_level: config.logging.ingest_level,
            logging_detect_silence: config.logging.detect_silence,
            logging_ignore: config.logging.ignore_lines.join(";"),
            processing_mode: config.processing.mode.to_string(),
            processing_stream_copy: config.processing.stream_copy,
            processing_stream_copy_audio_track: config.processing.stream_copy_audio_track,
            processing_add_logo: config.processing.add_logo,
            processing_logo: config.processing.logo,
            processing_logo_scale: config.processing.logo_scale,
            processing_logo_opacity: config.processing.logo_opacity,
            processing_logo_position: config.processing.logo_position,
            processing_logo_high_quality: config.processing.logo_high_quality,
            processing_graphics_cache_mib: config.processing.graphics_cache_mib,
            processing_volume: config.audio.volume,
            processing_loudness_scope: config.audio.loudness_scope.clone(),
            processing_program_audio_layout: config
                .audio
                .program_layout
                .clone()
                .unwrap_or_else(|| "stereo".into()),
            processing_compressor_ratio: config.audio.compressor_ratio,
            processing_compressor_attack_ms: config.audio.compressor_attack_ms,
            processing_compressor_hold_ms: config.audio.compressor_hold_ms,
            processing_compressor_release_ms: config.audio.compressor_release_ms,
            processing_compressor_strong_release_ms: config.audio.compressor_strong_release_ms,
            processing_compressor_knee_db: config.audio.compressor_knee_db,
            processing_pause_hold_ms: config.audio.pause_hold_ms,
            processing_pause_return_delay_ms: config.audio.pause_return_delay_ms,
            processing_loudness_output_max_correction_db: config
                .audio
                .loudness_output_max_correction_db,
            processing_loudness_output_gain_up_db_per_second: config
                .audio
                .loudness_output_gain_up_db_per_second,
            processing_loudness_output_gain_down_db_per_second: config
                .audio
                .loudness_output_gain_down_db_per_second,

            processing_compressor_threshold_dbfs: config.audio.compressor_threshold_dbfs,
            processing_pause_threshold_dbfs: config.audio.pause_threshold_dbfs,
            processing_loudness_enable: config.audio.loudness_scope != "off",
            processing_loudness_target_lufs: config.audio.loudness_target_lufs,
            processing_loudness_dead_band_lu: config.audio.loudness_dead_band_lu,
            processing_loudness_max_gain_db: config.audio.loudness_max_gain_db,
            processing_loudness_max_attenuation_db: config.audio.loudness_max_attenuation_db,
            processing_loudness_gain_up_db_per_second: config.audio.loudness_gain_up_db_per_second,
            processing_loudness_gain_down_db_per_second: config
                .audio
                .loudness_gain_down_db_per_second,
            processing_loudness_silence_gate_lufs: config.audio.loudness_silence_gate_lufs,
            processing_loudness_true_peak_ceiling_dbtp: config
                .audio
                .loudness_true_peak_ceiling_dbtp,
            processing_vtt_enable: config.processing.vtt_enable,
            processing_vtt_dummy: config.processing.vtt_dummy,
            processing_vtt_name: config.processing.vtt_name,
            processing_vtt_language: config.processing.vtt_language,
            processing_vtt_default: config.processing.vtt_default,
            playlist_day_start: config.playlist.day_start,
            playlist_length: config.playlist.length,
            playlist_infinit: config.playlist.infinit,
            storage_filler: config.storage.filler,
            storage_extensions: config.storage.extensions.join(";"),
            storage_shuffle: config.storage.shuffle,
            text_preset_id: config.text.preset_id,
            task_enable: config.task.enable,
            task_path: config.task.path.to_string_lossy().to_string(),
            output_id: config.output.id,
        }
    }
}

#[derive(Clone, Default, Debug, Deserialize, Serialize, sqlx::FromRow)]
pub struct Recording {
    pub id: i32,
    pub channel_id: i32,
    #[sqlx(try_from = "DbBool")]
    pub enabled: bool,
    pub source: String,
    pub source_output_id: Option<i32>,
    pub hls_variant: String,
    #[serde(default)]
    #[sqlx(try_from = "DbBool")]
    pub surround_audio: bool,
    pub path: String,
    pub segment_duration: i64,
    pub retention_days: i64,
    pub minimum_free_space_gb: i64,
    pub width: i64,
    pub height: i64,
    pub video_codec: String,
    pub video_options: String,
    pub audio_codec: String,
    pub audio_options: String,
    pub audio_bitrate: i64,
}

#[derive(Clone, Default, Debug, Deserialize, Serialize, sqlx::FromRow)]
pub struct Output {
    pub id: i32,
    #[sqlx(default)]
    #[serde(skip)]
    pub audio_layouts: Option<String>,
    #[sqlx(default)]
    #[serde(skip)]
    pub audio_tracks: String,
    #[sqlx(default)]
    #[serde(default)]
    pub label: String,
    #[sqlx(default)]
    #[serde(default)]
    #[sqlx(try_from = "DbBool")]
    pub configured: bool,
    #[sqlx(default)]
    #[serde(default)]
    #[sqlx(try_from = "DbBool")]
    pub inherit_resolution: bool,
    #[sqlx(default)]
    #[serde(default)]
    #[sqlx(try_from = "DbBool")]
    pub share_encoding: bool,
    #[sqlx(default)]
    #[serde(default)]
    pub encoding_source_id: Option<i32>,
    #[sqlx(default)]
    #[serde(default)]
    pub forward_listener_id: Option<i32>,
    #[sqlx(default)]
    #[serde(default)]
    pub forward_mode: String,
    #[sqlx(default)]
    #[serde(default)]
    pub encoding_variant: String,
    #[sqlx(default)]
    #[serde(default)]
    #[sqlx(try_from = "DbBool")]
    pub public_moq: bool,
    #[sqlx(default)]
    #[serde(default)]
    #[sqlx(try_from = "DbBool")]
    pub active: bool,
    #[sqlx(skip)]
    #[serde(default)]
    pub runtime_status: Option<String>,
    #[sqlx(skip)]
    #[serde(default)]
    pub runtime_error: Option<String>,
    #[sqlx(skip)]
    #[serde(default)]
    pub runtime_retryable: bool,
    #[sqlx(skip)]
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub runtime_stream_copy: bool,
    #[sqlx(skip)]
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub runtime_copy_tracks: Option<ff_engine::CopyTracks>,
    pub channel_id: i32,
    pub name: String,
    pub hls_variants: String,
    pub stream_url: String,
    #[sqlx(default)]
    #[serde(default)]
    pub device_backend: String,
    #[sqlx(default)]
    #[serde(default)]
    pub device_identifier: String,
    #[sqlx(default)]
    #[serde(default)]
    pub device_options: String,
    pub stream_type: Option<String>,
    pub stream_format: Option<String>,
    pub hls_playlist_name: Option<String>,
    pub hls_segment_duration: Option<i64>,
    pub hls_list_size: Option<i64>,
    #[sqlx(default)]
    #[serde(default)]
    #[sqlx(try_from = "DbBool")]
    pub desktop_fullscreen: bool,
    pub width: i64,
    pub height: i64,
    pub fps: f64,
    pub video_codec: Option<String>,
    pub video_options: String,
    pub protocol_options: String,
    pub muxer_options: String,
    pub metadata_options: String,
    pub audio_codec: Option<String>,
    pub audio_options: String,
    pub audio_bitrate: Option<i64>,
}

impl Output {
    pub fn new(channel_id: i32, mode: OutputMode) -> Self {
        let stream_url = if mode == OutputMode::Stream {
            "rtmp://127.0.0.1/live/stream".to_string()
        } else {
            Default::default()
        };
        let hls_playlist_name = (mode == OutputMode::HLS).then(|| "stream".to_string());
        let hls_segment_duration = (mode == OutputMode::HLS).then_some(6);
        let hls_list_size = (mode == OutputMode::HLS).then_some(600);
        let encoded = matches!(mode, OutputMode::HLS | OutputMode::Stream);

        Self {
            id: 0,
            audio_layouts: None,
            audio_tracks: String::new(),
            channel_id,
            active: false,
            label: String::new(),
            configured: false,
            inherit_resolution: false,
            share_encoding: true,
            encoding_source_id: None,
            forward_listener_id: None,
            forward_mode: "auto".into(),
            encoding_variant: String::new(),
            public_moq: false,
            runtime_status: None,
            runtime_error: None,
            runtime_retryable: false,
            runtime_stream_copy: false,
            runtime_copy_tracks: None,
            name: mode.to_string(),
            hls_variants: String::new(),
            stream_url,
            device_backend: String::new(),
            device_identifier: String::new(),
            device_options: "{}".into(),
            stream_type: (mode == OutputMode::Stream).then(|| "rtmp".to_string()),
            stream_format: None,
            hls_playlist_name,
            hls_segment_duration,
            hls_list_size,
            desktop_fullscreen: false,
            width: 1280,
            height: 720,
            fps: 25.0,
            video_codec: encoded.then(|| "libx264".to_string()),
            video_options: if encoded {
                "{\"preset\":\"faster\",\"rate_control\":\"crf\",\"quality\":\"23\",\"maxrate\":\"2400\"}".to_string()
            } else {
                Default::default()
            },
            protocol_options: "{}".to_string(),
            muxer_options: if mode == OutputMode::HLS {
                serde_json::json!(new_hls_muxer_options()).to_string()
            } else {
                "{}".to_string()
            },
            metadata_options: "{}".to_string(),
            audio_codec: encoded.then(|| "aac".to_string()),
            audio_options: "{}".to_string(),
            audio_bitrate: encoded.then_some(128),
        }
    }
}

fn default_vtt_name() -> String {
    "Subtitles".to_string()
}

fn default_vtt_language() -> String {
    "und".to_string()
}

#[derive(Debug, sqlx::FromRow)]
pub struct LiveInputRecord {
    #[sqlx(try_from = "DbBool")]
    pub auto_takeover: bool,
    #[sqlx(try_from = "i64")]
    pub idle_timeout_ms: u32,
    pub id: i32,
    pub priority: i32,
    #[sqlx(try_from = "DbBool")]
    pub enabled: bool,
    pub name: String,
    pub backend: String,
    pub identifier: String,
    pub options: String,
    pub demuxer_options: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SetupSettings {
    pub logs: String,
    pub playlists: String,
    pub public: String,
    pub storage: String,
    pub shared: bool,
    pub smtp_server: String,
    pub smtp_user: String,
    pub smtp_password: String,
    pub smtp_starttls: bool,
    pub smtp_port: u16,
}

impl From<GlobalSettings> for SetupSettings {
    fn from(settings: GlobalSettings) -> Self {
        Self {
            logs: settings.logs,
            playlists: settings.playlists,
            public: settings.public,
            storage: settings.storage,
            shared: settings.shared,
            smtp_server: settings.smtp_server,
            smtp_user: settings.smtp_user,
            smtp_password: String::new(),
            smtp_starttls: settings.smtp_starttls,
            smtp_port: settings.smtp_port,
        }
    }
}

#[derive(Debug)]
pub struct InitialSetup {
    pub settings: SetupSettings,
    pub channel_public: String,
    pub channel_playlists: String,
    pub channel_storage: String,
    pub username: String,
    pub mail: String,
    pub password_hash: String,
    pub two_factor: bool,
}

#[derive(Debug)]
pub(crate) struct SetupRollback {
    pub global: GlobalSettings,
    pub channel: Channel,
    pub active_outputs: Vec<i32>,
    pub user_id: i32,
}

#[cfg(test)]
mod channel_timezone_tests {
    use serde_json::{Value, json};

    use crate::utils::time_machine::time_now;

    use super::{Channel, TimeZone};

    #[test]
    fn channel_json_accepts_iana_names_and_rejects_non_iana_zones() {
        let mut json = serde_json::to_value(Channel::default()).unwrap();

        for name in ["Europe/Berlin", "US/Eastern", "UTC"] {
            json["timezone"] = json!(name);
            let channel = serde_json::from_value::<Channel>(json.clone()).unwrap();

            assert_eq!(serde_json::to_value(channel).unwrap()["timezone"], name);
        }

        for name in ["Etc/Unknown", "+02:00", "EST5EDT,M3.2.0,M11.1.0"] {
            json["timezone"] = json!(name);

            assert!(serde_json::from_value::<Channel>(json.clone()).is_err());
        }

        json["timezone"] = Value::Null;

        assert!(
            serde_json::from_value::<Channel>(json)
                .unwrap()
                .timezone
                .is_none()
        );
    }

    #[tokio::test]
    async fn channel_timezone_fallback_matches_the_playout_clock() {
        let system_zone = TimeZone::system();
        let expected = if system_zone.iana_name().is_some() {
            system_zone
        } else {
            TimeZone::UTC
        };
        let pool = crate::db::pool_options()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();

        for stored in [None, Some("+02:00"), Some("Etc/Unknown")] {
            let channel = sqlx::query_as::<_, Channel>("SELECT ? AS timezone")
                .bind(stored)
                .fetch_one(&pool)
                .await
                .unwrap();

            assert_eq!(channel.timezone.as_ref(), Some(&expected));
            assert_eq!(time_now(&None).time_zone(), &expected);
            assert_eq!(
                serde_json::to_value(channel).unwrap()["timezone"],
                expected.iana_name().unwrap()
            );
        }
    }
}
