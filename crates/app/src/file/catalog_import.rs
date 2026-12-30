use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

use anyhow::{Context, Result, ensure};
use ff_engine::media_preview;
use regex::{Regex, RegexSet};
use serde::Serialize;
use serde_json::json;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use walkdir::WalkDir;
use xxhash_rust::xxh3::Xxh3;

use crate::{
    db::{
        handles::media_catalog::{self, Capture, CatalogFile, FilenameRule},
        storage::{self, Pool},
    },
    file::ensure_path_within_root,
    player::utils::json_validate::av_duration_mismatch,
    utils::errors::ServiceError,
};

pub(crate) const PREVIEW_DIRS: [&str; 2] = ["00-thumbnails", "00-sprites"];

#[derive(Clone, Serialize)]
pub(crate) struct ImportEvent {
    pub status: &'static str,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<usize>,
}

pub struct ImportJob {
    pub channel: i32,
    pub user: i32,
    events: Mutex<Vec<ImportEvent>>,
    revision: watch::Sender<usize>,
    cancellation: CancellationToken,
}

#[derive(Serialize)]
pub struct ImportResume {
    id: String,
    after: usize,
}

impl ImportJob {
    pub(crate) fn cancel(&self) {
        self.cancellation.cancel();
    }

    fn push(
        &self,
        status: &'static str,
        path: String,
        detail: Option<String>,
        total: Option<usize>,
    ) {
        let mut events = self.events.lock().unwrap();
        let current = total.map(|_| events.len());

        events.push(ImportEvent {
            status,
            path,
            detail,
            current,
            total,
        });
        self.revision.send_replace(events.len());
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<usize> {
        self.revision.subscribe()
    }

    pub(crate) fn event(&self, index: usize) -> Option<ImportEvent> {
        self.events.lock().unwrap().get(index).cloned()
    }

    pub(crate) fn finished(&self) -> bool {
        self.events
            .lock()
            .unwrap()
            .last()
            .is_some_and(|event| event.status == "finished")
    }
}

#[derive(Default)]
pub struct CatalogImports {
    jobs: Mutex<VecDeque<(Uuid, Arc<ImportJob>)>>,
}

pub(crate) struct ImportRequest {
    pub pool: Pool,
    pub root: PathBuf,
    pub path: PathBuf,
    pub extensions: Vec<String>,
    pub channel: i32,
    pub user: i32,
    pub random_thumbnail: bool,
}

impl CatalogImports {
    pub(crate) fn start(&self, request: ImportRequest) -> Result<Uuid, ServiceError> {
        let mut jobs = self.jobs.lock().unwrap();
        if jobs.iter().any(|(_, job)| !job.finished()) {
            return Err(ServiceError::Conflict(
                "A media import is already running".into(),
            ));
        }
        if jobs.len() >= 8 {
            jobs.pop_front();
        }
        let id = Uuid::new_v4();
        let job = Arc::new(ImportJob {
            channel: request.channel,
            user: request.user,
            events: Mutex::default(),
            revision: watch::channel(0).0,
            cancellation: CancellationToken::new(),
        });
        jobs.push_back((id, job.clone()));

        tokio::spawn(async move {
            let result = run(request, &job).await;
            if job.cancellation.is_cancelled() {
                job.push("cancelled", String::new(), None, None);
            } else if let Err(error) = result {
                job.push("failed", String::new(), Some(error.to_string()), None);
            }
            job.push("finished", String::new(), None, None);
        });
        Ok(id)
    }

    pub(crate) fn latest(&self, channel: i32, user: i32) -> Option<Uuid> {
        self.jobs
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(_, job)| job.channel == channel && job.user == user)
            .map(|(id, _)| *id)
    }

    pub(crate) fn active(&self, channel: i32, user: i32) -> Option<ImportResume> {
        let jobs = self.jobs.lock().unwrap();
        let (id, job) = jobs
            .iter()
            .rev()
            .find(|(_, job)| job.channel == channel && job.user == user)?;
        let events = job.events.lock().unwrap();

        if events
            .last()
            .is_some_and(|event| event.status == "finished")
        {
            return None;
        }

        // Replay at most the last five records to refill the notification stack.
        Some(ImportResume {
            id: id.to_string(),
            after: events.len().saturating_sub(5),
        })
    }

    pub(crate) fn get(&self, id: Uuid) -> Option<Arc<ImportJob>> {
        self.jobs
            .lock()
            .unwrap()
            .iter()
            .find(|(key, _)| *key == id)
            .map(|(_, job)| job.clone())
    }
}

struct Rule {
    regex: Regex,
    captures: BTreeMap<String, Capture>,
}

fn compile_rule(rule: FilenameRule) -> Result<Rule> {
    let regex = media_catalog::validate_rule(&rule)?;

    Ok(Rule {
        regex,
        captures: rule.captures,
    })
}

