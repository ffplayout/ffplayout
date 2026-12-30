use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::db::{
    models::media_catalog::MediaEntry,
    storage::{self, Connection, Pool, Row},
};

use super::{
    Capture, FilenameRule, apply_captures, attribute_value, entry, type_fields, validate_rule,
};

#[derive(Default, Deserialize)]
pub struct CatalogFileEdit {
    pub name: String,
    pub description: String,
    pub category_assignment: Option<CategoryAssignment>,
    #[serde(default)]
    pub attributes: BTreeMap<i64, Value>,
    #[serde(default)]
    pub entries: BTreeMap<i64, Vec<i64>>,
    pub episode_assignment: Option<EpisodeAssignment>,
}

#[derive(Deserialize)]
pub struct CategoryAssignment {
    category_id: Option<i64>,
}

#[derive(Deserialize)]
pub struct EpisodeAssignment {
    series_id: Option<i64>,
    season: Option<u32>,
    episode: Option<u32>,
}

pub(crate) async fn update_file_details(
    pool: &Pool,
    channel: i32,
    id: i64,
    edit: CatalogFileEdit,
    global_admin: bool,
) -> Result<bool> {
    let name = edit.name.trim();

    anyhow::ensure!(
        !name.is_empty()
            && name.chars().count() <= 512
            && edit.description.chars().count() <= 16_384,
        "Invalid catalog name or description length"
    );
    anyhow::ensure!(
        edit.attributes.len() <= 256 && edit.entries.len() <= 100,
        "Too many catalog values"
    );

    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let updated = storage::query(
        "UPDATE media_files SET name = ?1, description = ?2,
            updated_at = ?5,
            metadata = json_set(metadata,
                '$.manual_name', CASE WHEN name <> ?1 THEN 1 ELSE json_extract(metadata, '$.manual_name') END,
                '$.manual_description', CASE WHEN description <> ?2 THEN 1 ELSE json_extract(metadata, '$.manual_description') END)
         WHERE id = ?3
         AND source_id IN (SELECT id FROM media_sources WHERE channel_id = ?4)",
    )
    .bind(name)
    .bind(&edit.description)
    .bind(id)
    .bind(channel)
    .bind(jiff::Timestamp::now().as_millisecond())
    .execute(&mut *tx)
    .await?;

    if updated.rows_affected() == 0 {
        return Ok(false);
    }

    if let Some(assignment) = edit.category_assignment {
        if let Some(category) = assignment.category_id {
            let exists: bool = storage::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM media_categories WHERE id = ?1 AND channel_id = ?2)",
            )
            .bind(category)
            .bind(channel)
            .fetch_one(&mut *tx)
            .await?;

            anyhow::ensure!(exists, "Unknown media category");
        }

        storage::query("UPDATE media_files SET category_id = ?1 WHERE id = ?2")
            .bind(assignment.category_id)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }

    if let Some(assignment) = edit.episode_assignment {
        if let Some(series) = assignment.series_id {
            let exists: bool = storage::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM media_series WHERE id = ?1 AND channel_id = ?2)",
            )
            .bind(series)
            .bind(channel)
            .fetch_one(&mut *tx)
            .await?;
            anyhow::ensure!(exists, "Series not found in this channel");
        }
        storage::query(
            "UPDATE media_files SET series_id = ?1, season = ?2, episode = ?3,
             metadata = json_set(metadata, '$.manual_series', 1, '$.manual_season', 1, '$.manual_episode', 1)
             WHERE id = ?4",
        )
        .bind(assignment.series_id).bind(assignment.season).bind(assignment.episode).bind(id)
        .execute(&mut *tx).await?;
    }

    for (attribute, value) in edit.attributes {
        let (kind, storage::Json(options)): (String, storage::Json<Value>) =
            storage::query_as("SELECT input_type, options FROM media_attributes WHERE id = ?1")
                .bind(attribute)
                .fetch_optional(&mut *tx)
                .await?
                .context("Media attribute not found")?;
        let value = validate_editor_value(&kind, &options, value)
            .with_context(|| format!("Invalid value for media attribute {attribute}"))?;

        storage::query(
            "INSERT INTO media_file_attributes (file_id, attribute_id, value, manual) VALUES (?1, ?2, ?3, 1)
             ON CONFLICT(file_id, attribute_id) DO UPDATE SET value = excluded.value, manual = 1",
        )
        .bind(id).bind(attribute).bind(storage::Json(value)).execute(&mut *tx).await?;
    }

    let storage::Json(mut manual_entries): storage::Json<Vec<i64>> = storage::query_scalar(
        "SELECT COALESCE(json_extract(metadata, '$.manual_entries'), '[]') FROM media_files WHERE id = ?1",
    ).bind(id).fetch_one(&mut *tx).await?;
    for (kind, mut entries) in edit.entries {
        anyhow::ensure!(
            entries.len() <= 256,
            "Too many entries for one attribute type"
        );
        entries.sort_unstable();
        entries.dedup();
        let visible: i64 = storage::query_scalar(
            "SELECT COUNT(*) FROM media_attribute_entries e WHERE e.type_id = ?1
               AND e.id IN (SELECT value FROM json_each(?2))
               AND (?3 OR EXISTS (
                  SELECT 1 FROM media_file_attribute_entries link
                  JOIN media_files f ON f.id = link.file_id JOIN media_sources s ON s.id = f.source_id
                  WHERE link.entry_id = e.id AND s.channel_id = ?4
               ))",
        )
        .bind(kind).bind(storage::Json(&entries)).bind(global_admin).bind(channel)
        .fetch_one(&mut *tx).await?;

        anyhow::ensure!(
            visible as usize == entries.len(),
            "Unknown or inaccessible media entry"
        );
        let type_exists: bool = storage::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM media_attribute_types WHERE id = ?1)",
        )
        .bind(kind)
        .fetch_one(&mut *tx)
        .await?;
        anyhow::ensure!(type_exists, "Media entry type not found");
        storage::query(
            "DELETE FROM media_file_attribute_entries WHERE file_id = ?1 AND entry_id IN (
                SELECT id FROM media_attribute_entries WHERE type_id = ?2
             )",
        )
        .bind(id)
        .bind(kind)
        .execute(&mut *tx)
        .await?;
        storage::query(
            "INSERT INTO media_file_attribute_entries (file_id, entry_id)
             SELECT ?1, value FROM json_each(?2)",
        )
        .bind(id)
        .bind(storage::Json(entries))
        .execute(&mut *tx)
        .await?;
        manual_entries.push(kind);
    }

    manual_entries.sort_unstable();
    manual_entries.dedup();
    storage::query(
        "UPDATE media_files SET metadata = json_set(metadata, '$.manual_entries', json(?1)) WHERE id = ?2",
    )
    .bind(storage::Json(manual_entries)).bind(id).execute(&mut *tx).await?;
    tx.commit().await?;

    Ok(true)
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct FilenameRuleChange {
    field: String,
    before: Value,
    after: Value,
}

