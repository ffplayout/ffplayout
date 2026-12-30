use std::{
    collections::HashSet,
    env, io,
    path::{self, PathBuf},
};

use axum::{
    Extension, Json,
    extract::{Multipart, Path, Query, State},
    http::{HeaderMap, StatusCode, header::AUTHORIZATION},
    response::Response,
};
use log::warn;
use protect_axum::authorities::AuthDetails;
use real::RealIp;
use serde::Deserialize;
use tokio::fs;
use uuid::Uuid;

use crate::{
    api::{
        auth::decode_jwt,
        file_access::{FileAccessData, FileAccessResponse, check_file_access, prune_file_access},
        routes::{AuthUser, FileObj, ImportObj, ensure_any_authority, stream_file},
        state::AppState,
    },
    db::{handles, models::Role},
    file::{
        MoveObject, PathObject, UploadStatus, UploadStatusQuery, ensure_path_within_root,
        norm_abs_path,
        selection::{BrowseRequest, Listing, SelectionMediaInfo, SelectionMediaRequest},
    },
    player::utils::import::import_file,
    utils::{
        errors::ServiceError,
        host_config::{Permissions, Uploads, playlist_io_error, require},
        playlist::playlist_path,
    },
};

async fn protected_playlist_paths(
    state: &AppState,
    permissions: Permissions,
) -> Result<Vec<PathBuf>, ServiceError> {
    if permissions.playlists.unrestricted() {
        return Ok(Vec::new());
    }

    let channels = handles::select_related_channels(&state.pool, None).await?;
    let mut protected: HashSet<_> = channels
        .into_iter()
        .filter(|channel| permissions.playlists.protects_path(&channel.playlists))
        .map(|channel| PathBuf::from(channel.playlists))
        .collect();
    let managers = state.controller.read().await.managers.clone();

    for manager in managers {
        // Keep both the current settings and the settings of an active
        // playout protected, including paths supplied by CLI overrides.
        let config = manager.config.read().await;
        let running = manager.running_config();

        for path in std::iter::once(&config.channel.playlists)
            .chain(running.as_ref().map(|config| &config.channel.playlists))
        {
            if permissions.playlists.protects_path(&path.to_string_lossy()) {
                protected.insert(path.clone());
            }
        }
    }

    Ok(protected.into_iter().collect())
}

pub async fn get_permissions(
    _user: AuthUser,
    Extension(permissions): Extension<Permissions>,
) -> Json<crate::utils::host_config::Permissions> {
    Json(permissions)
}

#[derive(Debug, Deserialize)]
pub struct FileQuery {
    #[serde(default)]
    access: Option<String>,
    #[serde(default)]
    storage_relative: bool,
}

#[derive(Debug, Deserialize)]
pub struct FileAccessRequest {
    filename: String,
    #[serde(default)]
    storage_relative: bool,
}

fn file_access_path(
    root: &path::Path,
    filename: &str,
    storage_relative: bool,
) -> Result<PathBuf, ServiceError> {
    if !storage_relative {
        return norm_abs_path(root, filename).map(|(path, _, _)| path);
    }

    let relative = path::Path::new(filename);

    if filename.is_empty()
        || filename.contains(['\\', '\0'])
        || relative
            .components()
            .any(|component| !matches!(component, path::Component::Normal(_)))
    {
        return Err(ServiceError::Forbidden(
            "Expected a storage-relative path".into(),
        ));
    }

    let path = root.join(relative);
    ensure_path_within_root(root, &path)?;

    Ok(path)
}

/// ### File Operations
///
/// **Get File/Folder List**
///
/// ```BASH
/// curl -X POST http://127.0.0.1:8787/api/file/1/browse -H 'Content-Type: application/json'
/// -d '{ "source": "/" }' -H 'Authorization: Bearer <TOKEN>'
/// ```
pub async fn file_browser(
    State(state): State<AppState>,
    Path(id): Path<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
    Json(data): Json<PathObject>,
) -> Result<Json<PathObject>, ServiceError> {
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

    match manager.storage.browser(&data).await {
        Ok(obj) => Ok(Json(obj)),
        Err(e) => Err(e),
    }
}

