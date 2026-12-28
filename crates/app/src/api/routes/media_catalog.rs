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
    utils::errors::ServiceError,
};

const PAGE_SIZE: i64 = 50;

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct CatalogPage {
    offset: i64,
    search: String,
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
) -> Result<Json<Page<MediaFileSummary>>, ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    let offset = page.offset()?;
    let search = page.search.trim();

    if search.chars().count() > 256 {
        return Err(ServiceError::BadRequest(
            "Catalog search is too long".into(),
        ));
    }

    let files =
        media_catalog::list_files(&state.pool, channel, search, offset, PAGE_SIZE + 1).await?;

    Ok(Json(Page::new(files, offset)))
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
    user: AuthUser,
) -> Result<Json<MediaFieldDetail>, ServiceError> {
    user.ensure_channel_or_admin(channel)?;
    let detail = media_catalog::field_detail(&state.pool, attribute)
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
    let offset = page.offset()?;
    let (definition, fields, entries) = media_catalog::type_detail(
        &state.pool,
        attribute,
        channel,
        user.is_global_admin(),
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
