use std::{
    ffi::OsStr,
    fmt,
    io::{Error, ErrorKind, Write},
    path::{Path, PathBuf},
    process::exit,
    str::FromStr,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use ff_engine::SourceInputOptions;
use jiff::{
    SignedDuration, Timestamp, ToSpan,
    civil::{Date, Time},
    fmt::rfc2822::DateTimeParser,
    tz::TimeZone,
};
use log::*;
use regex::Regex;
use reqwest::header;
use serde::{Deserialize, Serialize, de::Deserializer};
use serde_json::{Map, Value, json};
use tokio::{
    fs::{File, metadata},
    io::AsyncReadExt,
    sync::Semaphore,
    task,
};
use tokio_util::sync::CancellationToken;

pub mod import;
pub mod json_serializer;
pub mod json_validate;
mod playlist_file;

use crate::{
    player::controller::{
        ChannelManager,
        ProcessUnit::{self, *},
    },
    utils::{
        config::{OutputMode::*, PlayoutConfig, ProcessMode},
        errors::ProcessError,
        time_machine::time_now,
    },
};
pub use json_serializer::{JsonPlaylist, read_json};

pub type MediaProbe = ff_engine::EngineMediaProbe;
pub type SilenceDetection = ff_engine::SilenceDetection;

const REMOTE_PLAYLIST_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const REMOTE_PLAYLIST_TIMEOUT: Duration = Duration::from_secs(8);

/// Still images have no inherent media duration. Keep this aligned with the
/// duration assigned by the playlist editor when an image is dropped into it.
pub const DEFAULT_IMAGE_DURATION: f64 = 10.0;
/// Fallback playlist slot for a live transport without an explicit `out`.
/// A bounded slot lets the schedule advance and reconnect to a source that
/// ends unexpectedly; operators can always choose a longer explicit `out`.
pub const DEFAULT_LIVE_SOURCE_DURATION: f64 = 60.0;

pub(crate) fn is_live_source(source: &str) -> bool {
    ff_engine::is_live_input(source)
}

/// Live transports have no stable source timeline. Playlist `in` is therefore
/// ignored and an omitted `out` becomes a finite scheduling slot. Since a
/// live transport has no meaningful file duration, the slot is also its
/// effective duration; this prevents a playlist `out` beyond that duration.
pub(crate) fn normalize_live_source_timing(media: &mut Media) {
    if !is_live_source(&media.source) {
        return;
    }

    media.seek = 0.0;
    if !media.out.is_finite() || media.out <= 0.0 {
        media.out = DEFAULT_LIVE_SOURCE_DURATION;
    }
    if !media.duration.is_finite() || media.duration < media.out {
        media.duration = media.out;
    }
}

pub(crate) fn is_image_source(source: &str) -> bool {
    let source = source.split('?').next().unwrap_or(source);
    let Some(extension) = Path::new(source).extension().and_then(OsStr::to_str) else {
        return false;
    };

    matches!(
        extension.to_ascii_lowercase().as_str(),
        "apng"
            | "avif"
            | "bmp"
            | "exr"
            | "gif"
            | "jpeg"
            | "jpg"
            | "png"
            | "psd"
            | "tga"
            | "tif"
            | "tiff"
            | "webp"
    )
}

pub async fn probe_media(input: impl AsRef<std::path::Path>) -> Result<MediaProbe, ProcessError> {
    probe_source_media(input.as_ref(), SourceInputOptions::default()).await
}

async fn probe_source_media(
    input: &Path,
    options: SourceInputOptions,
) -> Result<MediaProbe, ProcessError> {
    let path = input.to_string_lossy().to_string();

    // Opening and probing an input blocks, for remote sources up to the
    // network timeout. Keep it off the async workers that the API, the event
    // streams and the play loops of all channels share.
    task::spawn_blocking(move || ff_engine::probe_media_with_options(&path, &options))
        .await
        .map_err(|error| ProcessError::Ffprobe(error.to_string()))?
        .map_err(|error| ProcessError::Ffprobe(error.to_string()))
}

// Keep the permit inside the blocking task: aborting a validator cannot
// release its slot while FFmpeg still owns the input and decoder.
static SILENCE_ANALYSIS: Semaphore = Semaphore::const_new(1);

pub async fn detect_audio_silence(
    input: impl AsRef<std::path::Path>,
    seek_seconds: f64,
    duration_seconds: f64,
    cancel_token: CancellationToken,
    options: SourceInputOptions,
) -> Result<SilenceDetection, ProcessError> {
    let path = input.as_ref().to_string_lossy().to_string();
    let window_seconds = 30.0_f64;
    let duration_seconds = duration_seconds.max(0.0);
    if duration_seconds < window_seconds {
        return Ok(SilenceDetection {
            silent: false,
            analyzed_seconds: duration_seconds,
        });
    }
    let analysis_seconds = window_seconds;
    let analysis_seek_seconds = seek_seconds.max(0.0) + (duration_seconds - analysis_seconds) / 2.0;
    run_silence_analysis(cancel_token, move |cancelled| {
        ff_engine::detect_source_audio_silence_with_cancel(
            &path,
            analysis_seek_seconds,
            analysis_seconds,
            -30.0,
            analysis_seconds,
            move || cancelled.is_cancelled(),
            &options,
        )
        .map_err(|error| ProcessError::Ffprobe(error.to_string()))
    })
    .await
}

async fn run_silence_analysis<T: Send + 'static>(
    cancel_token: CancellationToken,
    analyze: impl FnOnce(CancellationToken) -> Result<T, ProcessError> + Send + 'static,
) -> Result<T, ProcessError> {
    let cancelled = cancel_token.child_token();
    let _cancel_on_drop = cancelled.clone().drop_guard();
    let permit = tokio::select! {
        _ = cancelled.cancelled() => return Err(ProcessError::Custom("Silence analysis cancelled".to_string())),
        permit = SILENCE_ANALYSIS.acquire() => permit.map_err(|error| ProcessError::Custom(error.to_string()))?,
    };

    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        analyze(cancelled)
    })
    .await
    .map_err(|error| ProcessError::Custom(error.to_string()))?
}

