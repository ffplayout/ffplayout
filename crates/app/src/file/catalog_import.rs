use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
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

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

use crate::{
    db::{
        handles::{
            media_catalog::{
                self, Capture, CatalogFile, FilenameRule, Reconciliation, portable_path,
            },
            playlists,
        },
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
    shutdown: CancellationToken,
}

#[cfg_attr(test, derive(Clone))]
pub(crate) struct ImportRequest {
    pub pool: Pool,
    pub root: PathBuf,
    pub path: PathBuf,
    pub extensions: Vec<String>,
    pub channel: i32,
    pub user: i32,
    pub random_thumbnail: bool,
    pub force: bool,
    pub regenerate_previews: bool,
}

impl CatalogImports {
    pub(crate) fn start(&self, request: ImportRequest) -> Result<Uuid, ServiceError> {
        let mut jobs = self.jobs.lock().unwrap();
        if self.shutdown.is_cancelled() {
            return Err(ServiceError::ServiceUnavailable(
                "The server is shutting down".into(),
            ));
        }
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
            cancellation: self.shutdown.child_token(),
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

    pub fn begin_shutdown(&self) {
        // Serialize shutdown with start so all accepted jobs are visible to the waiter.
        let _jobs = self.jobs.lock().unwrap();
        self.shutdown.cancel();
    }

    pub async fn wait_for_shutdown(&self) {
        // The registry allows at most one running job.
        let job = self.jobs.lock().unwrap().back().map(|(_, job)| job.clone());
        let Some(job) = job else {
            return;
        };
        let mut revision = job.subscribe();

        loop {
            revision.borrow_and_update();
            if job.finished() || revision.changed().await.is_err() {
                return;
            }
        }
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
        let catalog = media_catalog::catalog_scan_paths(&request.pool, request.channel).await?;
        let root = request.root.clone();
        let scanned = request.path.clone();
        let cancellation = job.cancellation.clone();
        tokio::task::spawn_blocking(move || {
            catalog
                .into_iter()
                .take_while(|_| !cancellation.is_cancelled())
                .filter_map(|(id, folder, filename, parent, known_missing)| {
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
                    .then_some((id, folder, filename, parent, known_missing))
                })
                .collect::<Vec<_>>()
        })
        .await?
    } else {
        Vec::new()
    };

    // An empty mount point is also a readable directory. Without a trusted
    // storage identity, leave existing catalog records intact in this case.
    ensure!(
        request.path != request.root || !files.is_empty() || missing.is_empty(),
        "No media found in the storage root. Catalog cleanup skipped because storage may be unavailable."
    );

    let total = Some(files.len() + missing.iter().filter(|item| !item.4).count());

    job.push("started", String::new(), None, total);

    let movable: Vec<_> = missing
        .iter()
        .filter(|(_, folder, filename, parent, _)| {
            let relative = catalog_relative_path(folder, filename);
            parent_available(&request.root.join(relative), parent.as_deref())
        })
        .map(|(id, folder, filename, _, _)| (*id, folder.clone(), filename.clone()))
        .collect();
    let moved = if movable.is_empty() || files.is_empty() {
        HashMap::new()
    } else {
        relink_moves(&request, &files, &movable, &job.cancellation).await?
    };
    let mut import_failed = false;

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
                    Err(error) => {
                        import_failed = true;
                        job.push("failed", display, Some(format!("{error:#}")), total);
                    }
                }
            }
            Err(error) => {
                import_failed = true;
                job.push("failed", String::new(), Some(error.to_string()), total);
            }
        }
    }
    for (id, folder, filename, parent, known_missing) in missing {
        if job.cancellation.is_cancelled() {
            break;
        }

        let relative = catalog_relative_path(&folder, &filename);
        let path = request.root.join(&relative);
        let display = relative.display().to_string();

        if let Some(CatalogMove::Relinked(target)) = moved.get(&id) {
            if !known_missing {
                job.push("moved", target.display().to_string(), Some(display), total);
            }
            continue;
        }

        if import_failed
            || !request.path.is_dir()
            || validate_path(&request.root, &path).is_err()
            || !matches!(path.try_exists(), Ok(false))
            || !parent_available(&path, parent.as_deref())
        {
            if !known_missing {
                job.push(
                    "skipped",
                    display,
                    Some(
                        "Catalog cleanup skipped after an incomplete scan or storage change."
                            .into(),
                    ),
                    total,
                );
            }
            continue;
        }

        let ambiguous = matches!(moved.get(&id), Some(CatalogMove::Ambiguous));
        let result = media_catalog::reconcile_missing(
            &request.pool,
            request.channel,
            id,
            &folder,
            &filename,
            ambiguous,
        )
        .await;

        match result {
            Ok(Reconciliation::Missing) => job.push(
                "missing",
                display,
                ambiguous.then(|| {
                    "Multiple possible matches. Catalog entry retained for review.".into()
                }),
                total,
            ),
            Ok(Reconciliation::Removed(file) | Reconciliation::Archived(file)) => {
                cleanup_file_previews(&request.pool, &request.root, &file).await;
                if !known_missing {
                    job.push("removed", display, None, total);
                }
            }
            Ok(Reconciliation::Unchanged) if !known_missing => {
                job.push("skipped", display, None, total);
            }
            Ok(Reconciliation::Unchanged) => {}
            Err(error) if known_missing => return Err(error),
            Err(error) => job.push("failed", display, Some(error.to_string()), total),
        }
    }

    Ok(())
}

type CatalogPath = (i64, String, String);

enum CatalogMove {
    Relinked(PathBuf),
    Ambiguous,
}

