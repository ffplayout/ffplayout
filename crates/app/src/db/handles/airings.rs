use std::{collections::HashMap, sync::Arc};

use jiff::{Timestamp, civil::Date};
use log::warn;
use tokio::sync::mpsc::{self, Sender};
use uuid::Uuid;

use crate::db::storage::{self, Pool};

#[derive(Debug)]
pub(crate) struct Occurrence {
    pub date: String,
    pub item_id: String,
    pub media_file_id: Option<i64>,
    pub media_archive_id: Option<i64>,
    pub missing_video: bool,
    pub missing_audio: bool,
    pub planned_in: f64,
}

enum Event {
    Start(Uuid, Arc<Occurrence>, i64),
    End(Uuid, &'static str, i64),
}

pub(crate) struct History {
    channel: i32,
    events: Sender<Event>,
}

impl History {
    pub(crate) async fn new(
        pool: Pool,
        channel: i32,
        writer_lock: Arc<tokio::sync::Mutex<()>>,
    ) -> Self {
        let guard = writer_lock.lock_owned().await;
        let (events, mut queue) = mpsc::channel(64);

        tokio::spawn(async move {
            let _guard = guard;
            if let Err(error) = interrupt_open(&pool, channel).await {
                warn!(channel = channel; "Could not close interrupted airing records: {error}");
            }

            while let Some(event) = queue.recv().await {
                if let Err(error) = write(&pool, channel, event).await {
                    warn!(channel = channel; "Could not record program airing: {error}");
                }
            }
        });

        Self { channel, events }
    }

    pub(crate) fn start(&self, occurrence: &Arc<Occurrence>) -> Option<Uuid> {
        let id = Uuid::new_v4();
        let event = Event::Start(id, occurrence.clone(), Timestamp::now().as_millisecond());

        if self.events.try_send(event).is_err() {
            warn!(channel = self.channel; "Airing history queue unavailable");
            return None;
        }

        Some(id)
    }

    pub(crate) fn end(&self, id: Uuid, outcome: &'static str) {
        if self
            .events
            .try_send(Event::End(id, outcome, Timestamp::now().as_millisecond()))
            .is_err()
        {
            warn!(channel = self.channel; "Airing history queue unavailable");
        }
    }
}

pub(crate) async fn references_file(pool: &Pool, channel: i32, file: i64) -> storage::Result<bool> {
    storage::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM playout_airings WHERE channel_id = ?1 AND media_file_id = ?2)",
    )
    .bind(channel)
    .bind(file)
    .fetch_one(pool)
    .await
}

async fn interrupt_open(pool: &Pool, channel: i32) -> storage::Result<()> {
    // A previous run that stopped without reporting an outcome cannot be
    // counted as played, and its actual end time is unknown.
    storage::query(
        "UPDATE playout_airings SET outcome = 'interrupted'
         WHERE channel_id = ?1 AND outcome IS NULL",
    )
    .bind(channel)
    .execute(pool)
    .await?;

    Ok(())
}

