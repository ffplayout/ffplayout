use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::{Deserialize, Serialize};

use std::path::PathBuf;

use tokio_util::sync::CancellationToken;

use crate::{
    api::{routes::AuthUser, state::AppState},
    db::{
        handles::{media_catalog, playlists},
        models::media_catalog::{
            CatalogFilters, MediaAttributeType, MediaAttributes, MediaCategory, MediaCategoryEdit,
            MediaEntry, MediaFieldDetail, MediaFileDetail, MediaFileSummary, MediaSeries,
            MediaTypeField,
        },
    },
    file::catalog_import::{read_playlist_references, remove_catalog_file},
    utils::errors::ServiceError,
};

const PAGE_SIZE: i64 = 50;

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct CatalogPage {
    offset: i64,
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
    Query(filters): Query<CatalogFilters>,
    user: AuthUser,
) -> Result<Json<CatalogFilesPage>, ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    let offset = CatalogPage {
        offset: filters.offset,
        edit: false,
    }
    .offset()?;
    let search = filters.search.trim();

    if search.chars().count() > 256 {
        return Err(ServiceError::BadRequest(
            "Catalog search is too long".into(),
        ));
    }

    if filters.min_duration_ms.is_some_and(|value| value < 0)
        || filters
            .max_duration_ms
            .is_some_and(|value| value < filters.min_duration_ms.unwrap_or(0))
        || filters
            .validation_status
            .as_deref()
            .is_some_and(|status| !matches!(status, "valid" | "issues" | "unknown"))
        || filters
            .attribute_value
            .as_ref()
            .is_some_and(|value| filters.attribute_id.is_none() || value.len() > 4096)
    {
        return Err(ServiceError::BadRequest("Invalid catalog filters".into()));
    }

    let (files, total) = media_catalog::list_files(
        &state.pool,
        channel,
        search,
        &filters,
        offset,
        PAGE_SIZE + 1,
    )
    .await?;

    Ok(Json(CatalogFilesPage {
        page: Page::new(files, offset),
        total,
        page_size: PAGE_SIZE,
    }))
}

#[derive(Deserialize)]
pub struct SeriesEdit {
    name: String,
    #[serde(default)]
    description: String,
}

pub async fn catalog_series(
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    user: AuthUser,
) -> Result<Json<Vec<MediaSeries>>, ServiceError> {
    user.ensure_channel_or_admin(channel)?;

    Ok(Json(
        media_catalog::list_series(&state.pool, channel).await?,
    ))
}

pub async fn create_catalog_series(
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    user: AuthUser,
    Json(edit): Json<SeriesEdit>,
) -> Result<Json<i64>, ServiceError> {
    require_catalog_admin(&user, channel)?;
    let id = media_catalog::save_series(&state.pool, channel, None, &edit.name, &edit.description)
        .await
        .map_err(|error| ServiceError::BadRequest(error.to_string()))?
        .ok_or_else(|| ServiceError::BadRequest("Could not create series".into()))?;

    Ok(Json(id))
}

pub async fn update_catalog_series(
    State(state): State<AppState>,
    Path((channel, id)): Path<(i32, i64)>,
    user: AuthUser,
    Json(edit): Json<SeriesEdit>,
) -> Result<axum::http::StatusCode, ServiceError> {
    require_catalog_admin(&user, channel)?;
    let saved = media_catalog::save_series(
        &state.pool,
        channel,
        Some(id),
        &edit.name,
        &edit.description,
    )
    .await
    .map_err(|error| ServiceError::BadRequest(error.to_string()))?;

    if saved.is_none() {
        return Err(ServiceError::NotFound("Series not found".into()));
    }

    Ok(axum::http::StatusCode::NO_CONTENT)
}

pub async fn delete_catalog_series(
    State(state): State<AppState>,
    Path((channel, id)): Path<(i32, i64)>,
    user: AuthUser,
) -> Result<axum::http::StatusCode, ServiceError> {
    require_catalog_admin(&user, channel)?;
    if !media_catalog::delete_series(&state.pool, channel, id).await? {
        return Err(ServiceError::NotFound("Series not found".into()));
    }

    Ok(axum::http::StatusCode::NO_CONTENT)
}

pub async fn catalog_categories(
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    user: AuthUser,
) -> Result<Json<Vec<MediaCategory>>, ServiceError> {
    user.ensure_channel_or_admin(channel)?;

    Ok(Json(
        media_catalog::list_categories(&state.pool, channel).await?,
    ))
}

pub async fn create_catalog_category(
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    user: AuthUser,
    Json(edit): Json<MediaCategoryEdit>,
) -> Result<Json<i64>, ServiceError> {
    require_catalog_admin(&user, channel)?;
    let id = media_catalog::save_category(&state.pool, channel, None, edit)
        .await
        .map_err(|error| ServiceError::BadRequest(error.to_string()))?
        .ok_or_else(|| ServiceError::BadRequest("Could not create category".into()))?;

    Ok(Json(id))
}

