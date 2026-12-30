use std::collections::{BTreeMap, HashSet};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::db::{
    models::media_catalog::{
        MediaAttribute, MediaAttributeType, MediaAttributes, MediaEntry, MediaFieldDetail,
        MediaFileDetail, MediaFileSummary, MediaTypeField, MediaValue,
    },
    storage::{self, Connection, DbRow, Pool, Row},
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

#[derive(Deserialize, Serialize)]
pub struct FilenameRule {
    pub pattern: String,
    pub captures: BTreeMap<String, Capture>,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Capture {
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

pub(crate) fn validate_rule(rule: &FilenameRule) -> Result<regex::Regex> {
    let regex = regex::Regex::new(&rule.pattern)?;
    for (name, capture) in &rule.captures {
        anyhow::ensure!(
            regex.capture_names().flatten().any(|key| key == name),
            "Unknown capture group {name}"
        );
        match capture {
            Capture::File { file_field } => anyhow::ensure!(
                matches!(file_field.as_str(), "name" | "description"),
                "Unsupported media file field {file_field}"
            ),
            Capture::Attribute { separator, .. } | Capture::Entry { separator, .. } => {
                anyhow::ensure!(
                    separator.as_deref() != Some(""),
                    "Empty filename value separator"
                );
            }
        }
    }

    Ok(regex)
}

pub(crate) async fn rules(pool: &Pool, channel: i32) -> Result<Vec<FilenameRule>> {
    let rules: Option<String> =
        storage::query_scalar("SELECT filename_rules FROM config_media WHERE channel_id = ?1")
            .bind(channel)
            .fetch_optional(pool)
            .await?;
    Ok(serde_json::from_str(rules.as_deref().unwrap_or("[]"))?)
}

pub(crate) fn valid_excluded_folder(folder: &str) -> bool {
    folder.len() <= 1024 && valid_relative_path(folder)
}

pub(crate) fn excluded_folders_pattern(folders: &[String]) -> Result<regex::RegexSet> {
    let patterns = folders.iter().map(|folder| {
        let pattern = regex::escape(folder)
            .replace(r"\*", "[^/]*")
            .replace(r"\?", "[^/]");

        format!(r"\A{pattern}(?:/|\z)")
    });

    Ok(regex::RegexSet::new(patterns)?)
}

pub(crate) async fn excluded_folders(pool: &Pool, channel: i32) -> storage::Result<Vec<String>> {
    let folders: Option<storage::Json<Vec<String>>> =
        storage::query_scalar("SELECT excluded_folders FROM config_media WHERE channel_id = ?1")
            .bind(channel)
            .fetch_optional(pool)
            .await?;

    Ok(folders.map(|folders| folders.0).unwrap_or_default())
}

pub(crate) async fn save_excluded_folders(
    pool: &Pool,
    channel: i32,
    mut folders: Vec<String>,
) -> Result<()> {
    for folder in &mut folders {
        *folder = folder.trim().to_owned();
        anyhow::ensure!(
            valid_excluded_folder(folder),
            "Invalid storage-relative folder: {folder}"
        );
    }

    folders.sort_unstable();
    folders.dedup();
    anyhow::ensure!(folders.len() <= 100, "Too many excluded folders");
    excluded_folders_pattern(&folders).context("Invalid import exclusion patterns")?;
    storage::query(
        "INSERT INTO config_media (channel_id, excluded_folders) VALUES (?1, ?2)
         ON CONFLICT (channel_id) DO UPDATE SET excluded_folders = excluded.excluded_folders",
    )
    .bind(channel)
    .bind(storage::Json(folders))
    .execute(pool)
    .await?;

    Ok(())
}

pub(crate) async fn catalog_paths(pool: &Pool, channel: i32) -> Result<Vec<(i64, String, String)>> {
    Ok(storage::query_as(
        "SELECT f.id, s.path, f.filename FROM media_files f
         JOIN media_sources s ON s.id = f.source_id WHERE s.channel_id = ?1",
    )
    .bind(channel)
    .fetch_all(pool)
    .await?)
}

pub(crate) async fn update_file_details(
    pool: &Pool,
    channel: i32,
    id: i64,
    name: &str,
    description: &str,
) -> storage::Result<bool> {
    Ok(storage::query(
        "UPDATE media_files SET name = ?1, description = ?2 WHERE id = ?3
         AND source_id IN (SELECT id FROM media_sources WHERE channel_id = ?4)",
    )
    .bind(name)
    .bind(description)
    .bind(id)
    .bind(channel)
    .execute(pool)
    .await?
    .rows_affected()
        != 0)
}

pub(crate) struct DeletedFile {
    pub thumbnail: Option<String>,
    pub sprite_vtt: Option<String>,
    pub duration_ms: Option<i64>,
}

pub(crate) async fn delete_file(
    pool: &Pool,
    channel: i32,
    id: i64,
    expected_path: Option<(&str, &str)>,
) -> storage::Result<Option<DeletedFile>> {
    // A row ID from the directory scan may have been reused during the import.
    let (folder, filename) = expected_path.unzip();
    let row = storage::query(
        "DELETE FROM media_files WHERE id = ?1
         AND source_id IN (SELECT id FROM media_sources WHERE channel_id = ?2
                           AND (?3 IS NULL OR path = ?3))
         AND (?4 IS NULL OR filename = ?4)
         RETURNING thumbnail_path, sprite_vtt_path, duration_ms",
    )
    .bind(id)
    .bind(channel)
    .bind(folder)
    .bind(filename)
    .fetch_optional(pool)
    .await?;

    row.map(|row| {
        Ok(DeletedFile {
            thumbnail: row.try_get("thumbnail_path")?,
            sprite_vtt: row.try_get("sprite_vtt_path")?,
            duration_ms: row.try_get("duration_ms")?,
        })
    })
    .transpose()
}

pub(crate) struct CatalogFile<'a> {
    pub channel: i32,
    pub folder: &'a str,
    pub folder_name: &'a str,
    pub filename: &'a str,
    pub hash: &'a str,
    pub size: i64,
    pub created_at: Option<i64>,
    pub duration: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub metadata: &'a str,
    pub thumbnail: Option<&'a str>,
    pub sprite_vtt: Option<&'a str>,
    pub captures: Vec<(&'a Capture, &'a str)>,
    pub refresh_extracted_fields: bool,
}

pub(crate) struct ExistingFile {
    pub id: i64,
    pub hash: String,
    pub thumbnail: Option<String>,
    pub vtt: Option<String>,
    pub duration_ms: u64,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub validation_complete: bool,
    pub validation_issues: Option<Vec<String>>,
}

pub(crate) async fn existing_file(
    pool: &Pool,
    channel: i32,
    folder: &str,
    filename: &str,
) -> Result<Option<ExistingFile>> {
    let row = storage::query(
        "SELECT f.id, f.file_hash, f.thumbnail_path, f.sprite_vtt_path, f.duration_ms, f.width, f.height,
         json_extract(f.metadata, '$.validation_complete') AS validation_complete,
         json_extract(f.metadata, '$.validation_issues') AS validation_issues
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
            id: row.try_get("id")?,
            hash: row.try_get("file_hash")?,
            thumbnail: row.try_get("thumbnail_path")?,
            vtt: row.try_get("sprite_vtt_path")?,
            duration_ms: row
                .try_get::<Option<i64>, _>("duration_ms")?
                .unwrap_or(0)
                .max(0) as u64,
            width: row.try_get("width")?,
            height: row.try_get("height")?,
            validation_complete: row.try_get::<Option<i64>, _>("validation_complete")? == Some(1),
            validation_issues: row
                .try_get::<Option<storage::Json<Vec<String>>>, _>("validation_issues")?
                .map(|issues| issues.0),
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

pub(crate) async fn refresh_file_fields(
    pool: &Pool,
    id: i64,
    hash: &str,
    name: &str,
    created_at: Option<i64>,
    captures: Vec<(&Capture, &str)>,
) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let updated = storage::query(
        "UPDATE media_files SET name = ?1, created_at = COALESCE(?2, created_at, ?3)
         WHERE id = ?4 AND file_hash = ?5",
    )
    .bind(name)
    .bind(created_at)
    .bind(jiff::Timestamp::now().as_millisecond())
    .bind(id)
    .bind(hash)
    .execute(&mut *tx)
    .await?;

    anyhow::ensure!(
        updated.rows_affected() == 1,
        "Media catalog entry changed during import"
    );
    apply_captures(&mut tx, id, captures).await?;
    tx.commit().await?;

    Ok(())
}

pub(crate) fn extracted_name<'a>(stem: &'a str, captures: &[(&Capture, &'a str)]) -> &'a str {
    captures
        .iter()
        .find_map(|(capture, value)| match capture {
            Capture::File { file_field } if file_field == "name" => Some(*value),
            _ => None,
        })
        .unwrap_or(stem)
}

/// Return true for a new file. Ordinary imports reapply filename mappings.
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
    let stem = std::path::Path::new(file.filename)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(file.filename);
    let name = extracted_name(stem, &file.captures);

    let row_id = match id {
        Some(id) => id,
        None => storage::query_scalar(
            "INSERT INTO media_files (source_id, filename, name, file_hash) VALUES (?1, ?2, ?3, ?4) RETURNING id",
        ).bind(source_id).bind(file.filename).bind(name).bind(file.hash).fetch_one(&mut *tx).await?,
    };
    storage::query(
        "UPDATE media_files SET file_hash = ?1, size_bytes = ?2, duration_ms = ?3, width = ?4,
            height = ?5, metadata = ?6, thumbnail_path = ?7, sprite_vtt_path = ?8,
            created_at = COALESCE(?9, created_at, ?10) WHERE id = ?11",
    )
    .bind(file.hash)
    .bind(file.size)
    .bind(file.duration)
    .bind(file.width)
    .bind(file.height)
    .bind(file.metadata)
    .bind(file.thumbnail)
    .bind(file.sprite_vtt)
    .bind(file.created_at)
    .bind(jiff::Timestamp::now().as_millisecond())
    .bind(row_id)
    .execute(&mut *tx)
    .await?;

    if new || file.refresh_extracted_fields {
        if !new {
            storage::query("UPDATE media_files SET name = ?1 WHERE id = ?2")
                .bind(name)
                .bind(row_id)
                .execute(&mut *tx)
                .await?;
        }
        apply_captures(&mut tx, row_id, file.captures).await?;
    }

    tx.commit().await?;

    Ok(new)
}

async fn apply_captures(
    connection: &mut Connection,
    row_id: i64,
    captures: Vec<(&Capture, &str)>,
) -> Result<()> {
    let mut mapped_entries = BTreeMap::<i64, Vec<i64>>::new();

    for (capture, value) in captures {
        match capture {
            Capture::File { file_field } => match file_field.as_str() {
                "name" => {}
                "description" => {
                    storage::query("UPDATE media_files SET description = ?1 WHERE id = ?2")
                        .bind(value)
                        .bind(row_id)
                        .execute(&mut *connection)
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
                .fetch_optional(&mut *connection)
                .await?
                .with_context(|| format!("Unknown media attribute {attribute}"))?;
                let field_type: String = row.try_get("input_type")?;
                let attribute_id: i64 = row.try_get("id")?;
                let options: Value = serde_json::from_str(&row.try_get::<String, _>("options")?)?;
                let value = attribute_value(&field_type, &options, value, separator.as_deref())
                    .with_context(|| format!("Invalid value for media attribute {attribute}"))?;
                storage::query("INSERT INTO media_file_attributes (file_id, attribute_id, value) VALUES (?1, ?2, ?3)
                     ON CONFLICT(file_id, attribute_id) DO UPDATE SET value = excluded.value")
                    .bind(row_id).bind(attribute_id).bind(value.to_string()).execute(&mut *connection).await?;
            }
            Capture::Entry {
                entry_type,
                separator,
            } => {
                let row =
                    storage::query("SELECT id, fields FROM media_attribute_types WHERE key = ?1")
                        .bind(entry_type)
                        .fetch_optional(&mut *connection)
                        .await?
                        .with_context(|| format!("Unknown media entry type {entry_type}"))?;
                let type_id: i64 = row.try_get("id")?;
                let fields: Vec<Value> =
                    serde_json::from_str(&row.try_get::<String, _>("fields")?)?;
                let links = mapped_entries.entry(type_id).or_default();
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
                    .fetch_optional(&mut *connection)
                    .await?;
                    let entry_id = match existing {
                        Some(id) => id,
                        None => storage::query_scalar(
                            "INSERT INTO media_attribute_entries (type_id, values_json) VALUES (?1, ?2) RETURNING id",
                        ).bind(type_id).bind(values).fetch_one(&mut *connection).await?,
                    };
                    links.push(entry_id);
                    storage::query(
                        "INSERT INTO media_file_attribute_entries (file_id, entry_id) VALUES (?1, ?2)
                         ON CONFLICT (file_id, entry_id) DO NOTHING",
                    ).bind(row_id).bind(entry_id).execute(&mut *connection).await?;
                }
            }
        }
    }

    for (type_id, links) in mapped_entries {
        storage::query(
            "DELETE FROM media_file_attribute_entries WHERE file_id = ?1
             AND entry_id IN (SELECT id FROM media_attribute_entries WHERE type_id = ?2)
             AND entry_id NOT IN (SELECT value FROM json_each(?3))",
        )
        .bind(row_id)
        .bind(type_id)
        .bind(storage::Json(links))
        .execute(&mut *connection)
        .await?;
    }

    Ok(())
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImportRole {
    Label,
    FirstName,
    LastName,
}

impl ImportRole {
    fn key(self) -> &'static str {
        match self {
            Self::Label => "name",
            Self::FirstName => "first_name",
            Self::LastName => "last_name",
        }
    }
}

fn entry_import_fields(fields: &[Value]) -> Vec<(ImportRole, &Value)> {
    let find_role = |role: ImportRole| {
        fields
            .iter()
            .find(|field| field["import_role"].as_str() == Some(role.key()))
    };
    let find_key = |role: ImportRole| {
        fields
            .iter()
            .find(|field| field["key"].as_str() == Some(role.key()))
    };
    let first = ImportRole::FirstName;
    let last = ImportRole::LastName;
    let label = ImportRole::Label;
    let explicit = fields.iter().any(|field| field["import_role"].is_string());
    let find = |role| {
        if explicit {
            find_role(role)
        } else {
            find_key(role)
        }
    };

    if let (Some(first_field), Some(last_field)) = (find(first), find(last)) {
        return vec![(first, first_field), (last, last_field)];
    }

    find(label)
        .or_else(|| {
            explicit
                .then(|| find(first).or_else(|| find(last)))
                .flatten()
        })
        .or_else(|| fields.first())
        .map(|field| vec![(label, field)])
        .unwrap_or_default()
}

fn entry_values(fields: &[Value], label: &str) -> Result<Value> {
    let fields = entry_import_fields(fields);
    anyhow::ensure!(
        !fields.is_empty(),
        "Media entry type needs a field for its label"
    );
    let (first, last) = label
        .rsplit_once(char::is_whitespace)
        .unwrap_or(("", label));
    let mut values = serde_json::Map::new();

    for (role, field) in fields {
        let key = field["key"]
            .as_str()
            .context("Missing media entry field key")?;
        let kind = field["input_type"].as_str().unwrap_or("text");
        let text = match role {
            ImportRole::Label => label,
            ImportRole::FirstName => first.trim(),
            ImportRole::LastName => last,
        };
        let value = attribute_value(kind, &field["options"], text, None)
            .with_context(|| format!("Invalid value for media entry field {key}"))?;
        values.insert(key.to_owned(), value);
    }

    Ok(Value::Object(values))
}

fn file_summary(row: &DbRow) -> storage::Result<MediaFileSummary> {
    Ok(MediaFileSummary {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        filename: row.try_get("filename")?,
        folder: row.try_get("folder")?,
        duration_ms: row.try_get("duration_ms")?,
        thumbnail: row.try_get("thumbnail_path")?,
        validation_issues: row
            .try_get::<Option<storage::Json<Vec<String>>>, _>("validation_issues")?
            .map(|issues| issues.0),
    })
}

pub(crate) async fn list_files(
    pool: &Pool,
    channel: i32,
    search: &str,
    offset: i64,
    limit: i64,
) -> storage::Result<(Vec<MediaFileSummary>, i64)> {
    const FILTER: &str = "FROM media_files f JOIN media_sources s ON s.id = f.source_id
         WHERE s.channel_id = ?1 AND (?2 IS NULL OR regexp(?2, f.name)
            OR regexp(?2, f.filename) OR regexp(?2, s.path))";
    let search = (!search.is_empty()).then(|| format!("(?i){}", regex::escape(search)));
    let mut tx = pool.begin().await?;
    let total = storage::query_scalar(format!("SELECT COUNT(*) {FILTER}"))
        .bind(channel)
        .bind(&search)
        .fetch_one(&mut *tx)
        .await?;
    let rows = storage::query(format!(
        "SELECT f.id, f.name, f.filename, s.path AS folder, f.duration_ms, f.thumbnail_path,
            json_extract(f.metadata, '$.validation_issues') AS validation_issues
         {FILTER} ORDER BY f.name COLLATE NOCASE, f.id LIMIT ?3 OFFSET ?4",
    ))
    .bind(channel)
    .bind(search)
    .bind(limit)
    .bind(offset)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let items = rows
        .iter()
        .map(file_summary)
        .collect::<storage::Result<_>>()?;

    Ok((items, total))
}

pub(crate) async fn file_detail(
    pool: &Pool,
    channel: i32,
    id: i64,
) -> storage::Result<Option<MediaFileDetail>> {
    let mut tx = pool.begin().await?;
    let Some(row) = storage::query(
        "SELECT f.*, s.path AS folder,
            json_extract(f.metadata, '$.validation_issues') AS validation_issues FROM media_files f JOIN media_sources s ON s.id = f.source_id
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
        created_at: row.try_get("created_at")?,
        file_hash: row.try_get("file_hash")?,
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
    edit: bool,
) -> storage::Result<Option<MediaFieldDetail>> {
    storage::query(
        "SELECT id, key, name, input_type,
         CASE WHEN input_type = 'password' AND ?2 = 0 THEN '{}' ELSE options END AS options
         FROM media_attributes WHERE id = ?1",
    )
    .bind(id)
    .bind(i64::from(edit))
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
    edit: bool,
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
        type_fields(json_column(&row, "fields")?, edit),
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

fn type_fields(fields: Value, edit: bool) -> Vec<MediaTypeField> {
    let Value::Array(fields) = fields else {
        return Vec::new();
    };
    let mut keys = std::collections::HashSet::new();

    fields
        .into_iter()
        .filter_map(|field| serde_json::from_value::<MediaTypeField>(field).ok())
        .filter(|field| !field.key.trim().is_empty() && keys.insert(field.key.clone()))
        .map(|mut field| {
            if !edit {
                field.options = None;
            }

            field
        })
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

pub(crate) async fn save_rules(pool: &Pool, channel: i32, rules: &[FilenameRule]) -> Result<()> {
    anyhow::ensure!(rules.len() <= 100, "Too many filename rules");
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let fields: Vec<String> = storage::query_scalar("SELECT key FROM media_attributes")
        .fetch_all(&mut *tx)
        .await?;
    let types: Vec<String> = storage::query_scalar("SELECT key FROM media_attribute_types")
        .fetch_all(&mut *tx)
        .await?;

    for (index, rule) in rules.iter().enumerate() {
        anyhow::ensure!(
            !rule.pattern.trim().is_empty() && rule.pattern.len() <= 8192,
            "Invalid pattern length in filename rule {}",
            index + 1
        );
        validate_rule(rule).with_context(|| format!("Filename rule {}", index + 1))?;
        for capture in rule.captures.values() {
            let exists = match capture {
                Capture::File { .. } => true,
                Capture::Attribute { attribute, .. } => fields.contains(attribute),
                Capture::Entry { entry_type, .. } => types.contains(entry_type),
            };
            anyhow::ensure!(
                exists,
                "Filename rule {} refers to an unknown attribute",
                index + 1
            );
        }
    }

    storage::query(
        "INSERT INTO config_media (channel_id, filename_rules) VALUES (?1, ?2)
         ON CONFLICT (channel_id) DO UPDATE SET filename_rules = excluded.filename_rules",
    )
    .bind(channel)
    .bind(storage::Json(rules))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(())
}

#[derive(Deserialize)]
pub struct NewMediaField {
    key: String,
    previous_key: Option<String>,
    name: String,
    input_type: String,
    #[serde(default = "empty_options")]
    options: Value,
}

fn empty_options() -> Value {
    json!({})
}

#[derive(Deserialize)]
pub struct NewMediaType {
    key: String,
    name: String,
    fields: Vec<NewMediaField>,
    #[serde(default)]
    removed_fields: Vec<String>,
}

fn validate_definition(key: &str, name: &str) -> Result<()> {
    anyhow::ensure!(
        !key.is_empty()
            && key.len() <= 64
            && key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')),
        "Use letters, digits, underscores or hyphens for the key"
    );
    anyhow::ensure!(
        !name.trim().is_empty() && name.chars().count() <= 128,
        "Invalid name length"
    );

    Ok(())
}

impl NewMediaField {
    fn validate(&self) -> Result<()> {
        validate_definition(&self.key, &self.name)?;
        anyhow::ensure!(
            matches!(
                self.input_type.as_str(),
                "text"
                    | "textarea"
                    | "number"
                    | "date"
                    | "datetime-local"
                    | "time"
                    | "month"
                    | "week"
                    | "select"
                    | "multiselect"
                    | "checkbox"
                    | "radio"
                    | "range"
                    | "color"
                    | "email"
                    | "tel"
                    | "url"
                    | "search"
                    | "file"
                    | "hidden"
                    | "password"
            ),
            "Unsupported input type"
        );
        anyhow::ensure!(
            self.options.is_object(),
            "Field options must be a JSON object"
        );

        if matches!(self.input_type.as_str(), "select" | "multiselect" | "radio") {
            let choices = self.options["choices"]
                .as_array()
                .context("Choices are required")?;
            anyhow::ensure!(
                !choices.is_empty()
                    && choices.iter().all(|choice| {
                        choice["value"]
                            .as_str()
                            .is_some_and(|value| !value.trim().is_empty())
                            && choice["label"]
                                .as_str()
                                .is_some_and(|label| !label.trim().is_empty())
                    }),
                "Each choice requires a value and a label"
            );
        }

        Ok(())
    }
}

pub(crate) async fn create_field(pool: &Pool, field: NewMediaField) -> Result<i64> {
    field.validate()?;
    Ok(storage::query_scalar(
        "INSERT INTO media_attributes (key, name, input_type, options) VALUES (?1, ?2, ?3, ?4) RETURNING id",
    )
    .bind(&field.key).bind(field.name.trim()).bind(&field.input_type).bind(storage::Json(field.options))
    .fetch_one(pool).await?)
}

pub(crate) async fn create_type(pool: &Pool, definition: NewMediaType) -> Result<i64> {
    let fields = definition.validated_fields()?;

    Ok(storage::query_scalar(
        "INSERT INTO media_attribute_types (key, name, fields) VALUES (?1, ?2, ?3) RETURNING id",
    )
    .bind(&definition.key)
    .bind(definition.name.trim())
    .bind(storage::Json(fields))
    .fetch_one(pool)
    .await?)
}

impl NewMediaType {
    fn validated_fields(&self) -> Result<Vec<Value>> {
        validate_definition(&self.key, &self.name)?;
        anyhow::ensure!(
            (1..=64).contains(&self.fields.len()),
            "An attribute type requires between 1 and 64 fields"
        );
        let mut keys = std::collections::HashSet::new();
        let mut fields = Vec::new();

        for field in &self.fields {
            field.validate()?;
            anyhow::ensure!(keys.insert(&field.key), "Duplicate field key {}", field.key);
            fields.push(json!({"key": field.key, "name": field.name.trim(), "input_type": field.input_type, "options": field.options}));
        }

        Ok(fields)
    }
}

pub(crate) async fn update_field(pool: &Pool, id: i64, field: NewMediaField) -> Result<bool> {
    field.validate()?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let old: Option<(String, String)> =
        storage::query_as("SELECT key, input_type FROM media_attributes WHERE id = ?1")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some((old_key, old_type)) = old else {
        return Ok(false);
    };

    if old_type != field.input_type {
        let used: i64 = storage::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM media_file_attributes WHERE attribute_id = ?1 AND value <> 'null')"
        ).bind(id).fetch_one(&mut *tx).await?;
        anyhow::ensure!(
            used == 0,
            "The input type cannot change while the attribute has assigned values"
        );
    }

    storage::query(
        "UPDATE media_attributes SET key = ?1, name = ?2, input_type = ?3, options = ?4 WHERE id = ?5",
    )
    .bind(&field.key)
    .bind(field.name.trim())
    .bind(&field.input_type)
    .bind(storage::Json(field.options))
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if old_key != field.key {
        rewrite_capture_target(&mut tx, false, &old_key, Some(&field.key)).await?;
    }
    tx.commit().await?;

    Ok(true)
}

pub(crate) async fn update_type(pool: &Pool, id: i64, definition: NewMediaType) -> Result<bool> {
    let mut fields = definition.validated_fields()?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let old: Option<(String, storage::Json<Value>)> =
        storage::query_as("SELECT key, fields FROM media_attribute_types WHERE id = ?1")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some((old_key, old_fields)) = old else {
        return Ok(false);
    };

    let old_import_fields = entry_import_fields(old_fields.0.as_array().map_or(&[], Vec::as_slice));
    for (field, draft) in fields.iter_mut().zip(&definition.fields) {
        let prior = draft.previous_key.as_deref().unwrap_or(&draft.key);
        if let Some((role, _)) = old_import_fields
            .iter()
            .find(|(_, field)| field["key"].as_str() == Some(prior))
        {
            field["import_role"] = json!(role.key());
        }
    }

    let old_fields = type_fields(old_fields.0, false);
    let mut renamed = Vec::new();
    let mut previous = HashSet::new();
    for field in &definition.fields {
        let prior = field.previous_key.as_deref().unwrap_or(&field.key);
        if field.previous_key.is_some() {
            anyhow::ensure!(
                old_fields.iter().any(|old| old.key == prior),
                "Unknown previous field {prior}"
            );
        }

        anyhow::ensure!(previous.insert(prior), "Multiple fields refer to {prior}");
    }

    let removed: HashSet<_> = definition
        .removed_fields
        .iter()
        .map(String::as_str)
        .collect();
    for key in &removed {
        anyhow::ensure!(
            old_fields.iter().any(|old| old.key == *key),
            "Unknown removed field {key}"
        );
        anyhow::ensure!(
            !previous.contains(key),
            "Field {key} is both retained and removed"
        );
    }

    for old in &old_fields {
        if removed.contains(old.key.as_str()) {
            continue;
        }

        let new = definition
            .fields
            .iter()
            .find(|field| field.previous_key.as_deref().unwrap_or(&field.key) == old.key)
            .with_context(|| format!("Missing existing field {}", old.key))?;

        if new.key != old.key {
            renamed.push((old.key.as_str(), new.key.as_str()));
        }

        if old.input_type.as_deref().unwrap_or("text") != new.input_type {
            let used: i64 = storage::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM media_attribute_entries e, json_each(e.values_json) v
                 WHERE e.type_id = ?1 AND v.key = ?2 AND v.type <> 'null')",
            )
            .bind(id)
            .bind(&old.key)
            .fetch_one(&mut *tx)
            .await?;
            anyhow::ensure!(used == 0, "Field {} has assigned values", old.key);
        }
    }

    if !renamed.is_empty() || !removed.is_empty() {
        rewrite_entry_fields(&mut tx, id, &renamed, &removed).await?;
    }

    storage::query(
        "UPDATE media_attribute_types SET key = ?1, name = ?2, fields = ?3 WHERE id = ?4",
    )
    .bind(&definition.key)
    .bind(definition.name.trim())
    .bind(storage::Json(fields))
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if old_key != definition.key {
        rewrite_capture_target(&mut tx, true, &old_key, Some(&definition.key)).await?;
    }

    tx.commit().await?;

    Ok(true)
}

async fn rewrite_entry_fields(
    connection: &mut Connection,
    type_id: i64,
    renamed: &[(&str, &str)],
    removed: &HashSet<&str>,
) -> Result<()> {
    let rows: Vec<(i64, storage::Json<serde_json::Map<String, Value>>)> =
        storage::query_as("SELECT id, values_json FROM media_attribute_entries WHERE type_id = ?1")
            .bind(type_id)
            .fetch_all(&mut *connection)
            .await?;

    for (id, storage::Json(mut values)) in rows {
        let mut changed = false;
        for key in removed {
            changed |= values.remove(*key).is_some();
        }

        let moved: Vec<_> = renamed
            .iter()
            .filter_map(|(old, new)| values.remove(*old).map(|value| (*new, value)))
            .collect();

        for (key, value) in moved {
            anyhow::ensure!(
                !values.contains_key(key),
                "Field {key} already has a stored value"
            );
            values.insert(key.to_owned(), value);
            changed = true;
        }

        if changed {
            storage::query("UPDATE media_attribute_entries SET values_json = ?1 WHERE id = ?2")
                .bind(storage::Json(values))
                .bind(id)
                .execute(&mut *connection)
                .await?;
        }
    }

    Ok(())
}

async fn rewrite_capture_target(
    connection: &mut Connection,
    is_type: bool,
    old: &str,
    new: Option<&str>,
) -> Result<()> {
    let channels: Vec<(i32, storage::Json<Vec<FilenameRule>>)> =
        storage::query_as("SELECT channel_id, filename_rules FROM config_media")
            .fetch_all(&mut *connection)
            .await?;

    for (channel, storage::Json(mut rules)) in channels {
        let mut changed = false;

        rules.retain_mut(|rule| {
            let count = rule.captures.len();
            rule.captures.retain(|_, capture| {
                let key = match capture {
                    Capture::Attribute { attribute, .. } if !is_type => attribute,
                    Capture::Entry { entry_type, .. } if is_type => entry_type,
                    _ => return true,
                };
                if key != old {
                    return true;
                }

                changed = true;
                if let Some(new) = new {
                    *key = new.to_owned();
                    true
                } else {
                    false
                }
            });
            count == 0 || !rule.captures.is_empty()
        });

        if changed {
            storage::query("UPDATE config_media SET filename_rules = ?1 WHERE channel_id = ?2")
                .bind(storage::Json(rules))
                .bind(channel)
                .execute(&mut *connection)
                .await?;
        }
    }

    Ok(())
}

pub(crate) async fn delete_definition(pool: &Pool, id: i64, is_type: bool) -> Result<bool> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let sql = if is_type {
        "DELETE FROM media_attribute_types WHERE id = ?1 RETURNING key"
    } else {
        "DELETE FROM media_attributes WHERE id = ?1 RETURNING key"
    };
    let key: Option<String> = storage::query_scalar(sql)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(key) = key else {
        return Ok(false);
    };

    rewrite_capture_target(&mut tx, is_type, &key, None).await?;
    tx.commit().await?;

    Ok(true)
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

    #[test]
    fn validates_typed_entry_labels() {
        let fields = [json!({"key":"episode", "input_type":"number", "options":{"min":1}})];

        assert_eq!(entry_values(&fields, "02").unwrap(), json!({"episode":2.0}));
        assert!(entry_values(&fields, "abc").is_err());
        assert!(entry_values(&fields, "0").is_err());
    }
}
