//! Consistent settings snapshots and atomic restoration into an unused database.
use std::collections::BTreeMap;

use serde_json::Value;

mod restore;
mod tables;
#[cfg(test)]
mod tests;
mod validation;

use crate::db::storage::{self, Connection, Pool};
use crate::{
    db::models::{ConfigDump, SettingsRow},
    utils::errors::ProcessError,
};

pub use restore::restore;

const FORMAT: &str = "ffplayout-settings";
const SQLITE_DUMP_VERSION: u32 = 1;
const VERSION: u32 = 2;

fn invalid(message: impl Into<String>) -> ProcessError {
    ProcessError::Custom(message.into())
}

async fn snapshot(connection: &mut Connection) -> Result<ConfigDump, ProcessError> {
    let schema_version = super::init::schema_version(connection)
        .await?
        .ok_or_else(|| invalid(super::init::MISSING_SCHEMA))?;
    let mut tables = BTreeMap::new();

    for &table in tables::TABLES {
        // Identifiers come exclusively from TABLES; data is never interpolated.
        let query = format!("SELECT * FROM \"{table}\" ORDER BY rowid");
        let records = storage::query(query.as_str())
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
                    storage::Value::Null => Value::Null,
                    storage::Value::Integer(v) => Value::from(*v),
                    storage::Value::Real(v) => Value::from(*v),
                    storage::Value::Text(v) => Value::from(v.as_str()),
                    storage::Value::Blob(_) => {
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
        schema_version,
        tables,
    })
}

/// Read all records within one snapshot, without resolving paths or loading media.
pub async fn export(pool: &Pool) -> Result<ConfigDump, ProcessError> {
    let mut transaction = pool.begin().await?;
    let dump = snapshot(&mut transaction).await?;

    transaction.commit().await?;

    Ok(dump)
}
