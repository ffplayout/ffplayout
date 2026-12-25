use std::{borrow::Cow, fmt, path::Path, time::Instant};

use sha2::{Digest, Sha384};

use crate::{Error, Pool, Result, Sqlite, query::query_as};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MigrationType {
    Simple,
}

impl MigrationType {
    pub fn is_up_migration(self) -> bool {
        true
    }
}

#[derive(Clone, Debug)]
pub struct Migration {
    pub version: i64,
    pub description: Cow<'static, str>,
    pub migration_type: MigrationType,
    pub sql: Cow<'static, str>,
    /// SHA-384 of the SQL, compatible with databases created by sqlx.
    pub checksum: Cow<'static, [u8]>,
}

impl Migration {
    pub fn new(version: i64, description: &'static str, sql: &'static str) -> Self {
        Self {
            version,
            description: Cow::Borrowed(description),
            migration_type: MigrationType::Simple,
            sql: Cow::Borrowed(sql),
            checksum: Cow::Owned(Sha384::digest(sql.as_bytes()).to_vec()),
        }
    }
}

#[derive(Debug)]
pub enum MigrateError {
    Execute(Error),
    VersionMissing(i64),
    VersionMismatch(i64),
    Dirty(i64),
}

impl fmt::Display for MigrateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Execute(err) => write!(f, "while executing migrations: {err}"),
            Self::VersionMissing(v) => {
                write!(f, "migration {v} was previously applied but is missing in the resolved migrations")
            }
            Self::VersionMismatch(v) => {
                write!(f, "migration {v} was previously applied but has been modified")
            }
            Self::Dirty(v) => write!(f, "migration {v} is partially applied; fix and remove row from `_sqlx_migrations` table"),
        }
    }
}

impl std::error::Error for MigrateError {}

impl From<Error> for MigrateError {
    fn from(err: Error) -> Self {
        Self::Execute(err)
    }
}

#[derive(Clone, Debug)]
pub struct Migrator {
    migrations: Vec<Migration>,
}

impl Migrator {
    pub fn new(migrations: Vec<Migration>) -> Self {
        Self { migrations }
    }

    pub fn iter(&self) -> impl Iterator<Item = &Migration> {
        self.migrations.iter()
    }

    pub async fn run(&self, pool: &Pool<Sqlite>) -> std::result::Result<(), MigrateError> {
        self.run_to(i64::MAX, pool).await
    }

    /// Apply every pending migration up to and including `target`.
    pub async fn run_to(
        &self,
        target: i64,
        pool: &Pool<Sqlite>,
    ) -> std::result::Result<(), MigrateError> {
        let mut conn = pool.acquire().await?;

        crate::query::raw_sql(
            "CREATE TABLE IF NOT EXISTS _sqlx_migrations (
                version BIGINT PRIMARY KEY,
                description TEXT NOT NULL,
                installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
                success BOOLEAN NOT NULL,
                checksum BLOB NOT NULL,
                execution_time BIGINT NOT NULL
            )",
        )
        .execute(&mut *conn)
        .await?;

        let applied: Vec<(i64, Vec<u8>, bool)> =
            query_as("SELECT version, checksum, success FROM _sqlx_migrations ORDER BY version")
                .fetch_all(&mut *conn)
                .await?;

        for (version, _, success) in &applied {
            if !success {
                return Err(MigrateError::Dirty(*version));
            }
            if !self.migrations.iter().any(|m| m.version == *version) {
                return Err(MigrateError::VersionMissing(*version));
            }
        }

        for migration in &self.migrations {
            if let Some((_, checksum, _)) = applied.iter().find(|(v, ..)| *v == migration.version) {
                if checksum.as_slice() != migration.checksum.as_ref() {
                    return Err(MigrateError::VersionMismatch(migration.version));
                }
            }
        }

        for migration in self.migrations.iter().filter(|m| m.version <= target) {
            if applied.iter().any(|(v, ..)| *v == migration.version) {
                continue;
            }

            let start = Instant::now();
            let mut tx = conn.begin().await?;
            crate::query::raw_sql(migration.sql.as_ref())
                .execute(&mut *tx)
                .await?;
            crate::query::query::<Sqlite>(
                "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (?1, ?2, 1, ?3, ?4)",
            )
            .bind(migration.version)
            .bind(migration.description.as_ref())
            .bind(migration.checksum.as_ref())
            .bind(i64::try_from(start.elapsed().as_nanos()).unwrap_or(i64::MAX))
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }

        Ok(())
    }
}

/// File based database management, mirroring `sqlx::migrate::MigrateDatabase`.
pub trait MigrateDatabase {
    fn database_exists(url: &str) -> impl Future<Output = Result<bool>> + Send;
    fn create_database(url: &str) -> impl Future<Output = Result<()>> + Send;
    fn drop_database(url: &str) -> impl Future<Output = Result<()>> + Send;
}

fn db_path(url: &str) -> &str {
    url.strip_prefix("sqlite://")
        .or_else(|| url.strip_prefix("sqlite:"))
        .unwrap_or(url)
}

impl MigrateDatabase for Sqlite {
    async fn database_exists(url: &str) -> Result<bool> {
        let path = db_path(url);

        Ok(path == ":memory:" || Path::new(path).exists())
    }

    async fn create_database(url: &str) -> Result<()> {
        let path = db_path(url);

        if path != ":memory:" && !Path::new(path).exists() {
            tokio::fs::File::create(path).await?;
        }

        Ok(())
    }

    async fn drop_database(url: &str) -> Result<()> {
        let path = db_path(url);

        if path != ":memory:" {
            for suffix in ["", "-wal", "-shm"] {
                match tokio::fs::remove_file(format!("{path}{suffix}")).await {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
            }
        }

        Ok(())
    }
}
