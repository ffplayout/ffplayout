use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::{Deserialize, Serialize};

use crate::{
    api::{routes::AuthUser, state::AppState},
    db::{
        handles::media_catalog,
        models::media_catalog::{
            MediaAttributeType, MediaAttributes, MediaEntry, MediaFieldDetail, MediaFileDetail,
            MediaFileSummary, MediaTypeField,
        },
    },
    file::catalog_import::remove_catalog_file,
    utils::errors::ServiceError,
};

const PAGE_SIZE: i64 = 50;

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct CatalogPage {
    offset: i64,
    search: String,
    edit: bool,
}

impl CatalogPage {
    fn offset(&self) -> Result<i64, ServiceError> {
        (0..=i64::MAX - PAGE_SIZE)
            .contains(&self.offset)
            .then_some(self.offset)
            .ok_or_else(|| ServiceError::BadRequest("Invalid catalog page offset".into()))
    }
}

#[derive(Serialize)]
pub struct Page<T> {
    items: Vec<T>,
    next_offset: Option<i64>,
    previous_offset: Option<i64>,
}

impl<T> Page<T> {
    fn new(mut items: Vec<T>, offset: i64) -> Self {
        let next_offset = (items.len() > PAGE_SIZE as usize).then_some(offset + PAGE_SIZE);
        items.truncate(PAGE_SIZE as usize);

        Self {
            items,
            next_offset,
            previous_offset: (offset > 0).then_some((offset - PAGE_SIZE).max(0)),
        }
    }
}

#[derive(Serialize)]
pub struct CatalogFilesPage {
    #[serde(flatten)]
    page: Page<MediaFileSummary>,
    total: i64,
    page_size: i64,
}

#[derive(Serialize)]
pub struct AttributeTypeDetail {
    #[serde(flatten)]
    definition: MediaAttributeType,
    fields: Vec<MediaTypeField>,
    entries: Page<MediaEntry>,
}

pub async fn catalog_files(
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    Query(page): Query<CatalogPage>,
    user: AuthUser,
) -> Result<Json<CatalogFilesPage>, ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    let offset = page.offset()?;
    let search = page.search.trim();

    if search.chars().count() > 256 {
        return Err(ServiceError::BadRequest(
            "Catalog search is too long".into(),
        ));
    }

    let (files, total) =
        media_catalog::list_files(&state.pool, channel, search, offset, PAGE_SIZE + 1).await?;

    Ok(Json(CatalogFilesPage {
        page: Page::new(files, offset),
        total,
        page_size: PAGE_SIZE,
    }))
}

pub async fn catalog_file_detail(
    State(state): State<AppState>,
    Path((channel, file)): Path<(i32, i64)>,
    user: AuthUser,
) -> Result<Json<MediaFileDetail>, ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    let detail = media_catalog::file_detail(&state.pool, channel, file)
        .await?
        .ok_or_else(|| ServiceError::NotFound("Catalog file not found".into()))?;

    Ok(Json(detail))
}

pub async fn catalog_attributes(
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    user: AuthUser,
) -> Result<Json<MediaAttributes>, ServiceError> {
    user.ensure_channel_or_admin(channel)?;

    Ok(Json(media_catalog::list_attributes(&state.pool).await?))
}

pub async fn catalog_attribute_detail(
    State(state): State<AppState>,
    Path((channel, attribute)): Path<(i32, i64)>,
    Query(page): Query<CatalogPage>,
    user: AuthUser,
) -> Result<Json<MediaFieldDetail>, ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    if page.edit {
        require_definition_admin(&user)?;
    }
    let detail = media_catalog::field_detail(&state.pool, attribute, page.edit)
        .await?
        .ok_or_else(|| ServiceError::NotFound("Media attribute not found".into()))?;

    Ok(Json(detail))
}