/// map media struct to json object
pub fn get_media_map(media: Media) -> Value {
    let mut obj = json!({
        "in": media.seek,
        "out": media.out,
        "duration": media.duration,
        "ad": media.ad,
        "source": media.source,
    });

    if let Some(title) = media.title {
        obj.as_object_mut()
            .unwrap()
            .insert("title".to_string(), Value::String(title));
    }

    obj
}

/// prepare json object for response
pub async fn get_data_map(manager: &ChannelManager) -> Map<String, Value> {
    let current = manager.current_media.lock().await.clone();
    let (media, started_at) = current.map_or_else(
        || (Media::default(), None),
        |(media, started_at)| (media, Some(started_at)),
    );
    let channel = manager.channel.lock().await.clone();
    let (config, listeners, infinite) = {
        let saved = manager.config.read().await;
        (
            saved.processing.clone(),
            saved.ingest.listeners.clone(),
            saved.playlist.infinit,
        )
    };
    let playback_control = manager.playback_control.lock().await.clone();
    let (ingest_is_alive, ingest_listener_id) = playback_control.live_status();
    let ingest_listener = ingest_listener_id.and_then(|id| manager.running_listener_label(id));

    let mut data_map = Map::new();
    let shift = channel.time_shift;
    let played_time = if infinite && config.mode == ProcessMode::Playlist {
        // The UI subtracts this source position from the clip's out point.
        // A monotonic clock keeps it independent of midnight and clock changes.
        started_at.map_or(0.0, |start| media.seek + start.elapsed().as_secs_f64())
    } else {
        time_in_seconds(&channel.timezone) - (media.begin.unwrap_or(0.0) - shift)
    };

    data_map.insert("index".to_string(), json!(media.index));
    if config.mode == ProcessMode::Playlist {
        let date = manager.current_date.lock().await;
        data_map.insert("playlist_date".into(), json!(*date));
    }
    data_map.insert("ingest".to_string(), json!(ingest_is_alive));
    let ingest_control = playback_control.live_ingest();
    let statuses = ingest_control.snapshot();
    let health = ingest_control.listener_health();
    let inputs: Vec<_> = listeners
        .iter()
        .filter(|input| input.enabled)
        .map(|input| {
            let status = statuses.iter().find(|status| status.id == input.id);
            let health = health.get(&input.id);
            json!({
                "id": input.id,
                "name": input.name,
                "backend": input.backend,
                "auto_takeover": input.auto_takeover,
                "listener_phase": health.map_or(ff_engine::LiveListenerPhase::Stopped, |health| health.phase),
                "last_error": health.and_then(|health| health.last_error),
                "session": status.map_or("", |status| status.session.as_str()),
                "ready": status.is_some_and(|status| status.ready),
                "selected": status.is_some_and(|status| status.selected),
            })
        })
        .collect();
    data_map.insert("ingest_inputs".into(), json!(inputs));
    data_map.insert("ingest_listener_id".to_string(), json!(ingest_listener_id));
    data_map.insert(
        "ingest_listener_name".to_string(),
        json!(ingest_listener.as_ref().map(|(name, _)| name)),
    );
    data_map.insert(
        "ingest_listener_backend".to_string(),
        json!(ingest_listener.as_ref().map(|(_, backend)| backend)),
    );
    data_map.insert("mode".to_string(), json!(config.mode));
    data_map.insert(
        "shift".to_string(),
        json!((shift * 1000.0).round() / 1000.0),
    );
    data_map.insert(
        "elapsed".to_string(),
        json!((played_time * 1000.0).round() / 1000.0),
    );
    data_map.insert("media".to_string(), get_media_map(media));
    data_map.insert(
        "volume".to_string(),
        json!(manager.audio_effects.volume_f32()),
    );

    if let Ok(audio_level) = manager.audio_level.lock()
        && let Some(audio_level) = *audio_level
    {
        data_map.insert(
            "audio".to_string(),
            json!({
                "rms_db": (f64::from(audio_level.rms_db) * 10.0).round() / 10.0,
                "peak_db": (f64::from(audio_level.peak_db) * 10.0).round() / 10.0,
            }),
        );
    }
    if let Some(metrics) = manager.loudness_meter.metrics() {
        let round = |value: Option<f64>| value.map(|value| (value * 10.0).round() / 10.0);
        data_map.insert(
            "loudness".to_string(),
            json!({
                "momentary_lufs": round(metrics.momentary_lufs),
                "short_term_lufs": round(metrics.short_term_lufs),
                "integrated_lufs": round(metrics.integrated_lufs),
                "true_peak_dbtp": round(metrics.true_peak_dbtp),
            }),
        );
    }

    data_map
}

/// Preserve malformed input options so a playlist can still be loaded and repaired.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum ClipInputOptions {
    Valid(SourceInputOptions),
    Invalid(Arc<Value>),
}

