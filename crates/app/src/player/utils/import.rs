/// Import text/m3u file and create a playlist out of it
use std::{
    io::Error,
    path::{Path, PathBuf},
};

use tokio::{
    fs::File,
    io::{AsyncBufReadExt, BufReader},
};

use crate::player::utils::{
    Media, PLAYLIST_MUTATION, json_reader, json_serializer::JsonPlaylist,
    write_playlist_file_locked,
};

/// Import a text/m3u file into the playlist file of the given date.
///
/// `playlist_file` must already be validated and contained in the playlist
/// root, see `utils::playlist::playlist_path`.
pub async fn import_file(
    playlist_file: &PathBuf,
    date: &str,
    channel_name: Option<String>,
    path: &Path,
    permissions: crate::utils::host_config::PlaylistPermissions,
) -> Result<String, Error> {
    let mut playlist = JsonPlaylist {
        channel: channel_name.unwrap_or_else(|| "Channel 1".to_string()),
        date: date.to_string(),
        path: None,
        start_sec: None,
        length: None,
        modified: None,
        program: vec![],
    };

    playlist.program = read_playlist_lines(BufReader::new(File::open(path).await?)).await?;

    let guard = PLAYLIST_MUTATION.lock().await;
    let mut file_exists = false;

    if playlist_file.is_file() {
        file_exists = true;
        let mut existing_data = json_reader(playlist_file).await?;
        existing_data.program.append(&mut playlist.program);

        playlist.program = existing_data.program;
    };

    let msg = if file_exists {
        format!("Update playlist from {date} success!")
    } else {
        format!("Write playlist from {date} success!")
    };

    write_playlist_file_locked(playlist_file, playlist, permissions, false, guard).await?;

    Ok(msg)
}

pub(crate) async fn read_playlist_lines(
    reader: impl tokio::io::AsyncBufRead + Unpin,
) -> Result<Vec<Media>, Error> {
    let mut program = Vec::new();
    let mut lines = reader.lines();
    while let Some(line) = lines.next_line().await? {
        if !line.starts_with('#') {
            let item = Media::new(0, &line, true).await;

            if item.duration > 0.0 {
                program.push(item);
            }
        }
    }

    Ok(program)
}