pub async fn update_catalog_category(
    State(state): State<AppState>,
    Path((channel, id)): Path<(i32, i64)>,
    user: AuthUser,
    Json(edit): Json<MediaCategoryEdit>,
) -> Result<axum::http::StatusCode, ServiceError> {
    require_catalog_admin(&user, channel)?;
    media_catalog::save_category(&state.pool, channel, Some(id), edit)
        .await
        .map_err(|error| ServiceError::BadRequest(error.to_string()))?
        .ok_or_else(|| ServiceError::NotFound("Category not found".into()))?;

    Ok(axum::http::StatusCode::NO_CONTENT)
}

pub async fn delete_catalog_category(
    State(state): State<AppState>,
    Path((channel, id)): Path<(i32, i64)>,
    user: AuthUser,
) -> Result<axum::http::StatusCode, ServiceError> {
    require_catalog_admin(&user, channel)?;

    if !media_catalog::delete_category(&state.pool, channel, id).await? {
        return Err(ServiceError::NotFound("Category not found".into()));
    }

    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct SeriesMapping {
    attribute_id: i64,
}

pub async fn map_catalog_series(
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    user: AuthUser,
    Json(mapping): Json<SeriesMapping>,
) -> Result<Json<media_catalog::SeriesMappingResult>, ServiceError> {
    require_catalog_admin(&user, channel)?;
    let result = media_catalog::map_series_attribute(&state.pool, channel, mapping.attribute_id)
        .await
        .map_err(|error| ServiceError::BadRequest(format!("{error:#}")))?;

    Ok(Json(result))
}

#[derive(Deserialize)]
pub struct BulkAttributeEdit {
    files: Vec<i64>,
    attribute_id: i64,
    value: serde_json::Value,
}

pub async fn update_catalog_files_attribute(
    State(state): State<AppState>,
    Path(channel): Path<i32>,
    user: AuthUser,
    Json(edit): Json<BulkAttributeEdit>,
) -> Result<axum::http::StatusCode, ServiceError> {
    require_catalog_admin(&user, channel)?;
    media_catalog::bulk_attribute_value(
        &state.pool,
        channel,
        edit.files,
        edit.attribute_id,
        edit.value,
    )
    .await
    .map_err(|error| ServiceError::BadRequest(format!("{error:#}")))?;

    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct EntrySearch {
    search: String,
    offset: i64,
}

pub async fn catalog_entries(
    State(state): State<AppState>,
    Path((channel, kind)): Path<(i32, i64)>,
    Query(query): Query<EntrySearch>,
    user: AuthUser,
) -> Result<Json<Page<media_catalog::CatalogEntryRecord>>, ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    let offset = CatalogPage {
        offset: query.offset,
        edit: false,
    }
    .offset()?;
    let search = query.search.trim();

    if search.chars().count() > 256 {
        return Err(ServiceError::BadRequest("Entry search is too long".into()));
    }

    let entries = media_catalog::search_entries(
        &state.pool,
        channel,
        user.is_global_admin(),
        kind,
        search,
        offset,
        PAGE_SIZE + 1,
    )
    .await?;

    Ok(Json(Page::new(entries, offset)))
}

pub async fn create_catalog_entry(
    State(state): State<AppState>,
    Path((channel, kind)): Path<(i32, i64)>,
    user: AuthUser,
    Json(edit): Json<media_catalog::CatalogEntryEdit>,
) -> Result<Json<i64>, ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    require_definition_admin(&user)?;
    let id = media_catalog::save_entry(&state.pool, kind, None, edit)
        .await
        .map_err(|error| ServiceError::BadRequest(format!("{error:#}")))?
        .ok_or_else(|| ServiceError::BadRequest("Could not save entry".into()))?;

    Ok(Json(id))
}

pub async fn update_catalog_entry(
    State(state): State<AppState>,
    Path((channel, kind, id)): Path<(i32, i64, i64)>,
    user: AuthUser,
    Json(edit): Json<media_catalog::CatalogEntryEdit>,
) -> Result<axum::http::StatusCode, ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    require_definition_admin(&user)?;
    let saved = media_catalog::save_entry(&state.pool, kind, Some(id), edit)
        .await
        .map_err(|error| ServiceError::BadRequest(format!("{error:#}")))?;

    if saved.is_none() {
        return Err(ServiceError::NotFound("Media entry not found".into()));
    }

    Ok(axum::http::StatusCode::NO_CONTENT)
}

pub async fn delete_catalog_entry(
    State(state): State<AppState>,
    Path((channel, kind, id)): Path<(i32, i64, i64)>,
    user: AuthUser,
) -> Result<axum::http::StatusCode, ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    require_definition_admin(&user)?;
    if !media_catalog::delete_entry(&state.pool, kind, id).await? {
        return Err(ServiceError::NotFound("Media entry not found".into()));
    }

    Ok(axum::http::StatusCode::NO_CONTENT)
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
        require_catalog_admin(&user, channel)?;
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