pub(crate) async fn reapply_filename_rules(
    pool: &Pool,
    channel: i32,
    id: i64,
    confirmed: Option<Vec<FilenameRuleChange>>,
) -> Result<Option<Vec<FilenameRuleChange>>> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let filename: Option<String> = storage::query_scalar(
        "SELECT f.filename FROM media_files f JOIN media_sources s ON s.id = f.source_id
         WHERE f.id = ?1 AND s.channel_id = ?2",
    )
    .bind(id)
    .bind(channel)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(filename) = filename else {
        return Ok(None);
    };
    let rules: Option<storage::Json<Vec<FilenameRule>>> =
        storage::query_scalar("SELECT filename_rules FROM config_media WHERE channel_id = ?1")
            .bind(channel)
            .fetch_optional(&mut *tx)
            .await?;
    let rules = rules.map(|rules| rules.0).unwrap_or_default();
    let stem = Path::new(&filename)
        .file_stem()
        .and_then(|part| part.to_str())
        .unwrap_or(&filename);
    let mut mapped = Vec::new();

    for rule in &rules {
        let regex = validate_rule(rule)?;
        if let Some(matches) = regex.captures(stem) {
            mapped.extend(rule.captures.iter().filter_map(|(name, target)| {
                let value = matches.name(name)?.as_str().trim();
                (!value.is_empty()).then_some((target, value))
            }));
            break;
        }
    }

    let before = filename_rule_values(&mut tx, id).await?;

    storage::query("SAVEPOINT filename_rule_preview")
        .execute(&mut *tx)
        .await?;
    apply_filename_rule(&mut tx, id, mapped.clone()).await?;

    let mut after = filename_rule_values(&mut tx, id).await?;
    let mut changes = Vec::new();
    let mut changed_targets = BTreeSet::new();

    for (target, (field, before, private)) in before {
        let after_value = after
            .remove(&target)
            .map_or(Value::Null, |(_, value, _)| value);
        if before != after_value {
            changed_targets.insert(target);
            changes.push(FilenameRuleChange {
                field,
                before: preview_rule_value(before, private),
                after: preview_rule_value(after_value, private),
            });
        }
    }

    for (target, (field, value, private)) in after {
        if !value.is_null() {
            changed_targets.insert(target);
            changes.push(FilenameRuleChange {
                field,
                before: Value::Null,
                after: preview_rule_value(value, private),
            });
        }
    }
    changes.sort_by(|left, right| left.field.cmp(&right.field));

    if let Some(confirmed) = confirmed {
        anyhow::ensure!(
            confirmed == changes,
            "Filename rules or catalog values changed. Preview the changes again."
        );
        if changes.is_empty() {
            tx.rollback().await?;
        } else {
            // Replay only the captures that changed a value. The preview also
            // unlocked unchanged fields, which must keep their manual flags.
            storage::query("ROLLBACK TO filename_rule_preview")
                .execute(&mut *tx)
                .await?;
            storage::query("RELEASE filename_rule_preview")
                .execute(&mut *tx)
                .await?;
            mapped.retain(|(capture, _)| {
                changed_targets.contains(&match capture {
                    Capture::File { file_field } => (RuleTarget::File, file_field.clone()),
                    Capture::Attribute { attribute, .. } => {
                        (RuleTarget::Attribute, attribute.clone())
                    }
                    Capture::Entry { entry_type, .. } => (RuleTarget::Entry, entry_type.clone()),
                })
            });
            apply_filename_rule(&mut tx, id, mapped).await?;
            storage::query("UPDATE media_files SET updated_at = ?1 WHERE id = ?2")
                .bind(jiff::Timestamp::now().as_millisecond())
                .bind(id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
        }
    } else {
        tx.rollback().await?;
    }

    Ok(Some(changes))
}

