use std::sync::Arc;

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
                "INSERT INTO playout_airings (id, channel_id, broadcast_date, item_id, media_file_id, started_at)
                 VALUES (?1, ?2, ?3, ?4, (SELECT id FROM media_files WHERE id = ?5), ?6)",
            )
            .bind(id.to_string()).bind(channel).bind(&occurrence.date).bind(&occurrence.item_id)
            .bind(occurrence.media_file_id).bind(started).execute(pool).await?;
        }
        Event::End(id, outcome, finished) => {
            storage::query("UPDATE playout_airings SET finished_at = ?1, outcome = ?2 WHERE id = ?3 AND channel_id = ?4")
                .bind(finished).bind(outcome).bind(id.to_string()).bind(channel).execute(pool).await?;
        }
    }

    Ok(())
}

pub(crate) async fn recent_media(
    pool: &Pool,
    channel: i32,
    start: Date,
    today: Date,
    date: Date,
) -> storage::Result<Vec<i64>> {
    storage::query_scalar(
        "SELECT media_file_id FROM playout_airings
         WHERE channel_id = ?1 AND broadcast_date >= ?2 AND broadcast_date <= ?4
               AND outcome = 'played' AND media_file_id IS NOT NULL
         UNION
         SELECT i.media_file_id FROM playlists p JOIN playlist_items i ON i.playlist_id = p.id
         WHERE p.channel_id = ?1 AND p.date >= MAX(?2, ?3) AND p.date < ?4 AND i.media_file_id IS NOT NULL
         ORDER BY media_file_id",
    )
    .bind(channel).bind(start.to_string()).bind(today.to_string()).bind(date.to_string())
    .fetch_all(pool).await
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

        let ids = recent_media(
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

        assert_eq!(ids, [1, 5]);
        assert_eq!(outcomes, ["played", "live", "interrupted"]);
    }
}
