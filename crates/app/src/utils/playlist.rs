use std::path::{Path, PathBuf};

use jiff::{
    Timestamp,
    civil::{Date, Time},
    tz::TimeZone,
};
use log::*;
use tokio::fs;

use crate::{
    db::{handles::playlists, storage::Pool},
    file::{ensure_path_within_root, norm_abs_path},
    player::{
        controller::ChannelManager,
        utils::{JsonPlaylist, get_date, json_reader, write_playlist_file},
    },
    utils::{
        config::PlayoutConfig, errors::ServiceError, generator::playlist_generator,
        time_machine::time_now,
    },
};

pub(crate) fn infinite_broadcast_date(config: &PlayoutConfig) -> String {
    get_date(
        true,
        config.playlist.start_sec.unwrap_or_default(),
        false,
        &config.channel.timezone,
    )
}

pub(crate) fn infinite_loop_start(config: &PlayoutConfig, date: &str) -> Option<Timestamp> {
    let now = time_now(&config.channel.timezone);

    broadcast_start(
        date.parse().ok()?,
        config.playlist.start_sec.unwrap_or_default(),
        now.time_zone(),
    )
}

pub(crate) fn broadcast_start(date: Date, start: f64, timezone: &TimeZone) -> Option<Timestamp> {
    let time = Time::new(
        (start / 3600.0) as i8,
        ((start / 60.0) % 60.0) as i8,
        (start % 60.0) as i8,
        (start.fract() * 1_000_000_000.0) as i32,
    )
    .ok()?;

    timezone.to_timestamp(date.to_datetime(time)).ok()
}

pub(crate) fn loaded_playlist_date<'a>(
    config: &PlayoutConfig,
    file_date: &'a str,
    selected_date: &'a str,
    uses_daily_playlists: bool,
) -> &'a str {
    if uses_daily_playlists {
        return if config.playlist.infinit {
            selected_date
        } else {
            file_date
        };
    }

    if config.playlist.infinit
        && file_date <= selected_date
        && infinite_loop_start(config, file_date).is_some()
    {
        file_date
    } else {
        selected_date
    }
}

async fn sorted_entries(directory: &Path, keep: impl Fn(&str) -> bool) -> Vec<String> {
    let mut names = Vec::new();
    let Ok(mut entries) = fs::read_dir(directory).await else {
        return names;
    };

    while let Ok(Some(entry)) = entries.next_entry().await {
        if let Some(name) = entry.file_name().to_str()
            && keep(name)
        {
            names.push(name.to_owned());
        }
    }

    names.sort_unstable_by(|a, b| b.cmp(a));

    names
}

pub(crate) async fn active_infinite_playlist(
    config: &PlayoutConfig,
    date: &str,
) -> Option<(String, PathBuf)> {
    if let Some(path) = stored_playlist(config, date).await {
        return Some((date.to_owned(), path));
    }

    archived_infinite_playlist(config, date).await
}

pub(crate) async fn stored_playlist(config: &PlayoutConfig, date: &str) -> Option<PathBuf> {
    let path = playlist_path(config, date).ok()?;

    fs::metadata(&path).await.ok()?.is_file().then_some(path)
}

pub(crate) async fn archived_infinite_playlist(
    config: &PlayoutConfig,
    date: &str,
) -> Option<(String, PathBuf)> {
    let root = &config.channel.playlists;
    let year_limit = date.get(..4)?;
    let month_limit = date.get(..7)?;
    let numeric =
        |name: &str, len| name.len() == len && name.bytes().all(|byte| byte.is_ascii_digit());
    let years = sorted_entries(root, |name| numeric(name, 4) && name <= year_limit).await;

    for year in years {
        let year_path = root.join(&year);

        if ensure_path_within_root(root, &year_path).is_err() {
            continue;
        }

        let months = sorted_entries(&year_path, |name| {
            numeric(name, 2) && format!("{year}-{name}").as_str() <= month_limit
        })
        .await;

        for month in months {
            let month_path = year_path.join(&month);
            let prefix = format!("{year}-{month}-");

            if ensure_path_within_root(root, &month_path).is_err() {
                continue;
            }

            let names = sorted_entries(&month_path, |name| {
                name.strip_suffix(".json")
                    .is_some_and(|candidate| candidate.starts_with(&prefix) && candidate < date)
            })
            .await;

            for name in names {
                let candidate = name.trim_end_matches(".json");

                if let Some(path) = stored_playlist(config, candidate).await {
                    return Some((candidate.to_owned(), path));
                }
            }
        }
    }

    None
}

