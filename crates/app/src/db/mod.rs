use std::{
    borrow::Cow,
    fs, io,
    path::{Path, PathBuf},
    sync::{LazyLock, OnceLock},
    time::Duration,
};

use faccess::PathExt;
use inquire::Confirm;
use log::*;
pub mod handles;
pub mod models;
pub mod storage;

use storage::{OpenOptions, Pool, PoolOptions};

use crate::{ARGS, utils::errors::ProcessError};
use models::GlobalSettings;

const DB_MAX_CONNECTIONS: u32 = 3;
const DB_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);
const DB_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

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
pub async fn db_pool() -> Result<Pool, ProcessError> {
    let db_path = DB_PATH
        .as_ref()
        .map_err(|e| ProcessError::IO(e.to_string()))?;
    let options = OpenOptions::new()
        .filename(db_path.as_ref())
        .busy_timeout(DB_BUSY_TIMEOUT);
    let pool_options = || {
        PoolOptions::new()
            .max_connections(DB_MAX_CONNECTIONS)
            .acquire_timeout(DB_ACQUIRE_TIMEOUT)
    };

    if ARGS.dump_config {
        return Ok(pool_options().connect_with(options.read_only(true)).await?);
    }

    match fs::metadata(db_path.as_ref()) {
        Ok(metadata) if metadata.len() > 0 => {
            let probe = pool_options()
                .connect_with(options.clone().read_only(true))
                .await?;
            handles::init::check_existing_schema(&probe).await?;
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }

    Ok(pool_options()
        .connect_with(options.create_if_missing(true))
        .await?)
}

pub(crate) fn database_files(path: &Path) -> impl Iterator<Item = PathBuf> {
    ["", "-wal", "-shm", "-tshm"]
        .into_iter()
        .map(move |suffix| {
            let mut file = path.as_os_str().to_os_string();
            file.push(suffix);
            PathBuf::from(file)
        })
}

async fn remove_database_files(path: &Path) -> io::Result<()> {
    for file in database_files(path) {
        match tokio::fs::remove_file(file).await {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }

    Ok(())
}

pub async fn db_drop() -> Result<(), ProcessError> {
    let confirmed = Confirm::new("Drop Database: ")
        .with_default(false)
        .prompt()
        .unwrap_or(false);

    if confirmed {
        let path = DB_PATH
            .as_ref()
            .map_err(|error| ProcessError::IO(error.to_string()))?;
        remove_database_files(path.as_ref()).await?;

        println!("Successfully dropped DB");
    }

    Ok(())
}

pub async fn init_globales(conn: &Pool) -> Result<(), ProcessError> {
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

    #[tokio::test]
    async fn database_removal_cleans_turso_sidecars() {
        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("test.custom");
        for name in ["test.custom", "test.custom-wal", "test.custom-tshm"] {
            std::fs::write(directory.path().join(name), []).unwrap();
        }

        super::remove_database_files(&db_path).await.unwrap();
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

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