impl Default for ClipInputOptions {
    fn default() -> Self {
        Self::Valid(SourceInputOptions::default())
    }
}

impl ClipInputOptions {
    fn is_empty(&self) -> bool {
        matches!(self, Self::Valid(options) if options.is_empty())
    }

    pub(crate) fn resolve(
        &self,
        source: &str,
        defaults: &SourceInputOptions,
    ) -> Result<SourceInputOptions, String> {
        match self {
            Self::Valid(options) => defaults.resolve(source, options),
            Self::Invalid(_) => Err("Invalid input_options structure: expected protocol_options and demuxer_options with string values".into()),
        }
    }
}

/// Video clip struct to hold some important states and comments for current media.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Media {
    #[serde(skip)]
    pub(crate) occurrence: Option<Arc<crate::db::handles::airings::Occurrence>>,

    #[serde(skip_serializing, skip_deserializing)]
    pub begin: Option<f64>,

    #[serde(skip_serializing, skip_deserializing)]
    pub index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(rename = "in")]
    pub seek: f64,
    pub out: f64,
    pub duration: f64,

    #[serde(skip_serializing, skip_deserializing)]
    pub duration_audio: f64,

    #[serde(
        default,
        alias = "category",
        deserialize_with = "deserialize_ad",
        skip_serializing_if = "is_false"
    )]
    pub ad: bool,
    #[serde(deserialize_with = "null_string")]
    pub source: String,

    #[serde(default, skip_serializing_if = "ClipInputOptions::is_empty")]
    pub input_options: ClipInputOptions,

    #[serde(skip)]
    pub(crate) effective_input_options: SourceInputOptions,

    #[serde(
        default,
        deserialize_with = "null_string",
        skip_serializing_if = "is_empty_string"
    )]
    pub audio: String,

    /// Preserve optional/invalid graphics JSON so a malformed graphic cannot
    /// prevent media playback or disappear when an existing playlist is saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphics: Option<Arc<Value>>,

    #[serde(skip)]
    pub graphics_elapsed: f64,

    #[serde(skip_serializing, skip_deserializing)]
    pub probe: Option<MediaProbe>,

    #[serde(skip_serializing, skip_deserializing)]
    pub probe_audio: Option<MediaProbe>,

    #[serde(skip_serializing, skip_deserializing)]
    pub last_ad: bool,

    #[serde(skip_serializing, skip_deserializing)]
    pub next_ad: bool,

    #[serde(default, skip_serializing, skip_deserializing)]
    pub skip: bool,

    #[serde(default, skip_serializing, skip_deserializing)]
    pub is_placeholder: bool,

    #[serde(skip)]
    pub(crate) fallback_deadline: Option<Instant>,

    #[serde(default, skip_serializing)]
    pub unit: ProcessUnit,
}

impl Media {
    pub(crate) fn resolve_storage_paths(&mut self, root: &Path) {
        for path in [&mut self.source, &mut self.audio] {
            if !path.is_empty() && !path.contains("://") && Path::new(path).is_relative() {
                let relative = Path::new(path);
                let relative = relative.strip_prefix(".").unwrap_or(relative);

                *path = root.join(relative).to_string_lossy().into_owned();
            }
        }
    }

    pub(super) fn is_short_slot(&self) -> bool {
        self.duration > 0.0 && self.out - self.seek < 1.0
    }

    pub(crate) fn is_infinite_slot_playable(&self) -> bool {
        let duration = self.out - self.seek;

        duration.is_finite() && duration >= 1.0
    }

    pub async fn new(index: usize, src: &str, do_probe: bool) -> Self {
        let source_is_live = is_live_source(src);
        let mut duration = if is_image_source(src) {
            DEFAULT_IMAGE_DURATION
        } else {
            Default::default()
        };
        let mut probe = None;

        if do_probe
            && !source_is_live
            && (is_remote(src) || Path::new(src).is_file())
            && let Ok(p) = probe_media(src).await
        {
            probe = Some(p.clone());

            duration = p.format.duration.unwrap_or_default();
        }

        if source_is_live {
            duration = DEFAULT_LIVE_SOURCE_DURATION;
        }

        Self {
            begin: None,
            index: Some(index),
            title: None,
            seek: 0.0,
            out: duration,
            duration,
            duration_audio: 0.0,
            occurrence: None,
            ad: false,
            source: src.to_string(),
            audio: String::new(),
            input_options: Default::default(),
            effective_input_options: Default::default(),
            graphics: None,
            graphics_elapsed: 0.0,
            probe,
            probe_audio: None,
            last_ad: false,
            next_ad: false,
            skip: false,
            is_placeholder: false,
            fallback_deadline: None,
            unit: Decoder,
        }
    }

    pub(crate) fn resolve_input_options(
        &mut self,
        defaults: &SourceInputOptions,
    ) -> Result<(), String> {
        let options = self.input_options.resolve(&self.source, defaults)?;

        if options != self.effective_input_options {
            self.probe = None;
            self.effective_input_options = options;
        }

        Ok(())
    }

