use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::db::{
    models::media_catalog::{
        MediaAttribute, MediaAttributeType, MediaAttributes, MediaEntry, MediaFieldDetail,
        MediaFileDetail, MediaFileSummary, MediaTypeField, MediaValue,
    },
    storage::{self, DbRow, Pool, Row},
};

pub(crate) fn valid_filename(name: &str) -> bool {
    !name.trim().is_empty()
        && !matches!(name, "." | "..")
        && !name.contains(['/', '\\', '\0'])
        && name.as_bytes().get(1) != Some(&b':')
}

pub(crate) fn valid_relative_path(path: &str) -> bool {
    path.split('/').all(valid_filename)
}

#[derive(Deserialize)]
pub(crate) struct FilenameRule {
    pub pattern: String,
    pub captures: BTreeMap<String, Capture>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum Capture {
    File {
        file_field: String,
    },
    Attribute {
        attribute: String,
        separator: Option<String>,
    },
    Entry {
        entry_type: String,
        separator: Option<String>,
    },
}

pub(crate) async fn rules(pool: &Pool, channel: i32) -> Result<Vec<FilenameRule>> {
    let rules: Option<String> =
        storage::query_scalar("SELECT filename_rules FROM config_media WHERE channel_id = ?1")
            .bind(channel)
            .fetch_optional(pool)
            .await?;
    Ok(serde_json::from_str(rules.as_deref().unwrap_or("[]"))?)
}

pub(crate) async fn catalog_paths(pool: &Pool, channel: i32) -> Result<Vec<(String, String)>> {
    Ok(storage::query_as(
        "SELECT s.path, f.filename FROM media_files f
         JOIN media_sources s ON s.id = f.source_id WHERE s.channel_id = ?1",
    )
    .bind(channel)
    .fetch_all(pool)
    .await?)
}

pub(crate) struct CatalogFile<'a> {
    pub channel: i32,
    pub folder: &'a str,
    pub folder_name: &'a str,
    pub filename: &'a str,
    pub hash: &'a str,
    pub size: i64,
    pub duration: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub metadata: &'a str,
    pub thumbnail: Option<&'a str>,
    pub sprite_vtt: Option<&'a str>,
    pub captures: Vec<(&'a Capture, &'a str)>,
}

pub(crate) struct ExistingFile {
    pub hash: String,
    pub thumbnail: Option<String>,
    pub vtt: Option<String>,
    pub duration_ms: u64,
    pub has_video: bool,
}

pub(crate) async fn existing_file(
    pool: &Pool,
    channel: i32,
    folder: &str,
    filename: &str,
) -> Result<Option<ExistingFile>> {
    let row = storage::query(
        "SELECT f.file_hash, f.thumbnail_path, f.sprite_vtt_path, f.duration_ms, f.width
         FROM media_files f JOIN media_sources s ON s.id = f.source_id
         WHERE s.channel_id = ?1 AND s.path = ?2 AND f.filename = ?3",
    )
    .bind(channel)
    .bind(folder)
    .bind(filename)
    .fetch_optional(pool)
    .await?;

    row.map(|row| {
        Ok(ExistingFile {
            hash: row.try_get("file_hash")?,
            thumbnail: row.try_get("thumbnail_path")?,
            vtt: row.try_get("sprite_vtt_path")?,
            duration_ms: row
                .try_get::<Option<i64>, _>("duration_ms")?
                .unwrap_or(0)
                .max(0) as u64,
            has_video: row.try_get::<Option<i64>, _>("width")?.is_some(),
        })
    })
    .transpose()
}

pub(crate) async fn update_thumbnail(
    pool: &Pool,
    channel: i32,
    folder: &str,
    filename: &str,
    hash: &str,
    thumbnail: &str,
) -> Result<()> {
    let updated = storage::query(
        "UPDATE media_files SET thumbnail_path = ?1 WHERE filename = ?2 AND file_hash = ?3
         AND source_id IN (SELECT id FROM media_sources WHERE channel_id = ?4 AND path = ?5)",
    )
    .bind(thumbnail)
    .bind(filename)
    .bind(hash)
    .bind(channel)
    .bind(folder)
    .execute(pool)
    .await?;

    anyhow::ensure!(
        updated.rows_affected() == 1,
        "Media catalog entry changed during import"
    );

    Ok(())
}

