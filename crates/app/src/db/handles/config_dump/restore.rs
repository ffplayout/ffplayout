use serde_json::Value;

use crate::db::storage::{self, Connection, Pool};
use crate::{
    db::{
        handles::db_migrate,
        models::{ConfigDump, SettingsRow},
    },
    utils::errors::ProcessError,
};

use super::{SQLITE_DUMP_VERSION, export, invalid, snapshot, tables, validation::validate};

async fn insert_rows(
    connection: &mut Connection,
    table: &str,
    rows: &[SettingsRow],
) -> Result<(), ProcessError> {
    for row in rows {
        // validate() matched every key against the local schema and table
        // names against TABLES. Only those identifiers enter SQL; values bind.
        let names: Vec<_> = row.keys().map(|name| format!("\"{name}\"")).collect();
        let sql = format!(
            "INSERT INTO \"{table}\" ({}) VALUES ({})",
            names.join(","),
            vec!["?"; row.len()].join(",")
        );
        let mut query = storage::query(sql.as_str());

        for value in row.values() {
            query = match value {
                Value::Null => query.bind(Option::<String>::None),
                Value::String(text) => query.bind(text),
                Value::Number(number) if number.is_i64() => query.bind(number.as_i64()),
                Value::Number(number) => query.bind(number.as_f64()),
                _ => return Err(invalid("Invalid settings value")),
            };
        }

        query.execute(&mut *connection).await?;
    }

    Ok(())
}

fn fill_legacy_fields(dump: &mut ConfigDump) {
    if let Some(users) = dump.tables.get_mut("auth_user") {
        for user in users {
            // Older dumps could include this session value. The database initializes it on insert.
            user.remove("access_version");
        }
    }

    if dump.schema_version < 11
        && let Some(processing) = dump.tables.get_mut("config_processing")
    {
        for row in processing {
            row.entry("stream_copy".to_string())
                .or_insert(Value::from(0));
            row.entry("stream_copy_audio_track".to_string())
                .or_insert(Value::from(1));
        }
    }

    if let Some(outputs) = dump.tables.get_mut("config_output") {
        for output in outputs {
            // Dumps created before forwarding contain neither column.
            if !output.contains_key("forward_listener_id") && !output.contains_key("forward_mode") {
                output.insert("forward_listener_id".into(), Value::Null);
                output.insert("forward_mode".into(), Value::from("auto"));
            }
        }
    }

    if let Some(recordings) = dump.tables.get_mut("config_recording") {
        for recording in recordings {
            recording
                .entry("surround_audio".into())
                .or_insert(Value::from(0));
        }
    }

    dump.tables
        .entry("config_graphics_schedule".into())
        .or_default();

    for table in tables::MEDIA_CATALOG_TABLES {
        dump.tables.entry(table.into()).or_default();
    }
}

fn fill_legacy_catalog(dump: &mut ConfigDump) {
    // Development dumps may predate these catalog fields even at schema version 1.
    if let Some(channels) = dump.tables.get_mut("config_media") {
        for channel in channels {
            channel
                .entry("excluded_folders".into())
                .or_insert_with(|| Value::from("[]"));
        }
    }

    if !dump.tables.contains_key("media_archive") {
        dump.tables.insert("media_archive".into(), Vec::new());
        for table in ["playlist_items", "playout_airings"] {
            for row in dump.tables.get_mut(table).into_iter().flatten() {
                row.entry("media_archive_id".into()).or_insert(Value::Null);
                if table == "playlist_items" {
                    row.entry("audio_archive_id".into()).or_insert(Value::Null);
                }
            }
        }
    }
    dump.tables.entry("media_series".into()).or_default();
    dump.tables.entry("media_categories".into()).or_default();
    for name in [
        "playlists",
        "playlist_blocks",
        "playlist_items",
        "schedule_templates",
        "playout_airings",
    ] {
        dump.tables.entry(name.into()).or_default();
    }
    if let Some(rows) = dump.tables.get_mut("config_playlist") {
        for row in rows {
            row.entry("database".into()).or_insert(Value::from(0));
        }
    }
    if let Some(attributes) = dump.tables.get_mut("media_file_attributes") {
        for attribute in attributes {
            attribute.entry("manual".into()).or_insert(Value::from(0));
        }
    }
    if let Some(files) = dump.tables.get_mut("media_files") {
        for file in files {
            for key in [
                "created_at",
                "modified_at",
                "updated_at",
                "missing_since",
                "series_id",
                "category_id",
                "season",
                "episode",
            ] {
                file.entry(key.into()).or_insert(Value::Null);
            }
            file.entry("validation_status".into())
                .or_insert_with(|| Value::from("unknown"));

            if let Some(digest) = file
                .get("file_hash")
                .and_then(Value::as_str)
                .and_then(|hash| hash.strip_prefix("xxh3-128-sampled-v1:"))
                && digest.len() == 32
                && digest
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            {
                file.insert("file_hash".into(), Value::from(digest));
            }
        }
    }
}