    pub async fn add_probe(&mut self, check_audio: bool) -> Result<(), String> {
        let mut errors = vec![];
        let source_is_live = is_live_source(&self.source);

        if self.duration <= 0.0 && is_image_source(&self.source) {
            // A scheduled image may have an explicit `out` duration in a
            // playlist. Images are looped by the engine, so treat that as its
            // usable duration; otherwise use the same default as the editor.
            self.duration = self.out.max(DEFAULT_IMAGE_DURATION);
            if self.out <= 0.0 {
                self.out = self.duration;
            }
        }

        if !source_is_live && self.probe.is_none() {
            match probe_source_media(
                Path::new(&self.source),
                self.effective_input_options.clone(),
            )
            .await
            {
                Ok(probe) => self.probe = Some(probe),
                Err(e) => errors.push(format!("{}: {e}", media_path_for_log(&self.source))),
            };
        }

        // Apply metadata equally to fresh and reused probes. Explicit clip
        // boundaries are independent of the source file's total duration.
        if !source_is_live
            && let Some(dur) = self.probe.as_ref().and_then(|probe| probe.format.duration)
        {
            if !is_close(dur, self.duration, 0.5) {
                self.duration = dur;
            }

            if self.out == 0.0 {
                self.out = dur;
            }
        }

        if check_audio
            && !self.audio.is_empty()
            && self.probe_audio.is_none()
            && !is_live_source(&self.audio)
        {
            if is_remote(&self.audio) || Path::new(&self.audio).is_file() {
                match probe_media(&self.audio).await {
                    Ok(probe) => {
                        if let Some(audio) = probe.audio.first() {
                            self.duration_audio = audio.duration.unwrap_or_default();
                        }
                        self.probe_audio = Some(probe);
                    }
                    Err(e) => errors.push(format!("{}: {e}", media_path_for_log(&self.audio))),
                }
            } else {
                errors.push(format!(
                    "{}: External audio file is missing or inaccessible",
                    media_path_for_log(&self.audio)
                ));
            }
        }

        if !errors.is_empty() {
            return Err(errors.join(", "));
        }

        Ok(())
    }
}

impl Default for Media {
    fn default() -> Self {
        Self {
            begin: None,
            index: Some(0),
            title: None,
            seek: 0.0,
            out: 0.0,
            duration: 0.0,
            duration_audio: 0.0,
            occurrence: None,
            ad: false,
            source: String::new(),
            audio: String::new(),
            input_options: Default::default(),
            effective_input_options: Default::default(),
            graphics: None,
            graphics_elapsed: 0.0,
            probe: None,
            probe_audio: None,
            last_ad: false,
            next_ad: false,
            skip: false,
            is_placeholder: false,
            fallback_deadline: None,
            unit: Decoder,
        }
    }
}

impl Media {
    pub(crate) fn same_clip_settings(&self, other: &Self) -> bool {
        self.title == other.title
            && self.seek == other.seek
            && self.out == other.out
            && self.duration == other.duration
            && self.input_options == other.input_options
            && self.ad == other.ad
            && self.graphics == other.graphics
    }
}

impl PartialEq for Media {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source && self.audio == other.audio && self.same_clip_settings(other)
    }
}

impl Eq for Media {}

fn null_string<'de, D>(d: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Deserialize::deserialize(d).map(|x: Option<_>| x.unwrap_or_default())
}

fn deserialize_ad<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    match Value::deserialize(deserializer)? {
        Value::Bool(ad) => Ok(ad),
        Value::String(category) => Ok(category == "advertisement"),
        Value::Null => Ok(false),
        value => Err(serde::de::Error::custom(format!(
            "expected an ad boolean or legacy category string, got {value}"
        ))),
    }
}

const fn is_false(value: &bool) -> bool {
    !*value
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_empty_string(st: &String) -> bool {
    *st == String::new()
}

pub async fn json_reader(path: &PathBuf) -> Result<JsonPlaylist, Error> {
    let mut f = File::options().read(true).write(false).open(path).await?;
    let mut contents = String::new();
    f.read_to_string(&mut contents).await?;
    let p = serde_json::from_str(&contents)?;

    Ok(p)
}

#[cfg(test)]
pub async fn json_writer(path: &Path, data: JsonPlaylist) -> Result<(), Error> {
    write_playlist_file(path, data, Default::default(), false).await
}

pub(crate) static PLAYLIST_MUTATION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) async fn write_playlist_file(
    path: &Path,
    data: JsonPlaylist,
    permissions: crate::utils::host_config::PlaylistPermissions,
    create_only: bool,
) -> Result<(), Error> {
    write_playlist_file_locked(
        path,
        data,
        permissions,
        create_only,
        PLAYLIST_MUTATION.lock().await,
    )
    .await
}