async fn relink_moves(
    request: &ImportRequest,
    files: &[Result<PathBuf, walkdir::Error>],
    missing: &[CatalogPath],
    cancellation: &CancellationToken,
) -> Result<HashMap<i64, CatalogMove>> {
    let fingerprints = media_catalog::catalog_fingerprints(&request.pool, request.channel).await?;
    let missing_ids: HashSet<_> = missing.iter().map(|(id, _, _)| *id).collect();
    let mut previous = HashMap::<_, Vec<_>>::new();
    let mut known = HashSet::new();

    for (id, folder, filename, hash, size) in fingerprints {
        let relative = catalog_relative_path(&folder, &filename);
        known.insert(request.root.join(&relative));

        if missing_ids.contains(&id)
            && let Some(size) = size
        {
            previous
                .entry((hash, size))
                .or_default()
                .push((id, relative));
        }
    }

    if previous.is_empty() {
        return Ok(HashMap::new());
    }

    let unknown: Vec<_> = files
        .iter()
        .filter_map(|file| file.as_ref().ok())
        .filter(|file| !known.contains(*file))
        .cloned()
        .collect();
    let root = request.root.clone();
    let cancelled = cancellation.clone();
    let matches = tokio::task::spawn_blocking(move || {
        let mut matches = HashMap::<_, Vec<_>>::new();

        for path in unknown {
            ensure!(!cancelled.is_cancelled(), "Media import cancelled");
            validate_path(&root, &path)?;
            let (hash, size, modified, _) = fingerprint_cached(&path, None)?;

            if previous.contains_key(&(hash.clone(), size)) {
                matches
                    .entry((hash, size))
                    .or_default()
                    .push((path, modified));
            }
        }

        Ok::<_, anyhow::Error>((previous, matches))
    })
    .await?;
    let Ok((mut previous, matches)) = matches else {
        return Ok(HashMap::new());
    };
    if matches.is_empty() {
        return Ok(HashMap::new());
    }

    let mut relinked = HashMap::new();

    for (fingerprint, targets) in matches {
        if cancellation.is_cancelled() {
            break;
        }

        let Some(sources) = previous.remove(&fingerprint) else {
            continue;
        };
        let ([(id, source)], [(target, modified)]) = (sources.as_slice(), targets.as_slice())
        else {
            for (id, _) in sources {
                relinked.insert(id, CatalogMove::Ambiguous);
            }
            continue;
        };
        let absolute = request.root.join(source);
        let target_path = target.strip_prefix(&request.root)?;

        if !matches!(absolute.try_exists(), Ok(false))
            || validate_path(&request.root, target).is_err()
            || !target.metadata().is_ok_and(|metadata| {
                i64::try_from(metadata.len()).ok() == Some(fingerprint.1)
                    && metadata.modified().ok() == Some(*modified)
            })
        {
            continue;
        }

        media_catalog::prepare_catalog_move(&request.pool, request.channel, source, target_path)
            .await?
            .commit()
            .await?;
        relinked.insert(*id, CatalogMove::Relinked(target_path.to_owned()));
    }

    Ok(relinked)
}

fn catalog_relative_path(folder: &str, filename: &str) -> PathBuf {
    Path::new(if folder == "." { "" } else { folder }).join(filename)
}