// A deleted category or series can still be referenced by a template or an archive.
async fn reserve_referenced_ids(connection: &mut Connection) -> Result<(), ProcessError> {
    for (kind, table) in [("series", "media_series"), ("category", "media_categories")] {
        let highest: Option<i64> = storage::query_scalar(
            "SELECT MAX(id) FROM (
                SELECT json_extract(slot.value, '$.selector.id') AS id
                FROM schedule_templates t, json_each(t.slots) slot
                WHERE json_extract(slot.value, '$.selector.kind') = ?1
                UNION ALL
                SELECT CASE WHEN ?1 = 'series' THEN series_id ELSE category_id END FROM media_archive
             )",
        )
        .bind(kind)
        .fetch_one(&mut *connection)
        .await?;

        let Some(highest) = highest else {
            continue;
        };
        let updated =
            storage::query("UPDATE sqlite_sequence SET seq = MAX(seq, ?1) WHERE name = ?2")
                .bind(highest)
                .bind(table)
                .execute(&mut *connection)
                .await?;

        if updated.rows_affected() == 0 {
            storage::query("INSERT INTO sqlite_sequence (name, seq) VALUES (?1, ?2)")
                .bind(table)
                .bind(highest)
                .execute(&mut *connection)
                .await?;
        }
    }

    Ok(())
}

/// Restore only into an untouched, migrated database. Every write is transactional.
pub async fn restore(pool: &Pool, mut dump: ConfigDump) -> Result<(), ProcessError> {
    let baseline = storage::PoolOptions::new()
        .max_connections(1)
        .connect(":memory:")
        .await?;

    db_migrate(&baseline).await?;

    let pristine = export(&baseline).await?;
    let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;

    if dump.version == SQLITE_DUMP_VERSION {
        fill_legacy_fields(&mut dump);
    }

    // Both development layouts used schema version 1. A dump with archive
    // references but no archive table is incomplete, not an older layout.
    let before_archive = dump.schema_version == 1
        && !dump.tables.contains_key("media_archive")
        && ["playlist_items", "playout_airings"].iter().all(|table| {
            dump.tables.get(*table).into_iter().flatten().all(|row| {
                !row.contains_key("media_archive_id") && !row.contains_key("audio_archive_id")
            })
        });
    if dump.version == SQLITE_DUMP_VERSION || before_archive {
        fill_legacy_catalog(&mut dump);
    }

    // Schema 1 dumps made before public XMLTV feeds must stay private.
    if let Some(rows) = dump.tables.get_mut("config_playlist") {
        for row in rows {
            row.entry("public_epg".into()).or_insert(Value::from(0));
        }
    }

    validate(&mut transaction, &dump).await?;

    if snapshot(&mut transaction).await?.tables != pristine.tables {
        return Err(invalid(
            "Settings import requires a fresh, unconfigured database",
        ));
    }

    if dump.tables["auth_roles"] != pristine.tables["auth_roles"] {
        return Err(invalid("Unsupported authorization roles in settings dump"));
    }

    storage::query("PRAGMA defer_foreign_keys = ON")
        .execute(&mut *transaction)
        .await?;
    storage::query("DELETE FROM channels")
        .execute(&mut *transaction)
        .await?;

    let secret: String = storage::query_scalar("SELECT secret FROM config_global WHERE id = 1")
        .fetch_one(&mut *transaction)
        .await?;

    storage::query("DELETE FROM config_global")
        .execute(&mut *transaction)
        .await?;
    storage::query("DELETE FROM auth_roles")
        .execute(&mut *transaction)
        .await?;
    dump.tables.get_mut("config_global").unwrap()[0].insert("secret".into(), Value::from(secret));

    for &table in tables::TABLES {
        insert_rows(&mut transaction, table, &dump.tables[table]).await?;
    }

    if !dump.tables["schedule_templates"].is_empty() || !dump.tables["media_archive"].is_empty() {
        reserve_referenced_ids(&mut transaction).await?;
    }

    let broken = storage::query("PRAGMA foreign_key_check")
        .fetch_all(&mut *transaction)
        .await?;

    if !broken.is_empty() {
        return Err(invalid("Settings dump contains invalid relationships"));
    }

    transaction.commit().await?;
    baseline.close().await;

    Ok(())
}
