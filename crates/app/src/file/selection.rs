use std::{
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

use ff_engine::SourceInputOptions;
use lexical_sort::natural_lexical_cmp;
use serde::{Deserialize, Serialize};
use tokio::fs;

use crate::utils::errors::ServiceError;

use super::{ensure_path_within_root, local::LocalStorage, norm_abs_path};

#[derive(Deserialize)]
pub struct BrowseRequest {
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub initial: bool,
}

#[derive(Deserialize)]
pub struct SelectionMediaRequest {
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub input_options: Option<SourceInputOptions>,
    #[serde(default)]
    pub preview_path: bool,
}

#[derive(Serialize)]
pub struct SelectionMediaInfo {
    /// Keep the existing default duration for playlist clip selection.
    pub duration: f64,
    pub source_duration: Option<f64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    path: String,
    container: String,
    video_codec: Option<String>,
    frame_rate: Option<String>,
    video_tracks: Vec<SelectionVideoInfo>,
    audio_tracks: Vec<SelectionAudioInfo>,
    size: Option<i64>,
    bit_rate: Option<i64>,
}

#[derive(Serialize)]
struct SelectionVideoInfo {
    codec: Option<String>,
    encoder: Option<String>,
    width: Option<i64>,
    height: Option<i64>,
    frame_rate: String,
    duration: Option<f64>,
    frames: Option<i64>,
    bit_rate: Option<i64>,
}

#[derive(Serialize)]
struct SelectionAudioInfo {
    bit_rate: Option<i64>,
    codec: Option<String>,
    encoder: Option<String>,
    channels: Option<i64>,
    sample_rate: Option<i64>,
    duration: Option<f64>,
}

#[derive(Serialize)]
pub struct Entry {
    pub name: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

#[derive(Serialize)]
pub struct Listing {
    pub path: String,
    pub breadcrumbs: Vec<Entry>,
    pub folders: Vec<Entry>,
    pub files: Vec<Entry>,
    pub selected_path: Option<String>,
    pub fallback: bool,
}

fn selection_path(root: &Path, source: &str) -> Result<PathBuf, ServiceError> {
    let source = Path::new(source);

    if source
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return Err(ServiceError::Forbidden("Access denied".into()));
    }

    let path = if source.as_os_str().is_empty() {
        root.to_path_buf()
    } else if source.is_absolute() {
        source.to_path_buf()
    } else {
        root.join(source)
    };
    ensure_path_within_root(root, &path)?;

    Ok(path)
}

async fn preview_selection_path(root: &Path, source: &str) -> Result<PathBuf, ServiceError> {
    let path = Path::new(source);
    if path
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return Err(ServiceError::Forbidden("Access denied".into()));
    }

    match fs::canonicalize(path).await {
        Ok(resolved) => {
            // Playlist paths can use a filesystem alias for the storage root.
            let resolved_root = fs::canonicalize(root).await?;

            if resolved.starts_with(&resolved_root) {
                return Ok(path.to_path_buf());
            }

            // A storage-prefixed preview path can also exist outside the
            // channel on the host. Resolve the preview name within the root.
            let virtual_root = Path::new("/").join(root.file_name().unwrap_or_default());
            if virtual_root != Path::new("/") && path.starts_with(&virtual_root) {
                return Ok(norm_abs_path(root, source)?.0);
            }

            Err(ServiceError::Forbidden(format!(
                "Media path is outside the configured channel storage: {}",
                root.display()
            )))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(norm_abs_path(root, source)?.0),
        Err(error) => Err(error.into()),
    }
}

impl LocalStorage {
    pub async fn selection_media_info(
        &self,
        request: SelectionMediaRequest,
        defaults: &SourceInputOptions,
    ) -> Result<SelectionMediaInfo, ServiceError> {
        let root = self.root.read().await.clone();
        let path = if request.preview_path && Path::new(&request.source).is_absolute() {
            preview_selection_path(&root, &request.source).await?
        } else {
            selection_path(&root, &request.source)?
        };

        let metadata = fs::metadata(&path).await.map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                ServiceError::NotFound(format!("Media file not found: {}", path.display()))
            } else {
                error.into()
            }
        })?;

        if !metadata.is_file() {
            return Err(ServiceError::BadRequest("Not a file".into()));
        }

        let options = request
            .input_options
            .map(|overrides| defaults.resolve(&path.to_string_lossy(), &overrides))
            .transpose()
            .map_err(ServiceError::BadRequest)?
            .unwrap_or_default();

        tokio::task::spawn_blocking(move || {
            let probe = ff_engine::probe_media_with_options(&path.to_string_lossy(), &options)
                .map_err(|error| {
                    ServiceError::BadRequest(format!("Cannot inspect media: {error}"))
                })?;

            let video = probe.video.first();
            let source_duration = probe
                .format
                .duration
                .or_else(|| video.and_then(|stream| stream.duration))
                .filter(|duration| duration.is_finite() && *duration > 0.0);

            Ok(SelectionMediaInfo {
                duration: source_duration.unwrap_or(10.0),
                source_duration,
                width: video
                    .and_then(|stream| stream.width)
                    .filter(|value| *value > 0),
                height: video
                    .and_then(|stream| stream.height)
                    .filter(|value| *value > 0),
                path: path.to_string_lossy().into_owned(),
                container: probe.format.name,
                video_codec: video.and_then(|stream| stream.codec_name.clone()),
                frame_rate: video
                    .map(|stream| stream.frame_rate.clone())
                    .filter(|rate| !matches!(rate.as_str(), "" | "0/0" | "0/1")),
                video_tracks: probe
                    .video
                    .into_iter()
                    .map(|stream| SelectionVideoInfo {
                        codec: stream.codec_name,
                        encoder: stream.encoder,
                        width: stream.width.filter(|value| *value > 0),
                        height: stream.height.filter(|value| *value > 0),
                        frame_rate: stream.frame_rate,
                        duration: stream
                            .duration
                            .filter(|value| value.is_finite() && *value > 0.0),
                        frames: stream.nb_frames.filter(|value| *value > 0),
                        bit_rate: stream.bit_rate.filter(|value| *value > 0),
                    })
                    .collect(),
                audio_tracks: probe
                    .audio
                    .into_iter()
                    .map(|stream| SelectionAudioInfo {
                        bit_rate: stream.bit_rate,
                        codec: stream.codec_name,
                        encoder: stream.encoder,
                        channels: stream.channels.filter(|value| *value > 0),
                        sample_rate: stream.sample_rate.filter(|value| *value > 0),
                        duration: stream
                            .duration
                            .filter(|value| value.is_finite() && *value > 0.0),
                    })
                    .collect(),
                size: i64::try_from(metadata.len()).ok(),
                bit_rate: probe.format.bit_rate.filter(|value| *value > 0),
            })
        })
        .await
        .map_err(|error| ServiceError::BadRequest(format!("Media inspection failed: {error}")))?
    }

    /// List selectable paths without media probing or the media-extension filter.
    pub async fn browse_selection(&self, request: &BrowseRequest) -> Result<Listing, ServiceError> {
        let root = self.root.read().await.clone();
        let mut path = selection_path(&root, &request.source)?;

        let mut selected_path = None;
        let mut fallback = false;

        loop {
            match fs::metadata(&path).await {
                Ok(metadata) if metadata.is_dir() => break,
                Ok(metadata) if request.initial && metadata.is_file() => {
                    selected_path = Some(path.to_string_lossy().into_owned());
                    path.pop();
                    break;
                }
                Err(error) if request.initial && error.kind() == ErrorKind::NotFound => {
                    fallback = true;
                    if path == root || !path.pop() {
                        return Err(error.into());
                    }
                }
                Err(error) => return Err(error.into()),
                _ => return Err(ServiceError::BadRequest("Not a directory".into())),
            }
        }

        let mut folders = Vec::new();
        let mut files = Vec::new();
        let mut directory = fs::read_dir(&path).await?;

        while let Some(child) = directory.next_entry().await? {
            let child_path = child.path();
            let name = child.file_name().to_string_lossy().into_owned();

            if name.starts_with('.') || ensure_path_within_root(&root, &child_path).is_err() {
                continue;
            }

            let metadata = match child.metadata().await {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            let entry = Entry {
                name,
                path: child_path.to_string_lossy().into_owned(),
                size: metadata.is_file().then_some(metadata.len()),
            };

            if metadata.is_dir() {
                folders.push(entry);
            } else if metadata.is_file() {
                files.push(entry);
            }
        }
        folders.sort_by(|a, b| natural_lexical_cmp(&a.name, &b.name));
        files.sort_by(|a, b| natural_lexical_cmp(&a.name, &b.name));

        let mut current = root.clone();
        let mut breadcrumbs = vec![Entry {
            name: root
                .file_name()
                .unwrap_or(root.as_os_str())
                .to_string_lossy()
                .into_owned(),
            path: root.to_string_lossy().into_owned(),
            size: None,
        }];

        for component in path
            .strip_prefix(&root)
            .unwrap_or(Path::new(""))
            .components()
        {
            current.push(component);
            breadcrumbs.push(Entry {
                name: component.as_os_str().to_string_lossy().into_owned(),
                path: current.to_string_lossy().into_owned(),
                size: None,
            });
        }

        Ok(Listing {
            path: path.to_string_lossy().into_owned(),
            breadcrumbs,
            folders,
            files,
            selected_path,
            fallback,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn selection_lists_nonmedia_files_and_restores_file_and_missing_paths() {
        let root = std::env::temp_dir().join(format!("selection-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("nested")).await.unwrap();
        fs::write(root.join("nested/captions.vtt"), b"not media")
            .await
            .unwrap();
        fs::write(root.join("nested/task.sh"), b"not media")
            .await
            .unwrap();
        let storage = LocalStorage::new(root.clone(), vec!["mp4".into()])
            .await
            .unwrap();
        let listing = storage
            .browse_selection(&BrowseRequest {
                source: root
                    .join("nested/captions.vtt")
                    .to_string_lossy()
                    .into_owned(),
                initial: true,
            })
            .await
            .unwrap();
        assert_eq!(listing.files.len(), 2);
        assert!(listing.files.iter().all(|file| file.size == Some(9)));
        assert!(listing.breadcrumbs.iter().all(|entry| entry.size.is_none()));
        assert!(listing.selected_path.unwrap().ends_with("captions.vtt"));
        assert_eq!(listing.breadcrumbs.len(), 2);
        assert!(!listing.fallback);

        let listing = storage
            .browse_selection(&BrowseRequest {
                source: root
                    .join("nested/missing/filler.mp4")
                    .to_string_lossy()
                    .into_owned(),
                initial: true,
            })
            .await
            .unwrap();
        assert_eq!(Path::new(&listing.path), root.join("nested"));
        assert!(listing.fallback);
        assert!(listing.selected_path.is_none());
        assert!(
            storage
                .browse_selection(&BrowseRequest {
                    source: root.join("../outside").to_string_lossy().into_owned(),
                    initial: true,
                })
                .await
                .is_err()
        );
        fs::remove_dir_all(root).await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn selection_rejects_external_symlinks_and_hides_them_in_listings() {
        let directory = std::env::temp_dir().join(format!("selection-{}", uuid::Uuid::new_v4()));
        let root = directory.join("storage");
        fs::create_dir_all(&root).await.unwrap();
        fs::write(directory.join("secret"), b"secret")
            .await
            .unwrap();
        std::os::unix::fs::symlink(directory.join("secret"), root.join("link")).unwrap();
        let storage = LocalStorage::new(root, vec![]).await.unwrap();
        assert!(
            storage
                .browse_selection(&BrowseRequest {
                    source: "link".into(),
                    initial: true
                })
                .await
                .is_err()
        );
        let listing = storage
            .browse_selection(&BrowseRequest {
                source: String::new(),
                initial: false,
            })
            .await
            .unwrap();
        assert!(listing.files.is_empty());
        assert!(listing.folders.is_empty());
        fs::remove_dir_all(directory).await.unwrap();
    }
}
