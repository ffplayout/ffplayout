use anyhow::{Result, ensure};
use jiff::Timestamp;

use crate::db::storage::{self, Connection, Pool, Row};

use super::{CatalogFile, DeletedFile};

const GRACE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

pub(crate) enum Reconciliation {
    Missing,
    Removed(DeletedFile),
    Archived(DeletedFile),
    Unchanged,
}

pub(super) async fn invalidate(connection: &mut Connection, file: i64) -> storage::Result<()> {
    storage::query(
        "UPDATE playlists SET revision = lower(hex(randomblob(16)))
         WHERE id IN (SELECT playlist_id FROM playlist_items
                      WHERE media_file_id = ?1 OR audio_file_id = ?1)",
    )
    .bind(file)
    .execute(connection)
    .await?;

    Ok(())
}

// The caller has verified the folder and the absence of the file. Recheck identity
// and usage under the same write lock that changes the playlist references.
pub(crate) async fn reconcile_missing(
    pool: &Pool,
    channel: i32,
    id: i64,
    folder: &str,
    filename: &str,
    ambiguous: bool,
) -> Result<Reconciliation> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let row = storage::query(
        "SELECT f.missing_since, f.thumbnail_path, f.sprite_vtt_path, f.duration_ms,
                EXISTS(SELECT 1 FROM playlist_items WHERE media_file_id = ?1 OR audio_file_id = ?1)
                OR EXISTS(SELECT 1 FROM playout_airings WHERE media_file_id = ?1) AS used
         FROM media_files f JOIN media_sources s ON s.id = f.source_id
         WHERE f.id = ?1 AND s.channel_id = ?2 AND s.path = ?3 AND f.filename = ?4",
    )
    .bind(id)
    .bind(channel)
    .bind(folder)
    .bind(filename)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(row) = row else {
        return Ok(Reconciliation::Unchanged);
    };
    let since: Option<i64> = row.try_get("missing_since")?;
    let now = Timestamp::now().as_millisecond();
    let used: bool = row.try_get("used")?;

    if ambiguous || (used && since.is_none_or(|since| since > now - GRACE_MS)) {
        if since.is_some() && !ambiguous {
            return Ok(Reconciliation::Unchanged);
        }

        storage::query(
            "UPDATE media_files SET missing_since = COALESCE(missing_since, ?1),
             metadata = CASE WHEN ?2 THEN json_set(metadata, '$.ambiguous_move', 1) ELSE metadata END
             WHERE id = ?3",
        )
        .bind(now).bind(ambiguous).bind(id).execute(&mut *tx).await?;

        if since.is_none() {
            invalidate(&mut tx, id).await?;
        }

        tx.commit().await?;
        return Ok(if since.is_none() {
            Reconciliation::Missing
        } else {
            Reconciliation::Unchanged
        });
    }

    if used {
        archive(&mut tx, id).await?;
    }

    let previews = DeletedFile {
        thumbnail: row.try_get("thumbnail_path")?,
        sprite_vtt: row.try_get("sprite_vtt_path")?,
        duration_ms: row.try_get("duration_ms")?,
    };
    storage::query("DELETE FROM media_files WHERE id = ?1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    Ok(if used {
        Reconciliation::Archived(previews)
    } else {
        Reconciliation::Removed(previews)
    })
}

pub(super) async fn archive(connection: &mut Connection, file: i64) -> Result<()> {
    invalidate(connection, file).await?;
    let archive: Option<i64> = storage::query_scalar(
        "INSERT INTO media_archive (channel_id, path, filename, name, description, duration_ms,
            file_hash, size_bytes, series_id, series, category_id, category, season, episode,
            attributes, created_at, missing_since, archived_at)
         SELECT s.channel_id, s.path, f.filename, f.name, f.description, f.duration_ms,
            f.file_hash, f.size_bytes, f.series_id, series.name, f.category_id, category.name,
            f.season, f.episode, json_object(
                'fields', json((SELECT json_group_array(json_object(
                    'key', a.key, 'type', a.input_type, 'value', v.value, 'manual', v.manual))
                    FROM media_file_attributes v JOIN media_attributes a ON a.id = v.attribute_id
                    WHERE v.file_id = ?1)),
                'entries', json((SELECT json_group_array(json_object(
                    'type', t.key, 'values', e.values_json, 'id', e.id))
                    FROM media_file_attribute_entries v JOIN media_attribute_entries e ON e.id = v.entry_id
                    JOIN media_attribute_types t ON t.id = e.type_id WHERE v.file_id = ?1)),
                'edits', json(f.metadata)
            ), f.created_at, COALESCE(f.missing_since, ?2), ?2
         FROM media_files f JOIN media_sources s ON s.id = f.source_id
         LEFT JOIN media_series series ON series.id = f.series_id
         LEFT JOIN media_categories category ON category.id = f.category_id
         WHERE f.id = ?1 AND (
            EXISTS(SELECT 1 FROM playlist_items WHERE media_file_id = ?1 OR audio_file_id = ?1)
            OR EXISTS(SELECT 1 FROM playout_airings WHERE media_file_id = ?1)
         ) RETURNING id",
    )
    .bind(file).bind(Timestamp::now().as_millisecond()).fetch_optional(&mut *connection).await?;
    let Some(archive) = archive else {
        return Ok(());
    };

    for sql in [
        "UPDATE playlist_items SET media_archive_id = ?1, media_file_id = NULL WHERE media_file_id = ?2",
        "UPDATE playlist_items SET audio_archive_id = ?1, audio_file_id = NULL WHERE audio_file_id = ?2",
        "UPDATE playout_airings SET media_archive_id = ?1, media_file_id = NULL WHERE media_file_id = ?2",
    ] {
        storage::query(sql)
            .bind(archive)
            .bind(file)
            .execute(&mut *connection)
            .await?;
    }

    Ok(())
}

