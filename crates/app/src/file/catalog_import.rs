use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, ensure};
use ff_engine::media_preview;
use regex::Regex;
use serde::Serialize;
use serde_json::json;
use tokio::sync::watch;
use uuid::Uuid;
use walkdir::WalkDir;
use xxhash_rust::xxh3::{Xxh3, xxh3_64};

use crate::{
    db::{
        handles::media_catalog::{self, Capture, CatalogFile, FilenameRule},
        storage::Pool,
    },
    file::ensure_path_within_root,
    utils::errors::ServiceError,
};

const PREVIEW_DIRS: [&str; 2] = ["00-thumbnails", "00-sprites"];

#[derive(Clone, Serialize)]
pub(crate) struct ImportEvent {
    pub status: &'static str,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

pub struct ImportJob {
    pub channel: i32,
    pub user: i32,
    events: Mutex<Vec<ImportEvent>>,
    revision: watch::Sender<usize>,
}

impl ImportJob {
    fn push(&self, status: &'static str, path: String, detail: Option<String>) {
        let mut events = self.events.lock().unwrap();
        events.push(ImportEvent {
            status,
            path,
            detail,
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
        });
        jobs.push_back((id, job.clone()));

        tokio::spawn(async move {
            if let Err(error) = run(request, &job).await {
                job.push("failed", String::new(), Some(error.to_string()));
            }
            job.push("finished", String::new(), None);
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
    let regex = Regex::new(&rule.pattern)?;
    for (name, capture) in &rule.captures {
        ensure!(
            regex.capture_names().flatten().any(|key| key == name),
            "Unknown capture group {name}"
        );
        match capture {
            Capture::File { file_field } => ensure!(
                matches!(file_field.as_str(), "name" | "description"),
                "Unsupported media file field {file_field}"
            ),
            Capture::Attribute { separator, .. } | Capture::Entry { separator, .. } => {
                ensure!(
                    separator.as_deref() != Some(""),
                    "Empty filename value separator"
                );
            }
        }
    }
    Ok(Rule {
        regex,
        captures: rule.captures,
    })
}

async fn run(request: ImportRequest, job: &ImportJob) -> Result<()> {
    let rules = media_catalog::rules(&request.pool, request.channel)
        .await?
        .into_iter()
        .map(compile_rule)
        .collect::<Result<Vec<_>>>()?;
    let root = request.root.clone();
    let path = request.path.clone();
    let extensions = request.extensions.clone();
    let files = tokio::task::spawn_blocking(move || scan(&root, &path, &extensions)).await??;
    if request.path.is_dir() && files.iter().all(Result::is_ok) {
        let catalog = media_catalog::catalog_paths(&request.pool, request.channel).await?;
        let root = request.root.clone();
        let scanned = request.path.clone();
        let missing = tokio::task::spawn_blocking(move || {
            catalog
                .into_iter()
                .filter_map(|(folder, filename)| {
                    if !media_catalog::valid_filename(&filename)
                        || (folder != "." && !media_catalog::valid_relative_path(&folder))
                    {
                        return None;
                    }
                    let relative =
                        Path::new(if folder == "." { "" } else { &folder }).join(filename);
                    let path = root.join(&relative);
                    (path.starts_with(&scanned) && matches!(path.try_exists(), Ok(false)))
                        .then(|| relative.display().to_string())
                })
                .collect::<Vec<_>>()
        })
        .await?;
        for path in missing {
            job.push(
                "failed",
                path,
                Some("Catalog file is missing from storage".into()),
            );
        }
    }

    for file in files {
        match file {
            Ok(path) => {
                let display = path
                    .strip_prefix(&request.root)
                    .unwrap_or(&path)
                    .display()
                    .to_string();
                match import_file(&request, &rules, path).await {
                    Ok(status) => job.push(status, display, None),
                    Err(error) => job.push("failed", display, Some(format!("{error:#}"))),
                }
            }
            Err(error) => job.push("failed", String::new(), Some(error.to_string())),
        }
    }
    Ok(())
}

fn scan(root: &Path, path: &Path, extensions: &[String]) -> Result<Vec<walkdir::Result<PathBuf>>> {
    ensure!(path.starts_with(root), "Import path is outside storage");
    let reserved = |path: &Path| {
        path.strip_prefix(root)
            .ok()
            .and_then(|path| path.components().next())
            .is_some_and(|part| PREVIEW_DIRS.iter().any(|dir| part.as_os_str() == *dir))
    };
    ensure!(!reserved(path), "Generated previews cannot be imported");
    let allowed = |path: &Path| {
        path.extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                extensions
                    .iter()
                    .any(|allowed| allowed.trim_start_matches('.').eq_ignore_ascii_case(ext))
            })
    };
    if path.is_file() {
        ensure!(allowed(path), "Unsupported media extension");
        return Ok(vec![Ok(path.to_owned())]);
    }

    Ok(WalkDir::new(path)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| !reserved(entry.path()))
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
) -> Result<&'static str> {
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
    let (hash, size, modified) =
        tokio::task::spawn_blocking(move || fingerprint(&hash_path)).await??;