pub async fn update_catalog_file(
    State(state): State<AppState>,
    Path((channel, file)): Path<(i32, i64)>,
    user: AuthUser,
    Json(edit): Json<media_catalog::CatalogFileEdit>,
) -> Result<axum::http::StatusCode, ServiceError> {
    require_catalog_admin(&user, channel)?;
    if !media_catalog::update_file_details(&state.pool, channel, file, edit, user.is_global_admin())
        .await
        .map_err(|error| ServiceError::BadRequest(format!("{error:#}")))?
    {
        return Err(ServiceError::NotFound("Catalog file not found".into()));
    }
    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct FilenameRuleApplication {
    confirmed: Option<Vec<media_catalog::FilenameRuleChange>>,
}

pub async fn reapply_catalog_filename_rules(
    State(state): State<AppState>,
    Path((channel, file)): Path<(i32, i64)>,
    user: AuthUser,
    Json(application): Json<FilenameRuleApplication>,
) -> Result<Json<Vec<media_catalog::FilenameRuleChange>>, ServiceError> {
    require_catalog_admin(&user, channel)?;
    let changes =
        media_catalog::reapply_filename_rules(&state.pool, channel, file, application.confirmed)
            .await
            .map_err(|error| ServiceError::BadRequest(format!("{error:#}")))?
            .ok_or_else(|| ServiceError::NotFound("Catalog file not found".into()))?;

    Ok(Json(changes))
}

#[derive(Serialize)]
pub struct CatalogFileUsage {
    checked: bool,
    playlists: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    scheduled: Vec<playlists::ScheduledUsage>,
}

async fn catalog_usage(
    state: &AppState,
    channel: i32,
    file: i64,
    folder: &str,
    filename: &str,
) -> Result<(CatalogFileUsage, Option<PathBuf>), ServiceError> {
    let manager = state.controller.read().await.get(channel);
    let Some(manager) = manager else {
        return Ok((
            CatalogFileUsage {
                checked: false,
                playlists: Vec::new(),
                scheduled: Vec::new(),
            },
            None,
        ));
    };
    let root = manager.storage.root.read().await.clone();
    let root = tokio::fs::canonicalize(&root).await.unwrap_or(root);
    let playlist_path = manager.config.read().await.channel.playlists.clone();
    let path = if folder == "." {
        PathBuf::from(filename)
    } else {
        PathBuf::from(folder).join(filename)
    };
    let references =
        read_playlist_references(root.clone(), Some(playlist_path), CancellationToken::new())
            .await
            .map_err(|error| ServiceError::BadRequest(error.to_string()))?;
    let used_in = references
        .as_ref()
        .and_then(|references| references.get(&path));
    let mut dates = playlists::usage_dates(&state.pool, channel, file).await?;
    dates.extend(
        used_in
            .into_iter()
            .flatten()
            .filter_map(|path| path.file_name()?.to_str().map(str::to_owned))
            .take(100),
    );
    dates.sort_unstable();
    dates.dedup();
    dates.truncate(100);

    Ok((
        CatalogFileUsage {
            checked: references.is_some(),
            playlists: dates,
            scheduled: Vec::new(),
        },
        Some(root),
    ))
}

pub async fn catalog_file_usage(
    State(state): State<AppState>,
    Path((channel, file)): Path<(i32, i64)>,
    user: AuthUser,
) -> Result<Json<CatalogFileUsage>, ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    let (folder, filename) = media_catalog::catalog_file_path(&state.pool, channel, file)
        .await?
        .ok_or_else(|| ServiceError::NotFound("Catalog file not found".into()))?;
    let (mut usage, _) = catalog_usage(&state, channel, file, &folder, &filename).await?;
    usage.scheduled = playlists::scheduled_usage(&state.pool, channel, file).await?;

    Ok(Json(usage))
}

pub async fn delete_catalog_file(
    State(state): State<AppState>,
    Path((channel, file)): Path<(i32, i64)>,
    user: AuthUser,
) -> Result<axum::http::StatusCode, ServiceError> {
    require_catalog_admin(&user, channel)?;
    let (folder, filename) = media_catalog::catalog_file_path(&state.pool, channel, file)
        .await?
        .ok_or_else(|| ServiceError::NotFound("Catalog file not found".into()))?;
    let _playlist_guard = crate::player::utils::PLAYLIST_MUTATION.lock().await;
    let (usage, root) = catalog_usage(&state, channel, file, &folder, &filename).await?;

    if !usage.checked {
        return Err(ServiceError::Conflict(
            "Could not verify whether a playlist uses this media".into(),
        ));
    }
    if !usage.playlists.is_empty() {
        return Err(ServiceError::Conflict(format!(
            "Media is used by playlists: {}",
            usage.playlists.join(", ")
        )));
    }
    if !remove_catalog_file(
        &state.pool,
        root.as_deref(),
        channel,
        file,
        Some((&folder, &filename)),
    )
    .await?
    {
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
