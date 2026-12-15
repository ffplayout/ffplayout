use std::sync::atomic::Ordering;

use axum::{
    Json,
    extract::{Path, State},
};
use protect_axum::authorities::AuthDetails;
use serde::Deserialize;

use crate::{
    api::{
        routes::{AuthUser, ensure_any_authority},
        state::AppState,
    },
    db::{
        handles,
        models::{Role, TextPreset},
    },
    player::{
        controller::{ChannelManager, ProcessingGuard},
        utils::get_data_map,
    },
    utils::{
        control::{ControlParams, Process, ProcessCtl, control_state, send_message},
        errors::ServiceError,
    },
};

#[derive(Debug, Deserialize)]
pub struct AudioEffectsUpdate {
    volume: f64,
}

#[derive(Debug, Deserialize)]
pub struct LiveSelectionUpdate {
    listener_id: i32,
    session: String,
    active: bool,
}

pub async fn select_live_input(
    State(state): State<AppState>,
    Path(id): Path<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
    Json(update): Json<LiveSelectionUpdate>,
) -> Result<Json<&'static str>, ServiceError> {
    ensure_any_authority(
        &details,
        &[&Role::GlobalAdmin, &Role::ChannelAdmin, &Role::User],
    )?;
    user.ensure_channel_or_admin(id)?;
    let manager = state
        .controller
        .read()
        .await
        .get(id)
        .ok_or_else(|| ServiceError::BadRequest(format!("Channel {id} not found!")))?;
    if !manager.is_alive.load(Ordering::SeqCst) {
        return Err(ServiceError::Conflict("channel is not running".into()));
    }
    manager
        .playback_control
        .lock()
        .await
        .live_ingest()
        .select(update.listener_id, &update.session, update.active)
        .map_err(|error| ServiceError::Conflict(error.into()))?;

    Ok(Json("Success"))
}

pub async fn update_audio_effects(
    State(state): State<AppState>,
    Path(id): Path<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
    Json(update): Json<AudioEffectsUpdate>,
) -> Result<Json<&'static str>, ServiceError> {
    ensure_any_authority(&details, &[&Role::GlobalAdmin, &Role::ChannelAdmin])?;
    user.ensure_channel_or_admin(id)?;

    let manager = {
        let guard = state.controller.read().await;
        guard.get(id)
    }
    .ok_or_else(|| ServiceError::BadRequest(format!("Channel {id} not found!")))?;

    ff_engine::AudioEffectsControl::new(update.volume)
        .map_err(|error| ServiceError::BadRequest(error.to_string()))?;

    let _update = manager.configuration_update.lock().await;
    let config = manager.config.read().await;

    if update.volume != 1.0
        && (config.processing.stream_copy
            || manager
                .running_config()
                .is_some_and(|running| running.processing.stream_copy))
    {
        return Err(ServiceError::Conflict(
            "stream copy cannot adjust program volume".into(),
        ));
    }

    let config_id = config.general.id;
    drop(config);

    handles::update_configuration_volume(&state.pool, config_id, update.volume).await?;

    manager
        .audio_effects
        .set_volume(update.volume)
        .map_err(|error| ServiceError::BadRequest(error.to_string()))?;

    manager.config.write().await.audio.volume = update.volume;

    Ok(Json("Success"))
}

/// ### ffplayout controlling
///
/// here we communicate with the engine for:
/// - jump to last or next clip
/// - reset playlist state
/// - get infos about current, next, last clip
/// - send text to the engine, for overlaying it (as lower third etc.)
///
/// **Send Text to ffplayout**
///
/// ```BASH
/// curl -X POST http://127.0.0.1:8787/api/control/1/text \
/// -H 'Content-Type: application/json' -H 'Authorization: Bearer <TOKEN>' \
/// -d '{"name": "Message", "text": "Hello from ffplayout", "position_x": "center", "position_y": "end:72", "font_size": 24, "text_color": "#ffffff", "background_enabled": true}'
/// ```
pub async fn send_text_message(
    State(state): State<AppState>,
    Path(id): Path<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
    Json(data): Json<TextPreset>,
) -> Result<Json<serde_json::Map<String, serde_json::Value>>, ServiceError> {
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

    if manager.config.read().await.processing.stream_copy
        || manager
            .running_config()
            .is_some_and(|running| running.processing.stream_copy)
    {
        return Err(ServiceError::Conflict(
            "stream copy cannot render text overlays".into(),
        ));
    }

    if data.persistent && data.id <= 0 {
        return Err(ServiceError::BadRequest(
            "persistent text overlays require a saved preset".to_string(),
        ));
    }
    handles::set_persistent_preset(&state.pool, id, data.persistent.then_some(data.id)).await?;
    {
        let mut config = manager.config.write().await;
        config.text.preset_id = data.persistent.then_some(data.id);
        config.text.preset = data.persistent.then_some(data.clone());
    }

    match send_message(manager, data).await {
        Ok(res) => Ok(Json(res)),
        Err(e) => Err(e),
    }
}

