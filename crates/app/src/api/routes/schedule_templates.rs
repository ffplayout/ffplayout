use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use crate::{
    api::{routes::AuthUser, state::AppState},
    db::{handles::schedule_templates, models::schedule_templates::WeeklyTemplate},
    utils::{
        config::ProcessMode,
        errors::ServiceError,
        host_config::{Permissions, require},
        schedule_templates::{TemplatePreview, TemplatePreviewRequest, preview, recent_media},
    },
};

pub(crate) async fn weekly_templates(
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    user: AuthUser,
) -> Result<Json<Vec<WeeklyTemplate>>, ServiceError> {
    user.ensure_channel_or_admin(channel)?;

    Ok(Json(schedule_templates::list(&state.pool, channel).await?))
}

pub(crate) async fn save_weekly_template(
    Extension(permissions): Extension<Permissions>,
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    user: AuthUser,
    Json(template): Json<WeeklyTemplate>,
) -> Result<Json<WeeklyTemplate>, ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    let allowed = if template.id == 0 {
        permissions.playlists.write
    } else {
        permissions.playlists.update
    };
    require(allowed, "Saving schedule templates")?;

    Ok(Json(
        schedule_templates::save(&state.pool, channel, template).await?,
    ))
}

#[derive(Deserialize)]
pub(crate) struct TemplateRevision {
    revision: String,
}

pub(crate) async fn delete_weekly_template(
    Extension(permissions): Extension<Permissions>,
    State(state): State<AppState>,
    Path((channel, template)): Path<(i32, i64)>,
    Query(query): Query<TemplateRevision>,
    user: AuthUser,
) -> Result<StatusCode, ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    require(permissions.playlists.delete, "Deleting schedule templates")?;
    schedule_templates::delete(&state.pool, channel, template, &query.revision).await?;

    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn preview_weekly_template(
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    user: AuthUser,
    Json(request): Json<TemplatePreviewRequest>,
) -> Result<Json<TemplatePreview>, ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    let manager = state
        .controller
        .read()
        .await
        .get(channel)
        .ok_or_else(|| ServiceError::NotFound("Unknown channel".into()))?;
    let config = manager.config.read().await.clone();

    if config.processing.mode != ProcessMode::Playlist || config.playlist.infinit {
        return Err(ServiceError::BadRequest(
            "Weekly templates require dated playlists".into(),
        ));
    }

    Ok(Json(preview(&state.pool, &config, request).await?))
}

#[derive(Deserialize)]
pub(crate) struct RepeatWindow {
    date: String,
    days: u16,
    #[serde(default)]
    with_episodes: bool,
}

pub(crate) async fn schedule_recent_media(
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    Query(query): Query<RepeatWindow>,
    user: AuthUser,
) -> Result<Response, ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    crate::db::handles::playlists::validate_date(&query.date)?;
    let manager = state
        .controller
        .read()
        .await
        .get(channel)
        .ok_or_else(|| ServiceError::NotFound("Unknown channel".into()))?;
    let config = manager.config.read().await.clone();

    let recent = recent_media(&state.pool, &config, query.date.parse()?, query.days).await?;
    Ok(if query.with_episodes {
        Json(recent).into_response()
    } else {
        Json(recent.ids).into_response()
    })
}