async fn write_playlist_file_locked(
    path: &Path,
    data: JsonPlaylist,
    permissions: crate::utils::host_config::PlaylistPermissions,
    create_only: bool,
    guard: tokio::sync::MutexGuard<'static, ()>,
) -> Result<(), Error> {
    let path = path.to_path_buf();

    task::spawn_blocking(move || {
        let _guard = guard;
        // Resolve aliases before replacing the file so shared playlist links survive.
        let target = crate::utils::paths::resolve_existing_ancestor(&path)?;
        let original = match std::fs::metadata(&target) {
            Ok(metadata) if metadata.is_file() => Some((std::fs::File::open(&target)?, metadata)),
            Ok(_) => {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "Playlist target is not a regular file",
                ));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        permissions.check_write(original.is_some())?;

        if create_only && original.is_some() {
            return Err(Error::new(
                ErrorKind::AlreadyExists,
                "Playlist already exists",
            ));
        }

        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let exists = original.is_some();
        let temporary = target.with_file_name(format!(".playlist-{}.tmp", uuid::Uuid::new_v4()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if original.is_some() {
            use std::os::unix::fs::OpenOptionsExt;

            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        let result = (|| {
            serde_json::to_writer_pretty(&mut file, &data)?;
            file.flush()?;

            if let Some((source, metadata)) = original {
                playlist_file::preserve_metadata(&source, &metadata, &file).map_err(|error| {
                    if error.kind() == ErrorKind::InvalidInput {
                        error
                    } else {
                        Error::new(
                            ErrorKind::InvalidInput,
                            format!("Cannot preserve playlist file metadata: {error}"),
                        )
                    }
                })?;
            }

            drop(file);

            if exists || (permissions.update && !create_only) {
                std::fs::rename(&temporary, &target)
            } else {
                publish_new_playlist(&temporary, &target)
            }
        })();

        if result.is_err() {
            let _ = std::fs::remove_file(temporary);
        }

        result
    })
    .await?
}

fn publish_new_playlist(temporary: &Path, target: &Path) -> Result<(), Error> {
    // Publish the completed file with an exclusive rename where available,
    // or a hard link. Never copy into the final name.
    tempfile::TempPath::try_from_path(temporary)?
        .persist_noclobber(target)
        .map_err(|failure| failure.error)
}

/// Get current time in seconds.
pub fn time_in_seconds(timezone: &Option<TimeZone>) -> f64 {
    seconds_since_midnight(time_now(timezone).time())
}

pub(super) fn seconds_since_midnight(time: Time) -> f64 {
    time.duration_since(Time::MIN).as_secs_f64()
}

/// Get current date for playlist, but check time with conditions:
///
/// - When time is before playlist start, get date from yesterday.
/// - When given next_start is over target length (normally a full day), get date from tomorrow.
pub fn get_date(seek: bool, start: f64, get_next: bool, timezone: &Option<TimeZone>) -> String {
    let local = time_now(timezone);
    let seconds = seconds_since_midnight(local.time());
    let day = SignedDuration::from_secs(86_400);

    if seek && start > seconds {
        return local.date().yesterday().unwrap_or(local.date()).to_string();
    }

    if start == 0.0 && get_next && seconds > 86397.9 {
        return local.saturating_add(day).date().to_string();
    }

    local.date().to_string()
}

pub fn time_from_header(headers: &header::HeaderMap) -> Option<Timestamp> {
    let time = headers.get(header::LAST_MODIFIED)?;

    DateTimeParser::new().parse_timestamp(time.as_bytes()).ok()
}

/// Get file modification time.
pub async fn modified_time(path: &str) -> Option<String> {
    if is_remote(path) {
        let response = remote_playlist_client().head(path).send().await;

        if let Ok(resp) = response
            && resp.status().is_success()
            && let Some(time) = time_from_header(resp.headers())
        {
            return Some(time.to_string());
        }

        return None;
    }

    if let Ok(time) = metadata(path)
        .await
        .and_then(|metadata| metadata.modified())
    {
        return Timestamp::try_from(time).ok().map(|time| time.to_string());
    }

    None
}

/// Convert a formatted time string to seconds.
pub fn time_to_sec(time_str: &str, timezone: &Option<TimeZone>) -> f64 {
    if matches!(time_str, "now" | "" | "none") || !time_str.contains(':') {
        return time_in_seconds(timezone);
    }

    let mut t = time_str.split(':').filter_map(|n| f64::from_str(n).ok());

    t.next().unwrap_or(0.0) * 3600.0 + t.next().unwrap_or(0.0) * 60.0 + t.next().unwrap_or(0.0)
}

/// Convert floating number (seconds) to a formatted time string.
pub fn sec_to_time(sec: f64) -> String {
    let s = (sec * 1000.0).round() / 1000.0;

    format!(
        "{:0>2}:{:0>2}:{:06.3}",
        (s / 3600.0) as i32,
        (s / 60.0 % 60.0) as i32,
        (s % 60.0),
    )
}

/// get file extension
pub fn file_extension(filename: &Path) -> Option<&str> {
    filename.extension().and_then(OsStr::to_str)
}

/// Seconds by which the UTC offset of `now` differs from the one `window`
/// earlier, for example `3600.0` after clocks were set forward by an hour.
///
/// This tells a daylight-saving transition apart from a playout that is
/// really out of sync, and also covers zones that shift by less than an hour.
pub fn utc_offset_change(now: &jiff::ZonedDateTime, window: SignedDuration) -> f64 {
    let before = now.saturating_sub(window);

    f64::from(now.offset().seconds() - before.offset().seconds())
}

/// Test if given numbers are close to each other,
/// with a third number for setting the maximum range.
pub fn is_close(a: f64, b: f64, to: f64) -> bool {
    (a - b).abs() < to
}

/// add duration from all media clips
pub fn sum_durations(clip_list: &[Media]) -> f64 {
    clip_list.iter().map(|item| item.out).sum()
}

/// Get delta between clip start and current time. This value we need to check,
/// if we still in sync.
///
/// We also get here the global delta between clip start and time when a new playlist should start.
pub fn get_delta(config: &PlayoutConfig, begin: &f64) -> (f64, f64) {
    let mut current_time = time_in_seconds(&config.channel.timezone);
    let start = config.playlist.start_sec.unwrap();
    let length = config.playlist.length_sec.unwrap_or(86400.0);
    let mut target_length = 86400.0;

    if length > 0.0 && length != target_length {
        target_length = length;
    }

    if begin == &start && start == 0.0 && 86400.0 - current_time < 4.0 {
        current_time -= 86400.0;
    } else if start >= current_time && begin != &start {
        current_time += 86400.0;
    }

    let mut current_delta = begin - current_time;

    if is_close(
        current_delta.abs(),
        86400.0,
        config.general.stop_threshold + 2.0,
    ) {
        current_delta = current_delta.abs() - 86400.0;
    }

    let total_delta = if current_time < start {
        start - current_time
    } else {
        target_length + start - current_time
    };

    (current_delta, total_delta)
}

pub fn is_remote(path: &str) -> bool {
    static REMOTE_SOURCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(https?|rtmps?|rts?p|udp|tcp|srt|rist)://.*")
            .expect("remote source pattern must be valid")
    });

    REMOTE_SOURCE.is_match(path)
}

pub(crate) fn media_path_for_log(path: &str) -> String {
    let remote = if is_remote(path) {
        let Ok(mut url) = reqwest::Url::parse(path) else {
            return "<span class=\"log-addr\">invalid media URL</span>".into();
        };
        let _ = url.set_password(None);
        let _ = url.set_username("");
        url.set_query(None);
        url.set_fragment(None);
        Some(url)
    } else {
        None
    };
    let path = remote.as_ref().map_or(path, reqwest::Url::as_str);

    format!("<span class=\"log-addr\">{path}</span>")
}

/// Shared HTTP client for remote playlists.
///
/// These requests run between two clips of the play loop. A server that
/// accepts the connection but never answers must not stall the playout, so
/// every request has a deadline.
pub fn remote_playlist_client() -> &'static reqwest::Client {
    static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
        reqwest::Client::builder()
            .connect_timeout(REMOTE_PLAYLIST_CONNECT_TIMEOUT)
            .timeout(REMOTE_PLAYLIST_TIMEOUT)
            .build()
            .unwrap_or_default()
    });

    &CLIENT
}

