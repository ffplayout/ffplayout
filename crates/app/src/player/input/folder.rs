use std::sync::atomic::Ordering;

use async_walkdir::WalkDir;

use ff_engine::SourceInputOptions;
use log::*;
use rand::{SeedableRng, rngs::SmallRng, seq::SliceRandom};
use tokio_stream::StreamExt;

use crate::{
    player::{
        controller::ChannelManager,
        utils::{
            Media, include_file_extension, is_image_source, media_path_for_log, time_in_seconds,
        },
    },
    utils::config::PlayoutConfig,
};

/// Folder Sources
///
/// Like playlist source, we create here a folder list for iterate over it.
#[derive(Debug, Clone)]
pub struct FolderSource {
    manager: ChannelManager,
    shuffle: bool,
    copy: bool,
    backward: Option<usize>,
    remaining: Option<usize>,
}

impl FolderSource {
    pub async fn new(config: &PlayoutConfig, manager: ChannelManager) -> Self {
        Self::scan(config, manager, false).await
    }

    pub(super) async fn for_playout(config: &PlayoutConfig, manager: ChannelManager) -> Self {
        Self::scan(config, manager, config.processing.stream_copy).await
    }

    async fn scan(config: &PlayoutConfig, manager: ChannelManager, copy: bool) -> Self {
        let control = if copy {
            Some(manager.playback_control.lock().await.clone())
        } else {
            None
        };
        let id = config.general.channel_id;
        let mut path_list = vec![];
        let mut media_list = vec![];
        let mut index: usize = 0;

        if !config.storage.paths.is_empty() && config.general.generate.is_some() {
            path_list.extend(&config.storage.paths);
        } else {
            path_list.push(&config.channel.storage);
        }

        if let Some(dates) = &config.general.generate {
            debug!(channel = id;
                "generate: {dates:?}, paths: {path_list:?}"
            );
        }

        'paths: for path in &path_list {
            if !path.is_dir() {
                error!(channel = id; "Path not exists: <span class=\"log-addr\">{path:?}</span>");
            }

            let mut entries = WalkDir::new(path);

            while let Some(Ok(entry)) = entries.next().await {
                if let Some(control) = &control
                    && Self::stopping(&manager, control)
                {
                    break 'paths;
                }

                if entry.path().is_file() && include_file_extension(config, &entry.path()) {
                    let media = Media::new(0, &entry.path().to_string_lossy(), false).await;
                    media_list.push(media);
                }
            }
        }

        if media_list.is_empty() {
            error!(channel = id;
                "no playable files found under: <span class=\"log-addr\">{:?}</span>",
                path_list
            );
        }

        if config.storage.shuffle {
            info!(channel = id; "Shuffle files");
            let mut rng = SmallRng::from_rng(&mut rand::rng());
            media_list.shuffle(&mut rng);
        } else {
            media_list.sort_by(|d1, d2| d1.source.cmp(&d2.source));
        }

        for item in &mut media_list {
            item.index = Some(index);

            index += 1;
        }

        *manager.current_list.lock().await = media_list;

