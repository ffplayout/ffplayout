use std::{convert::Infallible, time::Duration};

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    response::{
        IntoResponse, Sse,
        sse::{Event, KeepAlive},
    },
};
use futures_util::stream;
use protect_axum::authorities::AuthDetails;
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    api::{
        routes::{AuthUser, ensure_any_authority},
        state::AppState,
    },
    db::models::Role,
    file::{catalog_import::ImportRequest, norm_abs_path},
    utils::{
        errors::ServiceError,
        host_config::{Permissions, require},
    },
};

#[derive(Deserialize)]
pub struct Source {
    source: String,
    #[serde(default)]
    random_thumbnail: bool,
    #[serde(default)]
    force: bool,
    #[serde(default)]
    regenerate_previews: bool,
}

pub async fn start_catalog_import(
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
    Extension(permissions): Extension<Permissions>,
    Json(source): Json<Source>,
) -> Result<Json<String>, ServiceError> {
    ensure_any_authority(&details, &[&Role::GlobalAdmin, &Role::ChannelAdmin])?;
    user.ensure_channel_or_admin(channel)?;
    require(
        permissions.media.create_directory,
        "Creating media previews",
    )?;
    let manager = state
        .controller
        .read()
        .await
        .get(channel)
        .ok_or_else(|| ServiceError::BadRequest("Unknown channel".into()))?;
    let root = tokio::fs::canonicalize(manager.storage.root.read().await.clone()).await?;
    let (path, _, _) = norm_abs_path(&root, &source.source)?;
    let path = tokio::fs::canonicalize(path).await?;
    if !path.starts_with(&root) {
        return Err(ServiceError::Forbidden("Access denied".into()));
    }

    if (source.random_thumbnail || source.regenerate_previews) && !path.is_file() {
        return Err(ServiceError::BadRequest(
            "A thumbnail requires one video file".into(),
        ));
    }

    if source.random_thumbnail && source.regenerate_previews {
        return Err(ServiceError::BadRequest(
            "Choose one preview operation".into(),
        ));
    }

    let id = state.catalog_imports.start(ImportRequest {
        pool: state.pool,
        root,
        path,
        playlists: Some(manager.config.read().await.channel.playlists.clone()),
        playlist_references: tokio::sync::OnceCell::new(),
        extensions: manager.storage.extensions.read().await.clone(),
        channel,
        user: user.id,
        random_thumbnail: source.random_thumbnail,
        force: source.force,
        regenerate_previews: source.regenerate_previews,
    })?;
    Ok(Json(id.to_string()))
}

pub async fn latest_catalog_import(
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
) -> Result<Json<Option<String>>, ServiceError> {
    ensure_any_authority(&details, &[&Role::GlobalAdmin, &Role::ChannelAdmin])?;
    user.ensure_channel_or_admin(channel)?;

    Ok(Json(
        state
            .catalog_imports
            .latest(channel, user.id)
            .map(|id| id.to_string()),
    ))
}

pub async fn active_catalog_import(
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    user: AuthUser,
    details: AuthDetails<Role>,
) -> Result<Json<Option<crate::file::catalog_import::ImportResume>>, ServiceError> {
    ensure_any_authority(&details, &[&Role::GlobalAdmin, &Role::ChannelAdmin])?;
    user.ensure_channel_or_admin(channel)?;

    Ok(Json(state.catalog_imports.active(channel, user.id)))
}

#[derive(Deserialize)]
pub struct Cursor {
    #[serde(default)]
    after: usize,
}

pub async fn catalog_import_events(
    State(state): State<AppState>,
    Path((channel, id)): Path<(i32, String)>,
    Query(cursor): Query<Cursor>,
    user: AuthUser,
    details: AuthDetails<Role>,
) -> Result<impl IntoResponse, ServiceError> {
    ensure_any_authority(&details, &[&Role::GlobalAdmin, &Role::ChannelAdmin])?;
    user.ensure_channel_or_admin(channel)?;
    let job = import_job(&state, channel, &id, &user)?;

    let revision = job.subscribe();
    let events = stream::unfold(
        (job, revision, cursor.after, false),
        |(job, mut revision, index, done)| async move {
            if done {
                return None;
            }
            loop {
                revision.borrow_and_update();
                if let Some(record) = job.event(index) {
                    let event = Event::default()
                        .id((index + 1).to_string())
                        .json_data(&record)
                        .expect("serializable media import event");
                    return Some((
                        Ok::<_, Infallible>(event),
                        (job, revision, index + 1, record.status == "finished"),
                    ));
                }
                if job.finished() {
                    job.event(index)?;
                    continue;
                }
                if revision.changed().await.is_err() {
                    return None;
                }
            }
        },
    );
    Ok(Sse::new(events).keep_alive(KeepAlive::new().interval(Duration::from_secs(10))))
}

pub async fn cancel_catalog_import(
    State(state): State<AppState>,
    Path((channel, id)): Path<(i32, String)>,
    user: AuthUser,
    details: AuthDetails<Role>,
) -> Result<axum::http::StatusCode, ServiceError> {
    ensure_any_authority(&details, &[&Role::GlobalAdmin, &Role::ChannelAdmin])?;
    user.ensure_channel_or_admin(channel)?;
    import_job(&state, channel, &id, &user)?.cancel();

    Ok(axum::http::StatusCode::ACCEPTED)
}

fn import_job(
    state: &AppState,
    channel: i32,
    id: &str,
    user: &AuthUser,
) -> Result<std::sync::Arc<crate::file::catalog_import::ImportJob>, ServiceError> {
    let job = Uuid::parse_str(id)
        .ok()
        .and_then(|id| state.catalog_imports.get(id))
        .filter(|job| job.channel == channel)
        .ok_or_else(|| ServiceError::BadRequest("Unknown media import".into()))?;
    user.ensure_self_or_admin(job.user)?;

    Ok(job)
}
