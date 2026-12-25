use serde_json::Value;
use sqlx::{AnyConnection, AnyPool};

use crate::{
    db::{
        handles::db_migrate,
        models::{ConfigDump, SettingsRow},
    },
    utils::errors::ProcessError,
};

use super::{export, invalid, quote_column, snapshot, tables, validation::validate};

async fn insert_rows(
    connection: &mut AnyConnection,
    table: &str,
    rows: &[SettingsRow],
) -> Result<(), ProcessError> {
    for row in rows {
        // validate() matched every key against the local schema and table
        // names against TABLES. Only those identifiers enter SQL; values bind.
        let names: Vec<_> = row.keys().map(|name| quote_column(name)).collect();
        let mut parameter = 0;
        let placeholders = row
            .values()
            .map(|value| {
                if value.is_null() {
                    "NULL".to_owned()
                } else {
                    parameter += 1;
                    format!("${parameter}")
                }
            })
            .collect::<Vec<_>>();
        let sql = format!(
            "INSERT INTO \"{table}\" ({}) VALUES ({})",
            names.join(","),
            placeholders.join(",")
        );
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()));

        for value in row.values() {
            query = match value {
                Value::Null => query,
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

/// Restore only into an untouched, migrated database. Every write is transactional.
pub async fn restore(pool: &AnyPool, mut dump: ConfigDump) -> Result<(), ProcessError> {
    let baseline = crate::db::pool_options()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await?;

    db_migrate(&baseline).await?;

    let pristine = export(&baseline).await?;
    let mut connection = pool.acquire().await?;
    let postgres = connection.backend_name() == "PostgreSQL";
    let mut transaction = if postgres {
        use sqlx::Connection;

        let mut transaction = connection.begin().await?;
        crate::db::handles::configuration::lock_channel_configuration(&mut transaction).await?;
        let locks = tables::TABLES.join(", ");
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "LOCK TABLE {locks} IN EXCLUSIVE MODE"
        )))
        .execute(&mut *transaction)
        .await?;

        transaction
    } else {
        use sqlx::Connection;

        connection.begin_with("BEGIN IMMEDIATE").await?
    };

    if let Some(users) = dump.tables.get_mut("auth_user") {
        for user in users {
            // Regenerate the login generation when a user is restored.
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
    validate(&mut transaction, &dump).await?;

    if snapshot(&mut transaction).await?.tables != pristine.tables {
        return Err(invalid(
            "Settings import requires a fresh, unconfigured database",
        ));
    }

    if dump.tables["auth_roles"] != pristine.tables["auth_roles"] {
        return Err(invalid("Unsupported authorization roles in settings dump"));
    }

    if !postgres {
        sqlx::query("PRAGMA defer_foreign_keys = ON")
            .execute(&mut *transaction)
            .await?;
    }
    sqlx::query("DELETE FROM channels")
        .execute(&mut *transaction)
        .await?;

    let secret: String = sqlx::query_scalar("SELECT secret FROM config_global WHERE id = 1")
        .fetch_one(&mut *transaction)
        .await?;

    sqlx::query("DELETE FROM config_global")
        .execute(&mut *transaction)
        .await?;
    sqlx::query("DELETE FROM auth_roles")
        .execute(&mut *transaction)
        .await?;
    dump.tables.get_mut("config_global").unwrap()[0].insert("secret".into(), Value::from(secret));

    for &table in tables::TABLES {
        insert_rows(&mut transaction, table, &dump.tables[table]).await?;
    }

    if postgres {
        // Explicit imported IDs do not advance PostgreSQL identity sequences.
        for table in [
            "channels",
            "auth_user",
            "auth_user_channels",
            "config",
            "config_text_presets",
            "config_live_input",
            "config_output",
            "config_output_audio",
        ] {
            let (sequence, next): (String, i64) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT quote_ident(n.nspname) || '.' || quote_ident(c.relname),
                    (SELECT COALESCE(MAX(id), 0) + 1 FROM {table})
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                 WHERE c.oid = pg_get_serial_sequence($1, 'id')::regclass"
            )))
            .bind(table)
            .fetch_one(&mut *transaction)
            .await?;

            // The catalog quotes the sequence identifier, and the restart
            // value is an integer. RESTART rolls back with the imported rows.
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "ALTER SEQUENCE {sequence} RESTART WITH {next}"
            )))
            .execute(&mut *transaction)
            .await?;
        }
    } else {
        let broken = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&mut *transaction)
            .await?;

        if !broken.is_empty() {
            return Err(invalid("Settings dump contains invalid relationships"));
        }
    }

    transaction.commit().await?;
    baseline.close().await;

    Ok(())
}