/// Check if file can include or has to exclude.
/// For example when a file is on given HLS output path, it should exclude.
/// Or when the file extension is set under storage config it can be include.
pub fn include_file_extension(config: &PlayoutConfig, file_path: &Path) -> bool {
    let mut include = false;

    if let Some(ext) = file_extension(file_path)
        && config.storage.extensions.contains(&ext.to_lowercase())
    {
        include = true;
    }

    if config.output.mode == HLS {
        let playlist_path = config
            .channel
            .public
            .join("live")
            .join(format!("{}.m3u8", config.output.hls_playlist_name));
        if playlist_path
            .parent()
            .is_some_and(|parent| file_path.starts_with(parent))
        {
            include = false;
        }
    }

    include
}

/// Generate a vector with dates, from given range.
pub fn get_date_range(id: i32, date_range: &[String]) -> Vec<String> {
    let start = match Date::strptime("%Y-%m-%d", &date_range[0]) {
        Ok(s) => s,
        Err(_) => {
            error!(channel = id; "date format error in: <span class=\"log-number\">{:?}</span>", date_range[0]);
            exit(1);
        }
    };

    let end = match Date::strptime("%Y-%m-%d", &date_range[2]) {
        Ok(e) => e,
        Err(_) => {
            error!(channel = id; "date format error in: <span class=\"log-number\">{:?}</span>", date_range[2]);
            exit(1);
        }
    };

    start
        .series(1.day())
        .take_while(|date| *date <= end)
        .map(|date| date.to_string())
        .collect()
}

pub fn custom_format<T: fmt::Display>(template: &str, args: &[T]) -> String {
    let mut filled_template = String::new();
    let mut arg_iter = args.iter().map(T::to_string);
    let mut template_iter = template.chars().peekable();

    while let Some(c) = template_iter.next() {
        if c == '{' {
            match template_iter.peek().copied() {
                Some('{') => {
                    template_iter.next();
                    filled_template.push('{');
                }
                Some('}') => {
                    template_iter.next();

                    if let Some(arg) = arg_iter.next() {
                        filled_template.push_str(&arg);
                    } else {
                        filled_template.push('{');
                        filled_template.push('}');
                    }
                }
                Some(nc) if nc.is_ascii_digit() => {
                    let mut index = String::new();

                    while let Some(nc) = template_iter.peek().copied() {
                        if nc.is_ascii_digit() {
                            index.push(nc);
                            template_iter.next();
                        } else {
                            break;
                        }
                    }

                    if matches!(template_iter.peek(), Some('}')) {
                        template_iter.next();

                        if let Ok(n) = index.parse::<usize>() {
                            if let Some(arg) = args.get(n) {
                                filled_template.push_str(&arg.to_string());
                            } else {
                                filled_template.push('{');
                                filled_template.push_str(&index);
                                filled_template.push('}');
                            }
                        } else {
                            filled_template.push('{');
                            filled_template.push_str(&index);
                            filled_template.push('}');
                        }
                    } else {
                        filled_template.push('{');
                        filled_template.push_str(&index);
                    }
                }
                _ => filled_template.push('{'),
            }
        } else if c == '}' {
            if matches!(template_iter.peek(), Some('}')) {
                template_iter.next();
                filled_template.push('}');
            } else {
                filled_template.push('}');
            }
        } else {
            filled_template.push(c);
        }
    }

    filled_template
}

#[cfg(test)]
mod tests {
    use std::{io::ErrorKind, path::PathBuf};

    use jiff::tz::TimeZone;
    use serde_json::json;

    use crate::utils::time_machine::with_mock_time;

    use super::{
        DEFAULT_IMAGE_DURATION, DEFAULT_LIVE_SOURCE_DURATION, Media, PlayoutConfig, custom_format,
        get_date, get_delta, is_remote, normalize_live_source_timing, probe_media,
        publish_new_playlist,
    };

