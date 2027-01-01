use std::{
    collections::VecDeque,
    fmt::Write,
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
    sync::{Arc, LazyLock, atomic::Ordering},
    time::{Duration, Instant},
};

use axum::{
    Extension, Router,
    body::Bytes,
    extract::{Path as RoutePath, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use regex::Regex;
use serde::Deserialize;
use tokio::sync::{Mutex, OnceCell};

use crate::{
    api::state::AppState,
    db::{
        handles::playlists::{self, EPG_REVISION, Schedule, ScheduledClip},
        storage::Pool,
    },
    player::utils::normalize_live_source_timing,
    utils::{
        errors::ServiceError,
        playlist::{broadcast_start, infinite_broadcast_date},
        time_machine::time_now,
    },
};

const NANOS: i128 = 1_000_000_000;
const TTL: Duration = Duration::from_secs(30);
const MAX_ENTRIES: usize = 8;
const MAX_BYTES: usize = 2 * 1024 * 1024;

#[derive(Default)]
struct Cache(Mutex<VecDeque<Entry>>);

#[derive(Clone, PartialEq, Eq)]
struct Key {
    channel: i32,
    name: String,
    from: Date,
    days: u8,
    timezone: TimeZone,
    day_start: u64,
    duration_limit: Option<i128>,
    infinite: bool,
    revision: u64,
}

struct Entry {
    key: Key,
    created: Instant,
    feed: Arc<OnceCell<Feed>>,
}

#[derive(Clone)]
struct Feed {
    body: Bytes,
    etag: HeaderValue,
}

impl Cache {
    async fn get(
        &self,
        key: Key,
        render: impl AsyncFnOnce(&Key) -> Result<String, ServiceError>,
    ) -> Result<Feed, ServiceError> {
        // A slow query for one window must not block hits for other channels.
        let cell = {
            let mut entries = self.0.lock().await;
            entries.retain(|entry| {
                entry.created.elapsed() < TTL && entry.key.revision >= key.revision
            });

            if let Some(entry) = entries.iter().find(|entry| entry.key == key) {
                entry.feed.clone()
            } else {
                if entries.len() >= MAX_ENTRIES {
                    entries.pop_front();
                }

                let feed = Arc::new(OnceCell::new());

                entries.push_back(Entry {
                    key: key.clone(),
                    created: Instant::now(),
                    feed: feed.clone(),
                });

                feed
            }
        };

        cell.get_or_try_init(|| async {
            let xml = render(&key).await?;
            let mut hash = DefaultHasher::new();

            xml.hash(&mut hash);

            Ok(Feed {
                etag: HeaderValue::from_str(&format!("\"{:016x}\"", hash.finish())).unwrap(),
                body: Bytes::from(xml),
            })
        })
        .await
        .cloned()
    }
}

#[derive(Deserialize)]
struct Window {
    from: Option<String>,
    days: Option<u8>,
}

pub(crate) fn epg_routes() -> Router<AppState> {
    Router::new()
        .route("/public/{id}/epg.xml", get(xmltv))
        .layer(Extension(Arc::new(Cache::default())))
}

async fn xmltv(
    State(state): State<AppState>,
    RoutePath(channel): RoutePath<i32>,
    Query(window): Query<Window>,
    Extension(cache): Extension<Arc<Cache>>,
    headers: HeaderMap,
) -> Result<Response, ServiceError> {
    let unavailable = || ServiceError::NotFound("XMLTV feed unavailable".into());
    let manager = state
        .controller
        .read()
        .await
        .get(channel)
        .ok_or_else(unavailable)?;
    let name = manager.channel.lock().await.name.clone();
    let config = manager.config.read().await;

    if !config.playlist.public_epg || !config.uses_database_playlist() {
        return Err(unavailable());
    }
    let days = window.days.unwrap_or(3);
    if !(1..=7).contains(&days) {
        return Err(ServiceError::BadRequest(
            "XMLTV export requires 1 to 7 days".into(),
        ));
    }
    let from = window
        .from
        .unwrap_or_else(|| infinite_broadcast_date(&config));
    playlists::validate_date(&from)?;
    let key = Key {
        channel,
        name,
        from: from.parse()?,
        days,
        timezone: time_now(&config.channel.timezone).time_zone().clone(),
        day_start: config.playlist.start_sec.unwrap_or_default().to_bits(),
        duration_limit: config
            .playlist
            .length_sec
            .filter(|seconds| *seconds > 0.0 && *seconds < 86_400.0)
            .map(nanos),
        infinite: config.playlist.infinit,
        revision: EPG_REVISION.load(Ordering::Acquire),
    };
    drop(config);

    let feed = cache
        .get(key, async |key| render(&state.pool, key).await)
        .await?;
    let unchanged = headers.get_all(header::IF_NONE_MATCH).iter().any(|value| {
        value.to_str().is_ok_and(|value| {
            value.split(',').any(|tag| {
                let tag = tag.trim();
                tag == "*" || tag.trim_start_matches("W/") == feed.etag.to_str().unwrap()
            })
        })
    });

    let mut response = if unchanged {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        (
            [(header::CONTENT_TYPE, "application/xml; charset=utf-8")],
            feed.body,
        )
            .into_response()
    };
    response.headers_mut().insert(header::ETAG, feed.etag);
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=0, must-revalidate"),
    );
    Ok(response)
}

fn nanos(seconds: f64) -> i128 {
    (seconds * NANOS as f64).round() as i128
}

fn day_start(key: &Key, date: Date) -> Result<i128, ServiceError> {
    broadcast_start(date, f64::from_bits(key.day_start), &key.timezone)
        .map(Timestamp::as_nanosecond)
        .ok_or_else(|| ServiceError::BadRequest("Invalid XMLTV broadcast day".into()))
}

fn guide_error(error: impl std::fmt::Display) -> ServiceError {
    log::error!("Could not read the XMLTV schedule: {error}");

    ServiceError::InternalServerError
}

async fn render(pool: &Pool, key: &Key) -> Result<String, ServiceError> {
    let id = format!("ffplayout-{}", key.channel);
    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE tv SYSTEM \"xmltv.dtd\">\n<tv>\n<channel id=\"{id}\"><display-name>"
    );
    escape(&mut xml, public_text(&key.name).unwrap_or(&id));
    xml.push_str("</display-name></channel>\n");

    let mut date = key.from;
    let mut window_start = day_start(key, date)?;
    let mut current = None;

    for index in 0..key.days {
        let start = day_start(key, date)?;
        let next = date.tomorrow()?;
        let mut lookup = date.to_string();

        if key.infinite && index == 0 {
            // Carry a previous day forward only if there is no replacement today.
            if let Some(active) = playlists::active_date(pool, key.channel, &lookup)
                .await
                .map_err(guide_error)?
            {
                lookup = active;
            }
        }

        let schedule = playlists::load_for_epg(pool, key.channel, &lookup)
            .await
            .map_err(guide_error)?;

        if key.infinite {
            if let Some(schedule) = schedule {
                if let Some(previous) = current.replace(schedule) {
                    append_window(&mut xml, &id, key, previous, window_start, start)?;
                }
                window_start = start;
            }
        } else if let Some(schedule) = schedule {
            append_window(&mut xml, &id, key, schedule, start, day_start(key, next)?)?;
        }
        date = next;
    }
    if let Some(schedule) = current {
        append_window(
            &mut xml,
            &id,
            key,
            schedule,
            window_start,
            day_start(key, date)?,
        )?;
    }
    xml.push_str("</tv>\n");
    check_size(&xml)?;

    Ok(xml)
}