pub(crate) async fn preview_is_referenced(pool: &Pool, path: &str) -> Result<bool> {
    let referenced: i64 = storage::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM media_files WHERE thumbnail_path = ?1 OR sprite_vtt_path = ?1)"
    ).bind(path).fetch_one(pool).await?;

    Ok(referenced != 0)
}

/// Return true for a new file. Editorial fields are populated on first import.
pub(crate) async fn save_file(pool: &Pool, file: CatalogFile<'_>) -> Result<bool> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    storage::query(
        "INSERT INTO media_sources (channel_id, path, name) VALUES (?1, ?2, ?3)
         ON CONFLICT (channel_id, path) DO NOTHING",
    )
    .bind(file.channel)
    .bind(file.folder)
    .bind(file.folder_name)
    .execute(&mut *tx)
    .await?;
    let source_id: i64 =
        storage::query_scalar("SELECT id FROM media_sources WHERE channel_id = ?1 AND path = ?2")
            .bind(file.channel)
            .bind(file.folder)
            .fetch_one(&mut *tx)
            .await?;
    let id: Option<i64> =
        storage::query_scalar("SELECT id FROM media_files WHERE source_id = ?1 AND filename = ?2")
            .bind(source_id)
            .bind(file.filename)
            .fetch_optional(&mut *tx)
            .await?;
    let new = id.is_none();
    let name = file
        .captures
        .iter()
        .find_map(|(capture, value)| match capture {
            Capture::File { file_field } if file_field == "name" => Some(*value),
            _ => None,
        })
        .unwrap_or_else(|| {
            std::path::Path::new(file.filename)
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or(file.filename)
        });

    let row_id = match id {
        Some(id) => id,
        None => storage::query_scalar(
            "INSERT INTO media_files (source_id, filename, name, file_hash) VALUES (?1, ?2, ?3, ?4) RETURNING id",
        ).bind(source_id).bind(file.filename).bind(name).bind(file.hash).fetch_one(&mut *tx).await?,
    };
    storage::query(
        "UPDATE media_files SET file_hash = ?1, size_bytes = ?2, duration_ms = ?3, width = ?4,
            height = ?5, metadata = ?6, thumbnail_path = ?7, sprite_vtt_path = ?8 WHERE id = ?9",
    )
    .bind(file.hash)
    .bind(file.size)
    .bind(file.duration)
    .bind(file.width)
    .bind(file.height)
    .bind(file.metadata)
    .bind(file.thumbnail)
    .bind(file.sprite_vtt)
    .bind(row_id)
    .execute(&mut *tx)
    .await?;

    if new {
        for (capture, value) in file.captures {
            match capture {
                Capture::File { file_field } => match file_field.as_str() {
                    "name" => {}
                    "description" => {
                        storage::query("UPDATE media_files SET description = ?1 WHERE id = ?2")
                            .bind(value)
                            .bind(row_id)
                            .execute(&mut *tx)
                            .await?;
                    }
                    field => bail!("Unsupported media file field {field}"),
                },
                Capture::Attribute {
                    attribute,
                    separator,
                } => {
                    let row = storage::query(
                        "SELECT id, input_type, options FROM media_attributes WHERE key = ?1",
                    )
                    .bind(attribute)
                    .fetch_optional(&mut *tx)
                    .await?
                    .with_context(|| format!("Unknown media attribute {attribute}"))?;
                    let field_type: String = row.try_get("input_type")?;
                    let attribute_id: i64 = row.try_get("id")?;
                    let options: Value =
                        serde_json::from_str(&row.try_get::<String, _>("options")?)?;
                    let value = attribute_value(&field_type, &options, value, separator.as_deref())
                        .with_context(|| {
                            format!("Invalid value for media attribute {attribute}")
                        })?;
                    storage::query("INSERT INTO media_file_attributes (file_id, attribute_id, value) VALUES (?1, ?2, ?3)")
                        .bind(row_id).bind(attribute_id).bind(value.to_string()).execute(&mut *tx).await?;
                }
                Capture::Entry {
                    entry_type,
                    separator,
                } => {
                    let row = storage::query(
                        "SELECT id, fields FROM media_attribute_types WHERE key = ?1",
                    )
                    .bind(entry_type)
                    .fetch_optional(&mut *tx)
                    .await?
                    .with_context(|| format!("Unknown media entry type {entry_type}"))?;
                    let type_id: i64 = row.try_get("id")?;
                    let fields: Vec<Value> =
                        serde_json::from_str(&row.try_get::<String, _>("fields")?)?;
                    for label in split_values(value, separator.as_deref()) {
                        let values = entry_values(&fields, label)?.to_string();
                        let existing: Option<i64> = storage::query_scalar(
                            "SELECT e.id FROM media_attribute_entries AS e WHERE e.type_id = ?1
                             AND NOT EXISTS (
                               SELECT 1 FROM json_each(?2) AS wanted
                               WHERE NOT EXISTS (
                                 SELECT 1 FROM json_each(e.values_json) AS stored
                                 WHERE stored.key = wanted.key AND stored.value = wanted.value
                               )
                             ) ORDER BY e.id LIMIT 1",
                        )
                        .bind(type_id)
                        .bind(&values)
                        .fetch_optional(&mut *tx)
                        .await?;
                        let entry_id = match existing {
                            Some(id) => id,
                            None => storage::query_scalar(
                                "INSERT INTO media_attribute_entries (type_id, values_json) VALUES (?1, ?2) RETURNING id",
                            ).bind(type_id).bind(values).fetch_one(&mut *tx).await?,
                        };
                        storage::query(
                            "INSERT INTO media_file_attribute_entries (file_id, entry_id) VALUES (?1, ?2)
                             ON CONFLICT (file_id, entry_id) DO NOTHING",
                        ).bind(row_id).bind(entry_id).execute(&mut *tx).await?;
                    }
                }
            }
        }
    }

    tx.commit().await?;
    Ok(new)
}