pub async fn browse_selection(
    State(state): State<AppState>,
    Path(id): Path<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
    Json(data): Json<BrowseRequest>,
) -> Result<Json<Listing>, ServiceError> {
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

    Ok(Json(manager.storage.browse_selection(&data).await?))
}

pub async fn selection_media_info(
    State(state): State<AppState>,
    Path(id): Path<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
    Json(data): Json<SelectionMediaRequest>,
) -> Result<Json<SelectionMediaInfo>, ServiceError> {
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
    let defaults = manager.config.read().await.source.clone();
    let info = manager
        .storage
        .selection_media_info(data, &defaults)
        .await?;

    Ok(Json(info))
}

/// **Create Folder**
///
/// ```BASH
/// curl -X POST http://127.0.0.1:8787/api/file/1/create-folder -H 'Content-Type: application/json'
/// -d '{"source": "<FOLDER PATH>"}' -H 'Authorization: Bearer <TOKEN>'
/// ```
pub async fn add_dir(
    Extension(permissions): Extension<Permissions>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
    Json(data): Json<PathObject>,
) -> Result<StatusCode, ServiceError> {
    ensure_any_authority(
        &details,
        &[&Role::GlobalAdmin, &Role::ChannelAdmin, &Role::User],
    )?;
    user.ensure_channel_or_admin(id)?;
    require(permissions.media.create_directory, "Creating media folders")?;

    let protected = protected_playlist_paths(&state, permissions).await?;

    let manager = {
        let guard = state.controller.read().await;
        guard.get(id)
    }
    .ok_or_else(|| ServiceError::BadRequest(format!("Channel {id} not found!")))?;

    manager.storage.mkdir(&data, &protected).await?;

    Ok(StatusCode::OK)
}