async fn write(pool: &Pool, channel: i32, event: Event) -> storage::Result<()> {
    match event {
        Event::Start(id, occurrence, started) => {
            storage::query(
                "INSERT INTO playout_airings (id, channel_id, broadcast_date, item_id, media_file_id, started_at, media_archive_id)
                 VALUES (?1, ?2, ?3, ?4, (SELECT f.id FROM media_files f JOIN media_sources s ON s.id = f.source_id
                     WHERE f.id = ?5 AND s.channel_id = ?2), ?6,
                     (SELECT id FROM media_archive WHERE id = ?7 AND channel_id = ?2))",
            )
            .bind(id.to_string()).bind(channel).bind(&occurrence.date).bind(&occurrence.item_id)
            .bind(occurrence.media_file_id).bind(started).bind(occurrence.media_archive_id).execute(pool).await?;
        }
        Event::End(id, outcome, finished) => {
            storage::query("UPDATE playout_airings SET finished_at = ?1, outcome = ?2 WHERE id = ?3 AND channel_id = ?4")
                .bind(finished).bind(outcome).bind(id.to_string()).bind(channel).execute(pool).await?;
        }
    }

    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Episode {
    pub season: Option<i64>,
    pub episode: i64,
}

impl Episode {
    // Match the catalog's episode_order, with unnumbered seasons last.
    pub fn key(self) -> (bool, Option<i64>, i64) {
        (self.season.is_none(), self.season, self.episode)
    }
}

#[derive(Default, serde::Serialize)]
pub(crate) struct RecentMedia {
    pub ids: Vec<i64>,
    pub latest: HashMap<i64, Episode>,
}

pub(crate) async fn recent_media(
    pool: &Pool,
    channel: i32,
    start: Date,
    today: Date,
    date: Date,
) -> storage::Result<RecentMedia> {
    let rows = storage::query_as::<(Option<i64>, Option<i64>, Option<i64>, Option<i64>)>(
        "WITH recent AS (
            SELECT media_file_id, media_archive_id FROM playout_airings
            WHERE channel_id = ?1 AND broadcast_date >= ?2 AND broadcast_date <= ?4 AND outcome = 'played'
            UNION
            SELECT i.media_file_id, i.media_archive_id FROM playlists p JOIN playlist_items i ON i.playlist_id = p.id
            WHERE p.channel_id = ?1 AND p.date >= MAX(?2, ?3) AND p.date < ?4
         )
         SELECT f.id, COALESCE(f.series_id, a.series_id), COALESCE(f.season, a.season),
                COALESCE(f.episode, a.episode)
         FROM recent r LEFT JOIN media_files f ON f.id = r.media_file_id
         LEFT JOIN media_archive a ON a.id = r.media_archive_id AND a.channel_id = ?1
         ORDER BY f.id",
    )
    .bind(channel).bind(start.to_string()).bind(today.to_string()).bind(date.to_string())
    .fetch_all(pool).await?;
    let mut recent = RecentMedia::default();
    for (id, series, season, episode) in rows {
        recent.ids.extend(id);
        if let (Some(series), Some(episode)) = (series, episode) {
            let current = Episode { season, episode };
            let latest = recent.latest.entry(series).or_insert(current);
            if current.key() > latest.key() {
                *latest = current;
            }
        }
    }
    Ok(recent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{handles::db_migrate, storage::PoolOptions};

    #[tokio::test]
    async fn recent_media_excludes_incomplete_airings_and_past_plans() {
        let pool = PoolOptions::new()
            .max_connections(1)
            .connect(":memory:")
            .await
            .unwrap();
        db_migrate(&pool).await.unwrap();
        storage::raw_sql(
            "INSERT INTO media_sources (id,channel_id,path,name) VALUES (10,1,'.','Root');
             INSERT INTO media_files (id,source_id,filename,name,file_hash) VALUES
                (1,10,'one','One','1'), (2,10,'two','Two','2'), (3,10,'three','Three','3'),
                (4,10,'four','Four','4'), (5,10,'five','Five','5');
             INSERT INTO playlists (id,channel_id,date,revision,created_at,updated_at) VALUES
                (1,1,'2026-03-26','old',0,0), (2,1,'2026-03-31','future',0,0);
             INSERT INTO playlist_items (playlist_id,id,position,media_file_id,clip) VALUES
                (1,'past',0,4,'{}'), (2,'future',0,5,'{}');",
        )
        .execute(&pool)
        .await
        .unwrap();

        for (file, outcome) in [(1, Some("played")), (2, Some("live")), (3, None)] {
            let id = Uuid::new_v4();
            let occurrence = Occurrence {
                date: "2026-03-27".into(),
                item_id: id.to_string(),
                media_file_id: Some(file),
                media_archive_id: None,
                missing_video: false,
                missing_audio: false,
                planned_in: 0.0,
            };

            write(&pool, 1, Event::Start(id, Arc::new(occurrence), 100))
                .await
                .unwrap();
            if let Some(outcome) = outcome {
                write(&pool, 1, Event::End(id, outcome, 200)).await.unwrap();
            }
        }

        interrupt_open(&pool, 1).await.unwrap();

        let recent = recent_media(
            &pool,
            1,
            "2026-03-25".parse().unwrap(),
            "2026-03-29".parse().unwrap(),
            "2026-04-02".parse().unwrap(),
        )
        .await
        .unwrap();
        let outcomes: Vec<String> =
            storage::query_scalar("SELECT outcome FROM playout_airings ORDER BY media_file_id")
                .fetch_all(&pool)
                .await
                .unwrap();

        assert_eq!(recent.ids, [1, 5]);
        assert_eq!(outcomes, ["played", "live", "interrupted"]);
    }
}
