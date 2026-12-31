use rand::{RngExt, distr::Alphanumeric};
use ring::digest::{SHA384, digest};

use crate::db::storage::{self, Connection, Pool};
use crate::utils::{config::new_hls_muxer_options, errors::ProcessError, is_running_in_container};

struct Migration {
    version: i64,
    description: &'static str,
    sql: &'static str,
}

impl Migration {
    fn checksum(&self) -> Vec<u8> {
        digest(&SHA384, self.sql.as_bytes()).as_ref().to_vec()
    }
}

const INITIAL_SCHEMA_VERSION: i64 = 1;

const MIGRATIONS: &[Migration] = &[Migration {
    version: INITIAL_SCHEMA_VERSION,
    description: "init",
    sql: include_str!("../../../../../migrations/00001_init.sql"),
}];

pub(super) const MISSING_SCHEMA: &str = "Database has no ffplayout Turso schema. Export settings with the previous ffplayout release and import them into a new database file.";

async fn migration_count(connection: &mut Connection) -> Result<Option<usize>, ProcessError> {
    let present: bool = storage::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = '_ff_migrations')",
    )
    .fetch_one(&mut *connection)
    .await?;

    if !present {
        return Ok(None);
    }

    let applied: Vec<(i64, Vec<u8>)> =
        storage::query_as("SELECT version, checksum FROM _ff_migrations ORDER BY version")
            .fetch_all(connection)
            .await?;

    if applied.is_empty() {
        return Err(ProcessError::Custom(
            "Empty ffplayout migration history".into(),
        ));
    }

    for (index, (version, checksum)) in applied.iter().enumerate() {
        let migration = MIGRATIONS
            .get(index)
            .filter(|migration| migration.version == *version);
        let Some(migration) = migration else {
            return Err(ProcessError::Custom(format!(
                "Unexpected Turso migration version {version} in ffplayout migration history"
            )));
        };

        if checksum != &migration.checksum() {
            return Err(ProcessError::Custom(format!(
                "Checksum mismatch for ffplayout migration {version} ({})",
                migration.description
            )));
        }
    }

    Ok(Some(applied.len()))
}

pub(super) async fn schema_version(
    connection: &mut Connection,
) -> Result<Option<i64>, ProcessError> {
    Ok(migration_count(connection)
        .await?
        .map(|count| MIGRATIONS[count - 1].version))
}

async fn ensure_empty_schema(connection: &mut Connection) -> Result<(), ProcessError> {
    let existing: bool = storage::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema
         WHERE type IN ('table', 'view') AND name NOT GLOB 'sqlite_*')",
    )
    .fetch_one(connection)
    .await?;

    if existing {
        return Err(ProcessError::Custom(MISSING_SCHEMA.into()));
    }

    Ok(())
}

/// Verify an existing file on a read-only pool before permitting writes.
pub(in crate::db) async fn check_existing_schema(pool: &Pool) -> Result<(), ProcessError> {
    let mut transaction = pool.begin().await?;
    if schema_version(&mut transaction).await?.is_none() {
        ensure_empty_schema(&mut transaction).await?;
    }
    transaction.commit().await?;

    Ok(())
}

/// Apply the remaining Turso migrations in order and record them atomically.
pub async fn db_migrate(pool: &Pool) -> Result<bool, ProcessError> {
    let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
    let count = migration_count(&mut transaction).await?;
    if count.is_none() {
        ensure_empty_schema(&mut transaction).await?;

        storage::query(
            "CREATE TABLE _ff_migrations (
                version INTEGER PRIMARY KEY,
                description TEXT NOT NULL,
                checksum BLOB NOT NULL,
                applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            )",
        )
        .execute(&mut *transaction)
        .await?;
    }

    for migration in &MIGRATIONS[count.unwrap_or(0)..] {
        storage::raw_sql(migration.sql)
            .execute(&mut *transaction)
            .await?;
        if migration.version == INITIAL_SCHEMA_VERSION {
            seed_initial_settings(&mut transaction).await?;
        }

        storage::query(
            "INSERT INTO _ff_migrations (version, description, checksum) VALUES (?1, ?2, ?3)",
        )
        .bind(migration.version)
        .bind(migration.description)
        .bind(migration.checksum())
        .execute(&mut *transaction)
        .await?;
    }

    transaction.commit().await?;

    Ok(count.is_none())
}

