use log::*;

pub mod folder;
pub mod playlist;

pub use playlist::CurrentProgram;

use crate::{
    player::{controller::ChannelManager, input::folder::FolderSource, utils::Media},
    utils::config::{PlayoutConfig, ProcessMode::*},
};

pub enum SourceIterator {
    Folder(Box<FolderSource>),
    Playlist(Box<CurrentProgram>),
}

impl SourceIterator {
    pub async fn next(&mut self) -> Option<Media> {
        match self {
            SourceIterator::Folder(folder_source) => folder_source.next().await,
            SourceIterator::Playlist(program) => program.next().await,
        }
    }
}

/// Create a source iterator from playlist, or from folder.
pub async fn source_generator(manager: ChannelManager) -> SourceIterator {
    let config = manager.config.read().await.clone();
    source_generator_with_config(manager, &config).await
}

pub(crate) async fn source_generator_with_config(
    manager: ChannelManager,
    config: &PlayoutConfig,
) -> SourceIterator {
    let id = config.general.channel_id;
    let is_alive = manager.is_alive.clone();
    let current_list = manager.current_list.clone();

    match config.processing.mode {
        Folder => {
            info!(channel = id; "Playout in folder mode");
            let config_clone = config.clone();

            manager
                .storage
                .watchman(config_clone, is_alive, current_list)
                .await;

            let folder_source = FolderSource::for_playout(config, manager);

            SourceIterator::Folder(Box::new(folder_source.await))
        }
        Playlist => {
            info!(channel = id; "Playout in playlist mode");
            let program = CurrentProgram::with_config(manager, config.clone());

            SourceIterator::Playlist(Box::new(program.await))
        }
    }
}