/// **Control Playout**
///
/// - next
/// - back
/// - reset
///
/// ```BASH
/// curl -X POST http://127.0.0.1:8787/api/control/1/playout -H 'Content-Type: application/json'
/// -d '{ "command": "reset" }' -H 'Authorization: Bearer <TOKEN>'
/// ```
pub async fn control_playout(
    State(state): State<AppState>,
    Path(id): Path<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
    Json(control): Json<ControlParams>,
) -> Result<Json<serde_json::Map<String, serde_json::Value>>, ServiceError> {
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

    let _processing = ProcessingGuard::acquire(&manager.is_processing).ok_or_else(|| {
        ServiceError::Conflict("A command is already being processed, please wait".to_string())
    })?;

    control_state(&state.pool, &manager, &control.control)
        .await
        .map(Json)
}

/// **Get current Clip**
///
/// ```BASH
/// curl -X GET http://127.0.0.1:8787/api/control/1/media/current
/// -H 'Content-Type: application/json' -H 'Authorization: Bearer <TOKEN>'
/// ```
///
/// **Response:**
///
/// ```JSON
///     {
///       "media": {
///         "ad": false,
///         "duration": 154.2,
///         "out": 154.2,
///         "in": 0.0,
///         "source": "/opt/tv-media/clip.mp4"
///       },
///       "index": 39,
///       "ingest": false,
///       "ingest_listener_id": null,
///       "ingest_listener_name": null,
///       "ingest_listener_backend": null,
///       "mode": "playlist",
///       "played": 67.808
///     }
/// ```
pub async fn media_current(
    State(state): State<AppState>,
    Path(id): Path<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
) -> Result<Json<serde_json::Map<String, serde_json::Value>>, ServiceError> {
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

    let media_map = get_data_map(&manager).await;

    Ok(Json(media_map))
}

/// #### ffplayout Process Control
///
/// Control ffplayout process, like:
/// - start
/// - stop
/// - restart
/// - status
///
/// ```BASH
/// curl -X POST http://127.0.0.1:8787/api/control/1/process
/// -H 'Content-Type: application/json' -H 'Authorization: Bearer <TOKEN>'
/// -d '{"command": "start"}'
/// ```
pub async fn process_control(
    State(state): State<AppState>,
    Path(id): Path<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
    Json(proc): Json<Process>,
) -> Result<Json<&'static str>, ServiceError> {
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

    manager.list_init.store(true, Ordering::SeqCst);

    // The guard clears the busy flag on every exit, including a failed step
    // and a request that is cancelled because the client disconnected.
    // Otherwise the channel would stay stuck reporting
    // "A command is already being processed".
    let _processing = acquire_process_command(&manager)?;

    run_process_command(&manager, proc.command).await
}

pub(super) fn acquire_process_command(
    manager: &ChannelManager,
) -> Result<ProcessingGuard, ServiceError> {
    ProcessingGuard::acquire(&manager.is_processing).ok_or_else(|| {
        ServiceError::Conflict("A command is already being processed, please wait".to_string())
    })
}

async fn run_process_command(
    manager: &ChannelManager,
    command: ProcessCtl,
) -> Result<Json<&'static str>, ServiceError> {
    match command {
        ProcessCtl::Status => {
            if manager.is_alive.load(Ordering::SeqCst) {
                Ok(Json("active"))
            } else {
                Ok(Json("not running"))
            }
        }
        ProcessCtl::Start => {
            if !manager.is_alive.load(Ordering::SeqCst) {
                manager.channel.lock().await.active = true;
                manager.start().await?;
            }
            Ok(Json("Success"))
        }
        ProcessCtl::Stop => {
            manager.channel.lock().await.active = false;
            manager.stop_all(true).await;
            manager.stop_supervisor().await;
            Ok(Json("Success"))
        }
        ProcessCtl::Restart => {
            restart_channel(manager).await?;
            Ok(Json("Success"))
        }
    }
}

pub(super) async fn restart_channel(manager: &ChannelManager) -> Result<(), ServiceError> {
    manager.list_init.store(true, Ordering::SeqCst);
    manager.channel.lock().await.active = false;
    manager.stop_all(false).await;
    manager.stop_supervisor().await;

    tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

    manager.channel.lock().await.active = true;
    manager.start().await
}
