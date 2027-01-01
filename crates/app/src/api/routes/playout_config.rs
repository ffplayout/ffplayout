use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, PoisonError, atomic::Ordering},
};

use axum::{
    Json,
    extract::{Path as AxumPath, Query, State},
};
use ff_engine::{DeckLinkDevice, DeviceBackend, decklink_devices, program_frame_rate};
use ff_graphics::style::LogoStyle;
use protect_axum::authorities::AuthDetails;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{
    api::{
        routes::{AuthUser, ensure_any_authority},
        state::AppState,
    },
    db::{
        handles,
        models::{Output, Role},
    },
    file::norm_abs_path,
    utils::{
        config::{Audio, MOQ_CANVAS_2D, OutputMode, PlayoutConfig, get_config},
        errors::ServiceError,
        paths::prepare_writable_directories,
    },
};

use super::control::{acquire_process_command, restart_channel};

fn validate_hls_http_destinations(
    channel_id: i32,
    config: &PlayoutConfig,
) -> Result<(), ServiceError> {
    for output in config.active_outputs() {
        output
            .hls_http_auth(channel_id)
            .map_err(ServiceError::BadRequest)?;
    }

    Ok(())
}

fn validate_decklink_devices(
    config: &PlayoutConfig,
    devices: &[DeckLinkDevice],
) -> Result<(), ServiceError> {
    for output in config.active_outputs().filter(|output| {
        output.mode == OutputMode::Device
            && output.device_backend().ok() == Some(DeviceBackend::DeckLink)
    }) {
        let identifier = output.device_identifier.trim();
        let mut matches = devices
            .iter()
            .filter(|device| device.id == identifier || device.name == identifier);
        let Some(device) = matches.next() else {
            continue;
        };
        if matches.next().is_some() {
            return Err(ServiceError::BadRequest(format!(
                "DeckLink device {identifier:?} is ambiguous. Select its hardware ID",
            )));
        }

        if !program_frame_rate(output.fps).is_some_and(|rate| device.frame_rates.contains(&rate)) {
            return Err(ServiceError::BadRequest(format!(
                "DeckLink device {:?} does not support 1080p at {} fps. Select a compatible device or change the program frame rate",
                device.name, output.fps,
            )));
        }
    }

    Ok(())
}

async fn discover_decklink_devices() -> Vec<DeckLinkDevice> {
    tokio::task::spawn_blocking(decklink_devices)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default()
}

#[derive(Debug, Serialize)]
pub struct CodecOption {
    pub name: String,
    pub display_name: String,
    pub codec_id: String,
    pub hardware: bool,
    pub uses_bitrate: bool,
    pub settings: Vec<EncoderSetting>,
}

#[derive(Debug, Serialize)]
pub struct EncoderSetting {
    pub key: String,
    pub label: String,
    pub kind: &'static str,
    pub default: String,
    pub choices: Vec<EncoderSettingChoice>,
    pub minimum: Option<f64>,
    pub maximum: Option<f64>,
    pub visible_when: Option<EncoderSettingVisibility>,
}

#[derive(Debug, Serialize)]
pub struct EncoderSettingChoice {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Serialize)]
pub struct EncoderSettingVisibility {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Serialize)]
pub struct OutputCodecOptions {
    pub video: Vec<CodecOption>,
    pub audio: Vec<CodecOption>,
}

#[derive(Debug, Serialize)]
pub struct PlayoutCodecOptions {
    pub desktop_available: bool,
    pub ndi_available: bool,
    pub decklink_available: bool,
    pub decklink_devices: Vec<(String, String)>,
    pub decklink_frame_rates: std::collections::BTreeMap<String, Vec<f64>>,
    pub moq: OutputCodecOptions,
    pub hls: OutputCodecOptions,
    pub hls_native: OutputCodecOptions,
    pub hls_native_copy: OutputCodecOptions,
    pub rtmp: OutputCodecOptions,
    pub srt: OutputCodecOptions,
    pub udp: OutputCodecOptions,
    pub custom: OutputCodecOptions,
    pub recording: OutputCodecOptions,
}

#[derive(Debug, Deserialize)]
#[serde(try_from = "Value")]
pub struct PlayoutConfigPayload {
    config: PlayoutConfig,
    source: Option<ff_engine::SourceInputOptions>,
    has_recording_audio_selection: bool,
}

impl TryFrom<Value> for PlayoutConfigPayload {
    type Error = serde_json::Error;

    fn try_from(mut payload: Value) -> Result<Self, Self::Error> {
        let has_recording_audio_selection = payload
            .get("recording")
            .and_then(|recording| recording.get("surround_audio"))
            .is_some();
        let source = payload
            .as_object_mut()
            .and_then(|object| object.remove("source"))
            .map(serde_json::from_value)
            .transpose()?
            .flatten();
        let config = serde_json::from_value(payload)?;

        Ok(Self {
            config,
            source,
            has_recording_audio_selection,
        })
    }
}

#[derive(Debug, Serialize)]
pub struct PlayoutConfigUpdate {
    pub requires_restart: bool,
}

