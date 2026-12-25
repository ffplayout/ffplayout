//! Consistent settings snapshots and atomic restoration into an unused database.
use std::collections::BTreeMap;

use serde_json::Value;
use sqlx::{AnyConnection, AnyPool, Column, Row, TypeInfo, ValueRef};

mod restore;
mod tables;
#[cfg(test)]
mod tests;
mod validation;

use crate::{
    db::{
        begin_read_snapshot,
        models::{ConfigDump, SettingsRow},
    },
    utils::errors::ProcessError,
};

pub use restore::restore;

const FORMAT: &str = "ffplayout-settings";
const VERSION: u32 = 1;

fn invalid(message: impl Into<String>) -> ProcessError {
    ProcessError::Custom(message.into())
}

fn quote_column(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

async fn schema_version(connection: &mut AnyConnection) -> Result<i64, ProcessError> {
    Ok(
        sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations WHERE success")
            .fetch_one(connection)
            .await?,
    )
}

async fn snapshot(connection: &mut AnyConnection) -> Result<ConfigDump, ProcessError> {
    let mut tables = BTreeMap::new();

    for &table in tables::TABLES {
        // Table names are allowlisted. Quote column names returned by metadata.
        let columns = validation::columns(connection, table).await?;
        let projection = columns
            .iter()
            .map(|(name, (kind, _))| {
                let name = quote_column(name);
                if kind == "BOOLEAN" {
                    format!("CAST({name} AS BIGINT) AS {name}")
                } else {
                    name
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let order = if connection.backend_name() == "PostgreSQL" {
            // Primary keys come first so exported records have a stable order.
            match table {
                "config_graphics" => "channel_id, layer_id",
                "config_graphics_schedule" => "channel_id, layer_id, position",
                _ if columns.contains_key("id") => "id",
                _ if columns.contains_key("config_id") => "config_id",
                _ => "channel_id",
            }
        } else {
            "rowid"
        };
        let query = format!("SELECT {projection} FROM \"{table}\" ORDER BY {order}");
        let records = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
            .fetch_all(&mut *connection)
            .await?;
        let mut rows = Vec::new();

        for record in records {
            let mut row = SettingsRow::new();

            for column in record.columns() {
                let name = column.name();

                let raw = record.try_get_raw(name)?;
                let value = if raw.is_null() {
                    Value::Null
                } else {
                    match raw.type_info().name() {
                        "SMALLINT" | "INTEGER" | "BIGINT" => {
                            Value::from(record.try_get::<i64, _>(name)?)
                        }
                        "REAL" | "DOUBLE" => Value::from(record.try_get::<f64, _>(name)?),
                        "TEXT" => Value::from(record.try_get::<String, _>(name)?),
                        _ => {
                            return Err(invalid(format!(
                                "Unsupported settings type in {table}.{name}"
                            )));
                        }
                    }
                };

                row.insert(name.to_owned(), value);
            }

            rows.push(row);
        }

        tables.insert(table.to_owned(), rows);
    }

    Ok(ConfigDump {
        format: FORMAT.into(),
        version: VERSION,
        ffplayout_version: env!("CARGO_PKG_VERSION").into(),
        schema_version: schema_version(connection).await?,
        tables,
    })
}

/// Read all records within one snapshot, without resolving paths or loading media.
pub async fn export(pool: &AnyPool) -> Result<ConfigDump, ProcessError> {
    let mut transaction = begin_read_snapshot(pool).await?;
    let dump = snapshot(&mut transaction).await?;

    transaction.commit().await?;

    Ok(dump)
}
