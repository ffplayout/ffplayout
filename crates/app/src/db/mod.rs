use std::{
    borrow::Cow,
    fs, io,
    path::Path,
    sync::{LazyLock, OnceLock},
    time::Duration,
};

use faccess::PathExt;
use inquire::Confirm;
use log::*;
use sqlx::{AnyPool, Sqlite, any::AnyPoolOptions, migrate::MigrateDatabase};

pub mod handles;
pub mod models;
mod values;

use crate::{
    ARGS,
    utils::{errors::ProcessError, host_config::DatabaseBackend},
};
use models::GlobalSettings;

const SQLITE_MAX_CONNECTIONS: u32 = 3;
const SQLITE_MIN_CONNECTIONS: u32 = 1;
const SQLITE_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);
const SQLITE_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

pub static DB_PATH: LazyLock<Result<Cow<'static, Path>, io::Error>> = LazyLock::new(|| {
    const DEFAULT_DIR: &str = "/usr/share/ffplayout/db/";
    const DEFAULT_PATH: &str = "/usr/share/ffplayout/db/ffplayout.db";
    const ASSET_DIR: &str = "./assets";
    const ASSET_PATH: &str = "./assets/ffplayout.db";
    const DB_NAME: &str = "ffplayout.db";

    let path = if let Some(path) = ARGS.db.as_deref() {
        let mut path = Cow::Borrowed(path);
        if !path.is_absolute() {
            path = std::env::current_dir()?.join(path).into();
        }
        if path.is_dir() {
            path = path.join(DB_NAME).into();
        }
        path
    } else {
        let sys_path = Path::new(DEFAULT_DIR);
        let asset_path = Path::new(ASSET_DIR);

        if !sys_path.writable() {
            error!("Path {} not writable!", sys_path.display());
        }

        if sys_path.is_dir() && sys_path.writable() {
            Path::new(DEFAULT_PATH).into()
        } else if asset_path.is_dir() {
            Path::new(ASSET_PATH).into()
        } else {
            Path::new(DB_NAME).into()
        }
    };

    if path.is_file() {
        path.access(faccess::AccessMode::WRITE)?;
    } else {
        ensure_database_parent(&path)?;
    }

    info!("Database path: {}", path.display());

    Ok(path)
});

fn ensure_database_parent(path: &Path) -> io::Result<()> {
    // `Path::parent()` is an empty path for a plain file name such as
    // `ffplayout.db`. That means the current working directory is the parent,
    // not that the database has no valid location. Create explicitly supplied
    // parent directories on first run as well.
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    parent.access(faccess::AccessMode::WRITE)
}

pub static GLOBAL_SETTINGS: OnceLock<GlobalSettings> = OnceLock::new();
pub fn pool_options() -> AnyPoolOptions {
    sqlx::any::install_default_drivers();

    AnyPoolOptions::new()
}

/// Multi-query reads require one snapshot on either backend.
async fn begin_read_snapshot(
    pool: &AnyPool,
) -> Result<sqlx::Transaction<'static, sqlx::Any>, ProcessError> {
    let mut transaction = pool.begin().await?;

    if transaction.backend_name() == "PostgreSQL" {
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *transaction)
            .await?;
    }

    Ok(transaction)
}

pub async fn db_pool() -> Result<AnyPool, ProcessError> {
    let options = pool_options()
        .max_connections(SQLITE_MAX_CONNECTIONS)
        .min_connections(SQLITE_MIN_CONNECTIONS)
        .acquire_timeout(SQLITE_ACQUIRE_TIMEOUT)
        .idle_timeout(SQLITE_IDLE_TIMEOUT);

    if ARGS.host.database.backend == DatabaseBackend::Postgres {
        let url = ARGS
            .host
            .database
            .url
            .as_deref()
            .ok_or("Missing database.url")?;
        let pool = options.connect(url).await.map_err(|error| {
            // Connection errors must not include the configured URL or password.
            ProcessError::Custom(match error {
                sqlx::Error::Database(error) => format!(
                    "PostgreSQL connection rejected (SQLSTATE {})",
                    error.code().as_deref().unwrap_or("unknown")
                ),
                sqlx::Error::PoolTimedOut => "PostgreSQL connection timed out".into(),
                _ => "PostgreSQL connection failed. Check the address and TLS settings.".into(),
            })
        })?;

        return Ok(pool);
    }

    let db_path = DB_PATH
        .as_ref()
        .map_err(|e| ProcessError::IO(e.to_string()))?;
    let path = db_path
        .to_str()
        .ok_or("SQLite database path must be valid UTF-8")?;
    // Use an opaque URL so drive letters, spaces and URL delimiters in a
    // filesystem path cannot be interpreted as URL syntax.
    let encoded = url::form_urlencoded::byte_serialize(path.as_bytes())
        .collect::<String>()
        .replace('+', "%20");
    let url = format!("sqlite:{encoded}?mode=rwc");

    let conn = options
        .after_connect(|connection, _| Box::pin(async move {
            sqlx::raw_sql("PRAGMA busy_timeout = 5000; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
                .execute(connection)
                .await?;
            Ok(())
        }))
        .connect(&url)
        .await?;

    Ok(conn)
}

pub async fn db_drop() {
    let drop = Confirm::new("Drop Database: ")
        .with_default(false)
        .prompt()
        .unwrap_or(false);

    if drop && ARGS.host.database.backend == DatabaseBackend::Sqlite {
        let db_path = DB_PATH.as_ref().unwrap();
        match Sqlite::drop_database(&db_path.to_string_lossy()).await {
            Ok(..) => println!("Successfully dropped DB"),
            Err(e) => eprintln!("{e}"),
        };
    };
}

pub async fn init_globales(conn: &AnyPool) -> Result<(), ProcessError> {
    let config = GlobalSettings::new(conn).await;
    GLOBAL_SETTINGS
        .set(config)
        .map_err(|_| "Failed to set global settings")?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::ensure_database_parent;

    #[test]
    fn creates_a_missing_database_parent_directory() {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "ffplayout-db-parent-test-{}-{suffix}",
            std::process::id()
        ));
        let database = root.join("nested").join("ffplayout.db");

        ensure_database_parent(&database).unwrap();

        assert!(database.parent().unwrap().is_dir());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn treats_a_plain_database_file_name_as_the_current_directory() {
        ensure_database_parent(std::path::Path::new("ffplayout.db")).unwrap();
    }
}