pub async fn catalog_attribute_type_detail(
    State(state): State<AppState>,
    Path((channel, attribute)): Path<(i32, i64)>,
    Query(page): Query<CatalogPage>,
    user: AuthUser,
) -> Result<Json<AttributeTypeDetail>, ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    if page.edit {
        require_definition_admin(&user)?;
    }
    let offset = page.offset()?;
    let (definition, fields, entries) = media_catalog::type_detail(
        &state.pool,
        attribute,
        channel,
        user.is_global_admin(),
        page.edit,
        offset,
        PAGE_SIZE + 1,
    )
    .await?
    .ok_or_else(|| ServiceError::NotFound("Media attribute type not found".into()))?;

    Ok(Json(AttributeTypeDetail {
        definition,
        fields,
        entries: Page::new(entries, offset),
    }))
}

fn require_catalog_admin(user: &AuthUser, channel: i32) -> Result<(), ServiceError> {
    user.ensure_channel_or_admin(channel)?;

    if !matches!(
        user.role,
        crate::db::models::Role::GlobalAdmin | crate::db::models::Role::ChannelAdmin
    ) {
        return Err(ServiceError::Forbidden(
            "Channel administrator required".into(),
        ));
    }

    Ok(())
}

pub async fn catalog_filename_rules(
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    user: AuthUser,
) -> Result<Json<Vec<media_catalog::FilenameRule>>, ServiceError> {
    require_catalog_admin(&user, channel)?;

    let rules = media_catalog::rules(&state.pool, channel)
        .await
        .map_err(|error| ServiceError::BadRequest(format!("{error:#}")))?;

    Ok(Json(rules))
}

pub async fn update_catalog_filename_rules(
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    user: AuthUser,
    Json(rules): Json<Vec<media_catalog::FilenameRule>>,
) -> Result<axum::http::StatusCode, ServiceError> {
    require_catalog_admin(&user, channel)?;
    media_catalog::save_rules(&state.pool, channel, &rules)
        .await
        .map_err(|error| ServiceError::BadRequest(format!("{error:#}")))?;

    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
pub struct CatalogExclusions {
    reserved: &'static [&'static str],
    folders: Vec<String>,
}

pub async fn catalog_excluded_folders(
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    user: AuthUser,
) -> Result<Json<CatalogExclusions>, ServiceError> {
    require_catalog_admin(&user, channel)?;

    Ok(Json(CatalogExclusions {
        reserved: &crate::file::catalog_import::PREVIEW_DIRS,
        folders: media_catalog::excluded_folders(&state.pool, channel).await?,
    }))
}

pub async fn update_catalog_excluded_folders(
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    user: AuthUser,
    Json(folders): Json<Vec<String>>,
) -> Result<axum::http::StatusCode, ServiceError> {
    require_catalog_admin(&user, channel)?;
    media_catalog::save_excluded_folders(&state.pool, channel, folders)
        .await
        .map_err(|error| ServiceError::BadRequest(format!("{error:#}")))?;

    Ok(axum::http::StatusCode::NO_CONTENT)
}

fn require_definition_admin(user: &AuthUser) -> Result<(), ServiceError> {
    if !user.is_global_admin() {
        return Err(ServiceError::Forbidden(
            "Global administrator required".into(),
        ));
    }

    Ok(())
}

pub async fn create_catalog_attribute(
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    user: AuthUser,
    Json(field): Json<media_catalog::NewMediaField>,
) -> Result<(axum::http::StatusCode, Json<i64>), ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    require_definition_admin(&user)?;
    let id = media_catalog::create_field(&state.pool, field)
        .await
        .map_err(|error| ServiceError::BadRequest(format!("{error:#}")))?;

    Ok((axum::http::StatusCode::CREATED, Json(id)))
}

pub async fn create_catalog_attribute_type(
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    user: AuthUser,
    Json(definition): Json<media_catalog::NewMediaType>,
) -> Result<(axum::http::StatusCode, Json<i64>), ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    require_definition_admin(&user)?;
    let id = media_catalog::create_type(&state.pool, definition)
        .await
        .map_err(|error| ServiceError::BadRequest(format!("{error:#}")))?;

    Ok((axum::http::StatusCode::CREATED, Json(id)))
}