fn append_window(
    xml: &mut String,
    id: &str,
    key: &Key,
    mut schedule: Schedule,
    start: i128,
    end: i128,
) -> Result<(), ServiceError> {
    let end = match key.duration_limit {
        Some(limit) if !key.infinite => end.min(start + limit),
        _ => end,
    };

    if start >= end {
        return Ok(());
    }

    let mut slots = Vec::new();
    let mut length = 0.0_f64;
    for item in &mut schedule.program {
        normalize_live_source_timing(&mut item.clip);
        let duration = item.clip.out - item.clip.seek;
        if !duration.is_finite()
            || duration <= 0.0
            || (key.infinite && !item.clip.is_infinite_slot_playable())
        {
            continue;
        }
        let offset = nanos(length);
        length += duration;
        let (title, description) = metadata(item);

        slots.push((offset, nanos(length), title, description));
    }
    let period = nanos(length);
    if period == 0 {
        return Ok(());
    }

    let mut origin = day_start(key, schedule.date.parse()?)?;
    if key.infinite {
        origin = start - (start - origin).rem_euclid(period);
    }
    loop {
        for &(from, until, title, description) in &slots {
            let from = origin.saturating_add(from).max(start);
            let until = origin.saturating_add(until).min(end);
            if from >= end {
                break;
            }
            if until <= from {
                continue;
            }
            // XMLTV has second precision. Round the same shared boundary once in
            // absolute time so adjacent slots retain the exact same boundary.
            let from = (from + NANOS / 2).div_euclid(NANOS) as i64;
            let until = (until + NANOS / 2).div_euclid(NANOS) as i64;
            if until <= from {
                continue;
            }

            let from = Timestamp::from_second(from)?.to_zoned_datetime(key.timezone.clone());
            let until = Timestamp::from_second(until)?.to_zoned_datetime(key.timezone.clone());
            writeln!(
                xml,
                "<programme start=\"{}\" stop=\"{}\" channel=\"{id}\">",
                from.strftime("%Y%m%d%H%M%S %z"),
                until.strftime("%Y%m%d%H%M%S %z")
            )
            .unwrap();

            xml.push_str("<title>");
            escape(xml, title);
            xml.push_str("</title>\n");

            if let Some(description) = description {
                xml.push_str("<desc>");
                escape(xml, description);
                xml.push_str("</desc>\n");
            }
            xml.push_str("</programme>\n");
            check_size(xml)?;
        }
        if !key.infinite {
            break;
        }
        origin = origin.saturating_add(period);
        if origin >= end {
            break;
        }
    }

    Ok(())
}