#[cfg(unix)]
fn storage_parent_identity(path: &Path) -> Option<String> {
    let metadata = path.metadata().ok()?;

    Some(format!("{}:{}", metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn storage_parent_identity(_path: &Path) -> Option<String> {
    None
}

fn parent_available(path: &Path, expected: Option<&str>) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    let Some(expected) = expected else {
        return parent.is_dir();
    };

    if let Some(identity) = storage_parent_identity(parent) {
        return identity == expected;
    }

    // Missing folders can be ordinary deletions. Require the nearest
    // still-accessible ancestor to be on the recorded device.
    let Some((device, _)) = expected.split_once(':') else {
        return false;
    };
    for ancestor in parent.ancestors().skip(1) {
        match ancestor.try_exists() {
            Ok(true) => {
                return storage_parent_identity(ancestor)
                    .is_some_and(|identity| identity.split(':').next() == Some(device));
            }
            Ok(false) => {}
            Err(_) => return false,
        }
    }

    false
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
) -> Result<Vec<Result<PathBuf, walkdir::Error>>> {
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

    let previous =
        media_catalog::existing_file(&request.pool, request.channel, &folder, filename).await?;
    let cached = previous.as_ref().and_then(|file| {
        (!request.force && !file.missing).then_some((
            file.size?,
            file.modified_at?,
            file.hash.clone(),
        ))
    });
    let hash_path = path.clone();
    let (hash, size, modified, created_at) =
        tokio::task::spawn_blocking(move || fingerprint_cached(&hash_path, cached)).await??;
    let modified_at = file_timestamp(modified);
    let storage_parent = path.parent().and_then(storage_parent_identity);
    let matching = previous.as_ref().filter(|file| file.hash == hash);
    let stem = relative
        .file_stem()
        .and_then(|name| name.to_str())
        .context("Filename has no stem")?;
    let (thumb, vtt) = preview_targets(request, folder_path, stem, previous.as_ref()).await?;
    let asset = |path: &Path| -> Result<String> { portable_path(path.strip_prefix(root)?) };
    let thumbnail_asset = asset(&thumb)?;
    let vtt_asset = asset(&vtt)?;
    let storyboard_ready = !request.regenerate_previews
        && matching.is_some_and(|file| {
            if file.width.is_none() || file.duration_ms == 0 {
                return file.vtt.is_none();
            }

            file.vtt
                .as_deref()
                .filter(|path| *path == vtt_asset)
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

    let current_thumbnail =
        matching_thumbnail.filter(|path| !request.regenerate_previews && *path == thumbnail_asset);

    let cached_issues = matching
        .filter(|file| file.validation_complete)
        .and_then(|file| file.validation_issues.as_ref());
    let saved_vtt = matching.and_then(|file| file.vtt.as_deref());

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

    if !request.force
        && !matching.is_some_and(|file| file.missing)
        && !request.random_thumbnail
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
            (modified_at, storage_parent.as_deref()),
            captures,
        )
        .await?;

        return Ok(("updated", issues.clone()));
    }

    let mut generated = GeneratedPreviews::default();
    if storyboard_ready
        && !matching.is_some_and(|file| file.missing)
        && request.random_thumbnail
        && matching.is_some_and(|file| file.width.is_some())
        && let Some(issues) = cached_issues
    {
        let input = path.clone();
        let target = generated.stage(root, &thumb)?;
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
        generated.publish(root, &thumb)?;
        media_catalog::update_thumbnail(
            &request.pool,
            request.channel,
            &folder,
            filename,
            &hash,
            &thumbnail_asset,
        )
        .await?;
        generated.published.clear();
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
    let preview_root = root.clone();
    let thumbnail_target = thumb.clone();
    let storyboard_target = vtt.clone();
    let random_thumbnail = request.random_thumbnail || request.regenerate_previews;
    let keep_thumbnail = current_thumbnail.is_some();
    let reuse_storyboard = storyboard_ready && (saved_vtt.is_some() || keep_thumbnail);
    let preview_cancellation = cancellation.clone();
    let (probe, previews, mut generated, mut issues, validation_complete) =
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
                            let thumb = generated.stage(&preview_root, &thumbnail_target)?;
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
                        let thumb = generated.stage(&preview_root, &thumbnail_target)?;
                        let vtt = generated.stage(&preview_root, &storyboard_target)?;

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

    let mut affected_playlists = Vec::new();
    if let Some(original) = previous
        .as_ref()
        .filter(|file| !file.missing && matching.is_none())
    {
        affected_playlists =
            playlists::usage_dates(&request.pool, request.channel, original.id).await?;
    }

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
        "storage_parent": storage_parent,
        "affected_playlists": affected_playlists,
    }).to_string();
    let thumbnail = previews.as_ref().map(|_| thumbnail_asset.as_str());
    let thumbnail = if request.random_thumbnail {
        thumbnail.or(matching_thumbnail)
    } else {
        current_thumbnail.or(thumbnail).or(matching_thumbnail)
    };
    let new_storyboard = previews.as_ref().is_some_and(|paths| paths.vtt.is_some());
    let sprite_vtt = new_storyboard.then_some(vtt_asset.as_str()).or(saved_vtt);
    if previews.is_some() && (current_thumbnail.is_none() || request.random_thumbnail) {
        generated.publish(root, &thumb)?;
    }
    let duration_ms = duration.unwrap_or_default().max(0) as u64;
    if new_storyboard {
        for sheet in media_preview::sprite_sheets(&vtt, duration_ms) {
            generated.publish(root, &sheet)?;
        }
        generated.publish(root, &vtt)?;
    }

    let status = media_catalog::save_file(
        &request.pool,
        CatalogFile {
            channel: request.channel,
            folder: &folder,
            folder_name,
            filename,
            hash: &hash,
            size,
            created_at,
            modified_at,
            validation_status: if !issues.is_empty() {
                "issues"
            } else if validation_complete {
                "valid"
            } else {
                "unknown"
            },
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
            refresh_extracted_fields: !request.random_thumbnail && !request.regenerate_previews,
        },
    )
    .await?;
    if status != "restored" && !affected_playlists.is_empty() {
        issues.push(format!(
            "Source changed. Check trims in {} playlist(s): {}",
            affected_playlists.len(),
            affected_playlists
                .iter()
                .take(10)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    generated.published.clear();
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
        if new_storyboard && previous.vtt.as_deref() == sprite_vtt {
            let count = media_preview::sprite_sheets(&vtt, duration_ms).count();
            for sheet in media_preview::sprite_sheets(&vtt, previous.duration_ms).skip(count) {
                remove_preview(root, &sheet);
            }
        } else {
            cleanup_preview(
                &request.pool,
                root,
                previous.vtt.as_deref(),
                PREVIEW_DIRS[1],
                previous.duration_ms,
            )
            .await;
        }
    }

    Ok((status, issues))
}

async fn preview_targets(
    request: &ImportRequest,
    folder: &Path,
    stem: &str,
    previous: Option<&media_catalog::ExistingFile>,
) -> Result<(PathBuf, PathBuf)> {
    let stem = &stem[..stem.floor_char_boundary(234)];
    let root = &request.root;
    let thumbnail_dir = root.join(PREVIEW_DIRS[0]).join(folder);
    let storyboard_dir = root.join(PREVIEW_DIRS[1]).join(folder);
    let old_thumbnail = previous.and_then(|file| file.thumbnail.as_deref());
    let old_vtt = previous.and_then(|file| file.vtt.as_deref());
    let owned_name = |asset: Option<&str>, directory: &Path, suffix: &str| {
        let path = root.join(asset?);
        if path.parent()? != directory {
            return None;
        }

        let name = path.file_name()?.to_str()?.strip_suffix(suffix)?;
        if name == stem
            || name
                .strip_prefix(stem)
                .and_then(|rest| rest.strip_prefix("--"))
                .is_some_and(|tag| {
                    tag.len() == 6 && tag.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
        {
            return Some(name.to_owned());
        }

        None
    };
    let available = async |path: &Path, owned: Option<&str>| -> Result<bool> {
        let relative = portable_path(path.strip_prefix(root)?)?;
        if owned == Some(relative.as_str()) {
            return Ok(true);
        }

        Ok(preview_target_is_absent(path)?
            && !media_catalog::preview_is_referenced(&request.pool, &relative).await?)
    };
    let mut name = owned_name(old_thumbnail, &thumbnail_dir, "--512.webp")
        .or_else(|| owned_name(old_vtt, &storyboard_dir, ".vtt"))
        .unwrap_or_else(|| stem.to_owned());

    for _ in 0..32 {
        let thumb = thumbnail_dir.join(format!("{name}--512.webp"));
        let vtt = storyboard_dir.join(format!("{name}.vtt"));
        if available(&thumb, old_thumbnail).await? && available(&vtt, old_vtt).await? {
            let vtt_asset = portable_path(vtt.strip_prefix(root)?)?;
            let mut sheets_available = true;
            if old_vtt != Some(vtt_asset.as_str()) {
                // Check every sheet name this storyboard can generate.
                for sheet in media_preview::sprite_sheets(&vtt, u64::MAX) {
                    if !preview_target_is_absent(&sheet)? {
                        sheets_available = false;
                        break;
                    }
                }
            }

            if sheets_available {
                return Ok((thumb, vtt));
            }
        }

        let tag = rand::random::<u32>() & 0x00ff_ffff;
        name = format!("{stem}--{tag:06x}");
    }

    anyhow::bail!("Could not find a free preview name for {stem}")
}

fn preview_target_is_absent(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error.into()),
    }
}

// Keep work files off the public paths until generation succeeds, and restore
// the previous files if the catalog write fails.
#[derive(Default)]
struct GeneratedPreviews {
    staged: HashMap<PathBuf, tempfile::TempDir>,
    published: Vec<(PathBuf, Option<PathBuf>)>,
}

impl GeneratedPreviews {
    fn stage(&mut self, root: &Path, path: &Path) -> Result<PathBuf> {
        validate_path(root, path)?;
        let parent = path.parent().context("Missing preview directory")?;

        if !self.staged.contains_key(parent) {
            fs::create_dir_all(parent)?;
            validate_path(root, path)?;
            let dir = tempfile::Builder::new()
                .prefix(".preview-")
                .tempdir_in(parent)?;
            self.staged.insert(parent.to_owned(), dir);
        }

        Ok(self.staged[parent]
            .path()
            .join(path.file_name().context("Missing preview filename")?))
    }

    fn publish(&mut self, root: &Path, path: &Path) -> Result<()> {
        let staged = self.stage(root, path)?;
        let backup = if path.try_exists()? {
            let backup = tempfile::NamedTempFile::new_in(
                staged.parent().context("Missing staging directory")?,
            )?
            .into_temp_path();
            fs::copy(path, &backup)?;
            Some(backup.keep()?)
        } else {
            None
        };
        fs::rename(staged, path)?;
        self.published.push((path.to_owned(), backup));

        Ok(())
    }
}

impl Drop for GeneratedPreviews {
    fn drop(&mut self) {
        for (path, backup) in self.published.drain(..).rev() {
            let result = if let Some(backup) = backup {
                fs::rename(backup, &path)
            } else {
                fs::remove_file(&path)
            };
            if let Err(error) = result {
                log::warn!("Could not restore preview {}: {error}", path.display());
            }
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
        cleanup_file_previews(pool, root, &file).await;
    }

    Ok(true)
}

async fn cleanup_file_previews(pool: &Pool, root: &Path, file: &media_catalog::DeletedFile) {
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

fn validate_path(root: &Path, path: &Path) -> Result<()> {
    ensure_path_within_root(root, path).map_err(|error| anyhow::anyhow!("{error}"))
}

// xxh3-128-sampled-v1 hashes the little-endian file length followed by
// the whole file up to 768 KiB, or three 256 KiB samples from larger files.
fn file_timestamp(time: SystemTime) -> Option<i64> {
    jiff::Timestamp::try_from(time)
        .ok()
        .map(jiff::Timestamp::as_millisecond)
}

fn fingerprint_cached(
    path: &Path,
    cached: Option<(i64, i64, String)>,
) -> Result<(String, i64, SystemTime, Option<i64>)> {
    const BLOCK: u64 = 256 * 1024;
    let mut file = File::open(path)?;
    let metadata = file.metadata()?;
    let len = metadata.len();
    let modified = metadata.modified()?;
    let created_at = metadata.created().ok().and_then(file_timestamp);
    let size = i64::try_from(len)?;

    if let Some((cached_size, cached_time, hash)) = cached
        && size == cached_size
        && file_timestamp(modified) == Some(cached_time)
    {
        return Ok((hash, size, modified, created_at));
    }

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
        size,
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

    fn fingerprint(path: &Path) -> Result<(String, i64, SystemTime, Option<i64>)> {
        fingerprint_cached(path, None)
    }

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
    async fn shutdown_cancels_import_and_rejects_new_jobs() {
        let pool = PoolOptions::new().connect(":memory:").await.unwrap();
        let request = ImportRequest {
            pool,
            root: PathBuf::new(),
            path: PathBuf::new(),
            extensions: Vec::new(),
            channel: 1,
            user: 2,
            random_thumbnail: false,
            force: false,
            regenerate_previews: false,
        };
        let imports = CatalogImports::default();
        let id = imports.start(request.clone()).unwrap();
        let job = imports.get(id).unwrap();

        imports.begin_shutdown();

        assert!(job.cancellation.is_cancelled());
        assert!(matches!(
            imports.start(request),
            Err(ServiceError::ServiceUnavailable(_))
        ));

        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            imports.wait_for_shutdown(),
        )
        .await
        .unwrap();

        assert_eq!(job.event(0).unwrap().status, "cancelled");
        assert!(job.finished());
        assert!(imports.active(1, 2).is_none());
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

    #[test]
    fn preview_publication_restores_previous_files_on_failure() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        let thumb = root.join(PREVIEW_DIRS[0]).join("clip.mp4--512.webp");
        let vtt = root.join(PREVIEW_DIRS[1]).join("clip.mp4.vtt");
        {
            let mut previews = GeneratedPreviews::default();
            let staged = previews.stage(&root, &thumb)?;
            fs::write(&thumb, b"previous")?;
            fs::write(staged, b"replacement")?;
            previews.publish(&root, &thumb)?;
            fs::write(previews.stage(&root, &vtt)?, b"storyboard")?;
            previews.publish(&root, &vtt)?;
            assert_eq!(fs::read(&thumb)?, b"replacement");
            assert!(vtt.is_file());
        }

        assert_eq!(fs::read(&thumb)?, b"previous");
        assert!(!vtt.exists());

        Ok(())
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
               VALUES (1, '[{"pattern":"^(?P<series>(?P<show>[^#]+))#(?P<name>[^#]+)#(?P<speakers>[^#]+)$",
                 "captures":{"series":{"attribute":"series"},"show":{"file_field":"series"},"name":{"file_field":"name"},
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
            force: false,
            regenerate_previews: false,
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
            (None, None),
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

        media_catalog::update_file_details(
            &pool,
            1,
            1,
            media_catalog::CatalogFileEdit {
                name: "Edited title".into(),
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();
        let mut rules_with_description = media_catalog::rules(&pool, 1).await.unwrap();
        rules_with_description[0].captures.insert(
            "speakers".into(),
            Capture::File {
                file_field: "description".into(),
            },
        );
        let rules_with_description = rules_with_description
            .into_iter()
            .map(compile_rule)
            .collect::<Result<Vec<_>>>()
            .unwrap();

        import_file(
            &request,
            &rules_with_description,
            first.clone(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        let edited = media_catalog::file_detail(&pool, 1, 1)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(edited.summary.name, "Edited title");
        assert_eq!(edited.description, "");
        assert!(edited.metadata.get("manual_name").is_none());
        assert!(edited.metadata.get("manual_description").is_none());

        let sources: Vec<String> = storage::query_scalar("SELECT path FROM media_sources")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(sources, ["Programs"]);
        let series: Vec<(i64, String)> = storage::query_as("SELECT id, name FROM media_series")
            .fetch_all(&pool)
            .await
            .unwrap();
        let series_links: Vec<i64> =
            storage::query_scalar("SELECT series_id FROM media_files ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();

        assert_eq!(series, [(1, "Series".into())]);
        assert_eq!(series_links, [1, 1]);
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
        let stem = first.file_stem().unwrap().to_str().unwrap();
        let other_name = Path::new(&previews[1].2)
            .file_stem()
            .unwrap()
            .to_str()
            .unwrap();
        let tag = other_name.strip_prefix(&format!("{stem}--")).unwrap();
        assert_eq!(tag.len(), 6);
        assert!(tag.bytes().all(|byte| byte.is_ascii_hexdigit()));
        for ((filename, thumbnail, vtt), name) in previews.iter().zip([stem, other_name]) {
            assert!(!filename.contains('/'));
            assert_eq!(
                thumbnail,
                &format!("00-thumbnails/Programs/{name}--512.webp")
            );
            assert_eq!(vtt, &format!("00-sprites/Programs/{name}.vtt"));
            let poster = ff_engine::probe_media(root.join(thumbnail).to_str().unwrap()).unwrap();
            assert_eq!(poster.video[0].width, Some(512));
            assert_eq!(poster.video[0].height, Some(288));
            assert_eq!(&fs::read(root.join(thumbnail)).unwrap()[8..12], b"WEBP");
            let contents = fs::read_to_string(root.join(vtt)).unwrap();
            assert!(contents.starts_with("WEBVTT\n\n00:00:00.000 --> "));
            assert!(contents.contains(".webp#xywh=0,0,160,90"));
            assert!(contents.contains("%23"));
        }

        let other = folder.join(&previews[1].0);
        import_file(&request, &rules, other, &CancellationToken::new())
            .await
            .unwrap();
        let other_entry = media_catalog::existing_file(&pool, 1, "Programs", &previews[1].0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            other_entry.thumbnail.as_deref(),
            Some(previews[1].1.as_str())
        );
        assert_eq!(other_entry.vtt.as_deref(), Some(previews[1].2.as_str()));

        let original_thumbnail = root.join(&previews[0].1);
        let original_vtt = root.join(&previews[0].2);
        let missing_sheet = media_preview::sprite_sheets(&original_vtt, 1)
            .next()
            .unwrap();

        // Old previews produced before stable filenames are replaced on reimport.
        let legacy = "00-thumbnails/Programs/legacy--512-old-hash-old-revision.webp";
        fs::rename(&original_thumbnail, root.join(legacy)).unwrap();
        storage::query("UPDATE media_files SET thumbnail_path = ?1 WHERE filename = ?2")
            .bind(legacy)
            .bind(&previews[0].0)
            .execute(&pool)
            .await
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
        assert!(original_vtt.is_file());
        assert!(!root.join(legacy).exists());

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
        storage::query(
            "UPDATE media_files SET metadata = json_remove(metadata, '$.validation_complete')
             WHERE filename = ?1",
        )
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
        assert_eq!(manual_thumbnail, original_thumbnail);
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

        // Force technical re-import without changing the decodable input.
        request.force = true;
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
        assert!(manual_thumbnail.is_file());
        assert!(repaired_vtt.is_file());
        assert!(
            media_preview::sprite_sheets(&repaired_vtt, repaired.duration_ms)
                .all(|path| path.is_file())
        );
        let name: String =
            storage::query_scalar("SELECT name FROM media_files ORDER BY id LIMIT 1")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(name, "Edited title");
        request.force = false;
        let edit: media_catalog::CatalogFileEdit = serde_json::from_value(json!({
            "name": "Edited title",
            "description": "",
            "attributes": {"17": null},
            "entries": {"12": [1, 2]}
        }))
        .unwrap();
        let first = folder.join("Series # Episode # Ada Example.mp4");

        media_catalog::update_file_details(&pool, 1, 1, edit, true)
            .await
            .unwrap();
        for regenerate in [false, true] {
            request.regenerate_previews = regenerate;
            import_file(&request, &rules, first.clone(), &CancellationToken::new())
                .await
                .unwrap();

            let file = media_catalog::file_detail(&pool, 1, 1)
                .await
                .unwrap()
                .unwrap();

            assert_eq!(file.summary.name, "Edited title");
            assert_eq!(file.description, "");
            assert!(file.attributes[0].value.is_null());
            assert_eq!(
                file.entries
                    .iter()
                    .map(|entry| entry.id)
                    .collect::<Vec<_>>(),
                [1, 2]
            );
        }
        request.regenerate_previews = false;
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
        assert_eq!(file.entries.len(), 2);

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
    async fn catalog_import_does_not_prune_an_empty_storage_root() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let pool = PoolOptions::new()
            .max_connections(1)
            .connect(":memory:")
            .await
            .unwrap();

        db_migrate(&pool).await.unwrap();
        storage::raw_sql(
            "INSERT INTO media_sources (id, channel_id, path, name) VALUES (1, 1, '.', 'Storage');
             INSERT INTO media_files (id, source_id, filename, name, file_hash)
             VALUES (1, 1, 'clip.mp4', 'Clip', 'hash');",
        )
        .execute(&pool)
        .await
        .unwrap();

        let request = ImportRequest {
            pool: pool.clone(),
            path: root.clone(),
            root,
            extensions: vec!["mp4".into()],
            channel: 1,
            user: 1,
            random_thumbnail: false,
            force: false,
            regenerate_previews: false,
        };
        let job = ImportJob {
            channel: 1,
            user: 1,
            events: Mutex::default(),
            revision: watch::channel(0).0,
            cancellation: CancellationToken::new(),
        };
        let error = run(request, &job).await.unwrap_err();

        assert!(error.to_string().contains("storage may be unavailable"));
        assert_eq!(
            media_catalog::catalog_paths(&pool, 1).await.unwrap().len(),
            1
        );
    }

    #[tokio::test]
    async fn catalog_import_distinguishes_moves_copies_and_playlist_references() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("media");
        let playlists = directory.path().join("day.json");
        let pool = PoolOptions::new()
            .max_connections(1)
            .connect(":memory:")
            .await
            .unwrap();

        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();

        db_migrate(&pool).await.unwrap();
        fs::write(root.join("old.mp4"), b"sample clip").unwrap();
        fs::write(root.join("audio.mp3"), b"sample audio").unwrap();
        fs::write(&playlists, r#"{"program":[{"source":"other.mp4"}]}"#).unwrap();

        let request = ImportRequest {
            pool: pool.clone(),
            path: root.clone(),
            root: root.clone(),
            extensions: vec!["mp4".into(), "mp3".into()],
            channel: 1,
            user: 1,
            random_thumbnail: false,
            force: false,
            regenerate_previews: false,
        };
        let job = || ImportJob {
            channel: 1,
            user: 1,
            events: Mutex::default(),
            revision: watch::channel(0).0,
            cancellation: CancellationToken::new(),
        };
        run(request.clone(), &job()).await.unwrap();

        let original = media_catalog::existing_file(&pool, 1, ".", "old.mp4")
            .await
            .unwrap()
            .unwrap();
        fs::rename(root.join("old.mp4"), root.join("renamed.mp4")).unwrap();
        fs::remove_file(root.join("audio.mp3")).unwrap();
        fs::write(
            &playlists,
            r#"{"program":[{"source":"old.mp4","audio":"audio.mp3"}]}"#,
        )
        .unwrap();
        storage::raw_sql(
            "INSERT INTO playlists (id, channel_id, date, revision, created_at, updated_at)
             VALUES (1, 1, '2026-01-01', 'initial', 0, 0);
             INSERT INTO playlist_items (playlist_id, id, position, audio_file_id, clip)
             SELECT 1, 'one', 0, id, '{}' FROM media_files WHERE filename = 'audio.mp3';",
        )
        .execute(&pool)
        .await
        .unwrap();

        let import = job();
        run(request.clone(), &import).await.unwrap();
        let progress = import.event(0).unwrap();
        assert_eq!(progress.status, "started");
        assert_eq!(progress.current, Some(0));
        assert_eq!(progress.total, Some(3));

        {
            let events = import.events.lock().unwrap();

            assert!(events.iter().any(|event| {
                event.status == "moved"
                    && event.path == "renamed.mp4"
                    && event.detail.as_deref() == Some("old.mp4")
            }));
            assert!(
                events
                    .iter()
                    .any(|event| { event.status == "missing" && event.path == "audio.mp3" })
            );
            assert!(!events.iter().any(|event| event.path == "old.mp4"));
        }

        let moved = media_catalog::existing_file(&pool, 1, ".", "renamed.mp4")
            .await
            .unwrap()
            .unwrap();
        let missing: Option<i64> = storage::query_scalar(
            "SELECT missing_since FROM media_files WHERE filename = 'audio.mp3'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();

        assert_eq!(moved.id, original.id);
        assert!(missing.is_some());
        let again = job();
        run(request.clone(), &again).await.unwrap();
        assert_eq!(again.event(0).unwrap().total, Some(1));
        assert!(
            !again
                .events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e.path == "audio.mp3")
        );

        fs::write(root.join("audio.mp3"), b"sample audio").unwrap();
        fs::rename(root.join("renamed.mp4"), root.join("copy-a.mp4")).unwrap();
        fs::copy(root.join("copy-a.mp4"), root.join("copy-b.mp4")).unwrap();
        storage::query("UPDATE media_files SET description = 'Manual notes' WHERE id = ?1")
            .bind(original.id)
            .execute(&pool)
            .await
            .unwrap();
        let recovered = job();
        run(request.clone(), &recovered).await.unwrap();
        assert!(
            recovered
                .events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e.path == "audio.mp3" && e.status == "restored")
        );
        // Both candidate files are already known during the second scan.
        run(request.clone(), &job()).await.unwrap();

        let paths = media_catalog::catalog_paths(&pool, 1).await.unwrap();
        let missing: Option<i64> = storage::query_scalar(
            "SELECT missing_since FROM media_files WHERE filename = 'audio.mp3'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();

        assert_eq!(paths.len(), 4);
        assert!(
            paths
                .iter()
                .any(|(id, _, name)| *id == moved.id && name == "renamed.mp4")
        );
        assert!(missing.is_none());

        let notes: String = storage::query_scalar(
            "SELECT description FROM media_files WHERE id = ?1 AND missing_since IS NOT NULL",
        )
        .bind(original.id)
        .fetch_one(&pool)
        .await
        .unwrap();

        assert_eq!(notes, "Manual notes");
        fs::copy(root.join("copy-a.mp4"), root.join("renamed.mp4")).unwrap();
        run(request.clone(), &job()).await.unwrap();

        let restored: i64 = storage::query_scalar(
            "SELECT count(*) FROM media_files WHERE id = ?1 AND missing_since IS NULL
             AND json_extract(metadata, '$.ambiguous_move') IS NULL",
        )
        .bind(original.id)
        .fetch_one(&pool)
        .await
        .unwrap();

        assert_eq!(restored, 1);
    }

    #[tokio::test]
    async fn archive_and_restore_preserve_program_audio_history_and_manual_edits() -> Result<()> {
        use crate::db::{handles::config_dump, models::media_catalog::CatalogFilters};

        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        let pool = PoolOptions::new()
            .max_connections(1)
            .connect(":memory:")
            .await?;
        db_migrate(&pool).await.unwrap();
        let request = ImportRequest {
            pool: pool.clone(),
            path: root.clone(),
            root: root.clone(),
            extensions: vec!["mp4".into()],
            channel: 1,
            user: 1,
            random_thumbnail: false,
            force: false,
            regenerate_previews: false,
        };
        let job = || ImportJob {
            channel: 1,
            user: 1,
            events: Mutex::default(),
            revision: watch::channel(0).0,
            cancellation: CancellationToken::new(),
        };
        let source = root.join("original.mp4");
        fs::write(&source, b"original")?;
        fs::write(root.join("other.mp4"), b"other")?;
        run(request.clone(), &job()).await?;
        fs::create_dir_all(root.join("00-thumbnails"))?;
        let poster = root.join("00-thumbnails/one.webp");
        fs::write(&poster, b"preview")?;
        storage::raw_sql(r#"
            UPDATE media_files SET name='Edited', description='Manual notes', thumbnail_path='00-thumbnails/one.webp',
                metadata=json_set(metadata, '$.manual_name', 1) WHERE filename='original.mp4';
            INSERT INTO media_attributes (id, key, name, input_type) VALUES (10,'speaker','Speaker','text');
            INSERT INTO media_file_attributes (file_id, attribute_id, value, manual)
                SELECT id, 10, '"Ada"', 1 FROM media_files WHERE filename='original.mp4';
            INSERT INTO playlists (id,channel_id,date,revision,created_at,updated_at)
                VALUES (1,1,'2026-01-01','initial',0,0);
            INSERT INTO playlist_items (playlist_id,id,position,media_file_id,audio_file_id,clip)
                SELECT 1,'b604326a-c3a1-4658-94eb-1b4a1f271173',0,id,id,
                    '{"source":"before-rename.mp4","audio":"before-rename.mp4","in":1,"out":3,"duration":4}'
                FROM media_files WHERE filename='original.mp4';
            INSERT INTO playout_airings (id,channel_id,broadcast_date,item_id,media_file_id,started_at,outcome)
                SELECT 'airing',1,'2026-01-01','slot',id,0,'played' FROM media_files WHERE filename='original.mp4';
        "#).execute(&pool).await?;
        fs::remove_file(&source)?;
        run(request.clone(), &job()).await?;

        let missing = playlists::load(&pool, 1, "2026-01-01")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(missing.program[0].warnings.len(), 2);
        assert!(poster.exists());
        assert_eq!(
            media_catalog::list_files(&pool, 1, "", &CatalogFilters::default(), 0, 50)
                .await?
                .1,
            1
        );
        storage::query("UPDATE media_files SET missing_since=1 WHERE filename='original.mp4'")
            .execute(&pool)
            .await?;
        let scan = job();
        run(request.clone(), &scan).await?;
        assert_eq!(scan.event(0).unwrap().total, Some(1));
        assert!(!poster.exists());

        let archived = playlists::load(&pool, 1, "2026-01-01")
            .await
            .unwrap()
            .unwrap();
        let item = &archived.program[0];
        assert_ne!(archived.revision, missing.revision);
        assert_eq!(item.clip.source, "original.mp4");
        assert_eq!(item.clip.audio, "original.mp4");
        assert_eq!((item.clip.seek, item.clip.out), (1., 3.));
        assert!(item.media_file_id.is_none() && item.audio_file_id.is_none());
        assert!(item.media_archive_id.is_some());
        assert_eq!(item.media_archive_id, item.audio_archive_id);
        let history: Option<i64> =
            storage::query_scalar("SELECT media_archive_id FROM playout_airings")
                .fetch_one(&pool)
                .await?;
        assert_eq!(history, item.media_archive_id);
        let filters = CatalogFilters {
            archived: true,
            ..Default::default()
        };
        let (files, total) = media_catalog::list_files(&pool, 1, "Edited", &filters, 0, 50).await?;
        assert_eq!(total, 1);
        assert_eq!(files[0].name, "Edited");

        let mut config = crate::utils::config::PlayoutConfig::default();
        config.general.channel_id = 1;
        config.storage.path.clone_from(&root);
        let mut invalid = archived.clone();
        invalid.program[0].audio_file_id = Some(1);
        assert!(
            playlists::save(&pool, &config, invalid, Default::default())
                .await
                .is_err()
        );
        playlists::save(&pool, &config, archived, Default::default())
            .await
            .unwrap();
        let saved = playlists::load(&pool, 1, "2026-01-01")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.program[0].media_archive_id, history);
        assert_eq!(saved.program[0].audio_archive_id, history);

        let dump = config_dump::export(&pool).await.unwrap();
        let other = PoolOptions::new()
            .max_connections(1)
            .connect(":memory:")
            .await?;
        db_migrate(&other).await.unwrap();
        config_dump::restore(&other, dump.clone()).await.unwrap();
        assert_eq!(config_dump::export(&other).await.unwrap(), dump);

        fs::write(&source, b"original")?;
        let recovered = job();
        run(request.clone(), &recovered).await?;
        assert!(
            recovered
                .events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e.status == "restored")
        );
        let restored = playlists::load(&pool, 1, "2026-01-01")
            .await
            .unwrap()
            .unwrap();
        let item = &restored.program[0];
        assert!(item.media_archive_id.is_none() && item.audio_archive_id.is_none());
        assert!(item.media_file_id.is_some());
        assert_eq!(item.media_file_id, item.audio_file_id);
        assert!(item.warnings.is_empty());
        let history: Option<i64> =
            storage::query_scalar("SELECT media_file_id FROM playout_airings")
                .fetch_one(&pool)
                .await?;
        assert_eq!(history, item.media_file_id);
        let (name, notes, value): (String,String,String) = storage::query_as(
            "SELECT name,description,value FROM media_files f JOIN media_file_attributes a ON f.id=a.file_id WHERE f.id=?1"
        ).bind(history).fetch_one(&pool).await?;
        assert_eq!(
            (name.as_str(), notes.as_str(), value.as_str()),
            ("Edited", "Manual notes", r#""Ada""#)
        );
        // A new file at the same path must not hijack the old program, even
        // during the grace period.
        fs::remove_file(&source)?;
        run(request.clone(), &job()).await?;
        fs::write(&source, b"different content")?;
        run(request.clone(), &job()).await?;
        let day = playlists::load(&pool, 1, "2026-01-01")
            .await
            .unwrap()
            .unwrap();
        assert!(day.program[0].media_file_id.is_none());
        assert!(day.program[0].media_archive_id.is_some());
        assert_eq!(day.program[0].warnings.len(), 2);
        let title: String =
            storage::query_scalar("SELECT name FROM media_files WHERE filename='original.mp4'")
                .fetch_one(&pool)
                .await?;
        assert_eq!(title, "original");

        // The intermediate file has its own schedule. Restoring the original
        // in place must not transfer that schedule to the original.
        storage::raw_sql(
            r#"INSERT INTO playlists (id,channel_id,date,revision,created_at,updated_at)
               VALUES (2,1,'2026-01-02','initial',0,0);
               INSERT INTO playlist_items (playlist_id,id,position,media_file_id,clip)
               SELECT 2,'second',0,id,'{"source":"original.mp4","in":0,"out":3,"duration":3}'
               FROM media_files WHERE filename='original.mp4';"#,
        )
        .execute(&pool)
        .await?;
        fs::write(&source, b"original")?;
        run(request, &job()).await?;

        let original = playlists::load(&pool, 1, "2026-01-01")
            .await
            .unwrap()
            .unwrap();
        let replacement = playlists::load(&pool, 1, "2026-01-02")
            .await
            .unwrap()
            .unwrap();

        assert!(original.program[0].warnings.is_empty());
        assert_eq!(original.program[0].media_name.as_deref(), Some("Edited"));
        assert!(replacement.program[0].media_archive_id.is_some());
        assert_eq!(
            replacement.program[0].media_name.as_deref(),
            Some("original")
        );

        Ok(())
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
            force: false,
            regenerate_previews: false,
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

        storage::query(
            "INSERT INTO playlists (id, channel_id, date, revision, created_at, updated_at)
             VALUES (1, 1, '2026-12-30', 'r1', 0, 0), (2, 1, '2026-12-31', 'r2', 0, 0)",
        )
        .execute(&pool)
        .await
        .unwrap();
        storage::query(
            "INSERT INTO playlist_items (playlist_id, id, position, media_file_id, audio_file_id, clip)
             VALUES (1, 'video', 0, ?1, NULL, '{}'), (2, 'audio', 0, NULL, ?1, '{}')",
        )
        .bind(stored.id)
        .execute(&pool)
        .await
        .unwrap();
        fs::write(&broken, b"changed media file").unwrap();

        let (status, issues) = import_file(&request, &[], broken, &CancellationToken::new())
            .await
            .unwrap();

        assert_eq!(status, "updated");
        assert!(
            issues
                .iter()
                .any(|issue| issue.contains("2026-12-30, 2026-12-31"))
        );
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