    #[test]
    fn exclusive_playlist_publish_keeps_an_existing_target() {
        let directory = tempfile::tempdir().unwrap();
        let temporary = directory.path().join("staged");
        let target = directory.path().join("playlist.json");

        std::fs::write(&temporary, b"original").unwrap();
        publish_new_playlist(&temporary, &target).unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        assert!(!temporary.exists());

        std::fs::write(&temporary, b"replacement").unwrap();

        let error = publish_new_playlist(&temporary, &target).unwrap_err();

        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        assert!(!temporary.exists());
    }

    #[tokio::test]
    async fn aborted_validator_keeps_analysis_slot_until_blocking_task_exits() {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(super::run_silence_analysis(
            tokio_util::sync::CancellationToken::new(),
            move |cancelled| {
                started_tx.send(cancelled.clone()).unwrap();
                release_rx.recv().unwrap();
                assert!(cancelled.is_cancelled());
                finished_tx.send(()).unwrap();
                Ok(())
            },
        ));
        let cancelled = started_rx.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let still_occupied = super::SILENCE_ANALYSIS.try_acquire().is_err();
        let was_cancelled = cancelled.is_cancelled();
        release_tx.send(()).unwrap();
        finished_rx.await.unwrap();
        let permit = super::SILENCE_ANALYSIS.acquire().await.unwrap();
        drop(permit);
        assert!(
            still_occupied,
            "aborting the async caller must not detach an unbounded analysis"
        );
        assert!(
            was_cancelled,
            "aborting the async caller must interrupt FFmpeg"
        );
    }

    #[test]
    fn get_date_yesterday_before_the_playlist_start() {
        with_mock_time("2022-05-20T05:59:24+02:00", || {
            assert_eq!(
                get_date(
                    true,
                    21600.0,
                    false,
                    &Some(TimeZone::get("Europe/Berlin").unwrap())
                ),
                "2022-05-19"
            );
        });
    }

    #[test]
    fn get_date_tomorrow_near_midnight() {
        with_mock_time("2022-05-20T23:59:58+02:00", || {
            assert_eq!(
                get_date(
                    false,
                    0.0,
                    true,
                    &Some(TimeZone::get("Europe/Berlin").unwrap())
                ),
                "2022-05-21"
            );
        });
    }

    #[test]
    fn delta_tracks_a_clip_across_midnight() {
        let mut config = PlayoutConfig::default();
        config.channel.timezone = Some(TimeZone::get("Europe/Berlin").unwrap());
        config.playlist.start_sec = Some(0.0);
        config.playlist.length_sec = Some(86400.0);
        with_mock_time("2022-05-09T23:59:59+02:00", || {
            let (delta, _) = get_delta(&config, &86401.0);

            assert!((delta - 2.0).abs() < 0.1, "delta is {delta}");
        });
    }

    #[tokio::test]
    async fn images_receive_a_default_playout_duration() {
        let media = Media::new(0, "still.jpg", false).await;

        assert_eq!(media.duration, DEFAULT_IMAGE_DURATION);
        assert_eq!(media.out, DEFAULT_IMAGE_DURATION);
    }

    #[tokio::test]
    async fn live_sources_receive_a_bounded_default_without_probing() {
        let media = Media::new(0, "srt://example.invalid:9000", true).await;

        assert_eq!(media.duration, DEFAULT_LIVE_SOURCE_DURATION);
        assert_eq!(media.out, DEFAULT_LIVE_SOURCE_DURATION);
        assert!(media.probe.is_none());
    }

    #[test]
    fn live_sources_ignore_playlist_seek_and_keep_explicit_out() {
        let mut media = Media {
            source: "udp://239.0.0.1:1234".to_string(),
            seek: 42.0,
            out: 120.0,
            ..Media::default()
        };

        normalize_live_source_timing(&mut media);

        assert_eq!(media.seek, 0.0);
        assert_eq!(media.out, 120.0);
        assert_eq!(media.duration, 120.0);
    }

    #[test]
    fn rist_sources_are_treated_as_remote_urls() {
        assert!(is_remote("rist://example.invalid:8193"));
    }

    #[tokio::test]
    async fn add_probe_checks_external_audio_when_main_probe_is_cached() {
        let audio_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_mix/audio.mp3");
        let mut media = Media::new(0, "cached-main.mp4", false).await;
        media.probe = Some(probe_media(&audio_path).await.unwrap());
        media.audio = audio_path.to_string_lossy().into_owned();

        media.add_probe(true).await.unwrap();

        assert!(media.probe_audio.is_some());
        assert!(media.duration_audio > 0.0);
    }

    #[tokio::test]
    async fn probe_errors_highlight_each_failed_media_path() {
        let directory = tempfile::tempdir().unwrap();
        let mut media = Media {
            source: directory.path().join("missing.mp4").display().to_string(),
            audio: directory.path().join("external.mp3").display().to_string(),
            ..Media::default()
        };
        let primary = format!("<span class=\"log-addr\">{}</span>:", media.source);
        let audio = format!("<span class=\"log-addr\">{}</span>:", media.audio);

        let error = media.add_probe(true).await.unwrap_err();
        assert!(error.contains(&primary));
        assert!(error.contains(&audio));
        assert!(error.contains("External audio file is missing or inaccessible"));

        std::fs::write(&media.audio, b"invalid media").unwrap();
        let error = media.add_probe(true).await.unwrap_err();
        assert!(error.contains(&primary));
        assert!(error.contains(&audio));
        assert!(!error.contains("External audio file is missing or inaccessible"));
    }