    let previous =
        media_catalog::existing_file(&request.pool, request.channel, &folder, filename).await?;
    let matching = previous.as_ref().filter(|file| file.hash == hash);
    let storyboard_ready = matching.is_some_and(|file| {
        if !file.has_video || file.duration_ms == 0 {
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

    if !request.random_thumbnail
        && storyboard_ready
        && matching.is_some_and(|file| {
            if file.has_video {
                matching_thumbnail.is_some()
            } else {
                file.thumbnail.is_none()
            }
        })
    {
        return Ok("exists");
    }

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
                    .collect(),
            )
        })
        .unwrap_or_default();

    // Each attempt owns its files until the database points to them.
    let stem = &stem[..stem.floor_char_boundary(144)];
    let base = format!(
        "{stem}--{:016x}-{}",
        xxh3_64(filename.as_bytes()),
        Uuid::new_v4().simple()
    );
    let mut generated = GeneratedPreviews {
        root: root.clone(),
        paths: Vec::new(),
    };
    let thumb = root
        .join(PREVIEW_DIRS[0])
        .join(folder_path)
        .join(format!("{base}.webp"));
    let vtt = root
        .join(PREVIEW_DIRS[1])
        .join(folder_path)
        .join(format!("{base}.vtt"));
    let asset = |path: &Path| -> Result<String> { portable_path(path.strip_prefix(root)?) };
    let confirm_source = || -> Result<()> {
        let current = fs::metadata(&path)?;

        ensure!(
            current.len() == size as u64 && current.modified()? == modified,
            "File changed during import"
        );

        Ok(())
    };