pub(crate) fn playlist_path(config: &PlayoutConfig, date: &str) -> Result<PathBuf, ServiceError> {
    let invalid_date =
        || ServiceError::BadRequest("Invalid playlist date; expected YYYY-MM-DD".into());
    let parsed = Date::strptime("%Y-%m-%d", date).map_err(|_| invalid_date())?;
    let normalized = parsed.strftime("%Y-%m-%d").to_string();

    if date.len() != 10 || date != normalized {
        return Err(invalid_date());
    }

    let root = &config.channel.playlists;

    // A configured single-file playlist is an explicit trusted target.
    if root
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
    {
        return Ok(root.clone());
    }

    let path = root
        .join(parsed.strftime("%Y").to_string())
        .join(parsed.strftime("%m").to_string())
        .join(normalized)
        .with_extension("json");

    // Resolve existing ancestors too, so new files through directory links
    // cannot escape the root. Keep the lexical path: deletion must unlink a
    // day alias, rather than delete its shared source file. This preflight
    // check assumes links are not concurrently swapped by filesystem writers.
    ensure_path_within_root(root, &path)?;

    Ok(path)
}

pub async fn read_database_playlist_for_validation(
    pool: &Pool,
    config: &PlayoutConfig,
    mut date: String,
) -> Result<JsonPlaylist, ServiceError> {
    let channel = config.general.channel_id;
    if config.playlist.infinit {
        let today = infinite_broadcast_date(config);
        date = playlists::active_date(pool, channel, &today)
            .await?
            .unwrap_or(today);
    }

    let mut playlist = playlists::load(pool, channel, &date)
        .await?
        .map(JsonPlaylist::from)
        .ok_or_else(|| ServiceError::NotFound(format!("No database playlist for {date}")))?;
    playlist.start_sec = config.playlist.start_sec;
    crate::player::utils::json_serializer::set_defaults(config, &mut playlist);

    Ok(playlist)
}

pub async fn read_playlist(
    config: &PlayoutConfig,
    date: String,
) -> Result<JsonPlaylist, ServiceError> {
    let playlist_path = playlist_path(config, &date)?;

    if !fs::try_exists(&playlist_path).await? {
        return Err(ServiceError::NoContent());
    }

    match json_reader(&playlist_path).await {
        Ok(p) => Ok(p),
        Err(e) => Err(ServiceError::Conflict(e.to_string())),
    }
}