        Self {
            manager,
            shuffle: config.storage.shuffle,
            copy,
            backward: None,
            remaining: None,
        }
    }

    pub async fn from_list(manager: &ChannelManager, list: Vec<Media>) -> Self {
        *manager.current_list.lock().await = list;

        Self {
            manager: manager.clone(),
            shuffle: false,
            copy: false,
            backward: None,
            remaining: None,
        }
    }

    pub async fn next(&mut self) -> Option<Media> {
        self.backward = None;
        self.remaining = None;

        self.next_candidate().await
    }

    // Keep direction and retry budget across a rejection by the copy engine.
    pub(crate) async fn next_candidate(&mut self) -> Option<Media> {
        let (timezone, id, generating, options) = {
            let config = self.manager.config.read().await;

            (
                config.channel.timezone.clone(),
                config.general.channel_id,
                config.general.generate.is_some(),
                self.copy.then(|| config.source.clone()),
            )
        };

        loop {
            let mut node = self.next_file(id, generating).await?;

            if let Some(options) = &options {
                if let Err(error) = Self::prepare_copy_clip(&mut node, options).await {
                    warn!(channel = id;
                        "Skipping folder clip {} in stream copy: {error}", media_path_for_log(&node.source));
                    continue;
                }
            } else {
                let _ = node.add_probe(false).await;
            }

            node.begin = Some(time_in_seconds(&timezone));

            return Some(node);
        }
    }

    async fn prepare_copy_clip(
        node: &mut Media,
        options: &SourceInputOptions,
    ) -> Result<(), String> {
        node.resolve_input_options(options)?;

        if is_image_source(&node.source) {
            return Err("still images require video encoding".into());
        }

        node.add_probe(false).await?;

        if !node.out.is_finite()
            || node.out <= 0.0
            || node
                .probe
                .as_ref()
                .is_none_or(|probe| probe.video.is_empty())
        {
            return Err("missing video track or usable duration".into());
        }

        Ok(())
    }

    fn stopping(manager: &ChannelManager, control: &ff_engine::PlaybackControl) -> bool {
        !manager.is_alive.load(Ordering::SeqCst)
            || manager.shutdown.is_cancelled()
            || control.restart_or_shutdown_requested()
    }

    async fn next_file(&mut self, id: i32, generating: bool) -> Option<Media> {
        let control = if self.copy {
            let control = self.manager.playback_control.lock().await;

            if Self::stopping(&self.manager, &control) {
                return None;
            }

            let target = self.manager.navigation_target.lock().await.take();

            if control.take_navigation() || target.is_some() {
                self.backward = target;
                self.remaining = None;
            }

            Some(control)
        } else {
            None
        };
        let mut nodes = self.manager.current_list.lock().await;
        let count = nodes.len();

        if count == 0 {
            return None;
        }

        let mut index = self.manager.current_index.load(Ordering::SeqCst);

        if control.is_some() {
            if self.manager.list_init.swap(false, Ordering::SeqCst) {
                index = 0;
                self.backward = None;
                self.remaining = None;
            }

            // Cover the remainder of this pass and, after shuffling or
            // re-sorting, one full pass in the new order.
            let attempts = self.remaining.get_or_insert_with(|| {
                if self.backward.is_some() || index == 0 {
                    count
                } else {
                    count.saturating_add(count.saturating_sub(index))
                }
            });
            *attempts = attempts.checked_sub(1)?;

            if let Some(previous) = self.backward {
                index = previous.min(count - 1);
                self.backward = Some(index.checked_sub(1).unwrap_or(count - 1));
            }
        }

        if index >= nodes.len() {
            if self.shuffle {
                if !generating {
                    info!(channel = id; "Shuffle files");
                }

                nodes.shuffle(&mut SmallRng::from_rng(&mut rand::rng()));
            } else {
                if !generating {
                    info!(channel = id; "Sort files");
                }

                nodes.sort_by(|first, second| first.source.cmp(&second.source));
            }

            for (index, item) in nodes.iter_mut().enumerate() {
                item.index = Some(index);
            }

            index = 0;
        }

        self.manager
            .current_index
            .store(index + 1, Ordering::SeqCst);

        Some(nodes[index].clone())
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use tokio_util::sync::CancellationToken;

    use crate::{
        db::models::Channel,
        utils::{
            config::ProcessMode,
            control::{PlayerCtl, control_state},
            system::SystemStat,
        },
    };

    use super::*;

    #[tokio::test]
    async fn copy_folder_skips_unreadable_files_and_repeats_playable_media() {
        let directory = tempfile::tempdir().unwrap();
        let asset = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_filler/filler_0.mp4");
        let bad = directory.path().join("b-broken.mp4");
        let first = directory.path().join("a-first.mp4");
        let second = directory.path().join("c-second.mp4");

        fs::write(&bad, b"invalid media").unwrap();
        fs::copy(&asset, &first).unwrap();
        fs::copy(&asset, &second).unwrap();

        let mut config = PlayoutConfig::default();
        config.channel.storage = directory.path().to_path_buf();
        config.processing.mode = ProcessMode::Folder;
        config.processing.stream_copy = true;
        config.storage.shuffle = false;
        config.storage.extensions = vec!["mp4".into()];

        let manager = ChannelManager::new(
            crate::db::pool_options()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await
                .unwrap(),
            Channel::default(),
            config.clone(),
            CancellationToken::new(),
            SystemStat::default(),
        )
        .await
        .unwrap();
        manager.is_alive.store(true, Ordering::SeqCst);

        let mut source = FolderSource::for_playout(&config, manager.clone()).await;

        for expected in [&first, &second, &first] {
            let item = source.next().await.unwrap();

            assert_eq!(Path::new(&item.source), expected);
            assert!(item.out.is_finite() && item.out > 0.0);
        }

        let control = manager.playback_control.lock().await.clone();

        control_state(&manager.db_pool, &manager, &PlayerCtl::Next)
            .await
            .unwrap();
        assert_eq!(Path::new(&source.next().await.unwrap().source), second);

        control_state(&manager.db_pool, &manager, &PlayerCtl::Back)
            .await
            .unwrap();
        assert!(control.take_navigation());
        assert_eq!(Path::new(&source.next().await.unwrap().source), first);

        control_state(&manager.db_pool, &manager, &PlayerCtl::Back)
            .await
            .unwrap();
        assert_eq!(Path::new(&source.next().await.unwrap().source), second);
        assert_eq!(
            Path::new(&source.next_candidate().await.unwrap().source),
            first
        );
        assert!(source.next_candidate().await.is_none());

        control_state(&manager.db_pool, &manager, &PlayerCtl::Reset)
            .await
            .unwrap();
        assert_eq!(Path::new(&source.next().await.unwrap().source), first);
        assert!(!control.take_navigation());

        manager.is_alive.store(false, Ordering::SeqCst);
        assert!(source.next().await.is_none());
        manager.is_alive.store(true, Ordering::SeqCst);

        fs::remove_file(first).unwrap();
        fs::remove_file(second).unwrap();

        assert!(source.next().await.is_none());

        fs::copy(&asset, directory.path().join("a-first.mp4")).unwrap();
        control.restart_playout();
        assert!(source.next().await.is_none());
    }
}
