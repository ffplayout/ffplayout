//! JSON settings files. Database access stays in db::handles.

use std::{
    fs::File,
    io::{BufReader, BufWriter, Write},
    path::{Path, PathBuf},
};

use crate::db::storage;
use crate::{
    db::{handles, models::ConfigDump},
    utils::errors::ProcessError,
};

pub async fn dump(pool: &storage::Pool) -> Result<PathBuf, ProcessError> {
    let dump = handles::config_dump::export(pool).await?;

    tokio::task::spawn_blocking(move || {
        let path = PathBuf::from("ffplayout.json");
        let mut temp = tempfile::NamedTempFile::new_in(".")?;

        {
            let mut writer = BufWriter::new(temp.as_file_mut());
            serde_json::to_writer_pretty(&mut writer, &dump)?;
            writer.write_all(b"\n")?;
            writer.flush()?;
        }

        temp.as_file().sync_all()?;
        temp.persist(&path).map_err(|error| error.error)?;

        Ok(path)
    })
    .await
    .map_err(|error| ProcessError::IO(error.to_string()))?
}

pub async fn import(pool: &storage::Pool, path: &Path) -> Result<(), ProcessError> {
    let path = path.to_path_buf();
    let dump: ConfigDump = tokio::task::spawn_blocking(move || {
        let file = File::open(path)?;
        serde_json::from_reader(BufReader::new(file))
            .map_err(|error| ProcessError::Custom(format!("Invalid JSON settings dump: {error}")))
    })
    .await
    .map_err(|error| ProcessError::IO(error.to_string()))??;

    handles::config_dump::restore(pool, dump).await
}