pub async fn write_playlist(
    config: &PlayoutConfig,
    mut json_data: JsonPlaylist,
    permissions: crate::utils::host_config::PlaylistPermissions,
) -> Result<String, ServiceError> {
    let storage_root = std::path::absolute(&config.storage.path)?;

    for (index, item) in json_data.program.iter_mut().enumerate() {
        item.resolve_storage_paths(&storage_root);
        item.input_options
            .resolve(&item.source, &config.source)
            .map_err(|detail| ServiceError::PlaylistInputOptions { index, detail })?;
    }

    let date = json_data.date.clone();
    let playlist_path = playlist_path(config, &date)?;

    let mut file_exists = false;

    permissions
        .check_write(fs::try_exists(&playlist_path).await?)
        .map_err(crate::utils::host_config::playlist_io_error)?;

    if playlist_path.is_file() {
        file_exists = true;
        if let Ok(existing_data) = json_reader(&playlist_path).await
            && json_data == existing_data
        {
            return Err(ServiceError::Conflict(format!(
                "Playlist from {date}, already exists!"
            )));
        }
    }

    match write_playlist_file(&playlist_path, json_data, permissions, false).await {
        Ok(..) => {
            return if file_exists {
                Ok(format!("Update playlist from {date} success!"))
            } else {
                Ok(format!("Write playlist from {date} success!"))
            };
        }
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(crate::utils::host_config::playlist_io_error(error));
        }
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::InvalidInput | std::io::ErrorKind::AlreadyExists
            ) =>
        {
            return Err(ServiceError::Conflict(error.to_string()));
        }
        Err(e) => {
            error!("{e}");
        }
    }

    Err(ServiceError::InternalServerError)
}

pub async fn generate_playlist(
    manager: ChannelManager,
    shuffle_override: Option<bool>,
    permissions: crate::utils::host_config::PlaylistPermissions,
) -> Result<JsonPlaylist, ServiceError> {
    crate::utils::host_config::require(permissions.write, "Generating playlists")?;

    let (template, storage_root) = {
        let mut config = manager.config.write().await;
        (
            config.general.template.take(),
            config.channel.storage.clone(),
        )
    };

    if let Some(mut template) = template {
        for source in &mut template.sources {
            let mut resolved_paths = Vec::with_capacity(source.paths.len());

            for path in &source.paths {
                let (safe_path, _, _) = norm_abs_path(&storage_root, &path.to_string_lossy())?;
                resolved_paths.push(safe_path);
            }

            source.paths = resolved_paths;
        }

        {
            let mut config = manager.config.write().await;
            config.general.template = Some(template);
        }
    }

    match playlist_generator(&manager, shuffle_override, permissions).await {
        Ok(playlists) => {
            if playlists.is_empty() {
                Err(ServiceError::Conflict(
                    "The playlist could not be written, maybe it already exists!".into(),
                ))
            } else {
                Ok(playlists[0].clone())
            }
        }
        Err(e) => {
            error!("{e}");
            Err(e)
        }
    }
}

pub async fn delete_playlist(
    config: &PlayoutConfig,
    date: &str,
    permissions: crate::utils::host_config::PlaylistPermissions,
) -> Result<String, ServiceError> {
    crate::utils::host_config::require(permissions.delete, "Deleting playlists")?;
    let _guard = crate::player::utils::PLAYLIST_MUTATION.lock().await;

    let playlist_path = playlist_path(config, date)?;

    if playlist_path == config.channel.playlists {
        return Err(ServiceError::BadRequest(
            "A fixed playlist file cannot be deleted by date".into(),
        ));
    }

    if playlist_path.is_file() || playlist_path.is_symlink() {
        match fs::remove_file(playlist_path).await {
            Ok(..) => Ok(format!("Delete playlist from {date} success!")),
            Err(e) => {
                error!("{e}");
                Err(ServiceError::InternalServerError)
            }
        }
    } else {
        Ok(format!("No playlist to delete on: {date}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infinite_loop_clock_accounts_for_both_daylight_saving_transitions() {
        let mut config = PlayoutConfig::default();
        config.channel.timezone = Some(jiff::tz::TimeZone::get("Europe/Berlin").unwrap());
        config.playlist.start_sec = Some(21_600.0);

        for (day_before, day_after, hours) in [
            ("2026-03-28", "2026-03-29", 23),
            ("2026-10-24", "2026-10-25", 25),
        ] {
            let start = infinite_loop_start(&config, day_before).unwrap();
            let next = infinite_loop_start(&config, day_after).unwrap();

            assert_eq!(
                next.duration_since(start),
                jiff::SignedDuration::from_hours(hours)
            );
        }
    }
}