/// **Rename File/Folder**
///
/// ```BASH
/// curl -X POST http://127.0.0.1:8787/api/file/1/rename -H 'Content-Type: application/json'
/// -d '{"source": "<SOURCE>", "target": "<TARGET>"}' -H 'Authorization: Bearer <TOKEN>'
/// ```
pub async fn move_rename(
    Extension(permissions): Extension<Permissions>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
    Json(data): Json<MoveObject>,
) -> Result<Json<MoveObject>, ServiceError> {
    ensure_any_authority(
        &details,
        &[&Role::GlobalAdmin, &Role::ChannelAdmin, &Role::User],
    )?;
    user.ensure_channel_or_admin(id)?;
    require(permissions.media.r#move, "Moving media")?;

    let protected = protected_playlist_paths(&state, permissions).await?;

    let manager = {
        let guard = state.controller.read().await;
        guard.get(id)
    }
    .ok_or_else(|| ServiceError::BadRequest(format!("Channel {id} not found!")))?;

    let (moved, catalog_update) = manager.storage.rename(&data, &protected, async |source, target| {
        handles::media_catalog::prepare_catalog_move(&state.pool, id, source, target)
            .await
            .map_err(|error| {
                warn!("Could not prepare catalog update for a media move in channel {id}: {error:#}");
                ServiceError::Conflict("Could not update the catalog for this move".into())
            })
    }).await?;

    if let Some(update) = catalog_update {
        update.commit().await.map_err(|error| {
            warn!("Media moved in channel {id} but the catalog commit failed: {error}");
            ServiceError::Conflict("Media moved, but the catalog update could not be saved".into())
        })?;
    }

    Ok(Json(moved))
}

/// **Remove File/Folder**
///
/// ```BASH
/// curl -X POST http://127.0.0.1:8787/api/file/1/remove -H 'Content-Type: application/json'
/// -d '{"source": "<SOURCE>"}' -H 'Authorization: Bearer <TOKEN>'
/// ```
pub async fn remove(
    Extension(permissions): Extension<Permissions>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
    Json(data): Json<PathObject>,
) -> Result<StatusCode, ServiceError> {
    ensure_any_authority(
        &details,
        &[&Role::GlobalAdmin, &Role::ChannelAdmin, &Role::User],
    )?;
    user.ensure_channel_or_admin(id)?;
    require(permissions.media.delete, "Deleting media")?;

    let protected = protected_playlist_paths(&state, permissions).await?;

    let manager = {
        let guard = state.controller.read().await;
        guard.get(id)
    }
    .ok_or_else(|| ServiceError::BadRequest(format!("Channel {id} not found!")))?;

    let recursive = data.recursive;

    match manager
        .storage
        .remove(&data.source, recursive, &protected)
        .await
    {
        Ok(_) => Ok(StatusCode::OK),
        Err(e) => Err(e),
    }
}

/// **Upload File**
///
/// ```BASH
/// curl -X PUT 'http://127.0.0.1:8787/api/file/1/upload?path=folder' \
/// -H 'Authorization: Bearer <TOKEN>' -F 'fileName=file.mp4' -F 'start=0' \
/// -F 'end=1024' -F 'size=1024' -F 'batch_id=<ID>' \
/// -F 'chunk=@chunk.bin;type=application/octet-stream'
/// ```
pub async fn upload_status(
    Extension(permissions): Extension<Permissions>,
    Extension(uploads): Extension<Uploads>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
    Query(query): Query<UploadStatusQuery>,
) -> Result<Json<UploadStatus>, ServiceError> {
    ensure_any_authority(
        &details,
        &[&Role::GlobalAdmin, &Role::ChannelAdmin, &Role::User],
    )?;
    user.ensure_channel_or_admin(id)?;
    require(permissions.media.upload, "Uploading media")?;

    let protected = protected_playlist_paths(&state, permissions).await?;

    let manager = {
        let guard = state.controller.read().await;
        guard.get(id)
    }
    .ok_or_else(|| ServiceError::BadRequest(format!("Channel {id} not found!")))?;

    Ok(Json(
        manager
            .storage
            .upload_status(&query, user.id, &protected, uploads.max_file_size_bytes())
            .await?,
    ))
}

pub async fn upload_file(
    (Extension(permissions), Extension(uploads)): (Extension<Permissions>, Extension<Uploads>),
    State(state): State<AppState>,
    Path(id): Path<i32>,
    Query(obj): Query<FileObj>,
    user: AuthUser,
    details: AuthDetails<Role>,
    payload: Multipart,
) -> Result<StatusCode, ServiceError> {
    ensure_any_authority(
        &details,
        &[&Role::GlobalAdmin, &Role::ChannelAdmin, &Role::User],
    )?;
    user.ensure_channel_or_admin(id)?;
    require(permissions.media.upload, "Uploading media")?;

    let protected = protected_playlist_paths(&state, permissions).await?;

    let manager = {
        let guard = state.controller.read().await;
        guard.get(id)
    }
    .ok_or_else(|| ServiceError::BadRequest(format!("Channel {id} not found!")))?;

    manager
        .storage
        .upload(
            payload,
            &obj.path,
            user.id,
            &protected,
            uploads.max_file_size_bytes(),
        )
        .await?;

    Ok(StatusCode::OK)
}

pub async fn create_file_access_token(
    real_ip: RealIp,
    State(state): State<AppState>,
    Path(id): Path<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
    Json(request): Json<FileAccessRequest>,
) -> Result<Json<FileAccessResponse>, ServiceError> {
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

    let config = manager.config.read().await;
    let storage = config.channel.storage.clone();
    let path = file_access_path(&storage, &request.filename, request.storage_relative)?;
    drop(config);

    let metadata = match fs::metadata(&path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(ServiceError::NotFound("File not found".to_string()));
        }
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file() {
        return Err(ServiceError::NotFound("File not found".to_string()));
    }

    let access_data = FileAccessData::new(real_ip.ip().to_string(), user.id, id, &path);
    let response = FileAccessResponse::from(&access_data);
    let mut tokens = state.file_access.tokens.lock().await;
    prune_file_access(&mut tokens);
    tokens.insert(access_data);

    Ok(Json(response))
}

/// **Get File**
///
/// Can be used for preview video files
///
/// ```BASH
/// curl -X GET http://127.0.0.1:8787/file/1/path/to/file.mp4
/// ```
pub async fn get_file(
    real_ip: RealIp,
    State(state): State<AppState>,
    Path((id, filename)): Path<(i32, String)>,
    Query(query): Query<FileQuery>,
    headers: HeaderMap,
) -> Result<Response, ServiceError> {
    let manager = {
        let guard = state.controller.read().await;
        guard.get(id)
    }
    .ok_or_else(|| ServiceError::BadRequest(format!("Channel {id} not found!")))?;

    let config = manager.config.read().await;
    let storage = config.channel.storage.clone();
    let path = file_access_path(&storage, &filename, query.storage_relative)?;
    drop(config);

    if let Some(token) = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
    {
        let claims = decode_jwt(&state.pool, token).await?;
        let auth = AuthUser {
            id: claims.id,
            channels: claims.channels,
            role: claims.role,
        };
        auth.ensure_channel_or_admin(id)?;
    } else if let Some(access) = query.access.as_deref() {
        let mut tokens = state.file_access.tokens.lock().await;
        check_file_access(&mut tokens, access, &real_ip.ip().to_string(), id, &path)?;
    } else {
        return Err(ServiceError::Unauthorized("Missing token".to_string()));
    }

    stream_file(&path, &headers).await
}

/// **Import playlist**
///
/// Import a text/M3U list or, for database channels, a portable JSON playlist.
///
/// ```BASH
/// curl -X PUT http://127.0.0.1:8787/api/file/1/import -H 'Authorization: Bearer <TOKEN>'
/// -F "file=@list.m3u"
/// ```
pub async fn import_playlist(
    Extension(permissions): Extension<Permissions>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
    Query(obj): Query<ImportObj>,
    user: AuthUser,
    details: AuthDetails<Role>,
    mut payload: Multipart,
) -> Result<Json<String>, ServiceError> {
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

    let channel_name = manager.channel.lock().await.name.clone();
    let config = manager.config.read().await.clone();
    if config.playlist.database {
        use crate::db::handles::playlists;
        use crate::player::utils::{JsonPlaylist, import::read_playlist_lines};

        let existing = playlists::load(&manager.db_pool, id, &obj.date).await?;
        permissions
            .playlists
            .check_write(existing.is_some())
            .map_err(playlist_io_error)?;
        let Some(field) = payload.next_field().await? else {
            return Err(ServiceError::BadRequest("No file provided".into()));
        };
        let is_json = field
            .file_name()
            .and_then(|name| path::Path::new(name).extension())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
        let bytes = field.bytes().await?;
        let schedule = existing.unwrap_or_else(|| playlists::Schedule {
            date: obj.date.clone(),
            ..Default::default()
        });
        let program = if is_json {
            serde_json::from_slice::<JsonPlaylist>(&bytes)
                .map_err(|error| ServiceError::BadRequest(error.to_string()))?
                .program
        } else {
            read_playlist_lines(bytes.as_ref())
                .await
                .map_err(playlist_io_error)?
        };

        playlists::import(
            &manager.db_pool,
            &config,
            schedule,
            permissions.playlists,
            program,
        )
        .await?;

        return Ok(Json(format!("Import playlist for {} success!", obj.date)));
    }

    let playlist_file = playlist_path(&config, &obj.date)?;
    permissions
        .playlists
        .check_write(fs::try_exists(&playlist_file).await?)
        .map_err(playlist_io_error)?;

    let path = env::temp_dir().join(format!("ffplayout-import-{}.tmp", Uuid::new_v4()));

    let Some(field) = payload.next_field().await? else {
        return Err(ServiceError::BadRequest("No file provided".into()));
    };

    let bytes = field.bytes().await?;

    fs::write(&path, &bytes).await?;

    let response = import_file(
        &playlist_file,
        &obj.date,
        Some(channel_name),
        &path,
        permissions.playlists,
    )
    .await;

    if let Err(e) = fs::remove_file(&path).await {
        warn!("Remove import file {path:?} failed: {e}");
    }

    let response = response.map_err(playlist_io_error)?;

    Ok(Json(response))
}