    #[test]
    fn logged_probe_urls_omit_credentials_and_query_parameters() {
        assert_eq!(
            super::media_path_for_log("https://user:pass@example.com/clip.mp3?token=secret"),
            "<span class=\"log-addr\">https://example.com/clip.mp3</span>"
        );
    }

    #[tokio::test]
    async fn reused_probe_applies_duration_without_changing_explicit_clip_boundaries() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_mix/with_audio.mp4");
        let source = path.to_string_lossy().into_owned();
        let mut fresh = Media {
            source,
            duration: 999.0,
            seek: 1.0,
            out: 2.0,
            ..Media::default()
        };
        fresh.add_probe(false).await.unwrap();
        let duration = fresh.probe.as_ref().unwrap().format.duration.unwrap();
        let mut reused = Media {
            source: "already-probed.mp4".to_string(),
            probe: fresh.probe.clone(),
            duration: 999.0,
            seek: 1.0,
            out: 2.0,
            ..Media::default()
        };
        reused.add_probe(false).await.unwrap();
        assert_eq!(fresh.duration, duration);
        assert_eq!(reused.duration, duration);
        assert_eq!((reused.seek, reused.out), (1.0, 2.0));
        reused.out = 0.0;
        reused.add_probe(false).await.unwrap();
        assert_eq!(reused.out, duration);
        assert_eq!(reused.seek, 1.0);
    }

    #[test]
    fn legacy_advertisement_category_is_serialized_as_ad() {
        let media: Media = serde_json::from_value(json!({
            "in": 0.0,
            "out": 10.0,
            "duration": 10.0,
            "category": "advertisement",
            "source": "spot.mp4"
        }))
        .unwrap();

        assert!(media.ad);

        let serialized = serde_json::to_value(media).unwrap();
        assert_eq!(serialized["ad"], true);
        assert!(serialized.get("category").is_none());
    }

    #[test]
    fn non_advertisement_legacy_category_is_not_an_ad() {
        let media: Media = serde_json::from_value(json!({
            "in": 0.0,
            "out": 10.0,
            "duration": 10.0,
            "category": "program",
            "source": "program.mp4"
        }))
        .unwrap();

        assert!(!media.ad);

        let serialized = serde_json::to_value(media).unwrap();
        assert!(serialized.get("ad").is_none());
        assert!(serialized.get("category").is_none());
    }

    #[test]
    fn legacy_custom_filter_is_ignored_when_resaving_a_clip() {
        let media: Media = serde_json::from_value(json!({
            "in": 0.0,
            "out": 10.0,
            "duration": 10.0,
            "source": "program.mp4",
            "custom_filter": "hflip"
        }))
        .unwrap();
        let serialized = serde_json::to_value(media).unwrap();

        assert_eq!(serialized["source"], "program.mp4");
        assert!(serialized.get("custom_filter").is_none());
    }

    #[test]
    fn custom_format_keeps_escaped_braces_without_args() {
        assert_eq!(custom_format::<&str>("{{}}", &[]), "{}");
    }

    #[test]
    fn custom_format_replaces_automatic_placeholders() {
        assert_eq!(custom_format("{} {}", &["foo", "bar"]), "foo bar");
    }

    #[test]
    fn custom_format_replaces_indexed_placeholders() {
        assert_eq!(custom_format("{1}-{0}", &["left", "right"]), "right-left");
        assert_eq!(
            custom_format("{10}", &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]),
            "10"
        );
    }

    #[test]
    fn custom_format_keeps_out_of_range_placeholders() {
        assert_eq!(custom_format("{9}", &["foo"]), "{9}");
        assert_eq!(custom_format("{}", &[] as &[&str]), "{}");
    }

    #[test]
    fn custom_format_keeps_invalid_or_unclosed_placeholders() {
        assert_eq!(custom_format("{x}", &["foo"]), "{x}");
        assert_eq!(custom_format("{0", &["foo"]), "{0");
        assert_eq!(custom_format("}", &["foo"]), "}");
    }

    #[test]
    fn utc_offset_change_detects_daylight_saving_transitions() {
        let day = jiff::SignedDuration::from_hours(24);
        let at = |time: &str, zone: &str| {
            time.parse::<jiff::civil::DateTime>()
                .unwrap()
                .to_zoned_datetime(TimeZone::get(zone).unwrap())
                .unwrap()
        };

        // Europe/Berlin: forward on 2024-03-31 02:00, back on 2024-10-27 03:00.
        assert_eq!(
            super::utc_offset_change(&at("2024-03-31T12:00:00", "Europe/Berlin"), day),
            3600.0
        );
        assert_eq!(
            super::utc_offset_change(&at("2024-10-27T12:00:00", "Europe/Berlin"), day),
            -3600.0
        );
        assert_eq!(
            super::utc_offset_change(&at("2024-04-02T12:00:00", "Europe/Berlin"), day),
            0.0
        );
        // Lord Howe Island shifts by half an hour.
        assert_eq!(
            super::utc_offset_change(&at("2024-10-06T12:00:00", "Australia/Lord_Howe"), day),
            1800.0
        );
        // No daylight saving time since 2019.
        assert_eq!(
            super::utc_offset_change(&at("2024-11-03T12:00:00", "America/Sao_Paulo"), day),
            0.0
        );
    }
}