async fn apply_filename_rule(
    connection: &mut Connection,
    id: i64,
    mapped: Vec<(&Capture, &str)>,
) -> Result<()> {
    let storage::Json(mut manual_entries): storage::Json<Vec<i64>> = storage::query_scalar(
        "SELECT COALESCE(json_extract(metadata, '$.manual_entries'), '[]') FROM media_files WHERE id = ?1",
    ).bind(id).fetch_one(&mut *connection).await?;

    for (capture, value) in &mapped {
        match capture {
            Capture::File { file_field } => {
                storage::query(
                    "UPDATE media_files SET metadata = json_remove(metadata, ?1) WHERE id = ?2",
                )
                .bind(format!("$.manual_{file_field}"))
                .bind(id)
                .execute(&mut *connection)
                .await?;
                if file_field == "name" {
                    storage::query("UPDATE media_files SET name = ?1 WHERE id = ?2")
                        .bind(*value)
                        .bind(id)
                        .execute(&mut *connection)
                        .await?;
                }
            }
            Capture::Attribute { attribute, .. } => {
                storage::query(
                    "UPDATE media_file_attributes SET manual = 0 WHERE file_id = ?1 AND attribute_id IN (
                       SELECT id FROM media_attributes WHERE key = ?2
                     )",
                ).bind(id).bind(attribute).execute(&mut *connection).await?;
            }
            Capture::Entry { entry_type, .. } => {
                let kind: Option<i64> =
                    storage::query_scalar("SELECT id FROM media_attribute_types WHERE key = ?1")
                        .bind(entry_type)
                        .fetch_optional(&mut *connection)
                        .await?;
                manual_entries.retain(|id| Some(*id) != kind);
            }
        }
    }

    storage::query("UPDATE media_files SET metadata = json_set(metadata, '$.manual_entries', json(?1)) WHERE id = ?2")
        .bind(storage::Json(manual_entries)).bind(id).execute(&mut *connection).await?;
    apply_captures(connection, id, mapped).await
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum RuleTarget {
    File,
    Attribute,
    Entry,
}

