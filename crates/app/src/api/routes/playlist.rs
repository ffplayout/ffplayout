use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    response::{IntoResponse, Response},
};
use protect_axum::authorities::AuthDetails;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    api::{
        routes::{AuthUser, DateObj, PathsObj, ensure_any_authority},
        state::AppState,
    },
    db::{handles::playlists, models::Role, storage::Pool},
    file::norm_abs_path,
    player::utils::{JsonPlaylist, Media},
    utils::{
        config::PlayoutConfig,
        errors::ServiceError,
        host_config::{Permissions, require},
        playlist::{
            active_infinite_playlist, delete_playlist, generate_playlist, infinite_broadcast_date,
            infinite_loop_start, loaded_playlist_date, playlist_path, read_playlist,
            write_playlist,
        },
    },
};

#[derive(Serialize)]
pub struct PlaylistResponse {
    exists: bool,
    channel: String,
    date: String,
    program: Vec<FilePlaylistClip>,
    #[serde(skip_serializing_if = "Option::is_none")]
    loop_start: Option<i64>,
}

#[derive(Serialize)]
struct FilePlaylistClip {
    #[serde(flatten)]
    clip: Media,
    #[serde(skip_serializing_if = "Option::is_none")]
    media_name: Option<String>,
}

impl PlaylistResponse {
    fn missing(date: String) -> Self {
        Self {
            exists: false,
            channel: String::new(),
            date,
            program: Vec::new(),
            loop_start: None,
        }
    }

    async fn from_file(
        pool: &Pool,
        config: &PlayoutConfig,
        playlist: JsonPlaylist,
        loop_start: Option<i64>,
        portable: bool,
    ) -> Result<Self, ServiceError> {
        let names = if portable {
            Default::default()
        } else {
            playlists::catalog_names_for_paths(
                pool,
                config.general.channel_id,
                &config.storage.path,
                playlist.program.iter(),
            )
            .await?
        };

        Ok(Self {
            exists: true,
            channel: playlist.channel,
            date: playlist.date,
            program: playlist
                .program
                .into_iter()
                .map(|clip| {
                    let media_name = names.get(&clip.source).cloned();

                    FilePlaylistClip { clip, media_name }
                })
                .collect(),
            loop_start,
        })
    }
}

/// #### ffplayout Playlist Operations
///
/// **Get playlist**
///
/// ```BASH
/// curl -X GET http://127.0.0.1:8787/api/playlist/1?date=2022-06-20
/// -H 'Content-Type: application/json' -H 'Authorization: Bearer <TOKEN>'
/// ```
pub async fn get_playlist(
    State(state): State<AppState>,
    Path(id): Path<i32>,
    Query(obj): Query<DateObj>,
    user: AuthUser,
    details: AuthDetails<Role>,
) -> Result<Response, ServiceError> {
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

    if config.playlist.database {
        let active = obj.active && config.playlist.infinit;
        let date = if active {
            let today = infinite_broadcast_date(&config);
            playlists::active_date(&manager.db_pool, id, &today)
                .await?
                .unwrap_or(today)
        } else {
            obj.date
        };

        if let Some(schedule) = playlists::load(&manager.db_pool, id, &date).await? {
            if obj.portable {
                return Ok(Json(JsonPlaylist::from(schedule)).into_response());
            }

            let mut schedule =
                playlists::check_unlinked_paths(schedule, config.storage.path.clone()).await?;
            playlists::populate_unlinked_names(
                &manager.db_pool,
                id,
                &config.storage.path,
                &mut schedule,
            )
            .await?;
            let loop_start = if active {
                infinite_loop_start(&config, &date).map(jiff::Timestamp::as_millisecond)
            } else {
                None
            };
            #[derive(Serialize)]
            struct StoredResponse {
                exists: bool,
                #[serde(skip_serializing_if = "Option::is_none")]
                loop_start: Option<i64>,
                #[serde(flatten)]
                schedule: playlists::Schedule,
            }

            return Ok(Json(StoredResponse {
                exists: true,
                loop_start,
                schedule,
            })
            .into_response());
        }

        return Ok(Json(PlaylistResponse::missing(date)).into_response());
    }

    if obj.active && config.playlist.infinit {
        let today = infinite_broadcast_date(&config);
        let Some((date, _)) = active_infinite_playlist(&config, &today).await else {
            return Ok(Json(PlaylistResponse::missing(today)).into_response());
        };
        let mut playlist = read_playlist(&config, date.clone()).await?;

        playlist.date = loaded_playlist_date(
            &config,
            &playlist.date,
            &date,
            config.channel.playlists.is_dir(),
        )
        .to_owned();

        let loop_start =
            infinite_loop_start(&config, &playlist.date).map(jiff::Timestamp::as_millisecond);

        let response = PlaylistResponse::from_file(
            &manager.db_pool,
            &config,
            playlist,
            loop_start,
            obj.portable,
        )
        .await?;

        return Ok(Json(response).into_response());
    }

    let playlist = read_playlist(&config, obj.date).await?;
    let response =
        PlaylistResponse::from_file(&manager.db_pool, &config, playlist, None, obj.portable)
            .await?;

    Ok(Json(response).into_response())
}