async fn run(request: ImportRequest, job: &ImportJob) -> Result<()> {
    if job.cancellation.is_cancelled() {
        return Ok(());
    }

    let rules = media_catalog::rules(&request.pool, request.channel)
        .await?
        .into_iter()
        .map(compile_rule)
        .collect::<Result<Vec<_>>>()?;
    let root = request.root.clone();
    let path = request.path.clone();
    let extensions = request.extensions.clone();
    let folders = media_catalog::excluded_folders(&request.pool, request.channel).await?;
    let excluded = Arc::new(media_catalog::excluded_folders_pattern(&folders)?);
    let scan_exclusions = excluded.clone();
    let cancellation = job.cancellation.clone();
    let files = tokio::task::spawn_blocking(move || {
        scan(&root, &path, &extensions, &scan_exclusions, &cancellation)
    })
    .await??;
    if job.cancellation.is_cancelled() {
        return Ok(());
    }

    let missing = if request.path.is_dir() && files.iter().all(Result::is_ok) {
        let catalog = media_catalog::catalog_paths(&request.pool, request.channel).await?;
        let root = request.root.clone();
        let scanned = request.path.clone();
        let cancellation = job.cancellation.clone();
        tokio::task::spawn_blocking(move || {
            catalog
                .into_iter()
                .take_while(|_| !cancellation.is_cancelled())
                .filter_map(|(id, folder, filename)| {
                    if !media_catalog::valid_filename(&filename)
                        || (folder != "." && !media_catalog::valid_relative_path(&folder))
                    {
                        return None;
                    }
                    let relative = catalog_relative_path(&folder, &filename);
                    let path = root.join(&relative);

                    (path.starts_with(&scanned)
                        && !excluded_folder(relative.parent().unwrap_or(Path::new("")), &excluded)
                        && matches!(path.try_exists(), Ok(false))
                        && validate_path(&root, &path).is_ok())
                    .then_some((id, folder, filename))
                })
                .collect::<Vec<_>>()
        })
        .await?
    } else {
        Vec::new()
    };
    let total = Some(files.len() + missing.len());

    job.push("started", String::new(), None, total);

    for file in files {
        if job.cancellation.is_cancelled() {
            return Ok(());
        }
        match file {
            Ok(path) => {
                let display = path
                    .strip_prefix(&request.root)
                    .unwrap_or(&path)
                    .display()
                    .to_string();
                let result = import_file(&request, &rules, path, &job.cancellation).await;
                if job.cancellation.is_cancelled() {
                    return Ok(());
                }
                match result {
                    Ok((status, issues)) => job.push(
                        status,
                        display,
                        (!issues.is_empty()).then(|| issues.join("\n")),
                        total,
                    ),
                    Err(error) => job.push("failed", display, Some(format!("{error:#}")), total),
                }
            }
            Err(error) => job.push("failed", String::new(), Some(error.to_string()), total),
        }
    }
    for (id, folder, filename) in missing {
        if job.cancellation.is_cancelled() {
            break;
        }

        let relative = catalog_relative_path(&folder, &filename);
        let path = request.root.join(&relative);
        let display = relative.display().to_string();

        if request.path.is_dir()
            && validate_path(&request.root, &path).is_ok()
            && matches!(path.try_exists(), Ok(false))
        {
            match remove_catalog_file(
                &request.pool,
                Some(&request.root),
                request.channel,
                id,
                Some((&folder, &filename)),
            )
            .await
            {
                Ok(true) => job.push("removed", display, None, total),
                Ok(false) => job.push("exists", display, None, total),
                Err(error) => job.push("failed", display, Some(error.to_string()), total),
            }
        } else {
            job.push("exists", display, None, total);
        }
    }
    Ok(())
}

fn catalog_relative_path(folder: &str, filename: &str) -> PathBuf {
    Path::new(if folder == "." { "" } else { folder }).join(filename)
}

fn excluded_folder(relative: &Path, excluded: &RegexSet) -> bool {
    if relative.as_os_str().is_empty() {
        return false;
    }

    let path = relative.to_string_lossy();
    #[cfg(windows)]
    let path = path.replace('\\', "/");

    PREVIEW_DIRS
        .iter()
        .any(|folder| relative.starts_with(folder))
        || excluded.is_match(&path)
}

fn scan(
    root: &Path,
    path: &Path,
    extensions: &[String],
    excluded: &RegexSet,
    cancellation: &CancellationToken,
) -> Result<Vec<walkdir::Result<PathBuf>>> {
    let relative = path
        .strip_prefix(root)
        .context("Import path is outside storage")?;
    let is_file = path.is_file();
    let folder = if is_file {
        relative.parent().unwrap_or(Path::new(""))
    } else {
        relative
    };

    ensure!(
        !excluded_folder(folder, excluded),
        "Path is excluded from media imports"
    );
    let allowed = |path: &Path| {
        path.extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                extensions
                    .iter()
                    .any(|allowed| allowed.trim_start_matches('.').eq_ignore_ascii_case(ext))
            })
    };
    if is_file {
        ensure!(allowed(path), "Unsupported media extension");
        return Ok(vec![Ok(path.to_owned())]);
    }

    Ok(WalkDir::new(path)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| {
            !entry.file_type().is_dir()
                || entry
                    .path()
                    .strip_prefix(root)
                    .is_ok_and(|relative| !excluded_folder(relative, excluded))
        })
        .take_while(|_| !cancellation.is_cancelled())
        .filter_map(|entry| match entry {
            Ok(entry) if entry.file_type().is_file() && allowed(entry.path()) => {
                Some(Ok(entry.into_path()))
            }
            Ok(_) => None,
            Err(error) => Some(Err(error)),
        })
        .collect())
}