fn check_size(xml: &str) -> Result<(), ServiceError> {
    if xml.len() > MAX_BYTES {
        return Err(ServiceError::BadRequest(
            "XMLTV feed too large. Request fewer days.".into(),
        ));
    }

    Ok(())
}

fn public_text(text: &str) -> Option<&str> {
    // Metadata can contain a pasted path, including an old location after a move.
    static PATH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)://|\\|(?:^|[\s"'(=:\[])(?:[a-z]:|\.{1,2}|~)?/\S"#)
            .expect("valid XMLTV path pattern")
    });
    let text = text.trim();

    (!text.is_empty() && !PATH.is_match(text)).then_some(text)
}

fn metadata(item: &ScheduledClip) -> (&str, Option<&str>) {
    if item.clip.ad {
        return ("Advertisement", None);
    }

    let source = item.clip.source.as_str();
    let safe = |text: &&str| {
        [source, &item.clip.audio]
            .iter()
            .all(|path| path.is_empty() || !text.contains(path))
    };
    let title = [item.clip.title.as_deref(), item.media_name.as_deref()]
        .into_iter()
        .flatten()
        .filter_map(public_text)
        .find(safe)
        .or_else(|| {
            if source.contains("://") || source.contains('?') || source.starts_with("//") {
                return None;
            }

            let name = source.rsplit(['/', '\\']).next()?;

            if name.contains(':') {
                return None;
            }

            public_text(Path::new(name).file_stem()?.to_str()?)
        })
        .unwrap_or("Programme");
    let description = item
        .media_description
        .as_deref()
        .and_then(public_text)
        .filter(safe);

    (title, description)
}

