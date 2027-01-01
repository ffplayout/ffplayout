use std::{fmt, str::FromStr};

use jiff::{
    civil::{Date, Time},
    tz::TimeZone,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod config_dump;
pub mod media_catalog;
pub(crate) mod schedule_templates;

use crate::db::storage::{self, DbRow, FromRow, Json, Pool, Row};
use crate::{
    db::handles,
    utils::{
        config::{OutputMode, PlayoutConfig, new_hls_muxer_options},
        time_machine::{
            default_channel_timezone, deserialize_channel_timezone, parse_channel_timezone,
        },
    },
};

pub use config_dump::{ConfigDump, SettingsRow};

/// Desired manual graphics state; playback clocks and prepared pixels stay in the engine.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GraphicLayer {
    pub layer_id: i64,
    pub name: String,
    pub settings: Json<Value>,
    pub running: bool,
    pub visible: bool,
}

impl storage::FromRow for GraphicLayer {
    fn from_row(row: &storage::DbRow) -> storage::Result<Self> {
        Ok(Self {
            layer_id: row.try_get("layer_id")?,
            name: row.try_get("name")?,
            settings: row.try_get("settings")?,
            running: row.try_get("running")?,
            visible: row.try_get("visible")?,
        })
    }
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

#[derive(Clone, Default, Debug, Deserialize, Serialize)]
pub struct GlobalSettings {
    pub id: i32,
    pub secret: Option<String>,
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
    pub notification_server: String,
    pub notification_token: String,
    pub setup_completed: bool,
}

impl storage::FromRow for GlobalSettings {
    fn from_row(row: &storage::DbRow) -> storage::Result<Self> {
        Ok(Self {
            id: row.try_get("id")?,
            secret: row.try_get("secret")?,
            logs: row.try_get("logs")?,
            playlists: row.try_get("playlists")?,
            public: row.try_get("public")?,
            storage: row.try_get("storage")?,
            shared: row.try_get("shared")?,
            smtp_server: row.try_get("smtp_server")?,
            smtp_user: row.try_get("smtp_user")?,
            smtp_password: row.try_get("smtp_password")?,
            smtp_starttls: row.try_get("smtp_starttls")?,
            smtp_port: row.try_get("smtp_port")?,
            notification_server: row.try_get("notification_server")?,
            notification_token: row.try_get("notification_token")?,
            setup_completed: row.try_get("setup_completed")?,
        })
    }
}

impl GlobalSettings {
    pub async fn new(conn: &Pool) -> Self {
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

impl FromRow for Channel {
    fn from_row(row: &DbRow) -> storage::Result<Self> {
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
            active: row.try_get("active").unwrap_or_default(),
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

impl FromRow for User {
    fn from_row(row: &DbRow) -> storage::Result<Self> {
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
            two_factor: row.try_get("two_factor").unwrap_or(true),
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

impl storage::Decode for Role {
    fn decode(value: storage::Value) -> storage::Result<Self> {
        String::decode(value)?
            .parse()
            .map_err(storage::Error::Decode)
    }
}

impl FromRow for Role {
    fn from_row(row: &DbRow) -> storage::Result<Self> {
        match row.get::<String, _>("name").as_str() {
            "global_admin" => Ok(Self::GlobalAdmin),
            "channel_admin" => Ok(Self::ChannelAdmin),
            "user" => Ok(Self::User),
            _ => Ok(Self::Guest),
        }
    }
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(default)]
pub struct TextPreset {
    #[serde(default)]
    pub id: i32,
    pub channel_id: i32,
    #[serde(default)]
    pub persistent: bool,
    pub name: String,
    pub text: String,
    pub use_filename: bool,
    pub font_family: String,
    pub font_weight: String,
    pub filename_regex: String,
    pub position_x: String,
    pub position_y: String,
    pub font_size: f32,
    pub line_spacing: f32,
    pub text_color: String,
    pub text_opacity: f64,
    pub background_enabled: bool,
    pub background_color: String,
    pub background_opacity: f64,
    pub background_padding: u32,
    pub opacity: f64,
    pub scroll_direction: String,
    pub scroll_speed: u32,
    pub scroll_repeat: i32,
    pub fade_in_seconds: f64,
    pub fade_out_seconds: f64,
}

impl storage::FromRow for TextPreset {
    fn from_row(row: &storage::DbRow) -> storage::Result<Self> {
        Ok(Self {
            id: row.try_get("id").unwrap_or_default(),
            channel_id: row.try_get("channel_id")?,
            persistent: row.try_get("persistent").unwrap_or_default(),
            name: row.try_get("name")?,
            text: row.try_get("text")?,
            use_filename: row.try_get("use_filename")?,
            font_family: row.try_get("font_family")?,
            font_weight: row.try_get("font_weight")?,
            filename_regex: row.try_get("filename_regex")?,
            position_x: row.try_get("position_x")?,
            position_y: row.try_get("position_y")?,
            font_size: row.try_get("font_size")?,
            line_spacing: row.try_get("line_spacing")?,
            text_color: row.try_get("text_color")?,
            text_opacity: row.try_get("text_opacity")?,
            background_enabled: row.try_get("background_enabled")?,
            background_color: row.try_get("background_color")?,
            background_opacity: row.try_get("background_opacity")?,
            background_padding: row.try_get("background_padding")?,
            opacity: row.try_get("opacity")?,
            scroll_direction: row.try_get("scroll_direction")?,
            scroll_speed: row.try_get("scroll_speed")?,
            scroll_repeat: row.try_get("scroll_repeat")?,
            fade_in_seconds: row.try_get("fade_in_seconds")?,
            fade_out_seconds: row.try_get("fade_out_seconds")?,
        })
    }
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

#[derive(Clone, Debug, Deserialize, Serialize)]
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
    pub logging_detect_silence: bool,
    #[serde(default)]
    pub logging_ignore: String,

    pub processing_mode: String,
    pub processing_stream_copy: bool,
    pub processing_stream_copy_audio_track: u32,
    pub processing_add_logo: bool,
    pub processing_logo: String,
    pub processing_logo_scale: String,
    pub processing_logo_opacity: f64,
    pub processing_logo_position: String,
    pub processing_logo_high_quality: bool,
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
    pub processing_vtt_enable: bool,
    #[serde(default)]
    pub processing_vtt_dummy: Option<String>,
    #[serde(default = "default_vtt_name")]
    pub processing_vtt_name: String,
    #[serde(default = "default_vtt_language")]
    pub processing_vtt_language: String,
    #[serde(default)]
    pub processing_vtt_default: bool,

    pub playlist_day_start: String,
    pub playlist_length: String,
    pub playlist_infinit: bool,
    pub playlist_database: bool,
    pub playlist_public_epg: bool,

    pub storage_filler: String,
    pub storage_extensions: String,
    pub storage_shuffle: bool,

    pub text_preset_id: Option<i32>,

    pub task_enable: bool,
    pub task_path: String,

    pub output_id: i32,
}

impl storage::FromRow for Configuration {
    fn from_row(row: &storage::DbRow) -> storage::Result<Self> {
        Ok(Self {
            id: row.try_get("id")?,
            channel_id: row.try_get("channel_id")?,
            general_stop_threshold: row.try_get("general_stop_threshold")?,
            mail_subject: row.try_get("mail_subject")?,
            mail_recipient: row.try_get("mail_recipient")?,
            mail_level: row.try_get("mail_level")?,
            mail_interval: row.try_get("mail_interval")?,
            notification_topic: row.try_get("notification_topic")?,
            notification_level: row.try_get("notification_level")?,
            notification_tags: row.try_get("notification_tags")?,
            logging_ffmpeg_level: row.try_get("logging_ffmpeg_level")?,
            logging_ingest_level: row.try_get("logging_ingest_level")?,
            logging_detect_silence: row.try_get("logging_detect_silence")?,
            logging_ignore: row.try_get("logging_ignore")?,
            processing_mode: row.try_get("processing_mode")?,
            processing_stream_copy: row.try_get("processing_stream_copy")?,
            processing_stream_copy_audio_track: row
                .try_get("processing_stream_copy_audio_track")?,
            processing_add_logo: row.try_get("processing_add_logo")?,
            processing_logo: row.try_get("processing_logo")?,
            processing_logo_scale: row.try_get("processing_logo_scale")?,
            processing_logo_opacity: row.try_get("processing_logo_opacity")?,
            processing_logo_position: row.try_get("processing_logo_position")?,
            processing_logo_high_quality: row.try_get("processing_logo_high_quality")?,
            processing_graphics_cache_mib: row.try_get("processing_graphics_cache_mib")?,
            processing_volume: row.try_get("processing_volume")?,
            processing_program_audio_layout: row.try_get("processing_program_audio_layout")?,
            processing_loudness_scope: row.try_get("processing_loudness_scope")?,
            processing_compressor_ratio: row.try_get("processing_compressor_ratio")?,
            processing_compressor_attack_ms: row.try_get("processing_compressor_attack_ms")?,
            processing_compressor_hold_ms: row.try_get("processing_compressor_hold_ms")?,
            processing_compressor_release_ms: row.try_get("processing_compressor_release_ms")?,
            processing_compressor_strong_release_ms: row
                .try_get("processing_compressor_strong_release_ms")?,
            processing_compressor_knee_db: row.try_get("processing_compressor_knee_db")?,
            processing_pause_hold_ms: row.try_get("processing_pause_hold_ms")?,
            processing_pause_return_delay_ms: row.try_get("processing_pause_return_delay_ms")?,
            processing_loudness_output_max_correction_db: row
                .try_get("processing_loudness_output_max_correction_db")?,
            processing_loudness_output_gain_up_db_per_second: row
                .try_get("processing_loudness_output_gain_up_db_per_second")?,
            processing_loudness_output_gain_down_db_per_second: row
                .try_get("processing_loudness_output_gain_down_db_per_second")?,
            processing_compressor_threshold_dbfs: row
                .try_get("processing_compressor_threshold_dbfs")?,
            processing_pause_threshold_dbfs: row.try_get("processing_pause_threshold_dbfs")?,
            processing_loudness_enable: row.try_get("processing_loudness_enable")?,
            processing_loudness_target_lufs: row.try_get("processing_loudness_target_lufs")?,
            processing_loudness_dead_band_lu: row.try_get("processing_loudness_dead_band_lu")?,
            processing_loudness_max_gain_db: row.try_get("processing_loudness_max_gain_db")?,
            processing_loudness_max_attenuation_db: row
                .try_get("processing_loudness_max_attenuation_db")?,
            processing_loudness_gain_up_db_per_second: row
                .try_get("processing_loudness_gain_up_db_per_second")?,
            processing_loudness_gain_down_db_per_second: row
                .try_get("processing_loudness_gain_down_db_per_second")?,
            processing_loudness_silence_gate_lufs: row
                .try_get("processing_loudness_silence_gate_lufs")?,
            processing_loudness_true_peak_ceiling_dbtp: row
                .try_get("processing_loudness_true_peak_ceiling_dbtp")?,
            processing_vtt_enable: row.try_get("processing_vtt_enable")?,
            processing_vtt_dummy: row.try_get("processing_vtt_dummy")?,
            processing_vtt_name: row.try_get("processing_vtt_name")?,
            processing_vtt_language: row.try_get("processing_vtt_language")?,
            processing_vtt_default: row.try_get("processing_vtt_default")?,
            playlist_day_start: row.try_get("playlist_day_start")?,
            playlist_length: row.try_get("playlist_length")?,
            playlist_infinit: row.try_get("playlist_infinit")?,
            playlist_database: row.try_get("playlist_database")?,
            playlist_public_epg: row.try_get("playlist_public_epg")?,
            storage_filler: row.try_get("storage_filler")?,
            storage_extensions: row.try_get("storage_extensions")?,
            storage_shuffle: row.try_get("storage_shuffle")?,
            text_preset_id: row.try_get("text_preset_id")?,
            task_enable: row.try_get("task_enable")?,
            task_path: row.try_get("task_path")?,
            output_id: row.try_get("output_id")?,
        })
    }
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
            playlist_database: config.playlist.database,
            playlist_public_epg: config.playlist.public_epg,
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

#[derive(Clone, Default, Debug, Deserialize, Serialize)]
pub struct Recording {
    pub id: i32,
    pub channel_id: i32,
    pub enabled: bool,
    pub source: String,
    pub source_output_id: Option<i32>,
    pub hls_variant: String,
    #[serde(default)]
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

impl storage::FromRow for Recording {
    fn from_row(row: &storage::DbRow) -> storage::Result<Self> {
        Ok(Self {
            id: row.try_get("id")?,
            channel_id: row.try_get("channel_id")?,
            enabled: row.try_get("enabled")?,
            source: row.try_get("source")?,
            source_output_id: row.try_get("source_output_id")?,
            hls_variant: row.try_get("hls_variant")?,
            surround_audio: row.try_get("surround_audio")?,
            path: row.try_get("path")?,
            segment_duration: row.try_get("segment_duration")?,
            retention_days: row.try_get("retention_days")?,
            minimum_free_space_gb: row.try_get("minimum_free_space_gb")?,
            width: row.try_get("width")?,
            height: row.try_get("height")?,
            video_codec: row.try_get("video_codec")?,
            video_options: row.try_get("video_options")?,
            audio_codec: row.try_get("audio_codec")?,
            audio_options: row.try_get("audio_options")?,
            audio_bitrate: row.try_get("audio_bitrate")?,
        })
    }
}

#[derive(Clone, Default, Debug, Deserialize, Serialize)]
pub struct Output {
    pub id: i32,
    #[serde(skip)]
    pub audio_layouts: Option<String>,
    #[serde(skip)]
    pub audio_tracks: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub configured: bool,
    #[serde(default)]
    pub inherit_resolution: bool,
    #[serde(default)]
    pub share_encoding: bool,
    #[serde(default)]
    pub encoding_source_id: Option<i32>,
    #[serde(default)]
    pub forward_listener_id: Option<i32>,
    #[serde(default)]
    pub forward_mode: String,
    #[serde(default)]
    pub encoding_variant: String,
    #[serde(default)]
    pub public_moq: bool,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub runtime_status: Option<String>,
    #[serde(default)]
    pub runtime_error: Option<String>,
    #[serde(default)]
    pub runtime_retryable: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub runtime_stream_copy: bool,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub runtime_copy_tracks: Option<ff_engine::CopyTracks>,
    pub channel_id: i32,
    pub name: String,
    pub hls_variants: String,
    pub stream_url: String,
    #[serde(default)]
    pub device_backend: String,
    #[serde(default)]
    pub device_identifier: String,
    #[serde(default)]
    pub device_options: String,
    pub stream_type: Option<String>,
    pub stream_format: Option<String>,
    pub hls_playlist_name: Option<String>,
    pub hls_segment_duration: Option<i64>,
    pub hls_list_size: Option<i64>,
    #[serde(default)]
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

impl storage::FromRow for Output {
    fn from_row(row: &storage::DbRow) -> storage::Result<Self> {
        Ok(Self {
            id: row.try_get("id")?,
            audio_layouts: row.try_get("audio_layouts").unwrap_or_default(),
            audio_tracks: row.try_get("audio_tracks").unwrap_or_default(),
            label: row.try_get("label").unwrap_or_default(),
            configured: row.try_get("configured").unwrap_or_default(),
            inherit_resolution: row.try_get("inherit_resolution").unwrap_or_default(),
            share_encoding: row.try_get("share_encoding").unwrap_or_default(),
            encoding_source_id: row.try_get("encoding_source_id").unwrap_or_default(),
            forward_listener_id: row.try_get("forward_listener_id").unwrap_or_default(),
            forward_mode: row.try_get("forward_mode").unwrap_or_default(),
            encoding_variant: row.try_get("encoding_variant").unwrap_or_default(),
            public_moq: row.try_get("public_moq").unwrap_or_default(),
            active: row.try_get("active").unwrap_or_default(),
            runtime_status: Default::default(),
            runtime_error: Default::default(),
            runtime_retryable: Default::default(),
            runtime_stream_copy: Default::default(),
            runtime_copy_tracks: Default::default(),
            channel_id: row.try_get("channel_id")?,
            name: row.try_get("name")?,
            hls_variants: row.try_get("hls_variants")?,
            stream_url: row.try_get("stream_url")?,
            device_backend: row.try_get("device_backend").unwrap_or_default(),
            device_identifier: row.try_get("device_identifier").unwrap_or_default(),
            device_options: row.try_get("device_options").unwrap_or_default(),
            stream_type: row.try_get("stream_type")?,
            stream_format: row.try_get("stream_format")?,
            hls_playlist_name: row.try_get("hls_playlist_name")?,
            hls_segment_duration: row.try_get("hls_segment_duration")?,
            hls_list_size: row.try_get("hls_list_size")?,
            desktop_fullscreen: row.try_get("desktop_fullscreen").unwrap_or_default(),
            width: row.try_get("width")?,
            height: row.try_get("height")?,
            fps: row.try_get("fps")?,
            video_codec: row.try_get("video_codec")?,
            video_options: row.try_get("video_options")?,
            protocol_options: row.try_get("protocol_options")?,
            muxer_options: row.try_get("muxer_options")?,
            metadata_options: row.try_get("metadata_options")?,
            audio_codec: row.try_get("audio_codec")?,
            audio_options: row.try_get("audio_options")?,
            audio_bitrate: row.try_get("audio_bitrate")?,
        })
    }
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

#[derive(Debug)]
pub struct LiveInputRecord {
    pub auto_takeover: bool,
    pub idle_timeout_ms: u32,
    pub id: i32,
    pub priority: i32,
    pub enabled: bool,
    pub name: String,
    pub backend: String,
    pub identifier: String,
    pub options: String,
    pub demuxer_options: String,
}

impl storage::FromRow for LiveInputRecord {
    fn from_row(row: &storage::DbRow) -> storage::Result<Self> {
        Ok(Self {
            auto_takeover: row.try_get("auto_takeover")?,
            idle_timeout_ms: row.try_get("idle_timeout_ms")?,
            id: row.try_get("id")?,
            priority: row.try_get("priority")?,
            enabled: row.try_get("enabled")?,
            name: row.try_get("name")?,
            backend: row.try_get("backend")?,
            identifier: row.try_get("identifier")?,
            options: row.try_get("options")?,
            demuxer_options: row.try_get("demuxer_options")?,
        })
    }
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
    use crate::db::storage::{self, Pool};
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
        let pool = Pool::connect(":memory:").await.unwrap();

        for stored in [None, Some("+02:00"), Some("Etc/Unknown")] {
            let channel = storage::query_as::<Channel>("SELECT ? AS timezone")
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