fn attribute_value(
    kind: &str,
    options: &Value,
    value: &str,
    separator: Option<&str>,
) -> Result<Value> {
    let check_choice = |value: &str| -> Result<()> {
        let choices = options["choices"]
            .as_array()
            .context("Missing attribute choices")?;

        anyhow::ensure!(
            choices
                .iter()
                .any(|choice| choice.as_str().or_else(|| choice["value"].as_str()) == Some(value)),
            "Value is not one of the configured choices"
        );

        Ok(())
    };

    match kind {
        "select" | "radio" => {
            check_choice(value)?;
            Ok(json!(value))
        }
        "multiselect" => {
            let values = split_values(value, separator);
            for value in &values {
                check_choice(value)?;
            }
            Ok(json!(values))
        }
        "number" | "range" => {
            let number: f64 = value.parse()?;
            anyhow::ensure!(number.is_finite(), "Expected a finite number");
            anyhow::ensure!(
                options["min"].as_f64().is_none_or(|min| number >= min),
                "Value is below the minimum"
            );
            anyhow::ensure!(
                options["max"].as_f64().is_none_or(|max| number <= max),
                "Value is above the maximum"
            );
            if let Some(step) = options["step"].as_f64() {
                let base = options["min"].as_f64().unwrap_or_default();
                let steps = (number - base) / step;
                anyhow::ensure!(
                    step > 0.0 && (steps - steps.round()).abs() <= 1e-8,
                    "Value does not fit the configured step"
                );
            }
            Ok(json!(number))
        }
        "checkbox" => Ok(json!(match value.to_ascii_lowercase().as_str() {
            "true" | "yes" | "1" => true,
            "false" | "no" | "0" => false,
            _ => bail!("Expected a checkbox value"),
        })),
        "date" => Ok(json!(value.parse::<jiff::civil::Date>()?.to_string())),
        "time" => Ok(json!(value.parse::<jiff::civil::Time>()?.to_string())),
        "datetime-local" => Ok(json!(value.parse::<jiff::civil::DateTime>()?.to_string())),
        _ => Ok(json!(value)),
    }
}

fn split_values<'a>(value: &'a str, separator: Option<&str>) -> Vec<&'a str> {
    match separator.filter(|value| !value.is_empty()) {
        Some(separator) => value
            .split(separator)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .collect(),
        None => vec![value],
    }
}