async fn seed_initial_settings(connection: &mut Connection) -> Result<(), ProcessError> {
    storage::query("UPDATE config_output SET muxer_options = ?1 WHERE name = 'hls'")
        .bind(serde_json::to_string(&new_hls_muxer_options())?)
        .execute(&mut *connection)
        .await?;

    let secret: String = rand::rng()
        .sample_iter(&Alphanumeric)
        .take(80)
        .map(char::from)
        .collect();

    storage::query("INSERT INTO config_global(secret, shared, setup_completed) VALUES(?1, ?2, 0)")
        .bind(secret)
        .bind(is_running_in_container())
        .execute(connection)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use storage::PoolOptions;

    use super::*;

    #[tokio::test]
    async fn refuses_to_initialize_an_existing_database_without_the_turso_schema() {
        let pool = PoolOptions::new()
            .max_connections(1)
            .connect(":memory:")
            .await
            .unwrap();

        storage::raw_sql("CREATE TABLE config_global(secret TEXT); INSERT INTO config_global VALUES ('original');")
            .execute(&pool).await.unwrap();

        let error = db_migrate(&pool).await.unwrap_err();
        let secret: String = storage::query_scalar("SELECT secret FROM config_global")
            .fetch_one(&pool)
            .await
            .unwrap();

        assert!(
            error
                .to_string()
                .contains("import them into a new database file")
        );
        assert_eq!(secret, "original");
    }

    #[tokio::test]
    async fn initial_schema_includes_archive_links() -> anyhow::Result<()> {
        let pool = PoolOptions::new()
            .max_connections(1)
            .connect(":memory:")
            .await?;
        assert!(db_migrate(&pool).await.unwrap());
        let versions: Vec<i64> = storage::query_scalar("SELECT version FROM _ff_migrations")
            .fetch_all(&pool)
            .await?;
        assert_eq!(versions, [INITIAL_SCHEMA_VERSION]);

        for (table, expected) in [("playlist_items", 2), ("playout_airings", 1)] {
            let links: i64 = storage::query_scalar(
                "SELECT COUNT(*) FROM pragma_foreign_key_list(?1) WHERE \"table\" = 'media_archive'",
            )
            .bind(table)
            .fetch_one(&pool)
            .await?;
            assert_eq!(links, expected);
        }
        Ok(())
    }

    #[tokio::test]
    async fn rejects_altered_and_unknown_migrations() {
        let pool = PoolOptions::new()
            .max_connections(1)
            .connect(":memory:")
            .await
            .unwrap();
        assert!(db_migrate(&pool).await.unwrap());
        assert!(!db_migrate(&pool).await.unwrap());

        let recorded: (i64, String, Vec<u8>, String) = storage::query_as(
            "SELECT version, description, checksum, applied_at FROM _ff_migrations WHERE version = ?1",
        )
        .bind(INITIAL_SCHEMA_VERSION)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(recorded.0, INITIAL_SCHEMA_VERSION);
        assert_eq!(recorded.1, "init");
        assert_eq!(recorded.2, MIGRATIONS[0].checksum());
        assert!(!recorded.3.is_empty());

        storage::query("UPDATE _ff_migrations SET checksum = X'00' WHERE version = ?1")
            .bind(INITIAL_SCHEMA_VERSION)
            .execute(&pool)
            .await
            .unwrap();
        let error = db_migrate(&pool).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Checksum mismatch for ffplayout migration 1")
        );

        storage::query("UPDATE _ff_migrations SET checksum = ?1 WHERE version = ?2")
            .bind(MIGRATIONS[0].checksum())
            .bind(INITIAL_SCHEMA_VERSION)
            .execute(&pool)
            .await
            .unwrap();
        storage::query("UPDATE _ff_migrations SET version = 99 WHERE version = ?1")
            .bind(MIGRATIONS.last().unwrap().version)
            .execute(&pool)
            .await
            .unwrap();
        let error = db_migrate(&pool).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Unexpected Turso migration version 99")
        );
    }

    #[tokio::test]
    async fn fresh_installation_applies_defaults_and_keeps_user_selections_on_restart() {
        let pool = PoolOptions::new()
            .max_connections(1)
            .connect(":memory:")
            .await
            .unwrap();
        db_migrate(&pool).await.unwrap();

        let read_hls_options = || async {
            let output = crate::db::handles::select_outputs(&pool, 1)
                .await
                .unwrap()
                .into_iter()
                .find(|output| output.name == "hls")
                .unwrap();

            serde_json::from_str::<serde_json::Value>(&output.muxer_options).unwrap()
        };
        let scope: String =
            storage::query_scalar("SELECT loudness_scope FROM config_audio WHERE config_id = 1")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(scope, "all");
        assert_eq!(
            read_hls_options().await,
            serde_json::json!({"ffplayout_packager": "native", "hls_flags": "program_date_time"})
        );

        storage::query("UPDATE config_audio SET loudness_scope = 'off' WHERE config_id = 1")
            .execute(&pool)
            .await
            .unwrap();
        storage::query("UPDATE config_output SET muxer_options = '{}' WHERE name = 'hls'")
            .execute(&pool)
            .await
            .unwrap();
        db_migrate(&pool).await.unwrap();

        let scope: String =
            storage::query_scalar("SELECT loudness_scope FROM config_audio WHERE config_id = 1")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(scope, "off");
        assert_eq!(read_hls_options().await, serde_json::json!({}));
    }
}
