use anyhow::Result;
use serde::Serialize;
use serde_json::Value;

use crate::db::{
    models::media_catalog::MediaSeries,
    storage::{self, Pool, Row},
};

pub(super) fn series_key(name: &str) -> Result<String> {
    let key = name
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();

    anyhow::ensure!(
        !key.is_empty() && key.chars().count() <= 512,
        "Invalid series name"
    );

    Ok(key)
}

pub(crate) async fn list_series(pool: &Pool, channel: i32) -> storage::Result<Vec<MediaSeries>> {
    storage::query("SELECT id, name, description FROM media_series WHERE channel_id = ?1 ORDER BY name_key, id")
        .bind(channel)
        .fetch_all(pool)
        .await?
        .iter()
        .map(|row| Ok(MediaSeries {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            description: row.try_get("description")?,
        }))
        .collect()
}

pub(crate) async fn save_series(
    pool: &Pool,
    channel: i32,
    id: Option<i64>,
    name: &str,
    description: &str,
) -> Result<Option<i64>> {
    let name = name.trim();
    let key = series_key(name)?;

    anyhow::ensure!(
        description.chars().count() <= 16_384,
        "Series description is too long"
    );
    let id = match id {
        Some(id) => {
            storage::query_scalar(
                "UPDATE media_series SET name = ?1, name_key = ?2, description = ?3
             WHERE channel_id = ?4 AND id = ?5 RETURNING id",
            )
            .bind(name)
            .bind(key)
            .bind(description)
            .bind(channel)
            .bind(id)
            .fetch_optional(pool)
            .await?
        }
        None => {
            storage::query_scalar(
                "INSERT INTO media_series (name, name_key, description, channel_id)
             VALUES (?1, ?2, ?3, ?4) RETURNING id",
            )
            .bind(name)
            .bind(key)
            .bind(description)
            .bind(channel)
            .fetch_optional(pool)
            .await?
        }
    };

    Ok(id)
}

pub(crate) async fn delete_series(pool: &Pool, channel: i32, id: i64) -> storage::Result<bool> {
    let result = storage::query("DELETE FROM media_series WHERE channel_id = ?1 AND id = ?2")
        .bind(channel)
        .bind(id)
        .execute(pool)
        .await?;

    Ok(result.rows_affected() != 0)
}

#[derive(Serialize)]
pub struct SeriesMappingResult {
    assigned: usize,
    ambiguous: Vec<i64>,
}

pub(crate) async fn map_series_attribute(
    pool: &Pool,
    channel: i32,
    attribute: i64,
) -> Result<SeriesMappingResult> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let eligible: bool = storage::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM media_attributes WHERE id = ?1 AND input_type IN ('text','textarea','select','radio','multiselect'))",
    ).bind(attribute).fetch_one(&mut *tx).await?;

    anyhow::ensure!(
        eligible,
        "Select a text or choice attribute for the series mapping"
    );
    let files: Vec<(i64, storage::Json<Value>)> = storage::query_as(
        "SELECT f.id, a.value FROM media_files f JOIN media_sources s ON s.id = f.source_id
         JOIN media_file_attributes a ON a.file_id = f.id
         WHERE s.channel_id = ?1 AND a.attribute_id = ?2 AND a.value <> 'null'
           AND f.series_id IS NULL AND COALESCE(json_extract(f.metadata, '$.manual_series'), 0) = 0",
    ).bind(channel).bind(attribute).fetch_all(&mut *tx).await?;
    let mut assigned = 0;
    let mut ambiguous = Vec::new();

    for (id, storage::Json(value)) in files {
        let name = match &value {
            Value::String(name) => Some(name.as_str()),
            Value::Array(values) if values.len() == 1 => values[0].as_str(),
            _ => None,
        };
        let Some((name, key)) =
            name.and_then(|name| series_key(name).ok().map(|key| (name.trim(), key)))
        else {
            ambiguous.push(id);
            continue;
        };
        storage::query(
            "INSERT INTO media_series (channel_id, name, name_key) VALUES (?1, ?2, ?3)
             ON CONFLICT (channel_id, name_key) DO NOTHING",
        )
        .bind(channel)
        .bind(name)
        .bind(&key)
        .execute(&mut *tx)
        .await?;
        storage::query(
            "UPDATE media_files SET series_id = (SELECT id FROM media_series WHERE channel_id = ?1 AND name_key = ?2),
             updated_at = ?3, metadata = json_set(metadata, '$.manual_series', 1) WHERE id = ?4",
        ).bind(channel).bind(key).bind(jiff::Timestamp::now().as_millisecond()).bind(id).execute(&mut *tx).await?;
        assigned += 1;
    }

    tx.commit().await?;

    Ok(SeriesMappingResult {
        assigned,
        ambiguous,
    })
}