type RuleValues = BTreeMap<(RuleTarget, String), (String, Value, bool)>;

fn preview_rule_value(value: Value, private: bool) -> Value {
    if private && !value.is_null() {
        json!("•••")
    } else {
        value
    }
}

async fn filename_rule_values(connection: &mut Connection, id: i64) -> storage::Result<RuleValues> {
    let row = storage::query(
        "SELECT f.name, f.description, f.season, f.episode, s.name AS series FROM media_files f
         LEFT JOIN media_series s ON f.series_id = s.id WHERE f.id = ?1",
    )
    .bind(id)
    .fetch_one(&mut *connection)
    .await?;
    let mut values = BTreeMap::new();

    for field in ["name", "description", "series"] {
        values.insert(
            (RuleTarget::File, field.to_owned()),
            (
                field.to_owned(),
                json!(row.try_get::<Option<String>, _>(field)?),
                false,
            ),
        );
    }
    for field in ["season", "episode"] {
        values.insert(
            (RuleTarget::File, field.to_owned()),
            (
                field.to_owned(),
                json!(row.try_get::<Option<i64>, _>(field)?),
                false,
            ),
        );
    }
    let attributes: Vec<(String, String, String, storage::Json<Value>)> = storage::query_as(
        "SELECT a.key, a.name, a.input_type, v.value
         FROM media_file_attributes v JOIN media_attributes a ON v.attribute_id = a.id WHERE v.file_id = ?1",
    ).bind(id).fetch_all(&mut *connection).await?;
    for (key, name, kind, storage::Json(value)) in attributes {
        let label = format!("Attribute: {name} ({key})");
        values.insert(
            (RuleTarget::Attribute, key),
            (label, value, kind == "password"),
        );
    }
    let entries = storage::query(
        "SELECT e.id, t.id AS type_id, t.key, t.name, t.fields, e.values_json
         FROM media_file_attribute_entries link
         JOIN media_attribute_entries e ON e.id = link.entry_id
         JOIN media_attribute_types t ON t.id = e.type_id
         WHERE link.file_id = ?1 ORDER BY t.id, e.position, e.id",
    )
    .bind(id)
    .fetch_all(&mut *connection)
    .await?;
    for row in &entries {
        let entry = entry(row)?;
        let label = format!("{} ({})", entry.definition.name, entry.definition.key);
        let (_, group, _) = values
            .entry((RuleTarget::Entry, entry.definition.key))
            .or_insert_with(|| (label, Value::Array(Vec::new()), false));
        if let Some(group) = group.as_array_mut() {
            group.push(entry.values);
        }
    }

    Ok(values)
}

