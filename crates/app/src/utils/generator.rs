/// Simple Playlist Generator
///
/// You can call ffplayout[.exe] -g YYYY-mm-dd - YYYY-mm-dd to generate JSON playlists.
///
/// The generator takes the files from storage, which are set in config.
/// It also respect the shuffle/sort mode.
use async_walkdir::WalkDir;
use lexical_sort::{StringSort, natural_lexical_cmp};
use log::*;
use rand::{RngExt, rng, seq::SliceRandom};
use tokio_stream::StreamExt;

use crate::{
    db::handles::playlists as database_playlists,
    player::{
        controller::ChannelManager,
        input::folder::FolderSource,
        utils::{
            Media, get_date_range, include_file_extension, json_serializer::JsonPlaylist,
            sum_durations,
        },
    },
    utils::{
        config::{PlayoutConfig, Template},
        errors::ServiceError,
        logging::Target,
        playlist::playlist_path,
        time_to_sec,
    },
};

pub fn random_list(clip_list: Vec<Media>, total_length: f64) -> Vec<Media> {
    let mut max_attempts = 10000;
    let mut randomized_clip_list: Vec<Media> = vec![];
    let mut target_duration = 0.0;
    let clip_list_length = clip_list.len();
    let usage_limit = (total_length / sum_durations(&clip_list)).floor() + 1.0;
    let mut last_clip = Media::default();

    while target_duration < total_length && max_attempts > 0 {
        let index = rand::rng().random_range(0..clip_list_length);
        let selected_clip = clip_list[index].clone();
        let selected_clip_count = randomized_clip_list
            .iter()
            .filter(|&n| *n == selected_clip)
            .count() as f64;

        if selected_clip_count == usage_limit
            || last_clip == selected_clip
            || target_duration + selected_clip.duration > total_length
        {
            max_attempts -= 1;
            continue;
        }

        target_duration += selected_clip.duration;
        randomized_clip_list.push(selected_clip.clone());
        max_attempts -= 1;
        last_clip = selected_clip;
    }

    randomized_clip_list
}

pub fn ordered_list(clip_list: Vec<Media>, total_length: f64) -> Vec<Media> {
    let mut index = 0;
    let mut skip_count = 0;
    let mut ordered_clip_list: Vec<Media> = vec![];
    let mut target_duration = 0.0;
    let clip_list_length = clip_list.len();

    while target_duration < total_length && skip_count < clip_list_length {
        if index == clip_list_length {
            index = 0;
        }

        let selected_clip = clip_list[index].clone();

        if sum_durations(&ordered_clip_list) + selected_clip.duration > total_length
            || (!ordered_clip_list.is_empty()
                && selected_clip == ordered_clip_list[ordered_clip_list.len() - 1])
        {
            skip_count += 1;
            index += 1;
            continue;
        }

        target_duration += selected_clip.duration;
        ordered_clip_list.push(selected_clip);
        index += 1;
    }

    ordered_clip_list
}

pub async fn filler_list(
    config: &PlayoutConfig,
    manager: &ChannelManager,
    total_length: f64,
) -> Vec<Media> {
    let filler_list = manager.storage.fill_filler_list(config, None).await;
    let mut index = 0;
    let mut filler_clip_list: Vec<Media> = vec![];
    let mut target_duration = 0.0;
    let clip_list_length = filler_list.len();

    if clip_list_length > 0 {
        while target_duration < total_length {
            if index == clip_list_length {
                index = 0;
            }

            let selected_clip = filler_list[index].clone();

            target_duration += selected_clip.duration;
            filler_clip_list.push(selected_clip);
            index += 1;
        }

        let over_length = target_duration - total_length;
        let last_index = filler_clip_list.len() - 1;

        filler_clip_list[last_index].out = filler_clip_list[last_index].duration - over_length;
    }

    filler_clip_list
}

pub async fn generate_from_template(
    config: &PlayoutConfig,
    manager: &ChannelManager,
    template: Template,
) -> FolderSource {
    let mut media_list = vec![];
    let mut index: usize = 0;
    let id = config.general.channel_id;

    for source in template.sources {
        let mut source_list = vec![];
        let duration = (source.duration.hour() as f64 * 3600.0)
            + (source.duration.minute() as f64 * 60.0)
            + source.duration.second() as f64;

        debug!(target: Target::All.as_str(), channel = id; "Generating playlist block with <span class=\"log-number\">{duration:.2}</span> seconds length");

        for path in source.paths {
            debug!("Search files in <span class=\"log-addr\">{path:?}</span>");
            let mut file_list = vec![];
            let mut entries = WalkDir::new(path);

            while let Some(Ok(entry)) = entries.next().await {
                if entry.path().is_file() && include_file_extension(config, &entry.path()) {
                    let file = entry.path().to_string_lossy().to_string();

                    file_list.push(file);
                }
            }

            if !source.shuffle {
                file_list.string_sort_unstable(natural_lexical_cmp);
            }

            for entry in file_list {
                let media = Media::new(0, &entry, true).await;
                source_list.push(media);
            }
        }

        let mut timed_list = if source.shuffle {
            let mut rng = rng();
            source_list.shuffle(&mut rng);

            random_list(source_list, duration)
        } else {
            ordered_list(source_list, duration)
        };

        let total_length = sum_durations(&timed_list);

        if duration > total_length {
            let mut filler = filler_list(config, manager, duration - total_length).await;

            timed_list.append(&mut filler);
        }

        media_list.append(&mut timed_list);
    }

    for item in &mut media_list {
        item.index = Some(index);

        index += 1;
    }

    FolderSource::from_list(manager, media_list).await
}