async fn import_file(
    request: &ImportRequest,
    rules: &[Rule],
    path: PathBuf,
    cancellation: &CancellationToken,
) -> Result<(&'static str, Vec<String>)> {
    let root = &request.root;
    validate_path(root, &path)?;
    let relative = path.strip_prefix(root)?;
    let filename = relative
        .file_name()
        .and_then(|name| name.to_str())
        .context("Filename is not UTF-8")?;
    ensure!(
        media_catalog::valid_filename(filename),
        "Invalid media filename"
    );
    let folder_path = relative.parent().context("Missing media folder")?;
    let folder = if folder_path.as_os_str().is_empty() {
        ".".into()
    } else {
        portable_path(folder_path)?
    };
    ensure!(
        folder == "." || media_catalog::valid_relative_path(&folder),
        "Invalid media folder"
    );
    let folder_name = folder_path
        .file_name()
        .and_then(|name| name.to_str())
        .or_else(|| root.file_name().and_then(|name| name.to_str()))
        .unwrap_or("Storage");

    let hash_path = path.clone();
    let (hash, size, modified, created_at) =
        tokio::task::spawn_blocking(move || fingerprint(&hash_path)).await??;

    let previous =
        media_catalog::existing_file(&request.pool, request.channel, &folder, filename).await?;
    let matching = previous.as_ref().filter(|file| file.hash == hash);
    let storyboard_ready = matching.is_some_and(|file| {
        if file.width.is_none() || file.duration_ms == 0 {
            return file.vtt.is_none();
        }

        file.vtt
            .as_deref()
            .and_then(|path| preview_path(root, path, PREVIEW_DIRS[1]))
            .is_some_and(|path| {
                path.is_file()
                    && media_preview::sprite_sheets(&path, file.duration_ms)
                        .all(|sheet| validate_path(root, &sheet).is_ok() && sheet.is_file())
            })
    });
    let matching_thumbnail = matching
        .and_then(|file| file.thumbnail.as_deref())
        .filter(|path| {
            preview_path(root, path, PREVIEW_DIRS[0]).is_some_and(|path| path.is_file())
        });

    let current_thumbnail = matching_thumbnail.filter(|path| {
        Path::new(path)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| stem.rsplit_once("--512-"))
            .is_some_and(|(_, version)| version.len() == 65 && version.as_bytes()[32] == b'-')
    });

    let cached_issues = matching
        .filter(|file| file.validation_complete)
        .and_then(|file| file.validation_issues.as_ref());
    let saved_vtt = matching.and_then(|file| file.vtt.as_deref());

    let stem = relative
        .file_stem()
        .and_then(|name| name.to_str())
        .context("Filename has no stem")?;
    let captures = rules
        .iter()
        .find_map(|rule| {
            let values = rule.regex.captures(stem)?;
            Some(
                rule.captures
                    .iter()
                    .filter_map(|(name, target)| {
                        let value = values.name(name)?.as_str().trim();
                        (!value.is_empty()).then_some((target, value))
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .unwrap_or_default();

    let confirm_source = || -> Result<()> {
        ensure!(!cancellation.is_cancelled(), "Media import cancelled");
        let current = fs::metadata(&path)?;

        ensure!(
            current.len() == size as u64 && current.modified()? == modified,
            "File changed during import"
        );

        Ok(())
    };

    if !request.random_thumbnail
        && let Some(issues) = cached_issues
        && storyboard_ready
        && let Some(matched) = matching
        && (if matched.width.is_some() {
            current_thumbnail.is_some()
        } else {
            matched.thumbnail.is_none()
        })
    {
        confirm_source()?;
        let name = media_catalog::extracted_name(stem, &captures);
        media_catalog::refresh_file_fields(
            &request.pool,
            matched.id,
            &hash,
            name,
            created_at,
            captures,
        )
        .await?;

        return Ok(("updated", issues.clone()));
    }

    // Each attempt owns its files until the database points to them.
    let stem = &stem[..stem.floor_char_boundary(144)];
    let revision = Uuid::new_v4().simple();

    let mut generated = GeneratedPreviews {
        root: root.clone(),
        paths: Vec::new(),
    };
    let thumb = root
        .join(PREVIEW_DIRS[0])
        .join(folder_path)
        .join(format!("{stem}--512-{hash}-{revision}.webp"));
    let vtt = root
        .join(PREVIEW_DIRS[1])
        .join(folder_path)
        .join(format!("{stem}--{revision}.vtt"));
    let asset = |path: &Path| -> Result<String> { portable_path(path.strip_prefix(root)?) };
    if storyboard_ready
        && request.random_thumbnail
        && matching.is_some_and(|file| file.width.is_some())
        && let Some(issues) = cached_issues
    {
        let input = path.clone();
        let target = thumb.clone();
        let thumbnail = asset(&thumb)?;

        generated.prepare(&thumb)?;
        let cancelled = cancellation.clone();
        tokio::task::spawn_blocking(move || {
            media_preview::generate_thumbnail(
                input.to_str().context("Media path is not UTF-8")?,
                rand::random::<f64>(),
                &target,
                move || cancelled.is_cancelled(),
            )
        })
        .await??;
        confirm_source()?;
        media_catalog::update_thumbnail(
            &request.pool,
            request.channel,
            &folder,
            filename,
            &hash,
            &thumbnail,
        )
        .await?;
        generated.paths.clear();
        cleanup_preview(
            &request.pool,
            root,
            previous.as_ref().and_then(|file| file.thumbnail.as_deref()),
            PREVIEW_DIRS[0],
            0,
        )
        .await;

        return Ok(("updated", issues.clone()));
    }

    let input = path.clone();
    let random_thumbnail = request.random_thumbnail;
    let keep_thumbnail = current_thumbnail.is_some();
    let reuse_storyboard = storyboard_ready && (saved_vtt.is_some() || keep_thumbnail);
    let preview_cancellation = cancellation.clone();
    let (probe, previews, mut generated, issues, validation_complete) =
        tokio::task::spawn_blocking(move || {
            let input = input.to_str().context("Media path is not UTF-8")?;
            let mut issues = Vec::new();
            let mut validation_complete = false;
            let cancelled = move || preview_cancellation.is_cancelled();
            let probe = match media_preview::inspect(input, cancelled.clone()) {
                Ok((probe, playback)) => {
                    match playback {
                        Ok(playback_issues) => {
                            validation_complete = true;
                            issues.extend(playback_issues);
                        }
                        Err(error) => issues.push(format!("Playback check failed: {error:#}")),
                    }
                    Some(probe)
                }
                Err(error) => {
                    issues.push(format!("Media could not be opened: {error:#}"));
                    None
                }
            };
            ensure!(!cancelled(), "Media import cancelled");
            let duration = probe
                .as_ref()
                .and_then(|probe| probe.format.duration)
                .map(|duration| (duration * 1000.0).round() as u64);
            let mut previews = None;

            if let Some(probe) = &probe {
                if probe.audio.is_empty() {
                    issues.push("No audio stream".into());
                }
                if probe.audio.is_empty() && probe.video.is_empty() {
                    issues.push("No playable audio or video stream".into());
                }

                if let Some(video) = probe.video.first()
                    && let Some(audio) = probe.audio.first()
                {
                    match (video.duration, audio.duration) {
                        (Some(video), Some(audio)) if video.is_finite() && audio.is_finite() => {
                            issues.extend(av_duration_mismatch(video, audio));
                        }
                        _ => {
                            issues.push(
                                "Audio and video stream durations could not be compared".into(),
                            );
                        }
                    }
                }

                if !probe.video.is_empty() {
                    if reuse_storyboard {
                        if random_thumbnail || !keep_thumbnail {
                            generated.prepare(&thumb)?;
                            let position = if random_thumbnail {
                                rand::random::<f64>()
                            } else {
                                0.5
                            };

                            match media_preview::generate_thumbnail(
                                input,
                                position,
                                &thumb,
                                cancelled.clone(),
                            ) {
                                Ok(()) => {
                                    previews = Some(media_preview::PreviewPaths {
                                        thumbnail: thumb,
                                        vtt: None,
                                    });
                                }
                                Err(error) => issues.push(format!(
                                    "Video preview could not be generated: {error:#}"
                                )),
                            }
                        }
                    } else {
                        generated.prepare(&thumb)?;
                        generated.prepare(&vtt)?;
                        for sheet in
                            media_preview::sprite_sheets(&vtt, duration.unwrap_or_default())
                        {
                            generated.prepare(&sheet)?;
                        }

                        let position = random_thumbnail.then(rand::random::<f64>);

                        match media_preview::generate(
                            input,
                            duration,
                            position,
                            &thumb,
                            &vtt,
                            cancelled.clone(),
                        ) {
                            Ok(paths) => previews = paths,
                            Err(error) => issues
                                .push(format!("Video preview could not be generated: {error:#}")),
                        }
                    }
                } else if random_thumbnail {
                    issues.push("Thumbnail requires a video stream".into());
                }
            }

            Ok::<_, anyhow::Error>((probe, previews, generated, issues, validation_complete))
        })
        .await??;
    confirm_source()?;

    let video = probe.as_ref().and_then(|probe| probe.video.first());
    let duration = probe
        .as_ref()
        .and_then(|probe| probe.format.duration)
        .map(|duration| (duration * 1000.0).round() as i64)
        .or_else(|| {
            if probe.is_none() {
                matching
                    .and_then(|file| i64::try_from(file.duration_ms).ok())
                    .filter(|duration| *duration > 0)
            } else {
                None
            }
        });
    let metadata = json!({
        "format": probe.as_ref().map(|probe| &probe.format.name),
        "video_codec": video.and_then(|stream| stream.codec_name.as_deref()),
        "frame_rate": video.map(|stream| stream.frame_rate.as_str()),
        "audio": probe.iter().flat_map(|probe| &probe.audio).map(|stream| json!({
            "codec": stream.codec_name, "channels": stream.channels, "sample_rate": stream.sample_rate
        })).collect::<Vec<_>>(),
        "validation_issues": issues,
        "validation_complete": validation_complete,
    }).to_string();
    let thumbnail = previews
        .as_ref()
        .map(|paths| asset(&paths.thumbnail))
        .transpose()?;
    let thumbnail = if request.random_thumbnail {
        thumbnail.as_deref().or(matching_thumbnail)
    } else {
        current_thumbnail
            .or(thumbnail.as_deref())
            .or(matching_thumbnail)
    };
    let sprite_vtt = previews
        .as_ref()
        .and_then(|paths| paths.vtt.as_deref())
        .map(asset)
        .transpose()?;
    let sprite_vtt = sprite_vtt.as_deref().or(saved_vtt);
    let new = media_catalog::save_file(
        &request.pool,
        CatalogFile {
            channel: request.channel,
            folder: &folder,
            folder_name,
            filename,
            hash: &hash,
            size,
            created_at,
            duration,
            width: video.and_then(|stream| stream.width).or_else(|| {
                matching
                    .filter(|_| probe.is_none())
                    .and_then(|file| file.width)
            }),
            height: video.and_then(|stream| stream.height).or_else(|| {
                matching
                    .filter(|_| probe.is_none())
                    .and_then(|file| file.height)
            }),
            metadata: &metadata,
            thumbnail,
            sprite_vtt,
            captures,
            refresh_extracted_fields: !request.random_thumbnail,
        },
    )
    .await?;
    // Keep the new storyboard and discard its unused poster during a repair.
    generated.paths.retain(|path| {
        previews.is_none()
            || (current_thumbnail.is_some()
                && !request.random_thumbnail
                && previews
                    .as_ref()
                    .is_some_and(|previews| *path == previews.thumbnail))
    });
    if let Some(previous) = previous.as_ref() {
        if previous.thumbnail.as_deref() != thumbnail {
            cleanup_preview(
                &request.pool,
                root,
                previous.thumbnail.as_deref(),
                PREVIEW_DIRS[0],
                0,
            )
            .await;
        }
        cleanup_preview(
            &request.pool,
            root,
            previous.vtt.as_deref(),
            PREVIEW_DIRS[1],
            previous.duration_ms,
        )
        .await;
    }

    Ok((if new { "imported" } else { "updated" }, issues))
}

struct GeneratedPreviews {
    root: PathBuf,
    paths: Vec<PathBuf>,
}

impl GeneratedPreviews {
    fn prepare(&mut self, path: &Path) -> Result<()> {
        validate_path(&self.root, path)?;
        fs::create_dir_all(path.parent().context("Missing preview directory")?)?;
        validate_path(&self.root, path)?;
        self.paths.push(path.to_owned());

        Ok(())
    }
}

impl Drop for GeneratedPreviews {
    fn drop(&mut self) {
        for path in &self.paths {
            remove_preview(&self.root, path);
        }
    }
}

fn preview_path(root: &Path, path: &str, directory: &str) -> Option<PathBuf> {
    let relative = Path::new(path);
    let joined = root.join(relative);

    (media_catalog::valid_relative_path(path)
        && relative.starts_with(directory)
        && validate_path(root, &joined).is_ok())
    .then_some(joined)
}

fn remove_preview(root: &Path, path: &Path) {
    // A symlink in a preview directory must not redirect deletion into media storage.
    let Ok(relative) = path.strip_prefix(root) else {
        return;
    };
    let Some(directory) = PREVIEW_DIRS
        .iter()
        .find(|directory| relative.starts_with(directory))
    else {
        return;
    };
    let (Ok(root), Some(parent)) = (root.canonicalize(), path.parent()) else {
        return;
    };
    if !parent
        .canonicalize()
        .is_ok_and(|parent| parent.starts_with(root.join(directory)))
    {
        return;
    }

    if let Err(error) = fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("Could not remove media preview {}: {error}", path.display());
    }
}

pub(crate) async fn remove_catalog_file(
    pool: &Pool,
    root: Option<&Path>,
    channel: i32,
    id: i64,
    expected_path: Option<(&str, &str)>,
) -> storage::Result<bool> {
    let Some(file) = media_catalog::delete_file(pool, channel, id, expected_path).await? else {
        return Ok(false);
    };

    if let Some(root) = root {
        cleanup_preview(pool, root, file.thumbnail.as_deref(), PREVIEW_DIRS[0], 0).await;
        cleanup_preview(
            pool,
            root,
            file.sprite_vtt.as_deref(),
            PREVIEW_DIRS[1],
            file.duration_ms.unwrap_or_default().max(0) as u64,
        )
        .await;
    }

    Ok(true)
}

async fn cleanup_preview(
    pool: &Pool,
    root: &Path,
    asset: Option<&str>,
    directory: &str,
    duration: u64,
) {
    let Some(asset) = asset else {
        return;
    };
    let Some(path) = preview_path(root, asset, directory) else {
        return;
    };

    match media_catalog::preview_is_referenced(pool, asset).await {
        Ok(false) => {
            if directory == PREVIEW_DIRS[1] {
                for sheet in media_preview::sprite_sheets(&path, duration) {
                    remove_preview(root, &sheet);
                }
            }
            remove_preview(root, &path);
        }
        Ok(true) => {}
        Err(error) => log::warn!("Could not check references to media preview {asset}: {error}"),
    }
}

fn portable_path(path: &Path) -> Result<String> {
    path.iter()
        .map(|part| part.to_str().context("Path is not UTF-8"))
        .collect::<Result<Vec<_>>>()
        .map(|parts| parts.join("/"))
}

fn validate_path(root: &Path, path: &Path) -> Result<()> {
    ensure_path_within_root(root, path).map_err(|error| anyhow::anyhow!("{error}"))
}

// xxh3-128-sampled-v1 hashes the little-endian file length followed by
// the whole file up to 768 KiB, or three 256 KiB samples from larger files.
fn fingerprint(path: &Path) -> Result<(String, i64, SystemTime, Option<i64>)> {
    const BLOCK: u64 = 256 * 1024;
    let mut file = File::open(path)?;
    let metadata = file.metadata()?;
    let len = metadata.len();
    let modified = metadata.modified()?;
    let created_at = metadata
        .created()
        .ok()
        .and_then(|time| jiff::Timestamp::try_from(time).ok())
        .map(jiff::Timestamp::as_millisecond);
    let mut hash = Xxh3::new();
    hash.update(&len.to_le_bytes());
    if len <= BLOCK * 3 {
        let mut buffer = vec![0; len as usize];
        file.read_exact(&mut buffer)?;
        hash.update(&buffer);
    } else {
        let mut buffer = vec![0; BLOCK as usize];
        for offset in [0, (len - BLOCK) / 2, len - BLOCK] {
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(&mut buffer)?;
            hash.update(&buffer);
        }
    }
    Ok((
        format!("{:032x}", hash.digest128()),
        len.try_into()?,
        modified,
        created_at,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        db::handles::db_migrate,
        db::storage::{self, PoolOptions},
    };

    #[test]
    fn active_import_resumes_with_the_recent_results_and_ignores_finished_jobs() {
        let imports = CatalogImports::default();
        let id = Uuid::new_v4();
        let job = Arc::new(ImportJob {
            channel: 1,
            user: 2,
            events: Mutex::default(),
            revision: watch::channel(0).0,
            cancellation: CancellationToken::new(),
        });

        imports.jobs.lock().unwrap().push_back((id, job.clone()));
        assert_eq!(imports.active(1, 2).unwrap().after, 0);
        assert!(imports.active(1, 1).is_none());
        assert!(imports.active(2, 2).is_none());

        job.push("started", String::new(), None, Some(12));
        for index in 1..=8 {
            job.push("imported", format!("clip-{index}.mp4"), None, Some(12));
        }

        let resume = imports.active(1, 2).unwrap();
        assert_eq!(resume.id, id.to_string());
        assert_eq!(resume.after, 4);
        assert_eq!(job.event(resume.after).unwrap().path, "clip-4.mp4");

        job.push("finished", String::new(), None, None);
        assert!(imports.active(1, 2).is_none());
        assert_eq!(imports.latest(1, 2), Some(id));
    }

    #[tokio::test]
    async fn catalog_pruning_checks_both_path_parts_before_deleting_a_reused_id() {
        let pool = PoolOptions::new()
            .max_connections(1)
            .connect(":memory:")
            .await
            .unwrap();

        db_migrate(&pool).await.unwrap();
        storage::raw_sql(
            "INSERT INTO media_sources (id, channel_id, path, name) VALUES (1, 1, 'New', 'New');
             INSERT INTO media_files (id, source_id, filename, name, file_hash)
             VALUES (7, 1, 'clip.mp4', 'New clip', 'hash');",
        )
        .execute(&pool)
        .await
        .unwrap();

        for stale in [("Old", "clip.mp4"), ("New", "old.mp4")] {
            assert!(
                !remove_catalog_file(&pool, None, 1, 7, Some(stale))
                    .await
                    .unwrap()
            );
        }

        assert!(
            remove_catalog_file(&pool, None, 1, 7, Some(("New", "clip.mp4")))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn reimports_extracted_fields_and_reuses_previews_and_shared_entries() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let folder = root.join("Programs");
        fs::create_dir(&folder).unwrap();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_mix/no_audio.mp4");
        let first = folder.join("Series # Episode # Ada Example.mp4");
        let second = folder.join("Series # Episode # Ada Example.mkv");
        fs::copy(&fixture, &first).unwrap();
        fs::copy(&fixture, &second).unwrap();

        let pool = PoolOptions::new()
            .max_connections(1)
            .connect(":memory:")
            .await
            .unwrap();
        db_migrate(&pool).await.unwrap();
        storage::raw_sql(
            r#"INSERT INTO media_attributes (id, key, name, input_type) VALUES (17, 'series', 'Series', 'select');
               UPDATE media_attributes SET options = '{"choices":[{"value":"Series","label":"Series"}]}' WHERE id = 17;
               INSERT INTO media_attribute_types (id, key, name, fields)
               VALUES (12, 'speaker', 'Speaker', '[{"key":"first_name"},{"key":"last_name"}]');
               INSERT INTO media_attribute_entries (type_id, values_json)
               VALUES (12, '{"first_name":"Ada","last_name":"Example","bio":"Kept"}');
               INSERT INTO config_media (channel_id, filename_rules)
               VALUES (1, '[{"pattern":"^(?P<series>[^#]+)#(?P<name>[^#]+)#(?P<speakers>[^#]+)$",
                 "captures":{"series":{"attribute":"series"},"name":{"file_field":"name"},
                 "speakers":{"entry_type":"speaker","separator":","}}}]');"#,
        ).execute(&pool).await.unwrap();
        let rules = media_catalog::rules(&pool, 1)
            .await
            .unwrap()
            .into_iter()
            .map(compile_rule)
            .collect::<Result<Vec<_>>>()
            .unwrap();
        let mut request = ImportRequest {
            pool: pool.clone(),
            root: root.clone(),
            path: folder.clone(),
            extensions: vec!["mp4".into(), "mkv".into()],
            channel: 1,
            user: 1,
            random_thumbnail: false,
        };

        let import_start = jiff::Timestamp::now().as_millisecond();
        let filesystem_date = fingerprint(&first).unwrap().3;

        assert_eq!(
            import_file(&request, &rules, first.clone(), &CancellationToken::new())
                .await
                .unwrap()
                .0,
            "imported"
        );
        assert_eq!(
            import_file(&request, &rules, second, &CancellationToken::new())
                .await
                .unwrap()
                .0,
            "imported"
        );
        let recorded = media_catalog::file_detail(&pool, 1, 1)
            .await
            .unwrap()
            .unwrap()
            .created_at
            .unwrap();

        if let Some(filesystem_date) = filesystem_date {
            assert_eq!(recorded, filesystem_date);
        } else {
            assert!((import_start..=jiff::Timestamp::now().as_millisecond()).contains(&recorded));
        }

        // Reimporting without a filesystem timestamp retains the date already stored.
        media_catalog::refresh_file_fields(
            &pool,
            1,
            &fingerprint(&first).unwrap().0,
            "Episode",
            None,
            vec![],
        )
        .await
        .unwrap();
        assert_eq!(
            media_catalog::file_detail(&pool, 1, 1)
                .await
                .unwrap()
                .unwrap()
                .created_at,
            Some(recorded)
        );

        let before = media_catalog::existing_file(
            &pool,
            1,
            "Programs",
            first.file_name().unwrap().to_str().unwrap(),
        )
        .await
        .unwrap()
        .unwrap();

        storage::raw_sql(
            r#"UPDATE media_files SET name = 'Stale', description = 'Keep this description' WHERE id = 1;
               UPDATE media_file_attributes SET value = '"Stale"' WHERE file_id = 1;
               INSERT INTO media_attribute_entries (type_id, values_json) VALUES (12, '{"first_name":"Old","last_name":"Speaker"}');
               UPDATE media_file_attribute_entries SET entry_id = 2 WHERE file_id = 1;"#,
        ).execute(&pool).await.unwrap();

        assert_eq!(
            import_file(&request, &rules, first.clone(), &CancellationToken::new())
                .await
                .unwrap()
                .0,
            "updated"
        );

        let after = media_catalog::existing_file(
            &pool,
            1,
            "Programs",
            first.file_name().unwrap().to_str().unwrap(),
        )
        .await
        .unwrap()
        .unwrap();
        let fields: (String, String, String) = storage::query_as(
            "SELECT f.name, f.description, a.value FROM media_files f
             JOIN media_file_attributes a ON a.file_id = f.id WHERE f.id = 1",
        )
        .fetch_one(&pool)
        .await
        .unwrap();

        assert_eq!(
            fields,
            (
                "Episode".into(),
                "Keep this description".into(),
                "\"Series\"".into()
            )
        );
        assert_eq!(before.hash, after.hash);
        assert_eq!(before.thumbnail, after.thumbnail);
        assert_eq!(before.vtt, after.vtt);

        let sources: Vec<String> = storage::query_scalar("SELECT path FROM media_sources")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(sources, ["Programs"]);
        let links: Vec<i64> = storage::query_scalar(
            "SELECT entry_id FROM media_file_attribute_entries ORDER BY file_id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(links, [1, 1]);
        let previews: Vec<(String, String, String)> = storage::query_as(
            "SELECT filename, thumbnail_path, sprite_vtt_path FROM media_files ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_ne!(previews[0].1, previews[1].1);
        for (filename, thumbnail, vtt) in &previews {
            assert!(!filename.contains('/'));
            assert!(thumbnail.starts_with("00-thumbnails/Programs/"));
            assert!(vtt.starts_with("00-sprites/Programs/"));
            let digest = fingerprint(&folder.join(filename)).unwrap().0;
            assert!(thumbnail.contains(&digest));
            assert!(!vtt.contains(&digest));
            let poster = ff_engine::probe_media(root.join(thumbnail).to_str().unwrap()).unwrap();
            assert_eq!(poster.video[0].width, Some(512));
            assert_eq!(poster.video[0].height, Some(288));
            assert_eq!(&fs::read(root.join(thumbnail)).unwrap()[8..12], b"WEBP");
            let contents = fs::read_to_string(root.join(vtt)).unwrap();
            assert!(contents.starts_with("WEBVTT\n\n00:00:00.000 --> "));
            assert!(contents.contains(".webp#xywh=0,0,160,90"));
            assert!(contents.contains("%23"));
        }

        let original_thumbnail = root.join(&previews[0].1);
        let original_vtt = root.join(&previews[0].2);
        let missing_sheet = media_preview::sprite_sheets(&original_vtt, 1)
            .next()
            .unwrap();

        fs::remove_file(&missing_sheet).unwrap();
        assert_eq!(
            import_file(&request, &rules, first.clone(), &CancellationToken::new())
                .await
                .unwrap()
                .0,
            "updated"
        );
        assert!(original_thumbnail.is_file());
        assert!(!original_vtt.exists());

        let repaired = media_catalog::existing_file(&pool, 1, "Programs", &previews[0].0)
            .await
            .unwrap()
            .unwrap();
        let repaired_vtt = root.join(repaired.vtt.as_ref().unwrap());

        assert!(repaired_vtt.is_file());
        assert!(
            media_preview::sprite_sheets(&repaired_vtt, repaired.duration_ms)
                .all(|path| path.is_file())
        );

        // A catalog entry from before validation still has a usable storyboard.
        storage::query("UPDATE media_files SET metadata = '{}' WHERE filename = ?1")
            .bind(&previews[0].0)
            .execute(&pool)
            .await
            .unwrap();

        request.random_thumbnail = true;
        assert_eq!(
            import_file(&request, &rules, first.clone(), &CancellationToken::new())
                .await
                .unwrap()
                .0,
            "updated"
        );

        let manual = media_catalog::existing_file(&pool, 1, "Programs", &previews[0].0)
            .await
            .unwrap()
            .unwrap();
        let manual_thumbnail = root.join(manual.thumbnail.unwrap());

        assert_eq!(&fs::read(&manual_thumbnail).unwrap()[8..12], b"WEBP");
        assert!(!original_thumbnail.exists());
        assert_eq!(manual.vtt, repaired.vtt);
        request.random_thumbnail = false;

        let invalid = folder.join("Unknown # Episode # Ada Example.mp4");
        fs::copy(&fixture, &invalid).unwrap();

        let error = import_file(&request, &rules, invalid.clone(), &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("configured choices"));
        for directory in PREVIEW_DIRS {
            assert!(
                fs::read_dir(root.join(directory).join("Programs"))
                    .unwrap()
                    .all(|entry| !entry
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .starts_with("Unknown"))
            );
        }
        fs::remove_file(invalid).unwrap();

        storage::query("UPDATE media_files SET name = 'Edited' WHERE filename = ?1")
            .bind(first.file_name().unwrap().to_str().unwrap())
            .execute(&pool)
            .await
            .unwrap();
        // Force technical re-import without changing the decodable input.
        storage::query("UPDATE media_files SET file_hash = 'older-hash' WHERE filename = ?1")
            .bind(first.file_name().unwrap().to_str().unwrap())
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            import_file(&request, &rules, first, &CancellationToken::new())
                .await
                .unwrap()
                .0,
            "updated"
        );
        assert!(!manual_thumbnail.exists());
        assert!(!repaired_vtt.exists());
        assert!(
            media_preview::sprite_sheets(&repaired_vtt, repaired.duration_ms)
                .all(|path| !path.exists())
        );
        let name: String =
            storage::query_scalar("SELECT name FROM media_files ORDER BY id LIMIT 1")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(name, "Episode");
        assert_eq!(
            scan(
                &root,
                &root,
                &request.extensions,
                &media_catalog::excluded_folders_pattern(&[]).unwrap(),
                &CancellationToken::new()
            )
            .unwrap()
            .len(),
            2
        );

        let renamed = serde_json::from_value(json!({
            "key": "speaker", "name": "Speaker",
            "fields": [
                {"previous_key":"first_name","key":"given_name","name":"Given name","input_type":"text"},
                {"previous_key":"last_name","key":"family_name","name":"Family name","input_type":"text"}
            ]
        })).unwrap();
        media_catalog::update_type(&pool, 12, renamed)
            .await
            .unwrap();

        let first = folder.join("Series # Episode # Ada Example.mp4");
        import_file(&request, &rules, first.clone(), &CancellationToken::new())
            .await
            .unwrap();
        let file = media_catalog::file_detail(&pool, 1, 1)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(file.entries[0].id, 1);
        assert_eq!(
            file.entries[0].values,
            json!({"given_name":"Ada","family_name":"Example"})
        );

        let missing = folder.join("Series # Episode # Ada Example.mkv");
        fs::remove_file(missing).unwrap();
        request.random_thumbnail = false;
        let job = ImportJob {
            channel: 1,
            user: 1,
            events: Mutex::default(),
            revision: watch::channel(0).0,
            cancellation: CancellationToken::new(),
        };
        job.cancel();
        run(request, &job).await.unwrap();
        assert!(job.event(0).is_none());
        assert_eq!(
            media_catalog::catalog_paths(&pool, 1).await.unwrap().len(),
            2
        );

        let thumbnail = root.join(file.summary.thumbnail.unwrap());
        let vtt: String =
            storage::query_scalar("SELECT sprite_vtt_path FROM media_files WHERE id = 1")
                .fetch_one(&pool)
                .await
                .unwrap();
        let vtt = root.join(vtt);
        let sheets: Vec<_> =
            media_preview::sprite_sheets(&vtt, file.summary.duration_ms.unwrap() as u64).collect();

        assert!(thumbnail.is_file() && vtt.is_file() && sheets.iter().all(|sheet| sheet.is_file()));
        assert!(
            remove_catalog_file(&pool, Some(&root), 1, 1, None)
                .await
                .unwrap()
        );
        assert!(first.is_file());
        assert!(!thumbnail.exists() && !vtt.exists() && sheets.iter().all(|sheet| !sheet.exists()));
    }

    #[tokio::test]
    async fn catalog_validation_records_unreadable_files_and_accepts_playable_media() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let broken = root.join("broken.mp4");
        let playable = root.join("playable.mp4");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_mix/short_audio.mp4");
        let pool = PoolOptions::new()
            .max_connections(1)
            .connect(":memory:")
            .await
            .unwrap();
        let request = ImportRequest {
            pool: pool.clone(),
            root: root.clone(),
            path: root,
            extensions: vec!["mp4".into()],
            channel: 1,
            user: 1,
            random_thumbnail: false,
        };

        db_migrate(&pool).await.unwrap();
        fs::copy(fixture, &playable).unwrap();
        fs::write(&broken, b"not an MP4 file").unwrap();

        let (status, issues) = import_file(&request, &[], playable, &CancellationToken::new())
            .await
            .unwrap();

        assert_eq!(status, "imported");
        assert!(issues.is_empty(), "{issues:?}");

        let (status, issues) =
            import_file(&request, &[], broken.clone(), &CancellationToken::new())
                .await
                .unwrap();
        let stored = media_catalog::existing_file(&pool, 1, ".", "broken.mp4")
            .await
            .unwrap()
            .unwrap();

        assert_eq!(status, "imported");
        assert!(
            issues
                .iter()
                .any(|issue| issue.starts_with("Media could not be opened"))
        );
        assert_eq!(stored.validation_issues, Some(issues));
        assert!(stored.thumbnail.is_none() && stored.vtt.is_none());
        assert!(!stored.validation_complete);

        let (status, issues) = import_file(&request, &[], broken, &CancellationToken::new())
            .await
            .unwrap();

        assert_eq!(status, "updated");
        assert!(
            issues
                .iter()
                .any(|issue| issue.starts_with("Media could not be opened"))
        );
    }

    #[test]
    fn small_fingerprints_cover_the_entire_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("small.mp4");
        fs::write(&path, "x").unwrap();
        let first = fingerprint(&path).unwrap().0;
        assert_eq!(first.len(), 32);
        assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
        fs::write(&path, "y").unwrap();
        assert_ne!(fingerprint(&path).unwrap().0, first);
    }
}