fn escape(xml: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => xml.push_str("&amp;"),
            '<' => xml.push_str("&lt;"),
            '>' => xml.push_str("&gt;"),
            '"' => xml.push_str("&quot;"),
            '\'' => xml.push_str("&apos;"),
            '\t'
            | '\r'
            | '\n'
            | '\u{20}'..='\u{d7ff}'
            | '\u{e000}'..='\u{fffd}'
            | '\u{10000}'..='\u{10ffff}' => xml.push(ch),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    fn key(channel: i32, revision: u64) -> Key {
        Key {
            channel,
            name: "Test".into(),
            from: "2026-03-29".parse().unwrap(),
            days: 1,
            timezone: TimeZone::UTC,
            day_start: 0,
            duration_limit: None,
            infinite: false,
            revision,
        }
    }

    #[tokio::test]
    async fn cache_coalesces_evicts_expires_and_invalidates() {
        let cache = Cache::default();
        let renders = AtomicUsize::new(0);
        let render = async |_: &Key| {
            renders.fetch_add(1, Ordering::Relaxed);
            tokio::task::yield_now().await;
            Ok("<tv/>".into())
        };
        let (first, second) =
            tokio::join!(cache.get(key(1, 0), render), cache.get(key(1, 0), render));
        assert_eq!(first.unwrap().etag, second.unwrap().etag);
        assert_eq!(renders.load(Ordering::Relaxed), 1);

        cache.0.lock().await[0].created = Instant::now() - TTL;
        cache.get(key(1, 0), render).await.unwrap();
        cache.get(key(1, 1), render).await.unwrap();
        assert_eq!(renders.load(Ordering::Relaxed), 3);
        for id in 2..=(MAX_ENTRIES as i32 + 1) {
            cache.get(key(id, 1), render).await.unwrap();
        }
        let entries = cache.0.lock().await;
        assert_eq!(entries.len(), MAX_ENTRIES);
        assert!(entries.iter().all(|entry| entry.key.channel != 1));
    }

    #[test]
    fn private_metadata_is_not_used_for_public_titles_or_descriptions() {
        let mut item: ScheduledClip = serde_json::from_value(serde_json::json!({
            "source": "media/story.mp4", "audio": "audio/track.wav",
            "in": 0, "out": 60, "duration": 60
        }))
        .unwrap();

        item.media_description = Some("Track: audio/track.wav".into());
        for title in [
            "   /srv/private/story.mp4",
            r"C:\private\story.mp4",
            "Original: C:/old/file.mp4",
            "See https://auth.example.invalid/?token=private",
            "Copy of media/story.mp4",
        ] {
            item.clip.title = Some(title.into());

            assert_eq!(metadata(&item), ("story", None));
        }

        item.clip.source = "https://private.invalid/channel?key=private".into();

        item.clip.title = None;
        assert_eq!(metadata(&item), ("Programme", None));

        item.clip.title = Some("Music / News".into());
        assert_eq!(metadata(&item), ("Music / News", None));
    }

    #[test]
    fn loop_phase_retains_submillisecond_durations_after_a_day() {
        let schedule = serde_json::from_value(serde_json::json!({
            "date": "2026-03-28",
            "program": [
                {"source": "One.mp4", "in": 0, "out": 6.0004, "duration": 6.0004},
                {"source": "Two.mp4", "in": 0, "out": 5, "duration": 5}
            ]
        }))
        .unwrap();
        let mut key = key(1, 0);
        key.infinite = true;
        let start = day_start(&key, key.from).unwrap();
        let mut xml = String::new();

        append_window(&mut xml, "test", &key, schedule, start, start + 8 * NANOS).unwrap();

        // After 7,854 loops, 2.8584 seconds of the first clip have elapsed.
        assert!(
            xml.contains("stop=\"20260329000003 +0000\" channel=\"test\">\n<title>One</title>"),
            "{xml}"
        );
        assert!(xml.contains("start=\"20260329000003 +0000\" stop=\"20260329000008 +0000\""));
    }

    #[tokio::test]
    async fn a_cache_hit_does_not_wait_for_an_unrelated_render() {
        let cache = Cache::default();

        cache
            .get(key(1, 0), async |_| Ok("cached".into()))
            .await
            .unwrap();

        let started = tokio::sync::Notify::new();
        let release = tokio::sync::Notify::new();
        let slow = cache.get(key(2, 0), async |_| {
            started.notify_one();
            release.notified().await;

            Ok("slow".into())
        });
        let hit = async {
            started.notified().await;

            let feed = cache
                .get(key(1, 0), async |_| panic!("unexpected cache miss"))
                .await
                .unwrap();

            assert_eq!(feed.body, "cached");
            release.notify_one();
        };

        tokio::time::timeout(Duration::from_secs(2), async {
            let (result, ()) = tokio::join!(slow, hit);

            result.unwrap();
        })
        .await
        .unwrap();
    }

    #[test]
    fn loop_phase_continues_across_broadcast_days() {
        let schedule = serde_json::from_value(serde_json::json!({
            "date": "2026-03-28",
            "program": [
                {"source": "One.mp4", "in": 0, "out": 6, "duration": 6},
                {"source": "Two.mp4", "in": 1, "out": 6, "duration": 6}
            ]
        }))
        .unwrap();
        let mut key = key(1, 0);
        key.infinite = true;
        key.day_start = 3600_f64.to_bits();
        let start = day_start(&key, key.from).unwrap();
        let mut xml = String::new();
        append_window(&mut xml, "test", &key, schedule, start, start + 10 * NANOS).unwrap();
        assert!(xml.starts_with("<programme start=\"20260329010000 +0000\" stop=\"20260329010005 +0000\" channel=\"test\">\n<title>Two</title>"), "{xml}");
        assert!(xml.contains("start=\"20260329010005 +0000\" stop=\"20260329010010 +0000\""));
    }
}