fn entry_values(fields: &[Value], label: &str) -> Result<Value> {
    let has = |key| {
        fields
            .iter()
            .any(|field| field["key"].as_str() == Some(key))
    };
    if has("first_name") && has("last_name") {
        let (first, last) = label
            .rsplit_once(char::is_whitespace)
            .unwrap_or(("", label));
        Ok(json!({ "first_name": first.trim(), "last_name": last }))
    } else {
        let key = if has("name") {
            Some("name")
        } else {
            fields.first().and_then(|field| field["key"].as_str())
        }
        .context("Media entry type needs a field for its label")?;
        Ok(json!({ key: label }))
    }
}

fn file_summary(row: &DbRow) -> storage::Result<MediaFileSummary> {
    Ok(MediaFileSummary {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        filename: row.try_get("filename")?,
        folder: row.try_get("folder")?,
        duration_ms: row.try_get("duration_ms")?,
    })
}

pub(crate) async fn list_files(
    pool: &Pool,
    channel: i32,
    search: &str,
    offset: i64,
    limit: i64,
) -> storage::Result<Vec<MediaFileSummary>> {
    storage::query(
        "SELECT f.id, f.name, f.filename, s.path AS folder, f.duration_ms
         FROM media_files f JOIN media_sources s ON s.id = f.source_id
         WHERE s.channel_id = ?1 AND (?2 IS NULL OR regexp(?2, f.name)
            OR regexp(?2, f.filename) OR regexp(?2, s.path))
         ORDER BY f.name COLLATE NOCASE, f.id LIMIT ?3 OFFSET ?4",
    )
    .bind(channel)
    .bind((!search.is_empty()).then(|| format!("(?i){}", regex::escape(search))))
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await?
    .iter()
    .map(file_summary)
    .collect()
}