fn validate_editor_value(kind: &str, options: &Value, value: Value) -> Result<Value> {
    match (kind, value) {
        (_, Value::Null) => Ok(Value::Null),
        ("checkbox", value @ Value::Bool(_)) => Ok(value),
        ("number" | "range", Value::Number(number)) => {
            attribute_value(kind, options, &number.to_string(), None)
        }
        ("multiselect", Value::Array(values)) => values
            .into_iter()
            .map(|value| {
                let choice = value.as_str().context("Expected an attribute choice")?;
                attribute_value("select", options, choice, None)
            })
            .collect::<Result<Vec<_>>>()
            .map(Value::Array),
        ("checkbox" | "number" | "range" | "multiselect", _) => {
            bail!("Unexpected attribute value type")
        }
        (_, Value::String(value)) => {
            anyhow::ensure!(
                value.chars().count() <= 16_384,
                "Attribute value is too long"
            );
            attribute_value(kind, options, &value, None)
        }
        _ => bail!("Expected an attribute value"),
    }
}

pub(crate) async fn bulk_attribute_value(
    pool: &Pool,
    channel: i32,
    mut files: Vec<i64>,
    attribute: i64,
    value: Value,
) -> Result<()> {
    anyhow::ensure!(
        !files.is_empty() && files.len() <= 100,
        "Select between 1 and 100 files"
    );
    files.sort_unstable();
    files.dedup();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let (kind, storage::Json(options)): (String, storage::Json<Value>) =
        storage::query_as("SELECT input_type, options FROM media_attributes WHERE id = ?1")
            .bind(attribute)
            .fetch_optional(&mut *tx)
            .await?
            .context("Media attribute not found")?;
    let value = validate_editor_value(&kind, &options, value)?;
    let count: i64 = storage::query_scalar(
        "SELECT COUNT(*) FROM media_files f JOIN media_sources s ON s.id = f.source_id
         WHERE s.channel_id = ?1 AND f.id IN (SELECT value FROM json_each(?2))",
    )
    .bind(channel)
    .bind(storage::Json(&files))
    .fetch_one(&mut *tx)
    .await?;

    anyhow::ensure!(
        count as usize == files.len(),
        "Unknown or inaccessible catalog file"
    );
    storage::query(
        "INSERT INTO media_file_attributes (file_id, attribute_id, value, manual)
         SELECT value, ?1, ?2, 1 FROM json_each(?3) WHERE true
         ON CONFLICT(file_id, attribute_id) DO UPDATE SET value = excluded.value, manual = 1",
    )
    .bind(attribute)
    .bind(storage::Json(value))
    .bind(storage::Json(&files))
    .execute(&mut *tx)
    .await?;
    storage::query(
        "UPDATE media_files SET updated_at = ?1 WHERE id IN (SELECT value FROM json_each(?2))",
    )
    .bind(jiff::Timestamp::now().as_millisecond())
    .bind(storage::Json(files))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(())
}

#[derive(Serialize)]
pub struct CatalogEntryRecord {
    #[serde(flatten)]
    entry: MediaEntry,
    position: i64,
    usage_count: i64,
}