pub async fn update_catalog_attribute(
    State(state): State<AppState>,
    Path((channel, attribute)): Path<(i32, i64)>,
    user: AuthUser,
    Json(field): Json<media_catalog::NewMediaField>,
) -> Result<axum::http::StatusCode, ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    require_definition_admin(&user)?;
    if !media_catalog::update_field(&state.pool, attribute, field)
        .await
        .map_err(|error| ServiceError::BadRequest(format!("{error:#}")))?
    {
        return Err(ServiceError::NotFound("Media attribute not found".into()));
    }

    Ok(axum::http::StatusCode::NO_CONTENT)
}

pub async fn update_catalog_attribute_type(
    State(state): State<AppState>,
    Path((channel, attribute)): Path<(i32, i64)>,
    user: AuthUser,
    Json(definition): Json<media_catalog::NewMediaType>,
) -> Result<axum::http::StatusCode, ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    require_definition_admin(&user)?;
    if !media_catalog::update_type(&state.pool, attribute, definition)
        .await
        .map_err(|error| ServiceError::BadRequest(format!("{error:#}")))?
    {
        return Err(ServiceError::NotFound(
            "Media attribute type not found".into(),
        ));
    }

    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct CatalogFileEdit {
    name: String,
    description: String,
}

pub async fn update_catalog_file(
    State(state): State<AppState>,
    Path((channel, file)): Path<(i32, i64)>,
    user: AuthUser,
    Json(edit): Json<CatalogFileEdit>,
) -> Result<axum::http::StatusCode, ServiceError> {
    require_catalog_admin(&user, channel)?;
    let name = edit.name.trim();
    if name.is_empty() || name.chars().count() > 512 || edit.description.chars().count() > 16384 {
        return Err(ServiceError::BadRequest(
            "Invalid catalog name or description length".into(),
        ));
    }
    if !media_catalog::update_file_details(&state.pool, channel, file, name, &edit.description)
        .await?
    {
        return Err(ServiceError::NotFound("Catalog file not found".into()));
    }
    Ok(axum::http::StatusCode::NO_CONTENT)
}

pub async fn delete_catalog_file(
    State(state): State<AppState>,
    Path((channel, file)): Path<(i32, i64)>,
    user: AuthUser,
) -> Result<axum::http::StatusCode, ServiceError> {
    require_catalog_admin(&user, channel)?;
    let manager = state.controller.read().await.get(channel);
    let root = match manager {
        Some(manager) => Some(manager.storage.root.read().await.clone()),
        None => None,
    };

    if !remove_catalog_file(&state.pool, root.as_deref(), channel, file, None).await? {
        return Err(ServiceError::NotFound("Catalog file not found".into()));
    }
    Ok(axum::http::StatusCode::NO_CONTENT)
}

pub async fn delete_catalog_attribute(
    State(state): State<AppState>,
    Path((channel, attribute)): Path<(i32, i64)>,
    user: AuthUser,
) -> Result<axum::http::StatusCode, ServiceError> {
    delete_definition(state, channel, attribute, user, false).await
}

pub async fn delete_catalog_attribute_type(
    State(state): State<AppState>,
    Path((channel, attribute)): Path<(i32, i64)>,
    user: AuthUser,
) -> Result<axum::http::StatusCode, ServiceError> {
    delete_definition(state, channel, attribute, user, true).await
}

async fn delete_definition(
    state: AppState,
    channel: i32,
    attribute: i64,
    user: AuthUser,
    is_type: bool,
) -> Result<axum::http::StatusCode, ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    require_definition_admin(&user)?;
    if !media_catalog::delete_definition(&state.pool, attribute, is_type)
        .await
        .map_err(|error| ServiceError::BadRequest(format!("{error:#}")))?
    {
        return Err(ServiceError::NotFound(
            "Media attribute definition not found".into(),
        ));
    }
    Ok(axum::http::StatusCode::NO_CONTENT)
}