#[derive(Debug, Serialize)]
pub struct PlayoutAudioUpdate {
    audio: Audio,
    requires_restart: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct AudioUpdateQuery {
    #[serde(default)]
    restart_if_running: bool,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConfigUpdateScope {
    Ingest,
    Logo,
    GraphicsCache,
}

#[derive(Debug, Default, Deserialize)]
pub struct ConfigUpdateQuery {
    scope: Option<ConfigUpdateScope>,
}

fn recording_encoder_key(config: &PlayoutConfig, id: Option<i32>) -> Option<String> {
    let output = config.output_source(id)?;
    let independent = config.recording.source == crate::utils::config::EncodingSource::Encode;

    if independent && output.mode == OutputMode::Device {
        return Some(format!("device recording {}", output.id));
    }

    let output = config.effective_output(output).ok()?;
    let (owner, rendition) = config.encoding_source(&output).ok()?;
    // A MoQ follower's audio settings only affect its delivery worker.
    let audio_mode = output.program_audio_mode();
    let compare_audio =
        !(independent && output.mode == OutputMode::Moq && output.encoding_source_id.is_some());

    Some(
        serde_json::json!({
            "owner": owner.id,
            "rendition": rendition,
            "width": output.width, "height": output.height, "fps": output.fps,
            "video_codec": output.video_codec, "video_options": output.video_options,
            "audio_codec": compare_audio.then_some(output.audio_codec),
            "audio_options": compare_audio.then_some(output.audio_options),
            "audio_bitrate": compare_audio.then_some(output.audio_bitrate),
            "audio_mode": audio_mode,
            "audio_tracks": (!independent).then_some(output.audio_tracks),
            "variants": output.hls_variants,
            "segment_seconds": output.hls_segment_duration,
        })
        .to_string(),
    )
}

fn changes_only_presentation_settings(current: &PlayoutConfig, updated: &PlayoutConfig) -> bool {
    let (Ok(mut current), Ok(mut updated)) =
        (serde_json::to_value(current), serde_json::to_value(updated))
    else {
        return false;
    };

    if current == updated {
        return false;
    }

    for config in [&mut current, &mut updated] {
        if let Some(playlist) = config["playlist"].as_object_mut() {
            playlist.remove("public_epg");
        }

        if let Some(options) = config["output"]["muxer_options"].as_object_mut() {
            options.remove(MOQ_CANVAS_2D);
        }

        if let Some(outputs) = config["outputs"].as_array_mut() {
            for output in outputs {
                if let Some(options) = output["muxer_options"].as_object_mut() {
                    options.remove(MOQ_CANVAS_2D);
                }
            }
        }
    }

    current == updated
}

/// Outputs use independent live workers. Program format, desktop and recording
/// changes still require a fresh engine; audio/mail/listener controls remain live.
fn requires_playout_restart(current: &PlayoutConfig, updated: &PlayoutConfig) -> bool {
    if current.recording.enable {
        let id = if current.recording.source == crate::utils::config::EncodingSource::Encode {
            Some(current.output.id)
        } else {
            current.recording.source_output_id
        };
        if recording_encoder_key(current, id) != recording_encoder_key(updated, id) {
            return true;
        }
    }
    let Ok(mut current) = serde_json::to_value(current) else {
        return true;
    };
    let Ok(mut updated) = serde_json::to_value(updated) else {
        return true;
    };

    for config in [&mut current, &mut updated] {
        let Some(config) = config.as_object_mut() else {
            return true;
        };

        let outputs: Vec<_> = config
            .get("output")
            .into_iter()
            .chain(
                config
                    .get("outputs")
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten(),
            )
            .cloned()
            .collect();
        let default_program = outputs.first().map(|output| {
            serde_json::json!({
                "width": output["width"], "height": output["height"], "fps": output["fps"],
            })
        });
        if config.get("program").is_none_or(serde_json::Value::is_null) {
            config.insert("program".into(), default_program.unwrap_or_default());
        }
        let desktops: Vec<_> = outputs
            .into_iter()
            .filter(|output| output["mode"] == "desktop" && output["enabled"] == true)
            .map(|output| {
                serde_json::json!({
                    "id": output["id"], "width": output["width"], "height": output["height"],
                    "inherit_resolution": output["inherit_resolution"],
                    "fullscreen": output["desktop_fullscreen"],
                })
            })
            .collect();
        config.insert("desktop_outputs".into(), serde_json::json!(desktops));
        config.remove("output");
        config.remove("outputs");
        config.remove("mail");
        config.remove("notification");
        config.remove("ingest");
        if let Some(playlist) = config.get_mut("playlist").and_then(Value::as_object_mut) {
            playlist.remove("public_epg");
        }

        if let Some(logging) = config
            .get_mut("logging")
            .and_then(serde_json::Value::as_object_mut)
        {
            logging.remove("ingest_level");
        }

        if let Some(processing) = config
            .get_mut("processing")
            .and_then(serde_json::Value::as_object_mut)
        {
            for key in [
                "add_logo",
                "logo",
                "logo_scale",
                "logo_opacity",
                "logo_position",
                "logo_high_quality",
                "graphics_cache_mib",
            ] {
                processing.remove(key);
            }
        }

        if let Some(audio) = config
            .get_mut("audio")
            .and_then(serde_json::Value::as_object_mut)
        {
            let scope = audio.get("loudness_scope").cloned();
            let layout = audio
                .get("program_layout")
                .filter(|value| !value.is_null())
                .cloned();
            audio.clear();
            audio.insert("loudness_scope".to_string(), scope.unwrap_or_default());
            audio.insert(
                "program_layout".to_string(),
                layout.unwrap_or_else(|| serde_json::json!("stereo")),
            );
        }
    }

    current != updated
}

fn running_listener_port_in_use(
    configs: &[(i32, Arc<PlayoutConfig>)],
    channel_id: i32,
    backend: &str,
    port: u16,
) -> bool {
    configs.iter().any(|(running_channel_id, config)| {
        *running_channel_id != channel_id
            && config.ingest.listeners.iter().any(|listener| {
                listener.enabled
                    && listener.backend == backend
                    && listener
                        .listen_port()
                        .is_ok_and(|used_port| used_port == port)
            })
    })
}

fn codec_option(codec: &ff_engine::FfmpegCodec) -> CodecOption {
    CodecOption {
        name: codec.name.clone(),
        display_name: codec.display_name.clone(),
        codec_id: codec.codec_id.clone(),
        hardware: codec.hardware,
        uses_bitrate: match codec.media_type {
            ff_engine::FfmpegMediaType::Video => ff_engine::video_codec_uses_bitrate(&codec.name),
            ff_engine::FfmpegMediaType::Audio => ff_engine::audio_codec_uses_bitrate(&codec.name),
            ff_engine::FfmpegMediaType::Subtitle => false,
        },
        settings: match codec.media_type {
            ff_engine::FfmpegMediaType::Video => ff_engine::video_option_specs(&codec.name),
            ff_engine::FfmpegMediaType::Audio => &[],
            ff_engine::FfmpegMediaType::Subtitle => &[],
        }
        .iter()
        .map(|setting| EncoderSetting {
            key: setting.key.to_string(),
            label: setting.label.to_string(),
            kind: match setting.kind {
                ff_engine::VideoOptionKind::Select => "select",
                ff_engine::VideoOptionKind::Number => "number",
            },
            default: setting.default.to_string(),
            choices: setting
                .choices
                .iter()
                .map(|choice| EncoderSettingChoice {
                    value: choice.value.to_string(),
                    label: choice.label.to_string(),
                })
                .collect(),
            minimum: setting.minimum,
            maximum: setting.maximum,
            visible_when: setting
                .visible_when
                .map(|condition| EncoderSettingVisibility {
                    key: condition.key.to_string(),
                    value: condition.value.to_string(),
                }),
        })
        .collect(),
    }
}

fn output_codec_options(target: ff_engine::FfmpegOutputTarget) -> OutputCodecOptions {
    let capabilities = ff_engine::ffmpeg_capabilities();

    OutputCodecOptions {
        video: capabilities
            .video_codecs_for(target)
            .iter()
            .map(codec_option)
            .collect(),
        audio: capabilities
            .audio_codecs_for(target)
            .iter()
            .filter(|codec| !codec.hardware)
            .map(codec_option)
            .collect(),
    }
}

fn moq_output_codec_options() -> OutputCodecOptions {
    let mut options = custom_output_codec_options();
    options
        .video
        .retain(|codec| crate::utils::moq_codecs::supports_video(&codec.codec_id));
    for codec in &mut options.video {
        if codec.name == "libx264" {
            codec.settings.retain(|setting| setting.key != "tune");
        }
    }
    options.audio = ff_engine::ffmpeg_capabilities()
        .encoders
        .iter()
        .filter(|codec| crate::utils::moq_codecs::supports_audio_encoder(codec))
        .map(codec_option)
        .collect();

    options
}

fn custom_output_codec_options() -> OutputCodecOptions {
    let capabilities = ff_engine::ffmpeg_capabilities();

    OutputCodecOptions {
        video: capabilities
            .usable_codecs(ff_engine::FfmpegMediaType::Video)
            .iter()
            .map(codec_option)
            .collect(),
        audio: capabilities
            .usable_codecs(ff_engine::FfmpegMediaType::Audio)
            .iter()
            .filter(|codec| !codec.hardware)
            .map(codec_option)
            .collect(),
    }
}

/// **Get Config**
///
/// ```BASH
/// curl -X GET http://127.0.0.1:8787/api/playout/config/1 -H 'Authorization: Bearer <TOKEN>'
/// ```
///
/// Response is a JSON object
pub async fn get_playout_config(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
) -> Result<Json<PlayoutConfig>, ServiceError> {
    ensure_any_authority(
        &details,
        &[&Role::GlobalAdmin, &Role::ChannelAdmin, &Role::User],
    )?;
    user.ensure_channel_or_admin(id)?;

    let manager = {
        let guard = state.controller.read().await;
        guard.get(id)
    }
    .ok_or_else(|| ServiceError::BadRequest(format!("Channel {id} not found!")))?;

    let config = manager.config.read().await.clone();

    Ok(Json(config))
}

/// **Update Config**
///
/// ```BASH
/// curl -X PUT http://127.0.0.1:8787/api/playout/config/1 -H "Content-Type: application/json" \
/// -d { <CONFIG DATA> } -H 'Authorization: Bearer <TOKEN>'
/// ```
#[allow(clippy::too_many_arguments)]
pub async fn update_playout_config(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
    Query(query): Query<ConfigUpdateQuery>,
    Json(PlayoutConfigPayload {
        config: mut data,
        source,
        has_recording_audio_selection,
    }): Json<PlayoutConfigPayload>,
) -> Result<Json<PlayoutConfigUpdate>, ServiceError> {
    ensure_any_authority(&details, &[&Role::GlobalAdmin, &Role::ChannelAdmin])?;
    user.ensure_channel_or_admin(id)?;

    let manager = {
        let guard = state.controller.read().await;
        guard.get(id)
    }
    .ok_or_else(|| ServiceError::BadRequest(format!("Channel {id} not found!")))?;
    data.logging
        .ingest_level
        .parse::<ff_engine::LogLevel>()
        .map_err(ServiceError::BadRequest)?;
    let _update = manager.configuration_update.lock().await;
    let p = manager.channel.lock().await.storage.clone();
    let storage = Path::new(&p);
    let config = manager.config.read().await.clone();
    data.source = source.unwrap_or_else(|| config.source.clone());
    if !has_recording_audio_selection
        && data.recording.source == config.recording.source
        && data.recording.source_output_id == config.recording.source_output_id
    {
        data.recording.surround_audio = config.recording.surround_audio;
    }
    if data.audio.program_layout.is_none() {
        data.audio
            .program_layout
            .clone_from(&config.audio.program_layout);
    }
    inherit_output_audio(&mut data, &config);

    let ingest_only = query.scope == Some(ConfigUpdateScope::Ingest);
    if ingest_only {
        let mut scoped = config.clone();
        scoped.ingest = data.ingest;
        scoped.logging.ingest_level = data.logging.ingest_level;
        data = scoped;
    }
    if query.scope == Some(ConfigUpdateScope::Logo) {
        let mut scoped = config.clone();
        scoped.processing.add_logo = data.processing.add_logo;
        scoped.processing.logo = data.processing.logo;
        scoped.processing.logo_scale = data.processing.logo_scale;
        scoped.processing.logo_opacity = data.processing.logo_opacity;
        scoped.processing.logo_position = data.processing.logo_position;
        scoped.processing.logo_high_quality = data.processing.logo_high_quality;
        data = scoped;
    }
    if query.scope == Some(ConfigUpdateScope::GraphicsCache) {
        let mut scoped = config.clone();
        scoped.processing.graphics_cache_mib = data.processing.graphics_cache_mib;
        data = scoped;
    }
    if !data.uses_database_playlist() {
        data.playlist.public_epg = false;
    }
    if !user.is_global_admin() {
        // Host paths are a global administrator's decision, as for the channel
        // paths: the task path is executed by the service, and the recording
        // path is written outside the channel storage.
        data.task.path.clone_from(&config.task.path);
        data.recording.path.clone_from(&config.recording.path);
    }

    if !(32..=1024).contains(&data.processing.graphics_cache_mib) {
        return Err(ServiceError::BadRequest(
            "Animation cache must be within 32..1024 MiB".into(),
        ));
    }
    let config_id = config.general.id;

    let (logo_path, _, logo) = norm_abs_path(storage, &data.processing.logo)?;
    if query.scope == Some(ConfigUpdateScope::Logo)
        && data.processing.add_logo
        && !logo_path.is_file()
    {
        return Err(ServiceError::BadRequest(
            "Enabled logo must refer to an existing local file".into(),
        ));
    }
    if !(0.0..=1.0).contains(&data.processing.logo_opacity)
        || !data.processing.logo_opacity.is_finite()
    {
        return Err(ServiceError::BadRequest(
            "Logo opacity must be between 0 and 1".into(),
        ));
    }
    if query.scope == Some(ConfigUpdateScope::Logo) && data.processing.add_logo {
        let canvas = data
            .program
            .as_ref()
            .map_or((data.output.width, data.output.height), |program| {
                (program.width, program.height)
            });
        LogoStyle {
            scale: (!data.processing.logo_scale.is_empty())
                .then(|| data.processing.logo_scale.clone()),
            opacity: data.processing.logo_opacity,
            position: data.processing.logo_position.clone(),
        }
        .validate(canvas)
        .map_err(|error| ServiceError::BadRequest(format!("Invalid logo layout: {error:#}")))?;
    }
    let (_, _, filler) = norm_abs_path(storage, &data.storage.filler)?;

    data.processing.logo = logo;
    data.storage.filler = filler;
    if let Some(preset_id) = data.text.preset_id {
        handles::select_preset(&state.pool, id, preset_id)
            .await
            .map_err(|_| ServiceError::BadRequest("invalid text preset".to_string()))?;
    }
    data.processing
        .hls_subtitle()
        .map_err(ServiceError::BadRequest)?;
    let mut listener_ports = HashSet::new();
    {
        let listeners = &mut data.ingest.listeners;

        if listeners.len() > 8 {
            return Err(ServiceError::BadRequest(
                "at most eight live listeners are supported".to_string(),
            ));
        }
        let mut ids = HashSet::new();
        let known_ids: HashSet<i32> = config
            .ingest
            .listeners
            .iter()
            .map(|listener| listener.id)
            .collect();

        for listener in listeners {
            if listener.idle_timeout_ms == 0 {
                return Err(ServiceError::BadRequest(
                    "live idle timeout must be greater than zero".to_string(),
                ));
            }

            let backend = ff_engine::LiveInputBackend::from_name(&listener.backend)
                .ok_or_else(|| ServiceError::BadRequest("invalid live input backend".into()))?;
            if !(0..=100).contains(&listener.priority) {
                return Err(ServiceError::BadRequest(
                    "invalid live listener backend or priority (expected 0–100)".to_string(),
                ));
            }
            if listener.id < 0
                || (listener.id != 0
                    && (!ids.insert(listener.id) || !known_ids.contains(&listener.id)))
            {
                return Err(ServiceError::BadRequest(
                    "duplicate or invalid live listener ID".to_string(),
                ));
            }
            if listener.name.chars().count() > 128 || listener.identifier.len() > 2048 {
                return Err(ServiceError::BadRequest(
                    "live listener name or URL is too long".to_string(),
                ));
            }
            if let Some(device) = backend.device() {
                listener.auto_takeover = false;
                if !listener.options.is_empty() || !listener.demuxer_options.is_empty() {
                    return Err(ServiceError::BadRequest(
                        "device capture does not use protocol or demuxer options".into(),
                    ));
                }
                if listener.enabled
                    && (!device.is_available()
                        || listener.identifier.trim().is_empty()
                        || listener.identifier.contains('\0'))
                {
                    return Err(ServiceError::BadRequest(format!(
                        "{backend} capture requires an available backend and a source name or device ID"
                    )));
                }
                continue;
            }

            ff_engine::validate_input_protocol_options(&listener.backend, &listener.options)
                .map_err(ServiceError::BadRequest)?;
            ff_engine::validate_live_demuxer_options(&listener.backend, &listener.demuxer_options)
                .map_err(ServiceError::BadRequest)?;
            if let Some(name) = listener
                .demuxer_options
                .keys()
                .find(|name| listener.options.contains_key(*name))
            {
                return Err(ServiceError::BadRequest(format!(
                    "live input option {name:?} is configured for both protocol and demuxer"
                )));
            }

            if !listener.enabled {
                continue;
            }

            if !ff_engine::live_protocol_available(backend) {
                return Err(ServiceError::BadRequest(format!(
                    "FFmpeg input protocol {:?} is unavailable in this build",
                    backend
                )));
            }

            let port = listener.listen_port().map_err(ServiceError::BadRequest)?;

            if !listener_ports.insert((listener.backend.clone(), port)) {
                return Err(ServiceError::BadRequest(format!(
                    "live listener port {port} is assigned to multiple listeners"
                )));
            }
        }
    }
    ff_engine::AudioEffectsControl::new(data.audio.volume)
        .map_err(|error| ServiceError::BadRequest(error.to_string()))?;
    validate_loudness(&data.audio)?;
    if data.program.is_none() {
        data.program = config.program.clone().or({
            Some(crate::utils::config::ProgramFormat {
                width: config.output.width,
                height: config.output.height,
                fps: config.output.fps,
            })
        });
    }
    if !data.output.enabled
        && let Some(index) = data.outputs.iter().position(|output| output.enabled)
    {
        std::mem::swap(&mut data.output, &mut data.outputs[index]);
    }
    for output in std::iter::once(&mut data.output).chain(data.outputs.iter_mut()) {
        output.apply_creation_defaults();

        if let Some(program) = &data.program {
            output.fps = program.fps;
            if output.inherit_resolution {
                output.width = program.width;
                output.height = program.height;
            }
        }
    }
    if !cfg!(any(feature = "desktop", feature = "desktop-cpu"))
        && data
            .active_outputs()
            .any(|output| output.mode == OutputMode::Desktop)
    {
        return Err(ServiceError::BadRequest(
            "desktop output is unavailable in this build".into(),
        ));
    }
    for output in data
        .active_outputs()
        .filter(|output| output.mode == OutputMode::Device)
    {
        let backend = output.device_backend().map_err(ServiceError::BadRequest)?;

        if !backend.is_available() {
            let message = match backend {
                ff_engine::DeviceBackend::Ndi => {
                    "NDI output requires a build with the ndi-output feature"
                }
                ff_engine::DeviceBackend::DeckLink => {
                    "DeckLink output is unavailable in this build"
                }
            };

            return Err(ServiceError::BadRequest(message.into()));
        }
    }
    data.source
        .validate_defaults()
        .map_err(ServiceError::BadRequest)?;
    validate_program_audio(&data, &data.audio)?;
    data.validate_outputs().map_err(ServiceError::BadRequest)?;
    validate_hls_http_destinations(id, &data)?;
    if data.active_outputs().any(|output| {
        output.mode == OutputMode::Device
            && output.device_backend().ok() == Some(DeviceBackend::DeckLink)
    }) {
        validate_decklink_devices(&data, &discover_decklink_devices().await)?;
    }
    data.recording
        .validate()
        .map_err(ServiceError::BadRequest)?;
    if data.recording.enable
        && data.recording.source != crate::utils::config::EncodingSource::Encode
    {
        let source = data
            .output_source(data.recording.source_output_id)
            .ok_or_else(|| {
                ServiceError::BadRequest(
                    "recording source must reference a configured output".into(),
                )
            })?;
        if data.recording.surround_audio
            && source.program_audio_mode() == crate::utils::config::OutputAudioMode::Stereo
        {
            return Err(ServiceError::BadRequest(
                "recording source has no 5.1 track".into(),
            ));
        }
        let expected = match data.recording.source {
            crate::utils::config::EncodingSource::Stream => OutputMode::Stream,
            crate::utils::config::EncodingSource::HlsVariant => OutputMode::HLS,
            crate::utils::config::EncodingSource::Encode => unreachable!(),
        };
        if source.mode != expected
            && !(expected == OutputMode::Stream && source.mode == OutputMode::Moq)
        {
            return Err(ServiceError::BadRequest(
                "recording source type does not match output".into(),
            ));
        }
        if expected == OutputMode::HLS
            && !data
                .effective_output(source)
                .map_err(ServiceError::BadRequest)?
                .hls_streams()
                .map_err(ServiceError::BadRequest)?
                .iter()
                .any(|variant| variant.name == data.recording.variant)
        {
            return Err(ServiceError::BadRequest(
                "unknown recording HLS variant".into(),
            ));
        }
    }

    let recording_directories = if data.recording.enable {
        Some(
            prepare_writable_directories(vec![("Recording", PathBuf::from(&data.recording.path))])
                .await?,
        )
    } else {
        None
    };

    // Reserve the SQLite writer before checking other channels. Concurrent
    // saves must not both observe the same listener port as available.
    let mut transaction = state.pool.begin_with("BEGIN IMMEDIATE").await?;
    let running_configs = {
        let controller = state.controller.read().await;

        let mut configs = Vec::new();
        for manager in &controller.managers {
            if manager.running_config().is_some() {
                configs.push((manager.id, Arc::new(manager.config.read().await.clone())));
            }
        }
        configs
    };

    for (backend, port) in listener_ports {
        if running_listener_port_in_use(&running_configs, id, &backend, port)
            || handles::live_listener_port_in_use_on(&mut transaction, id, &backend, port).await?
        {
            return Err(ServiceError::BadRequest(format!(
                "live listener port {port} is already assigned to another listener"
            )));
        }
    }

    handles::save_outputs_on(&mut transaction, config_id, &mut data).await?;
    handles::update_recording_on(&mut transaction, id, &data.recording).await?;
    handles::update_configuration_on(&mut transaction, config_id, data).await?;
    transaction.commit().await?;

    if let Some(directories) = recording_directories {
        directories.commit();
    }

    let new_config = get_config(&state.pool, id).await?;
    let mut queues = state.mail_queues.lock().await;

    for queue in queues.iter_mut() {
        let mut queue_lock = queue.lock().await;

        if queue_lock.id == id {
            if queue_lock.config.recipient != new_config.mail.recipient {
                queue_lock.clear_raw();
            }

            queue_lock.update(new_config.mail.clone());
            queue_lock.update_notification(new_config.notification.clone());
            break;
        }
    }

    let running_config = manager.running_config();
    let baseline = running_config.as_deref().unwrap_or(&config);
    let mut requires_restart = !ingest_only && requires_playout_restart(baseline, &new_config);
    if !ingest_only
        && !matches!(
            query.scope,
            Some(ConfigUpdateScope::Logo | ConfigUpdateScope::GraphicsCache)
        )
        && running_config.is_some()
        && !changes_only_presentation_settings(&config, &new_config)
    {
        if !requires_restart && manager.output_status.supports_live_updates() {
            crate::player::output::update_outputs(&manager, &new_config)?;
        } else if serde_json::to_value((&baseline.output, &baseline.outputs)).ok()
            != serde_json::to_value((&new_config.output, &new_config.outputs)).ok()
        {
            requires_restart = true;
        }
    }
    manager
        .audio_effects
        .set_volume(new_config.audio.volume)
        .map_err(|error| ServiceError::BadRequest(error.to_string()))?;
    manager.live_loudness.update(
        running_config
            .as_deref()
            .unwrap_or(&config)
            .audio
            .loudness_scope
            != "off",
        crate::player::controller::loudness_config(&new_config.audio),
    );
    if query.scope == Some(ConfigUpdateScope::Logo) {
        manager.update_logo_config(new_config).await?;
    } else {
        manager.update_config(new_config).await?;
    }

    Ok(Json(PlayoutConfigUpdate { requires_restart }))
}

pub async fn update_playout_audio(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
    Query(query): Query<AudioUpdateQuery>,
    Json(patch): Json<Map<String, Value>>,
) -> Result<Json<PlayoutAudioUpdate>, ServiceError> {
    ensure_any_authority(&details, &[&Role::GlobalAdmin, &Role::ChannelAdmin])?;
    user.ensure_channel_or_admin(id)?;

    let manager = {
        let guard = state.controller.read().await;
        guard.get(id)
    }
    .ok_or_else(|| ServiceError::BadRequest(format!("Channel {id} not found!")))?;
    let processing = (query.restart_if_running
        && (patch.contains_key("loudness_scope") || patch.contains_key("program_layout")))
    .then(|| acquire_process_command(&manager))
    .transpose()?;
    let update = manager.configuration_update.lock().await;
    let mut config = manager.config.write().await;
    let update_volume = patch.contains_key("volume");
    let mut audio = merge_audio_settings(&config.audio, patch)?;
    if audio.program_layout.is_none() {
        audio
            .program_layout
            .clone_from(&config.audio.program_layout);
    }

    ff_engine::AudioEffectsControl::new(audio.volume)
        .map_err(|error| ServiceError::BadRequest(error.to_string()))?;
    validate_loudness(&audio)?;
    if (config.processing.stream_copy
        || manager
            .running_config()
            .is_some_and(|running| running.processing.stream_copy))
        && (audio.volume != 1.0
            || audio.loudness_scope != "off"
            || audio
                .program_layout
                .as_deref()
                .is_some_and(|layout| layout != "stereo"))
    {
        return Err(ServiceError::BadRequest(
            "stream copy requires unmodified program audio".into(),
        ));
    }

    validate_program_audio(&config, &audio)?;
    audio.loudness_enable = audio.loudness_scope != "off";
    handles::update_configuration_audio(&state.pool, config.general.id, &audio).await?;

    if update_volume {
        manager
            .audio_effects
            .set_volume(audio.volume)
            .map_err(|error| ServiceError::BadRequest(error.to_string()))?;
    }

    let running = manager
        .running_config()
        .filter(|_| manager.is_alive.load(Ordering::SeqCst));
    let active_scope = running
        .as_ref()
        .map_or(audio.loudness_scope.as_str(), |config| {
            config.audio.loudness_scope.as_str()
        });
    let mut requires_restart = active_scope != audio.loudness_scope
        || running.as_ref().is_some_and(|running| {
            running.audio.program_layout.as_deref().unwrap_or("stereo")
                != audio.program_layout.as_deref().unwrap_or("stereo")
        });

    manager.live_loudness.update(
        active_scope != "off",
        crate::player::controller::loudness_config(&audio),
    );
    config.audio = audio.clone();
    drop(config);
    drop(update);

    if let Some(processing) = processing
        && requires_restart
    {
        // Keep the command guard until the restart finishes, including if the
        // client navigates away before it receives the response.
        tokio::spawn(async move {
            let _processing = processing;
            restart_channel(&manager).await
        })
        .await??;
        requires_restart = false;
    }

    Ok(Json(PlayoutAudioUpdate {
        audio,
        requires_restart,
    }))
}

fn merge_audio_settings(current: &Audio, patch: Map<String, Value>) -> Result<Audio, ServiceError> {
    let Value::Object(mut settings) = serde_json::to_value(current)? else {
        return Err(ServiceError::InternalServerError);
    };

    for (key, value) in patch {
        if key == "loudness_enable" || !settings.contains_key(&key) {
            return Err(ServiceError::BadRequest(format!(
                "Unknown audio setting: {key}"
            )));
        }

        settings.insert(key, value);
    }

    serde_json::from_value(Value::Object(settings))
        .map_err(|error| ServiceError::BadRequest(format!("Invalid audio settings: {error}")))
}

fn inherit_output_audio(updated: &mut PlayoutConfig, current: &PlayoutConfig) {
    for output in std::iter::once(&mut updated.output).chain(&mut updated.outputs) {
        let Some(previous) = current
            .output_source(Some(output.id))
            .filter(|old| old.id > 0)
        else {
            continue;
        };

        output.audio_mode = output.audio_mode.or(previous.audio_mode);
        if let Some(tracks) = &previous.audio_tracks {
            let updated_tracks = output.audio_tracks.get_or_insert_with(Default::default);

            for (layout, track) in tracks {
                if updated.processing.stream_copy
                    && output.enabled
                    && layout == "5.1"
                    && output.audio_mode == Some(crate::utils::config::OutputAudioMode::Stereo)
                {
                    continue;
                }
                updated_tracks
                    .entry(layout.clone())
                    .or_insert_with(|| track.clone());
            }
        }
    }
}

fn validate_program_audio(config: &PlayoutConfig, audio: &Audio) -> Result<(), ServiceError> {
    use crate::utils::config::OutputAudioMode;

    let layout = audio
        .program_audio_layout()
        .map_err(ServiceError::BadRequest)?;
    for output in config
        .required_program_outputs()
        .map_err(ServiceError::BadRequest)?
    {
        if layout != ff_engine::ProgramAudioLayout::Surround51
            && output.program_audio_mode() != OutputAudioMode::Stereo
        {
            return Err(ServiceError::BadRequest(
                "5.1 output requires a 5.1 program layout".into(),
            ));
        }
        if layout != ff_engine::ProgramAudioLayout::Stereo && output.mode == OutputMode::Desktop {
            return Err(ServiceError::BadRequest(
                "desktop output requires stereo program audio".into(),
            ));
        }

        for track in output.program_audio_mode().layouts() {
            let target = track.parse().map_err(ServiceError::BadRequest)?;
            output
                .audio_track(track)
                .validate_channel_map(layout, target)
                .map_err(ServiceError::BadRequest)?;
        }
    }

    Ok(())
}

fn validate_loudness(processing: &Audio) -> Result<(), ServiceError> {
    if !matches!(processing.loudness_scope.as_str(), "all" | "live" | "off") {
        return Err(ServiceError::BadRequest(
            "Invalid audio dynamics settings".to_string(),
        ));
    }

    crate::player::controller::loudness_config(processing)
        .validate()
        .map_err(|field| {
            ServiceError::BadRequest(format!("Invalid audio dynamics setting: {field}"))
        })
}

/// **Get Output**
///
/// ```BASH
/// curl -X GET http://127.0.0.1:8787/api/playout/output/1 -H 'Authorization: Bearer <TOKEN>'
/// ```
///
/// Response is a JSON object
pub async fn get_playout_outputs(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
) -> Result<Json<Vec<Output>>, ServiceError> {
    ensure_any_authority(
        &details,
        &[&Role::GlobalAdmin, &Role::ChannelAdmin, &Role::User],
    )?;
    user.ensure_channel_or_admin(id)?;

    if let Ok(mut outputs) = handles::select_outputs(&state.pool, id).await {
        let controller = state.controller.read().await;
        if let Some(manager) = controller.get(id) {
            let states = manager.output_status.snapshot();
            let running = manager.running_config();
            let copy_tracks = manager.output_status.copy_tracks();
            for output in &mut outputs {
                output.runtime_retryable = manager.output_status.can_retry(output.id);
                output.runtime_stream_copy = running.as_ref().is_some_and(|config| {
                    config.processing.stream_copy
                        && config.active_outputs().any(|active| active.id == output.id)
                });
                if output.runtime_stream_copy {
                    output.runtime_copy_tracks = copy_tracks.get(&output.id).copied();
                }
                if let Some(status) = states.get(&output.id) {
                    output.runtime_status = Some(status.phase.to_string());
                    output.runtime_error = status.error.clone();
                } else if running.as_ref().is_some_and(|config| {
                    config.active_outputs().any(|active| active.id == output.id)
                }) {
                    output.runtime_status = Some("running".into());
                } else {
                    output.runtime_status = Some("idle".into());
                }
                if output.name == "moq"
                    && !manager.moq_demand.active()
                    && manager
                        .live_output_config
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .as_ref()
                        .is_some_and(|config| {
                            config.active_outputs().any(|active| {
                                active.id == output.id
                                    && active.mode == OutputMode::Moq
                                    && !active.public_moq
                            })
                        })
                {
                    output.runtime_status = Some("idle".into());
                    output.runtime_error = None;
                    output.runtime_retryable = false;
                }
                if output.name == "moq"
                    && let Some(status) = crate::moq::status(id)
                {
                    // Encoder status alone cannot tell whether MoQ is publishing frames.
                    if matches!(
                        output.runtime_status.as_deref(),
                        Some("running" | "starting")
                    ) {
                        output.runtime_status = Some(status.phase.into());
                        output.runtime_error = status.error;
                    }
                }
            }
        }
        return Ok(Json(outputs));
    }

    Err(ServiceError::InternalServerError)
}

/// Reconnect one running destination without changing saved settings or restarting playout.
pub async fn retry_playout_output(
    State(state): State<AppState>,
    AxumPath((channel, output)): AxumPath<(i32, i32)>,
    user: AuthUser,
    details: AuthDetails<Role>,
) -> Result<Json<bool>, ServiceError> {
    ensure_any_authority(&details, &[&Role::GlobalAdmin, &Role::ChannelAdmin])?;
    user.ensure_channel_or_admin(channel)?;
    let controller = state.controller.read().await;
    let manager = controller
        .get(channel)
        .ok_or_else(|| ServiceError::Conflict("channel is not running".into()))?;

    if !manager.output_status.request_retry(output) {
        return Err(ServiceError::Conflict(
            "output has no failed destination to reconnect".into(),
        ));
    }

    Ok(Json(true))
}

pub async fn get_capture_inputs(
    AxumPath((id, backend)): AxumPath<(i32, String)>,
    user: AuthUser,
    details: AuthDetails<Role>,
) -> Result<Json<Vec<(String, String)>>, ServiceError> {
    ensure_any_authority(&details, &[&Role::GlobalAdmin, &Role::ChannelAdmin])?;
    user.ensure_channel_or_admin(id)?;
    let device = ff_engine::LiveInputBackend::from_name(&backend)
        .and_then(ff_engine::LiveInputBackend::device)
        .ok_or_else(|| ServiceError::BadRequest("invalid capture backend".into()))?;
    let sources = tokio::task::spawn_blocking(move || ff_engine::discover_capture_devices(device))
        .await
        .map_err(|error| ServiceError::Conflict(error.to_string()))?
        .map_err(|error| ServiceError::Conflict(error.to_string()))?;

    Ok(Json(sources))
}

pub async fn get_playout_codecs(
    AxumPath(id): AxumPath<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
) -> Result<Json<PlayoutCodecOptions>, ServiceError> {
    ensure_any_authority(
        &details,
        &[&Role::GlobalAdmin, &Role::ChannelAdmin, &Role::User],
    )?;
    user.ensure_channel_or_admin(id)?;

    let decklink_available = ff_engine::DeviceBackend::DeckLink.is_available();
    let decklink_devices = if decklink_available {
        discover_decklink_devices().await
    } else {
        Vec::new()
    };

    let decklink_frame_rates = decklink_devices
        .iter()
        .map(|device| {
            (
                device.id.clone(),
                device.frame_rates.iter().copied().map(f64::from).collect(),
            )
        })
        .collect();
    let decklink_devices = decklink_devices
        .into_iter()
        .map(|device| (device.id, device.name))
        .collect();

    Ok(Json(PlayoutCodecOptions {
        desktop_available: cfg!(any(feature = "desktop", feature = "desktop-cpu")),
        ndi_available: cfg!(feature = "ndi-output"),
        decklink_available,
        decklink_devices,
        decklink_frame_rates,
        moq: moq_output_codec_options(),
        hls: output_codec_options(ff_engine::FfmpegOutputTarget::Hls),
        hls_native: output_codec_options(ff_engine::FfmpegOutputTarget::HlsNative),
        hls_native_copy: output_codec_options(ff_engine::FfmpegOutputTarget::HlsNativeCopy),
        rtmp: output_codec_options(ff_engine::FfmpegOutputTarget::Rtmp),
        srt: output_codec_options(ff_engine::FfmpegOutputTarget::Srt),
        udp: output_codec_options(ff_engine::FfmpegOutputTarget::Udp),
        custom: custom_output_codec_options(),
        recording: output_codec_options(ff_engine::FfmpegOutputTarget::Matroska),
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{
        DeckLinkDevice, requires_playout_restart, running_listener_port_in_use,
        validate_decklink_devices, validate_hls_http_destinations,
    };
    use crate::utils::{
        config::{LiveInput, OutputMode, PlayoutConfig},
        errors::ServiceError,
    };

    #[test]
    fn hls_auth_validation_uses_the_channel_from_the_route() {
        let url = "https://origin.example/live/";
        let mut config = PlayoutConfig::default();

        config.general.channel_id = 2;
        config.output.enabled = true;
        config.output.mode = OutputMode::HLS;
        config
            .output
            .muxer_options
            .insert("hls_http_url".into(), url.into());
        config
            .output
            .muxer_options
            .insert("ffplayout_packager".into(), "native".into());

        config.output.muxer_options.insert(
            "hls_http_auth".into(),
            r#"{"type":"bearer","token_env":"FFPLAYOUT_HLS_2_TOKEN"}"#.into(),
        );

        assert!(validate_hls_http_destinations(2, &config).is_ok());
        assert!(matches!(
            validate_hls_http_destinations(1, &config),
            Err(ServiceError::BadRequest(error)) if error.contains("FFPLAYOUT_HLS_1_")
        ));
    }

    #[test]
    fn decklink_validation_rejects_a_known_card_at_an_unsupported_rate() {
        let mut config = PlayoutConfig::default();
        config.output.enabled = true;
        config.output.mode = OutputMode::Device;
        config.output.device_backend = "decklink".into();
        config.output.device_identifier = "id:25".into();
        config.output.fps = 59.94;
        let cards = [DeckLinkDevice {
            id: "id:25".into(),
            name: "Studio SDI".into(),
            frame_rates: vec![ff_engine::program_frame_rate(25.0).unwrap()],
        }];

        let error = validate_decklink_devices(&config, &cards)
            .unwrap_err()
            .to_string();
        assert!(error.contains("Studio SDI") && error.contains("59.94"));
        assert!(validate_decklink_devices(&config, &[]).is_ok());

        config.output.device_identifier = "Studio SDI".into();
        assert!(validate_decklink_devices(&config, &cards).is_err());

        config.output.fps = 25.0;
        assert!(validate_decklink_devices(&config, &cards).is_ok());
    }

    #[test]
    fn ndi_resolution_changes_are_live_with_an_independent_recording() {
        let mut current = PlayoutConfig::default();
        current.program = Some(crate::utils::config::ProgramFormat {
            width: current.output.width,
            height: current.output.height,
            fps: current.output.fps,
        });
        current.output.mode = OutputMode::Device;
        current.recording.enable = true;
        current.recording.source = crate::utils::config::EncodingSource::Encode;
        let mut updated = current.clone();
        updated.output.width *= 2;

        assert!(!requires_playout_restart(&current, &updated));
    }

    #[test]
    fn graphics_quality_and_cache_changes_do_not_restart_playout() {
        let current = PlayoutConfig::default();
        let mut updated = current.clone();
        updated.processing.logo_high_quality = false;
        updated.processing.graphics_cache_mib = 1024;
        assert!(!requires_playout_restart(&current, &updated));
        updated.processing.vtt_enable = !current.processing.vtt_enable;
        assert!(requires_playout_restart(&current, &updated));
    }

    #[test]
    fn logo_configuration_is_live_but_unrelated_processing_changes_still_restart() {
        let current = PlayoutConfig::default();
        let mut updated = current.clone();
        updated.processing.add_logo = !updated.processing.add_logo;
        updated.processing.logo = "new.gif".into();
        updated.processing.logo_scale = "120:-1".into();
        updated.processing.logo_opacity = 0.4;
        updated.processing.logo_position = "W-w-20:20".into();
        assert!(!requires_playout_restart(&current, &updated));
        updated.processing.vtt_enable = !updated.processing.vtt_enable;
        assert!(requires_playout_restart(&current, &updated));
    }

    #[test]
    fn public_moq_permission_changes_do_not_restart_encoding() {
        let current = PlayoutConfig::default();
        let mut updated = current.clone();
        updated.output.public_moq = true;
        assert!(!requires_playout_restart(&current, &updated));
        updated.output.width += 2;
        assert!(requires_playout_restart(&current, &updated));
    }

    #[test]
    fn epg_publication_leaves_playout_and_outputs_untouched() {
        let mut current = PlayoutConfig::default();
        current.playlist.database = true;
        let mut updated = current.clone();
        updated.playlist.public_epg = true;

        assert!(!requires_playout_restart(&current, &updated));
        assert!(super::changes_only_presentation_settings(
            &current, &updated
        ));
        updated.playlist.database = false;
        assert!(requires_playout_restart(&current, &updated));
        assert!(!super::changes_only_presentation_settings(
            &current, &updated
        ));
    }

    #[test]
    fn canvas_change_skips_output_reconciliation() {
        use super::{MOQ_CANVAS_2D, changes_only_presentation_settings};

        let mut current = PlayoutConfig::default();

        current.output.mode = OutputMode::Moq;

        let mut updated = current.clone();

        assert!(!changes_only_presentation_settings(&current, &updated));

        updated
            .output
            .muxer_options
            .insert(MOQ_CANVAS_2D.into(), "1".into());

        assert!(changes_only_presentation_settings(&current, &updated));
        assert!(changes_only_presentation_settings(&updated, &current));

        updated.output.audio_bitrate += 16;

        assert!(!changes_only_presentation_settings(&current, &updated));

        let mut moq = current.output.clone();

        moq.id = 2;
        current.output.mode = OutputMode::HLS;
        current.outputs.push(moq);
        updated = current.clone();
        updated.outputs[0]
            .muxer_options
            .insert(MOQ_CANVAS_2D.into(), "1".into());

        assert!(changes_only_presentation_settings(&current, &updated));

        updated.outputs[0].enabled = !current.outputs[0].enabled;

        assert!(!changes_only_presentation_settings(&current, &updated));
    }

    #[test]
    fn separate_moq_audio_changes_are_live_with_an_independent_recording() {
        use crate::utils::config::EncodingSource;

        let mut current = PlayoutConfig::default();
        let mut source = current.output.clone();

        source.id = 2;
        current.output.id = 1;
        current.output.mode = OutputMode::Moq;
        current.output.encoding_source_id = Some(source.id);
        current.output.encoding_variant = source.hls_playlist_name.clone();
        current
            .output
            .muxer_options
            .insert("moq_own_audio".into(), "1".into());
        current.outputs.push(source);
        current.recording.enable = true;
        current.recording.source = EncodingSource::Encode;

        let mut updated = current.clone();

        updated.output.audio_codec = "libopus".into();
        updated.output.audio_bitrate = 96;

        assert!(!requires_playout_restart(&current, &updated));

        updated.recording.audio_bitrate += 16;

        assert!(requires_playout_restart(&current, &updated));

        updated = current.clone();
        updated.output.encoding_source_id = None;

        assert!(requires_playout_restart(&current, &updated));
    }

    #[test]
    fn normalizing_the_legacy_sharing_flag_does_not_require_a_restart() {
        let mut current = PlayoutConfig::default();
        current.output.share_encoding = true;
        current.output.encoding_source_id = None;
        let mut updated = current.clone();
        updated.output.share_encoding = false;
        assert!(!requires_playout_restart(&current, &updated));
        updated.output.encoding_source_id = Some(42);
        assert!(!requires_playout_restart(&current, &updated));
    }

    #[test]
    fn moq_codec_options_follow_publisher_support_without_an_encoder_name_whitelist() {
        let options = super::moq_output_codec_options();
        let x264 = options
            .video
            .iter()
            .find(|codec| codec.name == "libx264")
            .unwrap();
        assert!(x264.settings.iter().all(|setting| setting.key != "tune"));
        let expected =
            ff_engine::ffmpeg_capabilities().usable_codecs(ff_engine::FfmpegMediaType::Video);
        for codec in expected
            .iter()
            .filter(|codec| crate::utils::moq_codecs::supports_video(&codec.codec_id))
        {
            assert!(options.video.iter().any(|option| option.name == codec.name));
        }
        assert!(
            options
                .video
                .iter()
                .all(|codec| crate::utils::moq_codecs::supports_video(&codec.codec_id))
        );
        let audio_options: Vec<_> = options
            .audio
            .iter()
            .map(|codec| codec.name.as_str())
            .collect();
        let encoders = &ff_engine::ffmpeg_capabilities().encoders;

        for codec in encoders
            .iter()
            .filter(|codec| codec.media_type == ff_engine::FfmpegMediaType::Audio)
        {
            assert_eq!(
                audio_options.contains(&codec.name.as_str()),
                matches!(codec.codec_id.as_str(), "aac" | "opus")
                    && !codec.experimental
                    && !codec.hardware,
                "{}",
                codec.name,
            );
        }
    }

    #[test]
    fn changing_only_idle_timeouts_does_not_require_restart() {
        let mut current = PlayoutConfig::default();
        current.ingest.listeners.push(LiveInput {
            id: 1,
            backend: "rtmp".to_string(),
            ..LiveInput::default()
        });
        let mut updated = current.clone();
        updated.ingest.listeners[0].idle_timeout_ms = 5000;
        assert!(!requires_playout_restart(&current, &updated));
        updated.ingest.listeners[0].identifier = "rtmp://127.0.0.1:1940/live/new".to_string();
        assert!(!requires_playout_restart(&current, &updated));
        let mut later = updated.clone();
        later.ingest.listeners[0].idle_timeout_ms = 3000;
        assert!(!requires_playout_restart(&current, &later));
    }

    #[test]
    fn ingest_log_level_updates_do_not_require_restart() {
        let mut current = PlayoutConfig::default();
        current.logging.ingest_level = "WARNING".into();
        let mut updated = current.clone();
        updated.logging.ingest_level = "ERROR".into();
        assert!(!requires_playout_restart(&current, &updated));
        updated.logging.ffmpeg_level = "ERROR".into();
        assert!(requires_playout_restart(&current, &updated));
    }

    #[test]
    fn changing_live_listeners_does_not_require_playout_restart() {
        let current = PlayoutConfig::default();
        let mut updated = current.clone();
        updated.ingest.listeners = vec![LiveInput {
            backend: "srt".to_string(),
            identifier: "srt://127.0.0.1:9000".to_string(),
            enabled: true,
            ..LiveInput::default()
        }];

        assert!(!requires_playout_restart(&current, &updated));
    }

    #[test]
    fn listener_and_volume_changes_can_be_applied_together() {
        let running = PlayoutConfig::default();
        let mut saved = running.clone();
        saved.ingest.listeners.push(LiveInput {
            backend: "srt".to_string(),
            identifier: "srt://127.0.0.1:9000".to_string(),
            enabled: true,
            ..LiveInput::default()
        });
        let mut second_save = saved.clone();
        second_save.audio.volume = 0.75;

        assert!(!requires_playout_restart(&saved, &second_save));
        assert!(!requires_playout_restart(&running, &second_save));
    }

    #[test]
    fn running_listener_reserves_its_old_port_until_playout_stops() {
        let mut running = PlayoutConfig::default();
        running.ingest.listeners.push(LiveInput {
            enabled: true,
            backend: "rtmp".to_string(),
            identifier: "rtmp://127.0.0.1:1936/live/stream".to_string(),
            ..LiveInput::default()
        });
        let configs = vec![(1, Arc::new(running))];
        let mut saved = (*configs[0].1).clone();
        saved.ingest.listeners[0].identifier = "rtmp://127.0.0.1:1940/live/stream".to_string();

        assert!(!running_listener_port_in_use(
            &[(1, Arc::new(saved))],
            2,
            "rtmp",
            1936
        ));
        assert!(running_listener_port_in_use(&configs, 2, "rtmp", 1936));
        assert!(!running_listener_port_in_use(&configs, 1, "rtmp", 1936));
        assert!(!running_listener_port_in_use(&configs, 2, "srt", 1936));

        let mut stopped = (*configs[0].1).clone();
        stopped.ingest.listeners[0].enabled = false;
        assert!(!running_listener_port_in_use(
            &[(1, Arc::new(stopped))],
            2,
            "rtmp",
            1936
        ));
    }

    #[test]
    fn program_layout_changes_require_restart_but_omitted_stereo_is_compatible() {
        let current = PlayoutConfig::default();
        let mut updated = current.clone();
        updated.audio.program_layout = Some("stereo".into());

        assert!(!requires_playout_restart(&current, &updated));

        updated.audio.program_layout = Some("5.1".into());
        updated.output.enabled = true;
        updated.output.mode = OutputMode::Stream;

        assert!(requires_playout_restart(&current, &updated));
        assert!(super::validate_program_audio(&updated, &updated.audio).is_ok());

        updated.output.mode = OutputMode::Desktop;

        assert!(super::validate_program_audio(&updated, &updated.audio).is_err());
    }

    #[test]
    fn program_layout_checks_disabled_recording_and_encoding_sources() {
        use crate::utils::config::{EncodingSource, OutputAudioMode, StreamType};

        let mut config = PlayoutConfig::default();
        config.output.id = 1;
        config.output.enabled = true;
        config.output.mode = OutputMode::Stream;
        let mut source = config.output.clone();
        source.id = 2;
        source.stream_type = StreamType::Srt;
        source.enabled = false;
        source.audio_mode = Some(OutputAudioMode::StereoAndSurround);
        config.outputs.push(source);

        assert!(super::validate_program_audio(&config, &config.audio).is_ok());

        config.recording.enable = true;
        config.recording.source = EncodingSource::Stream;
        config.recording.source_output_id = Some(2);

        assert!(super::validate_program_audio(&config, &config.audio).is_err());

        config.recording.enable = false;
        config.output.encoding_source_id = Some(2);

        assert!(super::validate_program_audio(&config, &config.audio).is_err());

        config.audio.program_layout = Some("5.1".into());

        assert!(super::validate_program_audio(&config, &config.audio).is_ok());
    }

    #[test]
    fn stream_copy_reset_replaces_saved_stereo_and_surround_overrides() {
        use crate::utils::config::OutputAudioMode;

        let mut current = PlayoutConfig::default();
        current.output.id = 1;
        current.output.enabled = true;
        current.output.audio_mode = Some(OutputAudioMode::StereoAndSurround);
        current.output.audio_tracks = Some(
            ["stereo", "5.1"]
                .map(|layout| {
                    (
                        layout.into(),
                        ff_engine::AudioTrackSettings {
                            bitrate: Some(192_000),
                            ..Default::default()
                        },
                    )
                })
                .into(),
        );
        let mut updated = current.clone();
        updated.processing.stream_copy = true;
        updated.output.audio_mode = Some(OutputAudioMode::Stereo);
        updated.output.audio_tracks = Some([("stereo".into(), Default::default())].into());

        super::inherit_output_audio(&mut updated, &current);

        let tracks = updated.output.audio_tracks.unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks["stereo"], ff_engine::AudioTrackSettings::default());
    }

    #[test]
    fn omitted_audio_tracks_are_inherited_before_validating_the_program_layout() {
        use crate::utils::config::StreamType;

        let mut current = PlayoutConfig::default();
        current.audio.program_layout = Some("5.1".into());
        current.output.id = 1;
        current.output.enabled = true;
        current.output.mode = OutputMode::Stream;
        current.output.stream_type = StreamType::Srt;
        current.output.audio_tracks = Some(
            [(
                "stereo".into(),
                ff_engine::AudioTrackSettings {
                    channel_map: [("FL".into(), "FC".into())].into(),
                    ..Default::default()
                },
            )]
            .into(),
        );
        let mut updated = current.clone();
        updated.audio.program_layout = Some("stereo".into());

        for tracks in [None, Some(Default::default())] {
            updated.output.audio_tracks = tracks;
            super::inherit_output_audio(&mut updated, &current);

            assert!(super::validate_program_audio(&updated, &updated.audio).is_err());
        }

        updated.output.audio_tracks = Some([("stereo".into(), Default::default())].into());
        super::inherit_output_audio(&mut updated, &current);

        assert!(super::validate_program_audio(&updated, &updated.audio).is_ok());
    }

    #[test]
    fn notification_and_volume_changes_do_not_require_restart() {
        let current = PlayoutConfig::default();
        let mut updated = current.clone();
        updated.mail.recipient = "ops@example.org".to_string();
        updated.notification.topic = "ffplayout-alerts".to_string();
        updated.audio.volume = 0.75;

        assert!(!requires_playout_restart(&current, &updated));
    }

    #[test]
    fn loudness_parameter_changes_do_not_require_restart() {
        let current = PlayoutConfig::default();
        let mut updated = current.clone();
        updated.audio.loudness_enable = true;
        updated.audio.loudness_target_lufs = -23.0;

        assert!(!requires_playout_restart(&current, &updated));
    }

    #[test]
    fn scope_changes_require_restart_but_dynamics_parameters_do_not() {
        let current = PlayoutConfig::default();
        let mut updated = current.clone();
        updated.audio.loudness_scope = "live".to_string();
        assert!(requires_playout_restart(&current, &updated));
        updated.audio.loudness_scope = current.audio.loudness_scope.clone();
        updated.audio.compressor_ratio = 4.0;
        updated.audio.compressor_attack_ms = 10.0;
        updated.audio.compressor_hold_ms = 200.0;
        updated.audio.compressor_release_ms = 2400.0;
        updated.audio.compressor_strong_release_ms = 1000.0;
        updated.audio.compressor_knee_db = 12.0;
        updated.audio.pause_hold_ms = 600.0;
        updated.audio.pause_return_delay_ms = 4000.0;
        updated.audio.loudness_output_max_correction_db = 6.0;
        updated.audio.loudness_output_gain_up_db_per_second = 0.2;
        updated.audio.loudness_output_gain_down_db_per_second = 0.5;

        updated.audio.compressor_threshold_dbfs = -30.0;
        updated.audio.pause_threshold_dbfs = -65.0;
        assert!(!requires_playout_restart(&current, &updated));
    }

    #[test]
    fn dynamics_validation_rejects_invalid_scope_and_detector_parameters() {
        let mut audio = crate::utils::config::Audio {
            loudness_scope: "all".to_string(),
            compressor_ratio: 3.0,
            compressor_attack_ms: 5.0,
            compressor_hold_ms: 100.0,
            compressor_release_ms: 1200.0,
            compressor_strong_release_ms: 500.0,
            compressor_knee_db: 6.0,
            pause_hold_ms: 300.0,
            pause_return_delay_ms: 2000.0,
            loudness_output_max_correction_db: 3.0,
            loudness_output_gain_up_db_per_second: 0.1,
            loudness_output_gain_down_db_per_second: 0.25,

            compressor_threshold_dbfs: -26.0,
            pause_threshold_dbfs: -55.0,
            ..Default::default()
        };
        assert!(super::validate_loudness(&audio).is_ok());
        audio.compressor_attack_ms = f64::NAN;
        assert!(super::validate_loudness(&audio).is_err());
        audio.compressor_attack_ms = 51.0;
        assert!(super::validate_loudness(&audio).is_err());
        audio.compressor_attack_ms = 5.0;
        audio.compressor_hold_ms = f64::NAN;
        assert!(super::validate_loudness(&audio).is_err());
        audio.compressor_hold_ms = 2001.0;
        assert!(super::validate_loudness(&audio).is_err());
        audio.compressor_hold_ms = 100.0;
        audio.compressor_release_ms = f64::NAN;
        assert!(super::validate_loudness(&audio).is_err());
        audio.compressor_release_ms = 10001.0;
        assert!(super::validate_loudness(&audio).is_err());
        audio.compressor_release_ms = 1200.0;
        audio.compressor_strong_release_ms = f64::NAN;
        assert!(super::validate_loudness(&audio).is_err());
        audio.compressor_strong_release_ms = 10001.0;
        assert!(super::validate_loudness(&audio).is_err());
        audio.compressor_strong_release_ms = 500.0;
        audio.compressor_knee_db = f64::NAN;
        assert!(super::validate_loudness(&audio).is_err());
        audio.compressor_knee_db = 25.0;
        assert!(super::validate_loudness(&audio).is_err());
        audio.compressor_knee_db = 6.0;
        audio.pause_hold_ms = f64::NAN;
        assert!(super::validate_loudness(&audio).is_err());
        audio.pause_hold_ms = 5001.0;
        assert!(super::validate_loudness(&audio).is_err());
        audio.pause_hold_ms = 300.0;
        audio.pause_return_delay_ms = f64::NAN;
        assert!(super::validate_loudness(&audio).is_err());
        audio.pause_return_delay_ms = 30001.0;
        assert!(super::validate_loudness(&audio).is_err());
        audio.pause_return_delay_ms = 2000.0;
        audio.loudness_output_max_correction_db = f64::NAN;
        assert!(super::validate_loudness(&audio).is_err());
        audio.loudness_output_max_correction_db = 13.0;
        assert!(super::validate_loudness(&audio).is_err());
        audio.loudness_output_max_correction_db = 3.0;
        audio.loudness_output_gain_up_db_per_second = f64::NAN;
        assert!(super::validate_loudness(&audio).is_err());
        audio.loudness_output_gain_up_db_per_second = 6.0;
        assert!(super::validate_loudness(&audio).is_err());
        audio.loudness_output_gain_up_db_per_second = 0.1;
        audio.loudness_output_gain_down_db_per_second = f64::NAN;
        assert!(super::validate_loudness(&audio).is_err());
        audio.loudness_output_gain_down_db_per_second = 6.0;
        assert!(super::validate_loudness(&audio).is_err());
        audio.loudness_output_gain_down_db_per_second = 0.25;
        audio.pause_return_delay_ms = audio.pause_hold_ms - 1.0;
        assert!(super::validate_loudness(&audio).is_err());
        audio.pause_return_delay_ms = 2000.0;
        audio.loudness_scope = "unknown".to_string();
        assert!(super::validate_loudness(&audio).is_err());
        audio.loudness_scope = "live".to_string();
        audio.compressor_ratio = f64::NAN;
        assert!(super::validate_loudness(&audio).is_err());
        audio.compressor_ratio = 3.0;
        audio.pause_threshold_dbfs = -10.0;
        assert!(super::validate_loudness(&audio).is_err());
    }

    #[test]
    fn forwarding_output_edits_do_not_restart_playout() {
        use crate::{
            db::models,
            utils::config::{Output, OutputMode},
        };

        let current = PlayoutConfig::default();
        let mut added = current.clone();
        let mut destination = Output::from_record(models::Output::new(1, OutputMode::Stream));

        destination.id = 12;
        destination.forward_listener_id = Some(2);
        destination.stream_url = "rtmp://example.invalid/live/first".into();
        added.outputs.push(destination);

        assert!(!requires_playout_restart(&current, &added));

        let mut edited = added.clone();
        let destination = &mut edited.outputs[0];

        destination.forward_listener_id = Some(3);
        destination.forward_mode = ff_engine::ForwardMode::Transcode;
        destination.stream_url = "rtmp://example.invalid/live/second".into();
        destination.enabled = false;

        assert!(!requires_playout_restart(&added, &edited));
        assert!(!requires_playout_restart(&edited, &current));
    }

    #[test]
    fn program_changes_require_restart_but_output_options_are_live() {
        let current = PlayoutConfig::default();
        let mut updated = current.clone();
        updated.output.width = 1920;

        assert!(requires_playout_restart(&current, &updated));

        let mut protocol_update = current.clone();
        protocol_update
            .output
            .protocol_options
            .insert("latency".to_string(), "2000000".to_string());
        assert!(!requires_playout_restart(&current, &protocol_update));

        let mut metadata_update = current.clone();
        metadata_update
            .output
            .metadata_options
            .insert("title".to_string(), "Example Program".to_string());
        assert!(!requires_playout_restart(&current, &metadata_update));
    }
}