pub(crate) async fn search_entries(
    pool: &Pool,
    channel: i32,
    all_entries: bool,
    kind: i64,
    search: &str,
    offset: i64,
    limit: i64,
) -> storage::Result<Vec<CatalogEntryRecord>> {
    let search = (!search.is_empty()).then(|| format!("(?i){}", regex::escape(search)));
    storage::query(
        "SELECT e.id, t.id AS type_id, t.key, t.name, t.fields, e.values_json, e.position,
            (SELECT COUNT(*) FROM media_file_attribute_entries link
             JOIN media_files f ON f.id = link.file_id JOIN media_sources s ON s.id = f.source_id
             WHERE link.entry_id = e.id AND (?3 OR s.channel_id = ?4)) AS usage_count
         FROM media_attribute_entries e JOIN media_attribute_types t ON t.id = e.type_id
         WHERE e.type_id = ?1 AND (?2 IS NULL OR EXISTS (
            SELECT 1 FROM json_each(t.fields) field
            JOIN json_each(e.values_json) v ON v.key = json_extract(field.value, '$.key')
            WHERE field.type = 'object'
              AND COALESCE(json_extract(field.value, '$.input_type'), '') <> 'password'
              AND regexp(?2, CAST(v.value AS TEXT))
         ))
         AND (?3 OR EXISTS (
            SELECT 1 FROM media_file_attribute_entries link
            JOIN media_files f ON f.id = link.file_id JOIN media_sources s ON s.id = f.source_id
            WHERE link.entry_id = e.id AND s.channel_id = ?4
         ))
         ORDER BY e.position, e.id LIMIT ?5 OFFSET ?6",
    )
    .bind(kind)
    .bind(search)
    .bind(all_entries)
    .bind(channel)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await?
    .iter()
    .map(|row| {
        Ok(CatalogEntryRecord {
            entry: entry(row)?,
            position: row.try_get("position")?,
            usage_count: row.try_get("usage_count")?,
        })
    })
    .collect()
}

#[derive(Deserialize)]
pub struct CatalogEntryEdit {
    values: BTreeMap<String, Value>,
    position: i64,
}

pub(crate) async fn save_entry(
    pool: &Pool,
    kind: i64,
    id: Option<i64>,
    edit: CatalogEntryEdit,
) -> Result<Option<i64>> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let storage::Json(fields): storage::Json<Value> =
        storage::query_scalar("SELECT fields FROM media_attribute_types WHERE id = ?1")
            .bind(kind)
            .fetch_optional(&mut *tx)
            .await?
            .context("Media entry type not found")?;
    let fields = type_fields(fields, true);
    let mut values: BTreeMap<String, Value> = match id {
        Some(id) => {
            let existing: Option<storage::Json<BTreeMap<String, Value>>> = storage::query_scalar(
                "SELECT values_json FROM media_attribute_entries WHERE id = ?1 AND type_id = ?2",
            )
            .bind(id)
            .bind(kind)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(storage::Json(values)) = existing else {
                return Ok(None);
            };
            values
        }
        None => BTreeMap::new(),
    };

    for (key, value) in edit.values {
        let definition = fields
            .iter()
            .find(|field| field.key == key)
            .context("Unknown media entry field")?;
        let field_type = definition.input_type.as_deref().unwrap_or("text");
        let value = validate_editor_value(
            field_type,
            definition.options.as_ref().unwrap_or(&Value::Null),
            value,
        )
        .with_context(|| format!("Invalid value for entry field {key}"))?;

        values.insert(key, value);
    }

    anyhow::ensure!(
        values.values().any(|value| !value.is_null()),
        "An entry needs at least one value"
    );
    let saved = match id {
        Some(id) => storage::query_scalar(
            "UPDATE media_attribute_entries SET values_json = ?1, position = ?2
             WHERE type_id = ?3 AND id = ?4 RETURNING id",
        )
        .bind(storage::Json(values)).bind(edit.position).bind(kind).bind(id)
        .fetch_optional(&mut *tx).await?,
        None => storage::query_scalar(
            "INSERT INTO media_attribute_entries (values_json, position, type_id) VALUES (?1, ?2, ?3) RETURNING id",
        )
        .bind(storage::Json(values)).bind(edit.position).bind(kind)
        .fetch_optional(&mut *tx).await?,
    };
    tx.commit().await?;

    Ok(saved)
}

pub(crate) async fn delete_entry(pool: &Pool, kind: i64, id: i64) -> storage::Result<bool> {
    let result =
        storage::query("DELETE FROM media_attribute_entries WHERE type_id = ?1 AND id = ?2")
            .bind(kind)
            .bind(id)
            .execute(pool)
            .await?;

    Ok(result.rows_affected() != 0)
}