// Only the original path AND fingerprint qualify for automatic restoration.
// A sampled hash alone is insufficient to identify a moved archived file.
pub(super) async fn matching_id(
    connection: &mut Connection,
    file: &CatalogFile<'_>,
) -> Result<Option<i64>> {
    let matches: Vec<i64> = storage::query_scalar(
        "SELECT id FROM media_archive WHERE channel_id = ?1 AND path = ?2 AND filename = ?3
         AND file_hash = ?4 AND size_bytes = ?5 LIMIT 2",
    )
    .bind(file.channel)
    .bind(file.folder)
    .bind(file.filename)
    .bind(file.hash)
    .bind(file.size)
    .fetch_all(&mut *connection)
    .await?;

    Ok(match matches.as_slice() {
        [id] => Some(*id),
        _ => None,
    })
}

pub(super) async fn restore(connection: &mut Connection, archive: i64, id: i64) -> Result<()> {
    let updated = storage::query(
        "UPDATE media_files SET (name, description, series_id, category_id, season, episode, created_at, metadata) =
         (SELECT a.name, a.description, s.id, c.id, a.season, a.episode, a.created_at,
                 COALESCE(json_extract(a.attributes, '$.edits'), '{}')
          FROM media_archive a LEFT JOIN media_series s ON s.id = a.series_id AND s.channel_id = a.channel_id
          LEFT JOIN media_categories c ON c.id = a.category_id AND c.channel_id = a.channel_id WHERE a.id = ?1)
         WHERE id = ?2",
    )
    .bind(archive).bind(id).execute(&mut *connection).await?;
    ensure!(
        updated.rows_affected() == 1,
        "Could not restore archived media"
    );

    for sql in [
        "INSERT INTO media_file_attributes (file_id, attribute_id, value, manual)
         SELECT ?1, a.id, json_extract(v.value, '$.value'), json_extract(v.value, '$.manual')
         FROM media_archive ar, json_each(ar.attributes, '$.fields') v
         JOIN media_attributes a ON a.key = json_extract(v.value, '$.key')
              AND a.input_type = json_extract(v.value, '$.type') WHERE ar.id = ?2",
        "INSERT INTO media_file_attribute_entries (file_id, entry_id)
         SELECT ?1, e.id FROM media_archive ar, json_each(ar.attributes, '$.entries') v
         JOIN media_attribute_entries e ON e.id = json_extract(v.value, '$.id')
              AND e.values_json = json_extract(v.value, '$.values')
         JOIN media_attribute_types t ON t.id = e.type_id AND t.key = json_extract(v.value, '$.type')
         WHERE ar.id = ?2",
        "UPDATE playlist_items SET media_file_id = ?1, media_archive_id = NULL WHERE media_archive_id = ?2",
        "UPDATE playlist_items SET audio_file_id = ?1, audio_archive_id = NULL WHERE audio_archive_id = ?2",
        "UPDATE playout_airings SET media_file_id = ?1, media_archive_id = NULL WHERE media_archive_id = ?2",
    ] {
        storage::query(sql).bind(id).bind(archive).execute(&mut *connection).await?;
    }

    storage::query("DELETE FROM media_archive WHERE id = ?1")
        .bind(archive)
        .execute(&mut *connection)
        .await?;
    invalidate(connection, id).await?;

    Ok(())
}
