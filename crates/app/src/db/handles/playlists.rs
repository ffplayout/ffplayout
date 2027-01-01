use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

use jiff::{Timestamp, civil::Date};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    db::{
        handles::media_catalog,
        storage::{self, Connection, DbRow, FromRow, Json, Pool, Row},
    },
    player::utils::{JsonPlaylist, Media},
    utils::{
        config::PlayoutConfig,
        errors::ServiceError,
        host_config::{PlaylistPermissions, playlist_io_error, require},
    },
};

// A committed playlist mutation invalidates any rendered public schedule.
pub(crate) static EPG_REVISION: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct Schedule {
    #[serde(default)]
    pub channel: String,
    pub date: String,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub blocks: Vec<ProgramBlock>,
    pub program: Vec<ScheduledClip>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ProgramBlock {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ScheduledClip {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_file_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_file_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_archive_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_archive_id: Option<i64>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub media_name: Option<String>,
    #[serde(skip)]
    pub(crate) media_description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<ClipWarning>,
    #[serde(flatten)]
    pub clip: Media,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ClipWarning {
    Missing,
    MissingAudio,
    TrimTooLong,
}

impl FromRow for ScheduledClip {
    fn from_row(row: &DbRow) -> storage::Result<Self> {
        let Json(mut clip): Json<Media> = row.try_get("clip")?;
        let mut warnings = Vec::new();
        let video_duration: Option<i64> = row.try_get("video_duration")?;
        let audio_duration: Option<i64> = row.try_get("audio_duration")?;

        if row.try_get::<bool, _>("missing")? {
            warnings.push(ClipWarning::Missing);
        }

        if row.try_get::<bool, _>("missing_audio")? {
            warnings.push(ClipWarning::MissingAudio);
        }

        // Both inputs use the clip's out point. Allow one millisecond for catalog rounding.
        if [video_duration, audio_duration]
            .into_iter()
            .flatten()
            .any(|ms| ms > 0 && clip.out * 1000.0 - ms as f64 > 1.0)
        {
            warnings.push(ClipWarning::TrimTooLong);
        }

        if let Some(video) = row.try_get("video_path")? {
            clip.source = video;
        }

        if let Some(audio) = row.try_get("audio_path")? {
            clip.audio = audio;
        }

        Ok(Self {
            item_id: row.try_get("id")?,
            block_id: row.try_get("block_id")?,
            media_file_id: row.try_get("media_file_id")?,
            audio_file_id: row.try_get("audio_file_id")?,
            media_archive_id: row.try_get("media_archive_id")?,
            audio_archive_id: row.try_get("audio_archive_id")?,
            media_name: row.try_get("media_name")?,
            media_description: row.try_get("media_description")?,
            warnings,
            clip,
        })
    }
}

impl From<Media> for ScheduledClip {
    fn from(clip: Media) -> Self {
        Self {
            item_id: None,
            block_id: None,
            media_file_id: None,
            audio_file_id: None,
            media_archive_id: None,
            audio_archive_id: None,
            media_name: None,
            media_description: None,
            warnings: Vec::new(),
            clip,
        }
    }
}

impl From<JsonPlaylist> for Schedule {
    fn from(playlist: JsonPlaylist) -> Self {
        Self {
            channel: playlist.channel,
            date: playlist.date,
            program: playlist
                .program
                .into_iter()
                .map(ScheduledClip::from)
                .collect(),
            ..Self::default()
        }
    }
}

impl From<Schedule> for JsonPlaylist {
    fn from(schedule: Schedule) -> Self {
        let Schedule {
            channel,
            date,
            revision,
            program,
            ..
        } = schedule;
        let program = program
            .into_iter()
            .map(|item| {
                let mut clip = item.clip;
                if let Some(item_id) = item.item_id {
                    clip.occurrence = Some(std::sync::Arc::new(
                        crate::db::handles::airings::Occurrence {
                            date: date.clone(),
                            item_id,
                            media_file_id: item.media_file_id,
                            media_archive_id: item.media_archive_id,
                            missing_video: item.warnings.contains(&ClipWarning::Missing),
                            missing_audio: item.warnings.contains(&ClipWarning::MissingAudio),
                            planned_in: clip.seek,
                        },
                    ));
                }
                clip
            })
            .collect();

        Self {
            channel,
            date,
            modified: revision,
            program,
            ..Self::default()
        }
    }
}

pub(crate) fn validate_date(date: &str) -> Result<(), ServiceError> {
    if date.len() != 10
        || !date
            .parse::<Date>()
            .is_ok_and(|parsed| parsed.to_string() == date)
    {
        return Err(ServiceError::BadRequest(
            "Invalid playlist date; expected YYYY-MM-DD".into(),
        ));
    }

    Ok(())
}

pub(crate) async fn revision(
    pool: &Pool,
    channel: i32,
    date: &str,
) -> storage::Result<Option<String>> {
    storage::query_scalar("SELECT revision FROM playlists WHERE channel_id = ?1 AND date = ?2")
        .bind(channel)
        .bind(date)
        .fetch_optional(pool)
        .await
}

pub(crate) async fn active_date(
    pool: &Pool,
    channel: i32,
    today: &str,
) -> storage::Result<Option<String>> {
    storage::query_scalar(
        "SELECT date FROM playlists WHERE channel_id = ?1 AND date <= ?2 ORDER BY date DESC LIMIT 1",
    )
    .bind(channel)
    .bind(today)
    .fetch_optional(pool)
    .await
}

pub(crate) async fn load(
    pool: &Pool,
    channel: i32,
    date: &str,
) -> Result<Option<Schedule>, ServiceError> {
    load_day(pool, channel, date, false).await
}

pub(crate) async fn load_for_epg(
    pool: &Pool,
    channel: i32,
    date: &str,
) -> Result<Option<Schedule>, ServiceError> {
    load_day(pool, channel, date, true).await
}

async fn load_day(
    pool: &Pool,
    channel: i32,
    date: &str,
    include_descriptions: bool,
) -> Result<Option<Schedule>, ServiceError> {
    validate_date(date)?;
    let mut tx = pool.begin().await?;
    let header: Option<(i64, String, String)> = storage::query_as(
        "SELECT p.id, p.revision, c.name FROM playlists p JOIN channels c ON c.id = p.channel_id
         WHERE p.channel_id = ?1 AND p.date = ?2",
    )
    .bind(channel)
    .bind(date)
    .fetch_optional(&mut *tx)
    .await?;

    let Some((id, revision, channel)) = header else {
        return Ok(None);
    };
    let blocks: Vec<(String, String)> = storage::query_as(
        "SELECT id, title FROM playlist_blocks WHERE playlist_id = ?1 ORDER BY id",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;

    // Use the current catalog path for each reference while retaining the
    // stored path as a portable fallback if its catalog entry is removed.
    let program = storage::query_as(
        "SELECT i.id, i.block_id, i.media_file_id, i.audio_file_id, i.media_archive_id, i.audio_archive_id, i.clip,
                COALESCE(CASE WHEN vs.id IS NOT NULL THEN v.name END, va.name) AS media_name,
                CASE WHEN ?2 THEN COALESCE(CASE WHEN vs.id IS NOT NULL THEN v.description END, va.description) END AS media_description,
                CASE WHEN COALESCE(vs.path, va.path) = '.' THEN COALESCE(v.filename, va.filename)
                     ELSE COALESCE(vs.path, va.path) || '/' || COALESCE(v.filename, va.filename) END AS video_path,
                CASE WHEN COALESCE(aus.path, aa.path) = '.' THEN COALESCE(a.filename, aa.filename)
                     ELSE COALESCE(aus.path, aa.path) || '/' || COALESCE(a.filename, aa.filename) END AS audio_path,
                COALESCE(v.duration_ms, va.duration_ms) AS video_duration,
                COALESCE(a.duration_ms, aa.duration_ms) AS audio_duration,
                (v.missing_since IS NOT NULL OR i.media_archive_id IS NOT NULL) AS missing,
                (a.missing_since IS NOT NULL OR i.audio_archive_id IS NOT NULL) AS missing_audio
         FROM playlist_items i
         JOIN playlists p ON p.id = i.playlist_id
         LEFT JOIN media_files v ON v.id = i.media_file_id
         LEFT JOIN media_sources vs ON vs.id = v.source_id AND vs.channel_id = p.channel_id
         LEFT JOIN media_files a ON a.id = i.audio_file_id
         LEFT JOIN media_sources aus ON aus.id = a.source_id AND aus.channel_id = p.channel_id
         LEFT JOIN media_archive va ON va.id = i.media_archive_id AND va.channel_id = p.channel_id
         LEFT JOIN media_archive aa ON aa.id = i.audio_archive_id AND aa.channel_id = p.channel_id
         WHERE i.playlist_id = ?1 ORDER BY i.position",
    )
    .bind(id)
    .bind(include_descriptions)
    .fetch_all(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(Some(Schedule {
        channel,
        date: date.to_owned(),
        revision: Some(revision),
        blocks: blocks
            .into_iter()
            .map(|(id, title)| ProgramBlock { id, title })
            .collect(),
        program,
    }))
}

pub(crate) async fn usage_dates(
    pool: &Pool,
    channel: i32,
    file: i64,
) -> storage::Result<Vec<String>> {
    storage::query_scalar(
        "SELECT DISTINCT p.date FROM playlist_items i JOIN playlists p ON p.id = i.playlist_id
         WHERE p.channel_id = ?1 AND (i.media_file_id = ?2 OR i.audio_file_id = ?2)
         ORDER BY p.date LIMIT 100",
    )
    .bind(channel)
    .bind(file)
    .fetch_all(pool)
    .await
}

#[derive(Serialize)]
pub(crate) struct ScheduledUsage {
    date: String,
    offset: f64,
    as_audio: bool,
}

pub(crate) async fn scheduled_usage(
    pool: &Pool,
    channel: i32,
    file: i64,
) -> storage::Result<Vec<ScheduledUsage>> {
    let occurrences: Vec<(String, f64, bool)> = storage::query_as(
        "WITH candidates AS (
             SELECT playlist_id FROM playlist_items WHERE media_file_id = ?1
             UNION SELECT playlist_id FROM playlist_items WHERE audio_file_id = ?1
         ), timeline AS (
             SELECT p.date, i.position, i.media_file_id, i.audio_file_id,
                    CAST(COALESCE(SUM(MAX(0, json_extract(i.clip, '$.out') - json_extract(i.clip, '$.in')))
                         OVER (PARTITION BY p.id ORDER BY i.position ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING), 0) AS REAL) AS offset
             FROM candidates c JOIN playlists p ON p.id = c.playlist_id
             JOIN playlist_items i ON i.playlist_id = p.id WHERE p.channel_id = ?2
         )
         SELECT date, offset, COALESCE(audio_file_id = ?1, 0)
         FROM timeline WHERE media_file_id = ?1 OR audio_file_id = ?1
         ORDER BY date, position LIMIT 100",
    )
    .bind(file)
    .bind(channel)
    .fetch_all(pool)
    .await?;

    Ok(occurrences
        .into_iter()
        .map(|(date, offset, as_audio)| ScheduledUsage {
            date,
            offset,
            as_audio,
        })
        .collect())
}

fn conflict() -> ServiceError {
    ServiceError::Conflict("This playlist changed. Reload it before applying your changes.".into())
}

pub(crate) fn validate_blocks(schedule: &Schedule) -> Result<(), ServiceError> {
    let ids: HashSet<_> = schedule
        .blocks
        .iter()
        .map(|block| block.id.as_str())
        .collect();
    let mut started = HashSet::new();
    let mut previous = None;

    if ids.len() != schedule.blocks.len()
        || schedule
            .blocks
            .iter()
            .any(|block| Uuid::parse_str(&block.id).is_err() || block.title.trim().is_empty())
    {
        return Err(ServiceError::BadRequest("Invalid program blocks".into()));
    }

    for clip in &schedule.program {
        let block = clip.block_id.as_deref();

        if block != previous
            && let Some(id) = block
            && (!ids.contains(id) || !started.insert(id))
        {
            return Err(ServiceError::BadRequest(
                "Program block items must be consecutive".into(),
            ));
        }

        previous = block;
    }

    if started.len() != ids.len() {
        return Err(ServiceError::BadRequest(
            "A program block has no clips".into(),
        ));
    }

    Ok(())
}

async fn resolve_file(
    connection: &mut Connection,
    channel: i32,
    id: Option<i64>,
    archived: Option<i64>,
    path: &mut String,
) -> Result<(), ServiceError> {
    if let Some(archive) = archived {
        if id.is_some() {
            return Err(ServiceError::BadRequest(
                "Conflicting catalog and archive references".into(),
            ));
        }
        *path = storage::query_scalar(
            "SELECT CASE WHEN path = '.' THEN filename ELSE path || '/' || filename END
             FROM media_archive WHERE id = ?1 AND channel_id = ?2",
        )
        .bind(archive)
        .bind(channel)
        .fetch_optional(connection)
        .await?
        .ok_or_else(|| ServiceError::BadRequest("Unknown archive entry for this channel".into()))?;
    } else if let Some(id) = id {
        *path = storage::query_scalar(
            "SELECT CASE WHEN s.path = '.' THEN f.filename ELSE s.path || '/' || f.filename END
             FROM media_files f JOIN media_sources s ON s.id = f.source_id
             WHERE f.id = ?1 AND s.channel_id = ?2",
        )
        .bind(id)
        .bind(channel)
        .fetch_optional(connection)
        .await?
        .ok_or_else(|| ServiceError::BadRequest("Unknown catalog file for this channel".into()))?;
    }

    Ok(())
}

fn storage_path<'a>(root: &Path, source: &'a str) -> Option<&'a Path> {
    if source.is_empty() || source.contains("://") {
        return None;
    }

    let path = Path::new(source);
    let relative = if path.is_absolute() && root.is_relative() {
        path.strip_prefix(std::path::absolute(root).ok()?).ok()?
    } else if path.is_absolute() {
        path.strip_prefix(root).ok()?
    } else {
        path
    };

    Some(relative.strip_prefix(".").unwrap_or(relative))
}

fn catalog_relative_path(root: &Path, source: &str) -> Option<String> {
    let path = media_catalog::portable_path(storage_path(root, source)?).ok()?;

    media_catalog::valid_relative_path(&path).then_some(path)
}

/// Look up display names for path-only clips without changing their references.
pub(crate) async fn catalog_names_for_paths<'a>(
    pool: &Pool,
    channel: i32,
    root: &Path,
    clips: impl Iterator<Item = &'a Media>,
) -> storage::Result<HashMap<String, String>> {
    let sources: HashSet<_> = clips
        .filter(|clip| {
            clip.title
                .as_deref()
                .is_none_or(|title| title.trim().is_empty())
        })
        .map(|clip| clip.source.as_str())
        .collect();
    let paths: Vec<_> = sources
        .into_iter()
        .filter_map(|source| Some((source, catalog_relative_path(root, source)?)))
        .collect();

    if paths.is_empty() {
        return Ok(HashMap::new());
    }

    let wanted: Vec<_> = paths
        .iter()
        .map(|(source, path)| {
            let (folder, filename) = path.rsplit_once('/').unwrap_or((".", path));

            (source, folder, filename)
        })
        .collect();
    let names = storage::query_as(
        "SELECT json_extract(wanted.value, '$[0]'), f.name
         FROM json_each(?1) wanted
         CROSS JOIN media_sources s ON s.channel_id = ?2 AND s.path = json_extract(wanted.value, '$[1]')
         CROSS JOIN media_files f ON f.source_id = s.id AND f.filename = json_extract(wanted.value, '$[2]')
         WHERE f.missing_since IS NULL",
    )
    .bind(Json(wanted))
    .bind(channel)
    .fetch_all(pool)
    .await?;

    Ok(names.into_iter().collect())
}

pub(crate) async fn populate_unlinked_names(
    pool: &Pool,
    channel: i32,
    root: &Path,
    schedule: &mut Schedule,
) -> storage::Result<()> {
    let unlinked =
        |item: &ScheduledClip| item.media_file_id.is_none() && item.media_archive_id.is_none();
    let names = catalog_names_for_paths(
        pool,
        channel,
        root,
        schedule
            .program
            .iter()
            .filter(|item| unlinked(item))
            .map(|item| &item.clip),
    )
    .await?;

    for item in schedule.program.iter_mut().filter(|item| unlinked(item)) {
        item.media_name = names.get(&item.clip.source).cloned();
    }

    Ok(())
}

// Database days can contain paths from portable JSON without any catalog record.
// Check only these paths when the editor requests a day, outside the DB transaction.
pub(crate) async fn check_unlinked_paths(
    mut schedule: Schedule,
    root: std::path::PathBuf,
) -> Result<Schedule, ServiceError> {
    if !schedule.program.iter().any(|item| {
        (item.media_file_id.is_none() && item.media_archive_id.is_none())
            || (!item.clip.audio.is_empty()
                && item.audio_file_id.is_none()
                && item.audio_archive_id.is_none())
    }) {
        return Ok(schedule);
    }

    Ok(tokio::task::spawn_blocking(move || {
        let mut checked = HashMap::new();

        for item in &mut schedule.program {
            for (source, linked, warning) in [
                (
                    &item.clip.source,
                    item.media_file_id.or(item.media_archive_id),
                    ClipWarning::Missing,
                ),
                (
                    &item.clip.audio,
                    item.audio_file_id.or(item.audio_archive_id),
                    ClipWarning::MissingAudio,
                ),
            ] {
                if linked.is_some() {
                    continue;
                }

                let Some(relative) = storage_path(&root, source) else {
                    continue;
                };
                let missing = checked.entry(relative).or_insert_with(|| {
                    let path = root.join(relative);
                    crate::file::ensure_path_within_root(&root, &path).is_ok()
                        && match path.metadata() {
                            Ok(metadata) => !metadata.is_file(),
                            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
                        }
                });

                if *missing {
                    item.warnings.push(warning);
                }
            }
        }

        schedule
    })
    .await?)
}

// Find an existing copy anywhere in the day, or the longest prefix already at its end.
// Matching a sequence keeps intentional repetitions and distinct cuts of the same file.
fn import_start(root: &Path, existing: &[ScheduledClip], incoming: &[Media]) -> usize {
    if existing.is_empty() || incoming.is_empty() {
        return existing.len();
    }

    let same_path = |a: &str, b: &str| {
        a == b || storage_path(root, a).is_some_and(|path| Some(path) == storage_path(root, b))
    };
    let matches = |a: &Media, b: &Media| {
        a.same_clip_settings(b) && same_path(&a.source, &b.source) && same_path(&a.audio, &b.audio)
    };

    // Prefix lengths avoid rescanning long runs of identical clips.
    let mut prefix = vec![0; incoming.len()];
    let advance = |mut matched: usize, clip: &Media, prefix: &[usize]| {
        loop {
            if matches(&incoming[matched], clip) {
                return matched + 1;
            }

            if matched == 0 {
                return 0;
            }

            matched = prefix[matched - 1];
        }
    };

    for i in 1..incoming.len() {
        prefix[i] = advance(prefix[i - 1], &incoming[i], &prefix);
    }

    let mut matched = 0;

    for (i, item) in existing.iter().enumerate() {
        matched = advance(matched, &item.clip, &prefix);

        if matched == incoming.len() {
            return i + 1 - matched;
        }
    }

    existing.len() - matched
}

async fn catalog_id_for_path(
    connection: &mut Connection,
    channel: i32,
    root: &Path,
    source: &str,
) -> storage::Result<Option<i64>> {
    let Some(path) = catalog_relative_path(root, source) else {
        return Ok(None);
    };

    let (folder, filename) = path.rsplit_once('/').unwrap_or((".", &path));

    storage::query_scalar(
        "SELECT f.id FROM media_sources s JOIN media_files f ON f.source_id = s.id
         WHERE s.channel_id = ?1 AND s.path = ?2 AND f.filename = ?3",
    )
    .bind(channel)
    .bind(folder)
    .bind(filename)
    .fetch_optional(connection)
    .await
}

async fn merge_import(
    connection: &mut Connection,
    config: &PlayoutConfig,
    existing: &mut Vec<ScheduledClip>,
    incoming: Vec<Media>,
) -> Result<bool, ServiceError> {
    if incoming.is_empty() {
        return Err(ServiceError::BadRequest(
            "The imported playlist is empty".into(),
        ));
    }

    let root = &config.storage.path;
    let start = import_start(root, existing, &incoming);
    let end = start + incoming.len();
    let appended = end > existing.len();

    existing.extend(
        incoming
            .into_iter()
            .skip(existing.len() - start)
            .map(ScheduledClip::from),
    );

    let linked = link_catalog_paths(connection, config, &mut existing[start..end]).await?;

    Ok(appended || linked)
}

async fn link_catalog_paths(
    connection: &mut Connection,
    config: &PlayoutConfig,
    program: &mut [ScheduledClip],
) -> storage::Result<bool> {
    let mut changed = false;
    let mut files = HashMap::new();

    for item in program {
        for (path, id, archive) in [
            (
                item.clip.source.as_str(),
                &mut item.media_file_id,
                item.media_archive_id,
            ),
            (
                item.clip.audio.as_str(),
                &mut item.audio_file_id,
                item.audio_archive_id,
            ),
        ] {
            if path.is_empty() || id.is_some() || archive.is_some() {
                continue;
            }

            let file = match files.get(path) {
                Some(&file) => file,
                None => {
                    let file = catalog_id_for_path(
                        connection,
                        config.general.channel_id,
                        &config.storage.path,
                        path,
                    )
                    .await?;

                    files.insert(path, file);
                    file
                }
            };

            *id = file;
            changed |= file.is_some();
        }
    }

    Ok(changed)
}

pub(crate) async fn save(
    pool: &Pool,
    config: &PlayoutConfig,
    schedule: Schedule,
    permissions: PlaylistPermissions,
) -> Result<String, ServiceError> {
    persist(pool, config, schedule, permissions, None).await
}

pub(crate) async fn import(
    pool: &Pool,
    config: &PlayoutConfig,
    schedule: Schedule,
    permissions: PlaylistPermissions,
    program: Vec<Media>,
) -> Result<String, ServiceError> {
    persist(pool, config, schedule, permissions, Some(program)).await
}

async fn persist(
    pool: &Pool,
    config: &PlayoutConfig,
    mut schedule: Schedule,
    permissions: PlaylistPermissions,
    incoming: Option<Vec<Media>>,
) -> Result<String, ServiceError> {
    validate_date(&schedule.date)?;
    validate_blocks(&schedule)?;

    let channel = config.general.channel_id;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let current: Option<(i64, String)> =
        storage::query_as("SELECT id, revision FROM playlists WHERE channel_id = ?1 AND date = ?2")
            .bind(channel)
            .bind(&schedule.date)
            .fetch_optional(&mut *tx)
            .await?;

    permissions
        .check_write(current.is_some())
        .map_err(playlist_io_error)?;
    if schedule.revision.as_deref() != current.as_ref().map(|(_, revision)| revision.as_str()) {
        return Err(conflict());
    }

    if let Some(program) = incoming {
        let changed = merge_import(&mut tx, config, &mut schedule.program, program).await?;

        if !changed && let Some((_, revision)) = current {
            tx.commit().await?;

            return Ok(revision);
        }
    } else {
        link_catalog_paths(&mut tx, config, &mut schedule.program).await?;
    }

    if schedule.program.is_empty() {
        return Err(ServiceError::BadRequest("The playlist is empty".into()));
    }

    let revision = Uuid::new_v4().to_string();
    let now = Timestamp::now().as_millisecond();
    let id = if let Some((id, _)) = current {
        storage::query("UPDATE playlists SET revision = ?1, updated_at = ?2 WHERE id = ?3")
            .bind(&revision)
            .bind(now)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        storage::query("DELETE FROM playlist_items WHERE playlist_id = ?1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        storage::query("DELETE FROM playlist_blocks WHERE playlist_id = ?1")
            .bind(id)
            .execute(&mut *tx)
            .await?;

        id
    } else {
        storage::query_scalar(
            "INSERT INTO playlists (channel_id, date, revision, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?4) RETURNING id",
        )
        .bind(channel)
        .bind(&schedule.date)
        .bind(&revision)
        .bind(now)
        .fetch_one(&mut *tx)
        .await?
    };

    for block in &schedule.blocks {
        storage::query("INSERT INTO playlist_blocks (playlist_id, id, title) VALUES (?1, ?2, ?3)")
            .bind(id)
            .bind(&block.id)
            .bind(block.title.trim())
            .execute(&mut *tx)
            .await?;
    }

    let mut ids = HashSet::new();
    for (index, item) in schedule.program.iter_mut().enumerate() {
        let clip = &mut item.clip;

        resolve_file(
            &mut tx,
            channel,
            item.media_file_id,
            item.media_archive_id,
            &mut clip.source,
        )
        .await?;
        resolve_file(
            &mut tx,
            channel,
            item.audio_file_id,
            item.audio_archive_id,
            &mut clip.audio,
        )
        .await?;
        clip.input_options
            .resolve(&clip.source, &config.source)
            .map_err(|detail| ServiceError::PlaylistInputOptions { index, detail })?;
        if config.processing.stream_copy && (clip.graphics.is_some() || !clip.audio.is_empty()) {
            return Err(ServiceError::BadRequest(format!(
                "stream copy cannot use graphics or external audio on playlist item {}",
                index + 1
            )));
        }
        let item_id = item
            .item_id
            .get_or_insert_with(|| Uuid::new_v4().to_string());

        if Uuid::parse_str(item_id).is_err() || !ids.insert(item_id.clone()) {
            return Err(ServiceError::BadRequest(
                "Invalid or duplicate playlist item ID".into(),
            ));
        }

        storage::query(
            "INSERT INTO playlist_items (playlist_id, id, position, block_id, media_file_id, audio_file_id, clip, media_archive_id, audio_archive_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )
        .bind(id).bind(item_id.as_str()).bind(index as i64).bind(&item.block_id)
        .bind(item.media_file_id).bind(item.audio_file_id).bind(Json(&*clip)).bind(item.media_archive_id).bind(item.audio_archive_id).execute(&mut *tx).await?;
    }

    tx.commit().await?;
    EPG_REVISION.fetch_add(1, Ordering::Release);

    Ok(revision)
}

pub(crate) async fn delete(
    pool: &Pool,
    channel: i32,
    date: &str,
    revision: Option<&str>,
    permissions: PlaylistPermissions,
) -> Result<(), ServiceError> {
    require(permissions.delete, "Deleting playlists")?;
    validate_date(date)?;
    let result = storage::query(
        "DELETE FROM playlists WHERE channel_id = ?1 AND date = ?2 AND revision = ?3",
    )
    .bind(channel)
    .bind(date)
    .bind(revision)
    .execute(pool)
    .await?;

    if result.rows_affected() != 1 {
        return Err(conflict());
    }
    EPG_REVISION.fetch_add(1, Ordering::Release);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_json_paths_match_a_relative_catalog_root() {
        let root = Path::new("storage");
        let source = std::path::absolute(root.join("shows/clip.mp4")).unwrap();

        assert_eq!(
            catalog_relative_path(root, source.to_str().unwrap()).as_deref(),
            Some("shows/clip.mp4")
        );
    }

    #[test]
    fn import_matches_whole_sequences_and_only_overlaps_the_end() {
        let clip = |source: &str| Media {
            source: source.to_owned(),
            ..Default::default()
        };
        let existing: Vec<_> = ["a", "a", "a", "b", "c"]
            .into_iter()
            .map(|name| ScheduledClip::from(clip(name)))
            .collect();
        let start = |names: &[&str]| {
            let incoming: Vec<_> = names.iter().map(|name| clip(name)).collect();

            import_start(Path::new("storage"), &existing, &incoming)
        };

        assert_eq!(start(&["a", "a", "b"]), 1);
        assert_eq!(start(&["a", "a", "b", "c", "d"]), 1);
        assert_eq!(start(&["b", "c", "b"]), 3);
        assert_eq!(start(&["a", "b", "d"]), 5);
        assert_eq!(start(&["c", "c"]), 4);
    }
}