/// **Save playlist**
///
/// ```BASH
/// curl -X POST http://127.0.0.1:8787/api/playlist/1
/// -H 'Content-Type: application/json' -H 'Authorization: Bearer <TOKEN>'
/// --data "{<JSON playlist data>}"
/// ```
pub async fn save_playlist(
    Extension(permissions): Extension<Permissions>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
    Json(data): Json<Value>,
) -> Result<Json<Value>, ServiceError> {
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

    if config.playlist.database {
        let schedule: playlists::Schedule = serde_json::from_value(data)
            .map_err(|error| ServiceError::BadRequest(error.to_string()))?;
        let revision =
            playlists::save(&manager.db_pool, &config, schedule, permissions.playlists).await?;

        return Ok(Json(json!({ "revision": revision })));
    }

    let data: JsonPlaylist = serde_json::from_value(data)
        .map_err(|error| ServiceError::BadRequest(error.to_string()))?;

    if config.processing.stream_copy
        && let Some(index) = data
            .program
            .iter()
            .position(|clip| clip.graphics.is_some() || !clip.audio.is_empty())
    {
        return Err(ServiceError::BadRequest(format!(
            "stream copy cannot use graphics or external audio on playlist item {}",
            index + 1
        )));
    }

    match write_playlist(&config, data, permissions.playlists).await {
        Ok(res) => Ok(Json(json!(res))),
        Err(e) => Err(e),
    }
}

/// **Generate Playlist**
///
/// A new playlist will be generated and response.
///
/// ```BASH
/// curl -X POST http://127.0.0.1:8787/api/playlist/1/generate/2022-06-20
/// -H 'Content-Type: application/json' -H 'Authorization: Bearer <TOKEN>'
/// --data '{ "paths": [<list of paths>], "shuffle": true }' # <- data is optional
/// ```
///
/// Or with template:
/// ```BASH
/// curl -X POST http://127.0.0.1:8787/api/playlist/1/generate/2023-00-05
/// -H 'Content-Type: application/json' -H 'Authorization: Bearer <TOKEN>'
/// --data '{"template": {"sources": [\
///            {"start": "00:00:00", "duration": "10:00:00", "shuffle": true, "paths": ["path/1", "path/2"]}, \
///            {"start": "10:00:00", "duration": "14:00:00", "shuffle": false, "paths": ["path/3", "path/4"]}]}}'
/// ```
pub async fn gen_playlist(
    Extension(permissions): Extension<Permissions>,
    State(state): State<AppState>,
    Path((id, date)): Path<(i32, String)>,
    user: AuthUser,
    details: AuthDetails<Role>,
    Json(obj): Json<PathsObj>,
) -> Result<Json<JsonPlaylist>, ServiceError> {
    ensure_any_authority(
        &details,
        &[&Role::GlobalAdmin, &Role::ChannelAdmin, &Role::User],
    )?;
    user.ensure_channel_or_admin(id)?;
    require(permissions.playlists.write, "Generating playlists")?;

    let manager = {
        let guard = state.controller.read().await;
        guard.get(id)
    }
    .ok_or_else(|| ServiceError::BadRequest(format!("Channel {id} not found!")))?;

    {
        let config = manager.config.read().await;
        if config.playlist.database {
            playlists::validate_date(&date)?;
        } else {
            playlist_path(&config, &date)?;
        }
    }

    let shuffle = obj.template.is_none().then_some(obj.shuffle);

    {
        let mut config = manager.config.write().await;

        config.general.generate = Some(vec![date.clone()]);

        if let Some(paths) = &obj.paths {
            let mut path_list = Vec::with_capacity(paths.len());
            let storage_root = config.channel.storage.clone();

            for path in paths {
                let (p, _, _) = norm_abs_path(&storage_root, path)?;
                path_list.push(p);
            }

            config.storage.paths = path_list;
        } else {
            config.storage.paths.clear();
        }

        config.general.template = obj.template.clone();
    }

    match generate_playlist(manager, shuffle, permissions.playlists).await {
        Ok(playlist) => Ok(Json(playlist)),
        Err(e) => Err(e),
    }
}

/// **Delete Playlist**
///
/// ```BASH
/// curl -X DELETE http://127.0.0.1:8787/api/playlist/1/2022-06-20
/// -H 'Content-Type: application/json' -H 'Authorization: Bearer <TOKEN>'
/// ```
#[derive(Deserialize)]
pub struct PlaylistRevision {
    revision: Option<String>,
}

pub async fn del_playlist(
    Extension(permissions): Extension<Permissions>,
    State(state): State<AppState>,
    Path((id, date)): Path<(i32, String)>,
    Query(query): Query<PlaylistRevision>,
    user: AuthUser,
    details: AuthDetails<Role>,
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

    let config = manager.config.read().await.clone();

    if config.playlist.database {
        playlists::delete(
            &manager.db_pool,
            id,
            &date,
            query.revision.as_deref(),
            permissions.playlists,
        )
        .await?;

        return Ok(Json(format!("Delete playlist from {date} success!")));
    }

    match delete_playlist(&config, &date, permissions.playlists).await {
        Ok(m) => Ok(Json(m)),
        Err(e) => Err(e),
    }
}