/// Generate playlists
pub async fn playlist_generator(
    manager: &ChannelManager,
    shuffle_override: Option<bool>,
    permissions: crate::utils::host_config::PlaylistPermissions,
) -> Result<Vec<JsonPlaylist>, ServiceError> {
    let mut config = manager.config.read().await.clone();
    if let Some(shuffle) = shuffle_override {
        config.storage.shuffle = shuffle;
    }
    let id = config.general.channel_id;
    let channel_name = manager.channel.lock().await.name.clone();

    let total_length = match config.playlist.length_sec {
        Some(length) => length,
        None => {
            if config.playlist.length.contains(':') {
                time_to_sec(&config.playlist.length, &config.channel.timezone)
            } else {
                86400.0
            }
        }
    };
    let playlist_root = &config.channel.playlists;
    crate::utils::host_config::require(permissions.write, "Generating playlists")?;
    let mut playlists = vec![];
    let mut date_range = vec![];
    let mut from_template = false;

    if !config.playlist.database && !playlist_root.is_dir() {
        error!(
            target: Target::All.as_str(), channel = id;
            "Playlist folder <span class=\"log-addr\">{:?}</span> not exists!",
            config.channel.playlists
        );
    }

    if let Some(range) = config.general.generate.clone() {
        date_range = range;
    }

    if date_range.contains(&"-".to_string()) && date_range.len() == 3 {
        date_range = get_date_range(id, &date_range);
    }

    let targets = date_range
        .into_iter()
        .map(|date| {
            let path = if config.playlist.database {
                database_playlists::validate_date(&date)?;
                None
            } else {
                Some(playlist_path(&config, &date)?)
            };
            Ok::<_, ServiceError>((date, path))
        })
        .collect::<Result<Vec<_>, _>>()?;

    // gives an iterator with infinit length
    let mut folder_iter = if let Some(template) = &config.general.template {
        from_template = true;

        generate_from_template(&config, manager, template.clone()).await
    } else {
        FolderSource::new(&config, manager.clone()).await
    };

    let list_length = manager.current_list.lock().await.len();

    for (date, playlist_file) in targets {
        let mut length = 0.0;
        let mut round = 0;

        let exists = match &playlist_file {
            Some(path) => path.is_file(),
            None => database_playlists::revision(&manager.db_pool, id, &date)
                .await?
                .is_some(),
        };

        if exists {
            warn!(
                target: Target::All.as_str(), channel = id;
                "Playlist exists, skip: <span class=\"log-addr\">{}</span>",
                playlist_file.as_deref().map_or_else(|| format!("database:{date}"), |path| path.display().to_string())
            );

            continue;
        }

        info!(
            target: Target::All.as_str(), channel = id;
            "Generate playlist: <span class=\"log-addr\">{}</span>",
            playlist_file.as_deref().map_or_else(|| format!("database:{date}"), |path| path.display().to_string())
        );

        let mut playlist = JsonPlaylist {
            channel: channel_name.clone(),
            date,
            path: None,
            start_sec: None,
            length: None,
            modified: None,
            program: vec![],
        };

        if from_template {
            let media_list = manager.current_list.lock().await;
            playlist.program = media_list.to_vec();
        } else {
            while let Some(item) = folder_iter.next().await {
                let duration = item.duration;

                if total_length >= length + duration {
                    playlist.program.push(item);

                    length += duration;
                } else if round == list_length - 1 {
                    break;
                } else {
                    round += 1;
                }
            }

            let list_duration = sum_durations(&playlist.program);

            if config.playlist.length_sec.unwrap() > list_duration {
                let time_left = config.playlist.length_sec.unwrap() - list_duration;
                let mut fillers = filler_list(&config, manager, time_left).await;

                playlist.program.append(&mut fillers);
            }
        }

        if let Some(path) = playlist_file {
            match crate::player::utils::write_playlist_file(
                &path,
                playlist.clone(),
                permissions,
                true,
            )
            .await
            {
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                result => result?,
            }
        } else {
            database_playlists::save(
                &manager.db_pool,
                &config,
                playlist.clone().into(),
                permissions,
            )
            .await?;
        }

        playlists.push(playlist);
    }

    Ok(playlists)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clips() -> Vec<Media> {
        [
            ("first", 30.0),
            ("second", 30.0),
            ("third", 30.0),
            ("advertisement", 25.0),
        ]
        .into_iter()
        .map(|(source, duration)| Media {
            source: source.to_string(),
            duration,
            out: duration,
            ..Media::default()
        })
        .collect()
    }

    #[test]
    fn random_list_stays_within_the_requested_duration() {
        let list = random_list(clips(), 200.0);
        let duration = sum_durations(&list);

        assert!(
            (170.0..=200.0).contains(&duration),
            "duration is {duration}"
        );
        assert!(list.windows(2).all(|pair| pair[0] != pair[1]));
    }

    #[test]
    fn ordered_list_fills_the_duration_in_source_order() {
        let list = ordered_list(clips(), 85.0);

        assert_eq!(list.len(), 3);
        assert_eq!(list[2].duration, 25.0);
        assert_eq!(sum_durations(&list), 85.0);
        let list = ordered_list(clips(), 120.0);

        assert_eq!(list.len(), 4);
        assert_eq!(list[2].duration, 30.0);
        assert_eq!(sum_durations(&list), 115.0);
    }
}
