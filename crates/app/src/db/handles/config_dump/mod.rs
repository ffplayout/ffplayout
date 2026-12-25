//! Consistent settings snapshots and atomic restoration into an unused database.
use std::collections::BTreeMap;

use serde_json::Value;
use turso_sql::{SqliteConnection, SqlitePool};

mod restore;
mod tables;
#[cfg(test)]
mod tests;
mod validation;

use crate::{
    db::models::{ConfigDump, SettingsRow},
    utils::errors::ProcessError,
};

pub use restore::restore;

const FORMAT: &str = "ffplayout-settings";
const VERSION: u32 = 1;

fn invalid(message: impl Into<String>) -> ProcessError {
    ProcessError::Custom(message.into())
}

async fn schema_version(connection: &mut SqliteConnection) -> Result<i64, ProcessError> {
    Ok(
        turso_sql::query_scalar("SELECT MAX(version) FROM _sqlx_migrations WHERE success = 1")
            .fetch_one(connection)
            .await?,
    )
}

async fn snapshot(connection: &mut SqliteConnection) -> Result<ConfigDump, ProcessError> {
    let mut tables = BTreeMap::new();

    for &table in tables::TABLES {
        // Identifiers come exclusively from TABLES; data is never interpolated.
        let query = format!("SELECT * FROM \"{table}\" ORDER BY rowid");
        let records = turso_sql::query(turso_sql::AssertSqlSafe(query.as_str()))
            .fetch_all(&mut *connection)
            .await?;
        let mut rows = Vec::new();

        for record in records {
            let mut row = SettingsRow::new();

            for (name, raw) in record.columns().iter().zip(record.values()) {
                if tables::omitted(table, name) {
                    continue;
                }

                let value = match raw {
                    turso_sql::Value::Null => Value::Null,
                    turso_sql::Value::Integer(v) => Value::from(*v),
                    turso_sql::Value::Real(v) => Value::from(*v),
                    turso_sql::Value::Text(v) => Value::from(v.as_str()),
                    turso_sql::Value::Blob(_) => {
                        return Err(invalid(format!(
                            "Unsupported settings type in {table}.{name}"
                        )));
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
pub async fn export(pool: &SqlitePool) -> Result<ConfigDump, ProcessError> {
    let mut transaction = pool.begin().await?;
    let dump = snapshot(&mut transaction).await?;

    transaction.commit().await?;

    Ok(dump)
}