    if storyboard_ready && request.random_thumbnail && matching.is_some_and(|file| file.has_video) {
        let input = path.clone();
        let target = thumb.clone();
        let thumbnail = asset(&thumb)?;

        generated.prepare(&thumb)?;
        tokio::task::spawn_blocking(move || {
            media_preview::generate_thumbnail(
                input.to_str().context("Media path is not UTF-8")?,
                rand::random::<f64>(),
                &target,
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

        return Ok("updated");
    }

    let input = path.clone();
    let random_thumbnail = request.random_thumbnail;
    let (probe, previews, mut generated) = tokio::task::spawn_blocking(move || {
        let input = input.to_str().context("Media path is not UTF-8")?;
        let probe = ff_engine::probe_media(input)?;
        let duration = probe
            .format
            .duration
            .map(|duration| (duration * 1000.0).round() as u64);
        let previews = if probe.video.is_empty() {
            ensure!(!random_thumbnail, "Media has no video stream");
            None
        } else {
            generated.prepare(&thumb)?;
            generated.prepare(&vtt)?;
            for sheet in media_preview::sprite_sheets(&vtt, duration.unwrap_or_default()) {
                generated.prepare(&sheet)?;
            }
            let position = random_thumbnail.then(rand::random::<f64>);

            media_preview::generate(input, duration, position, &thumb, &vtt)?
        };

        Ok::<_, anyhow::Error>((probe, previews, generated))
    })
    .await??;
    confirm_source()?;

    let video = probe.video.first();
    let duration = probe
        .format
        .duration
        .map(|duration| (duration * 1000.0).round() as i64);
    let metadata = json!({
        "format": probe.format.name,
        "video_codec": video.and_then(|stream| stream.codec_name.as_deref()),
        "frame_rate": video.map(|stream| stream.frame_rate.as_str()),
        "audio": probe.audio.iter().map(|stream| json!({
            "codec": stream.codec_name, "channels": stream.channels, "sample_rate": stream.sample_rate
        })).collect::<Vec<_>>(),
    }).to_string();
    let thumbnail = previews
        .as_ref()
        .map(|paths| asset(&paths.thumbnail))
        .transpose()?;
    let thumbnail = if request.random_thumbnail {
        thumbnail.as_deref()
    } else {
        matching_thumbnail.or(thumbnail.as_deref())
    };
    let sprite_vtt = previews
        .as_ref()
        .and_then(|paths| paths.vtt.as_deref())
        .map(asset)
        .transpose()?;
    let new = media_catalog::save_file(
        &request.pool,
        CatalogFile {
            channel: request.channel,
            folder: &folder,
            folder_name,
            filename,
            hash: &hash,
            size,
            duration,
            width: video.and_then(|stream| stream.width),
            height: video.and_then(|stream| stream.height),
            metadata: &metadata,
            thumbnail,
            sprite_vtt: sprite_vtt.as_deref(),
            captures,
        },
    )
    .await?;
    // Keep the new storyboard and discard its unused poster during a repair.
    generated.paths.retain(|path| {
        matching_thumbnail.is_some()
            && !request.random_thumbnail
            && previews
                .as_ref()
                .is_some_and(|previews| *path == previews.thumbnail)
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

    Ok(if new { "imported" } else { "updated" })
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
    if validate_path(root, path).is_ok()
        && let Err(error) = fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("Could not remove media preview {}: {error}", path.display());
    }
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

fn fingerprint(path: &Path) -> Result<(String, i64, std::time::SystemTime)> {
    const BLOCK: u64 = 256 * 1024;
    let mut file = File::open(path)?;
    let metadata = file.metadata()?;
    let len = metadata.len();
    let modified = metadata.modified()?;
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
        format!("xxh3-128-sampled-v1:{:032x}", hash.digest128()),
        len.try_into()?,
        modified,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        db::handles::db_migrate,
        db::storage::{self, PoolOptions},
    };

    #[tokio::test]
    async fn imports_previews_and_reuses_entries_without_replacing_editorial_data() {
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

        assert_eq!(
            import_file(&request, &rules, first.clone()).await.unwrap(),
            "imported"
        );
        assert_eq!(
            import_file(&request, &rules, second).await.unwrap(),
            "imported"
        );
        assert_eq!(
            import_file(&request, &rules, first.clone()).await.unwrap(),
            "exists"
        );

        let sources: Vec<String> = storage::query_scalar("SELECT path FROM media_sources")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(sources, ["Programs"]);
        let links: Vec<i64> =
            storage::query_scalar("SELECT entry_id FROM media_file_attribute_entries ORDER BY id")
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
            import_file(&request, &rules, first.clone()).await.unwrap(),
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

        request.random_thumbnail = true;
        assert_eq!(
            import_file(&request, &rules, first.clone()).await.unwrap(),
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

        let error = import_file(&request, &rules, invalid.clone())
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
            import_file(&request, &rules, first).await.unwrap(),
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
        assert_eq!(name, "Edited");
        assert_eq!(scan(&root, &root, &request.extensions).unwrap().len(), 2);
    }

    #[test]
    fn small_fingerprints_cover_the_entire_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("small.mp4");
        fs::write(&path, "x").unwrap();
        let first = fingerprint(&path).unwrap().0;
        fs::write(&path, "y").unwrap();
        assert_ne!(fingerprint(&path).unwrap().0, first);
    }
}
