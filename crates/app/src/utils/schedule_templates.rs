use std::{collections::HashSet, path::Path};

use jiff::{
    ToSpan,
    civil::{Date, Time},
    tz::AmbiguousOffset,
};
use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    db::{
        handles::{
            airings, media_catalog,
            playlists::{ProgramBlock, ScheduledClip, validate_date},
            schedule_templates,
        },
        models::{
            media_catalog::CatalogFilters,
            schedule_templates::{TemplateSelector, TemplateSlot},
        },
        storage::Pool,
    },
    player::utils::Media,
    utils::{config::PlayoutConfig, errors::ServiceError, time_machine::time_now},
};

#[derive(Deserialize)]
pub(crate) struct TemplatePreviewRequest {
    date: String,
    name: String,
    slots: Vec<TemplateSlot>,
    #[serde(default)]
    program: Vec<ScheduledClip>,
    #[serde(default)]
    repeat_days: u16,
}

#[derive(Serialize)]
pub(crate) struct TemplatePreview {
    program: Vec<ScheduledClip>,
    blocks: Vec<ProgramBlock>,
    notices: Vec<SlotNotice>,
}

#[derive(Serialize)]
struct SlotNotice {
    slot: String,
    code: NoticeCode,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum NoticeCode {
    LocalTime,
    Overlap,
    NoMedia,
    OutsideDay,
    ShortSlot,
}

fn seconds(time: Time) -> f64 {
    f64::from(time.hour()) * 3600.0
        + f64::from(time.minute()) * 60.0
        + f64::from(time.second())
        + f64::from(time.subsec_nanosecond()) / 1e9
}

fn fixed_offset(
    config: &PlayoutConfig,
    broadcast_date: Date,
    start: f64,
    time: Time,
) -> Result<Option<f64>, ServiceError> {
    let second = seconds(time);
    let date = if second < start {
        broadcast_date.tomorrow()?
    } else {
        broadcast_date
    };
    let now = time_now(&config.channel.timezone);
    let local = now
        .time_zone()
        .to_ambiguous_zoned_datetime(date.to_datetime(time));

    Ok(match local.offset() {
        AmbiguousOffset::Unambiguous { .. } => Some((second - start).rem_euclid(86400.0)),
        AmbiguousOffset::Gap { .. } | AmbiguousOffset::Fold { .. } => None,
    })
}

fn append_clip(
    program: &mut Vec<ScheduledClip>,
    media_file_id: Option<i64>,
    clip: Media,
    block_id: Option<String>,
) {
    program.push(ScheduledClip {
        item_id: Some(Uuid::new_v4().to_string()),
        block_id,
        media_file_id,
        audio_file_id: None,
        media_archive_id: None,
        audio_archive_id: None,
        media_name: None,
        media_description: None,
        warnings: Vec::new(),
        clip,
    });
}

pub(crate) async fn recent_media(
    pool: &Pool,
    config: &PlayoutConfig,
    date: Date,
    days: u16,
) -> Result<airings::RecentMedia, ServiceError> {
    if days == 0 {
        return Ok(airings::RecentMedia::default());
    }

    let start = date.checked_sub(i32::from(days).days())?;
    let today = crate::utils::playlist::infinite_broadcast_date(config).parse()?;

    Ok(airings::recent_media(pool, config.general.channel_id, start, today, date).await?)
}

pub(crate) async fn preview(
    pool: &Pool,
    config: &PlayoutConfig,
    request: TemplatePreviewRequest,
) -> Result<TemplatePreview, ServiceError> {
    validate_date(&request.date)?;
    schedule_templates::validate(&request.name, &request.slots)?;

    let date: Date = request.date.parse()?;
    let weekday = date.weekday().to_monday_one_offset();
    let start = config
        .playlist
        .start_sec
        .ok_or_else(|| ServiceError::Conflict("Broadcast start is unavailable".into()))?;
    let length = config
        .playlist
        .length_sec
        .ok_or_else(|| ServiceError::Conflict("Broadcast length is unavailable".into()))?;
    let mut cursor = 0.0;
    let recent = recent_media(pool, config, date, request.repeat_days).await?;
    let mut used_ids: HashSet<_> = recent.ids.into_iter().collect();
    let mut used_paths = HashSet::new();
    let mut result = TemplatePreview {
        program: Vec::new(),
        blocks: Vec::new(),
        notices: Vec::new(),
    };

    for item in &request.program {
        let span = item.clip.out - item.clip.seek;
        if !span.is_finite() || span < 0.0 {
            return Err(ServiceError::BadRequest(
                "The draft contains an invalid clip range".into(),
            ));
        }
        cursor += span;
        used_ids.extend(item.media_file_id);
        let source = Path::new(&item.clip.source);
        used_paths.insert(
            source
                .strip_prefix(&config.storage.path)
                .unwrap_or(source)
                .to_path_buf(),
        );
    }

    for slot in request
        .slots
        .into_iter()
        .filter(|slot| slot.weekday == weekday)
    {
        let begin = if let Some(time) = slot.fixed_start {
            let Some(offset) = fixed_offset(config, date, start, time)? else {
                result.notices.push(SlotNotice {
                    slot: slot.title,
                    code: NoticeCode::LocalTime,
                });
                continue;
            };
            offset
        } else {
            cursor
        };
        if begin + 0.001 < cursor {
            result.notices.push(SlotNotice {
                slot: slot.title,
                code: NoticeCode::Overlap,
            });
            continue;
        }
        if begin >= length {
            result.notices.push(SlotNotice {
                slot: slot.title,
                code: NoticeCode::OutsideDay,
            });
            continue;
        }

        let budget = (f64::from(slot.minutes) * 60.0).min(length - begin);
        let series = matches!(slot.selector, TemplateSelector::Series { .. });
        let (search, filters) = slot_filters(&slot.selector);
        let previous = filters.series_id.and_then(|id| recent.latest.get(&id));
        let mut files = Vec::new();
        let mut offset = 0;
        loop {
            let (page, total) = media_catalog::list_files(
                pool,
                config.general.channel_id,
                search,
                &filters,
                offset,
                500,
            )
            .await?;
            offset += page.len() as i64;
            if page.is_empty() {
                break;
            }
            files.extend(page);
            if offset >= total {
                break;
            }
        }

        let path_for = |file: &crate::db::models::media_catalog::MediaFileSummary| {
            Path::new(if file.folder == "." { "" } else { &file.folder }).join(&file.filename)
        };
        let mut episodes: HashSet<_> = if series {
            files
                .iter()
                .filter(|file| used_ids.contains(&file.id) || used_paths.contains(&path_for(file)))
                .filter_map(|file| Some((file.season, file.episode?)))
                .collect()
        } else {
            HashSet::new()
        };
        let latest = if series {
            files.iter().rposition(|file| {
                file.episode.is_some_and(|episode| {
                    episodes.contains(&(file.season, episode))
                        || previous.is_some_and(|last| {
                            let candidate = airings::Episode {
                                season: file.season,
                                episode,
                            };
                            candidate.key() <= last.key()
                        })
                })
            })
        } else {
            if slot.shuffle {
                files.shuffle(&mut rand::rng());
            }
            None
        };
        let block_id = Uuid::new_v4().to_string();
        let mut used = 0.0;
        for file in files.into_iter().skip(latest.map_or(0, |index| index + 1)) {
            let path = path_for(&file);
            let episode = file.episode.map(|episode| (file.season, episode));
            if used_ids.contains(&file.id)
                || used_paths.contains(&path)
                || (series && episode.is_none_or(|key| episodes.contains(&key)))
            {
                continue;
            }

            let duration = file.duration_ms.unwrap_or_default() as f64 / 1000.0;
            if duration <= 0.0 || file.missing_since.is_some() || file.validation_status != "valid"
            {
                continue;
            }

            if duration > budget - used + 0.001 {
                if series {
                    break;
                }
                continue;
            }
            if used == 0.0 && begin > cursor + 0.001 {
                let gap = begin - cursor;
                append_clip(
                    &mut result.program,
                    None,
                    Media {
                        duration: gap,
                        out: gap,
                        ..Default::default()
                    },
                    None,
                );
            }

            episodes.extend(episode);
            used_ids.insert(file.id);
            used_paths.insert(path.clone());
            append_clip(
                &mut result.program,
                Some(file.id),
                Media {
                    source: path.to_string_lossy().into_owned(),
                    title: Some(file.name),
                    out: duration,
                    duration,
                    ..Default::default()
                },
                Some(block_id.clone()),
            );
            used += duration;
        }

        if used > 0.0 {
            result.blocks.push(ProgramBlock {
                id: block_id,
                title: slot.title.clone(),
            });
            cursor = begin + used;
            if used + 1.0 < budget {
                result.notices.push(SlotNotice {
                    slot: slot.title,
                    code: NoticeCode::ShortSlot,
                });
            }
        } else {
            result.notices.push(SlotNotice {
                slot: slot.title,
                code: NoticeCode::NoMedia,
            });
        }
    }

    Ok(result)
}

fn slot_filters(selector: &TemplateSelector) -> (&str, CatalogFilters) {
    let mut filters = CatalogFilters {
        available: Some(true),
        validation_status: Some("valid".into()),
        min_duration_ms: Some(1),
        ..Default::default()
    };
    let search = match selector {
        TemplateSelector::Series { id } => {
            filters.series_id = Some(*id);
            filters.available = None;
            filters.validation_status = None;
            filters.min_duration_ms = None;
            filters.episode_order = true;
            ""
        }
        TemplateSelector::Category { id } => {
            filters.category_id = Some(*id);
            ""
        }
        TemplateSelector::Folder { path } => {
            filters.folder = Some(path.clone());
            ""
        }
        TemplateSelector::Search { query } => query.trim(),
    };

    (search, filters)
}