pub(crate) async fn file_detail(
    pool: &Pool,
    channel: i32,
    id: i64,
) -> storage::Result<Option<MediaFileDetail>> {
    let mut tx = pool.begin().await?;
    let Some(row) = storage::query(
        "SELECT f.*, s.path AS folder FROM media_files f JOIN media_sources s ON s.id = f.source_id
         WHERE s.channel_id = ?1 AND f.id = ?2",
    )
    .bind(channel)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(None);
    };
    let attributes = storage::query(
        "SELECT a.id, a.key, a.name, a.input_type,
            CASE WHEN a.input_type = 'password' THEN 'null' ELSE v.value END AS value
         FROM media_file_attributes v JOIN media_attributes a ON a.id = v.attribute_id
         WHERE v.file_id = ?1 ORDER BY a.name COLLATE NOCASE, a.id",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?
    .iter()
    .map(|row| {
        Ok(MediaValue {
            attribute: attribute(row)?,
            value: json_column(row, "value")?,
        })
    })
    .collect::<storage::Result<_>>()?;
    let entries = storage::query(
        "SELECT e.id, t.id AS type_id, t.key, t.name, t.fields, e.values_json
         FROM media_file_attribute_entries link
         JOIN media_attribute_entries e ON e.id = link.entry_id
         JOIN media_attribute_types t ON t.id = e.type_id
         WHERE link.file_id = ?1 ORDER BY t.position, t.id, e.position, e.id",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?
    .iter()
    .map(entry)
    .collect::<storage::Result<_>>()?;
    tx.commit().await?;

    Ok(Some(MediaFileDetail {
        summary: file_summary(&row)?,
        description: row.try_get("description")?,
        width: row.try_get("width")?,
        height: row.try_get("height")?,
        size_bytes: row.try_get("size_bytes")?,
        file_hash: row.try_get("file_hash")?,
        thumbnail: row.try_get("thumbnail_path")?,
        metadata: json_column(&row, "metadata")?,
        attributes,
        entries,
    }))
}

pub(crate) async fn list_attributes(pool: &Pool) -> storage::Result<MediaAttributes> {
    let fields = storage::query(
        "SELECT id, key, name, input_type FROM media_attributes ORDER BY name COLLATE NOCASE, id",
    )
    .fetch_all(pool)
    .await?
    .iter()
    .map(attribute)
    .collect::<storage::Result<_>>()?;
    let types = storage::query(
        "SELECT id AS type_id, key, name FROM media_attribute_types ORDER BY position, id",
    )
    .fetch_all(pool)
    .await?
    .iter()
    .map(attribute_type)
    .collect::<storage::Result<_>>()?;

    Ok(MediaAttributes { fields, types })
}

pub(crate) async fn field_detail(
    pool: &Pool,
    id: i64,
) -> storage::Result<Option<MediaFieldDetail>> {
    storage::query(
        "SELECT id, key, name, input_type,
         CASE WHEN input_type = 'password' THEN '{}' ELSE options END AS options
         FROM media_attributes WHERE id = ?1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    .as_ref()
    .map(|row| {
        Ok(MediaFieldDetail {
            definition: attribute(row)?,
            options: json_column(row, "options")?,
        })
    })
    .transpose()
}

pub(crate) async fn type_detail(
    pool: &Pool,
    id: i64,
    channel: i32,
    all_entries: bool,
    offset: i64,
    limit: i64,
) -> storage::Result<Option<(MediaAttributeType, Vec<MediaTypeField>, Vec<MediaEntry>)>> {
    let mut tx = pool.begin().await?;
    let Some(row) = storage::query(
        "SELECT id AS type_id, key, name, fields FROM media_attribute_types WHERE id = ?1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(None);
    };
    let entries = storage::query(
        "SELECT e.id, t.id AS type_id, t.key, t.name, t.fields, e.values_json FROM media_attribute_entries e
         JOIN media_attribute_types t ON t.id = e.type_id
         WHERE e.type_id = ?1 AND (?2 = 1 OR EXISTS (
             SELECT 1 FROM media_file_attribute_entries link
             JOIN media_files f ON f.id = link.file_id JOIN media_sources s ON s.id = f.source_id
             WHERE link.entry_id = e.id AND s.channel_id = ?3))
         ORDER BY e.position, e.id LIMIT ?4 OFFSET ?5",
    )
    .bind(id)
    .bind(i64::from(all_entries))
    .bind(channel)
    .bind(limit)
    .bind(offset)
    .fetch_all(&mut *tx).await?.iter().map(entry).collect::<storage::Result<_>>()?;
    tx.commit().await?;

    Ok(Some((
        attribute_type(&row)?,
        type_fields(json_column(&row, "fields")?),
        entries,
    )))
}

fn attribute(row: &DbRow) -> storage::Result<MediaAttribute> {
    Ok(MediaAttribute {
        id: row.try_get("id")?,
        key: row.try_get("key")?,
        name: row.try_get("name")?,
        input_type: row.try_get("input_type")?,
    })
}

fn attribute_type(row: &DbRow) -> storage::Result<MediaAttributeType> {
    Ok(MediaAttributeType {
        id: row.try_get("type_id")?,
        key: row.try_get("key")?,
        name: row.try_get("name")?,
    })
}

fn type_fields(fields: Value) -> Vec<MediaTypeField> {
    let Value::Array(fields) = fields else {
        return Vec::new();
    };
    let mut keys = std::collections::HashSet::new();

    fields
        .into_iter()
        .filter_map(|field| serde_json::from_value::<MediaTypeField>(field).ok())
        .filter(|field| !field.key.trim().is_empty() && keys.insert(field.key.clone()))
        .collect()
}

fn entry(row: &DbRow) -> storage::Result<MediaEntry> {
    let fields = json_column(row, "fields")?;
    let mut values = json_column(row, "values_json")?;

    if let Some(values) = values.as_object_mut() {
        values.retain(|key, _| {
            fields.as_array().is_some_and(|fields| {
                fields.iter().any(|field| {
                    field["key"].as_str() == Some(key)
                        && field["input_type"].as_str() != Some("password")
                })
            })
        });
    }

    Ok(MediaEntry {
        id: row.try_get("id")?,
        definition: attribute_type(row)?,
        values,
    })
}

fn json_column(row: &DbRow, column: &str) -> storage::Result<Value> {
    let storage::Json(value) = row.try_get(column)?;

    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_typed_filename_captures() {
        let options = json!({"choices":[{"value":"News","label":"News"}]});
        assert_eq!(
            attribute_value("select", &options, "News", None).unwrap(),
            json!("News")
        );
        assert!(attribute_value("multiselect", &options, "News, Sports", Some(",")).is_err());
        assert!(attribute_value("date", &json!({}), "2026-02-29", None).is_err());
        assert_eq!(
            attribute_value("date", &json!({}), "2028-02-29", None).unwrap(),
            json!("2028-02-29")
        );
        assert!(attribute_value("range", &json!({"min":2,"max":10,"step":2}), "5", None).is_err());
    }
}
