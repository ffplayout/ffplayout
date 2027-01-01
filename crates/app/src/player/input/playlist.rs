use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use jiff::{SignedDuration, civil::Date};
use log::*;

use crate::{
    db::handles,
    player::{
        controller::ChannelManager,
        utils::{
            JsonPlaylist, Media, get_date, get_delta, is_close, is_image_source, is_live_source,
            is_remote,
            json_serializer::{read_json, set_defaults},
            modified_time, probe_media, time_in_seconds, utc_offset_change,
        },
    },
    utils::{
        config::PlayoutConfig,
        playlist::{
            archived_infinite_playlist, infinite_broadcast_date, infinite_loop_start,
            stored_playlist,
        },
        time_machine::time_now,
    },
};

const NEXT_START_THRESHOLD: f64 = 1.5;
const IS_CLOSE_THRESHOLD: f64 = 2.0;
const CLIP_DURATION_ADJUSTMENT_THRESHOLD: f64 = 0.5;
const DAY_END_ADJUSTMENT_LIMIT: f64 = 5.0;
const INFINITE_ARCHIVE_SCAN_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, PartialEq)]
enum LastClipEnd {
    Adjust { scheduled_duration: f64, out: f64 },
    TooShort { missing_duration: f64 },
    Unchanged,
}

fn placeholder_duration(requested: f64, natural: f64) -> f64 {
    let requested = requested
        .is_finite()
        .then_some(requested)
        .filter(|d| *d > 0.0);
    let natural = natural.is_finite().then_some(natural).filter(|d| *d > 0.0);

    match (requested, natural) {
        (Some(requested), Some(natural)) => requested.min(natural),
        (Some(requested), None) => requested,
        (None, Some(natural)) => natural,
        (None, None) => 0.0,
    }
}

fn last_clip_end(node: &Media, total_delta: f64) -> LastClipEnd {
    let scheduled_duration = node.out - node.seek;
    let available_duration = node.duration - node.seek;
    let extends_past_playlist_end = node.duration > total_delta || node.out > total_delta;
    let can_fill_remaining_time =
        available_duration >= total_delta || scheduled_duration >= total_delta;
    let differs_significantly =
        (scheduled_duration - total_delta).abs() > CLIP_DURATION_ADJUSTMENT_THRESHOLD;
    let missing_duration = total_delta - scheduled_duration;
    let can_extend = missing_duration > 0.0
        && missing_duration <= DAY_END_ADJUSTMENT_LIMIT
        && available_duration >= total_delta;

    if can_extend
        || (total_delta > 1.0
            && extends_past_playlist_end
            && can_fill_remaining_time
            && differs_significantly
            && scheduled_duration > total_delta)
    {
        return LastClipEnd::Adjust {
            scheduled_duration,
            out: if node.seek > 0.0 {
                node.seek + total_delta
            } else {
                total_delta
            },
        };
    }

    if total_delta > scheduled_duration {
        return LastClipEnd::TooShort {
            missing_duration: total_delta - scheduled_duration,
        };
    }

    LastClipEnd::Unchanged
}

/// Struct for current playlist.
///
/// Here we prepare the init clip and build a iterator where we pull our clips.
#[derive(Debug)]
pub struct CurrentProgram {
    channel_id: i32,
    config: PlayoutConfig,
    manager: ChannelManager,
    date: String,
    start_sec: f64,
    length_sec: f64,
    json_playlist: JsonPlaylist,
    current_node: Media,
    is_alive: Arc<AtomicBool>,
    last_json_path: Option<String>,
    last_node_ad: bool,
    end_padding: bool,
    infinite_archive_scan: Option<(String, Instant)>,
    database_playlist_loaded: bool,
}

/// Prepare a playlist iterator.
impl CurrentProgram {
    pub async fn new(manager: ChannelManager) -> Self {
        let config = manager.config.read().await.clone();

        Self::with_config(manager, config).await
    }

    pub(crate) async fn with_config(manager: ChannelManager, config: PlayoutConfig) -> Self {
        let is_alive = manager.is_alive.clone();
        let date = if config.playlist.infinit {
            infinite_broadcast_date(&config)
        } else {
            get_date(
                true,
                config.playlist.start_sec.unwrap(),
                true,
                &config.channel.timezone,
            )
        };

        Self {
            channel_id: config.general.channel_id,
            config: config.clone(),
            manager,
            date: date.clone(),
            start_sec: config.playlist.start_sec.unwrap(),
            length_sec: config.playlist.length_sec.unwrap(),
            json_playlist: JsonPlaylist::new(date, config.playlist.start_sec.unwrap()),
            current_node: Media::default(),
            is_alive,
            last_json_path: None,
            last_node_ad: false,
            end_padding: false,
            infinite_archive_scan: None,
            database_playlist_loaded: false,
        }
    }

    // Check if there is no current playlist or file got updated,
    // and when is so load/reload it.
    async fn load_or_update_playlist(&mut self) {
        if self.config.playlist.database {
            self.reload_database_playlist().await;
            return;
        }

        let mut get_current = false;
        let mut reload = false;
        let mut source = self.json_playlist.path.clone();

        let infinite_directory =
            self.config.playlist.infinit && self.config.channel.playlists.is_dir();
        if infinite_directory {
            let today = infinite_broadcast_date(&self.config);
            let first_lookup = self.infinite_archive_scan.is_none();
            let today_path = stored_playlist(&self.config, &today).await;
            let scan_due = self
                .infinite_archive_scan
                .as_ref()
                .is_none_or(|(date, last)| {
                    *date != today || last.elapsed() >= INFINITE_ARCHIVE_SCAN_INTERVAL
                });
            let selected = if let Some(path) = today_path {
                self.infinite_archive_scan = Some((today.clone(), Instant::now()));
                Some((today.clone(), path))
            } else if scan_due
                || (source.is_some() && stored_playlist(&self.config, &self.date).await.is_none())
            {
                let candidate = archived_infinite_playlist(&self.config, &today).await;
                self.infinite_archive_scan = Some((today.clone(), Instant::now()));
                candidate
            } else {
                source.as_ref().map(|path| (self.date.clone(), path.into()))
            };
            let (date, path) = selected.map_or((today, None), |(date, path)| {
                (date, Some(path.to_string_lossy().into_owned()))
            });

            if first_lookup || path != source || self.date != date {
                self.date = date;
                source = path;
                get_current = true;
            }
        }

        if !get_current && let Some(path) = &source {
            if (Path::new(path).is_file() || is_remote(path))
                && self.json_playlist.modified != modified_time(path).await
            {
                info!(channel = self.channel_id; "Reload playlist <span class=\"log-addr\">{path}</span>");
                self.manager.list_init.store(true, Ordering::SeqCst);
                get_current = true;
                reload = true;
            }
        } else if !infinite_directory && source.is_none() {
            get_current = true;
        }

        if get_current {
            let date = if self.config.playlist.infinit
                && !infinite_directory
                && !is_remote(&self.config.channel.playlists.to_string_lossy())
            {
                infinite_broadcast_date(&self.config)
            } else {
                self.date.clone()
            };

            self.json_playlist = if infinite_directory && source.is_none() {
                JsonPlaylist::new(date, self.start_sec)
            } else {
                read_json(
                    &self.manager,
                    &mut self.config,
                    self.manager.current_list.clone(),
                    source,
                    self.is_alive.clone(),
                    date,
                )
                .await
            };

            if self.config.playlist.infinit {
                self.manager.list_init.store(true, Ordering::SeqCst);
            }

            if !reload && let Some(file) = &self.json_playlist.path {
                info!(channel = self.channel_id; "Read playlist: <span class=\"log-addr\">{file}</span>");
            }

            if !reload || self.config.playlist.infinit {
                let new_date = self.json_playlist.date.clone();

                let last_date_mismatch = {
                    let channel = self.manager.channel.lock().await;
                    channel.last_date.as_ref() != Some(&new_date)
                };

                if last_date_mismatch {
                    self.set_status(&Some(new_date.clone()), 0.0).await;
                }

                self.manager.current_date.lock().await.clone_from(&new_date);
            }

            self.manager
                .current_list
                .lock()
                .await
                .clone_from(&self.json_playlist.program);

            if self.json_playlist.path.is_none() {
                trace!("missing playlist");

                self.current_node = Media::default();
                self.manager.list_init.store(true, Ordering::SeqCst);
                self.manager.current_index.store(0, Ordering::SeqCst);
            }
        }
    }

    async fn reload_database_playlist(&mut self) {
        use crate::db::handles::playlists;

        let channel = self.channel_id;
        let date = if self.config.playlist.infinit {
            let today = infinite_broadcast_date(&self.config);
            match playlists::active_date(&self.manager.db_pool, channel, &today).await {
                Ok(date) => date.unwrap_or(today),
                Err(error) => {
                    error!(channel = channel; "Could not find active database playlist: {error}");
                    return;
                }
            }
        } else {
            self.date.clone()
        };

        let revision = match playlists::revision(&self.manager.db_pool, channel, &date).await {
            Ok(revision) => revision,
            Err(error) => {
                error!(channel = channel; "Could not check database playlist revision: {error}");
                return;
            }
        };
        if self.database_playlist_loaded
            && self.json_playlist.modified == revision
            && self.json_playlist.date == date
        {
            return;
        }

        let schedule = match playlists::load(&self.manager.db_pool, channel, &date).await {
            Ok(schedule) => schedule,
            Err(error) => {
                error!(channel = channel; "Could not reload database playlist for {date}: {error}");
                return;
            }
        };
        self.date = date;
        self.json_playlist =
            if let Some(schedule) = schedule.filter(|schedule| !schedule.program.is_empty()) {
                crate::player::utils::json_serializer::prepare_database_playlist(
                    &self.manager,
                    &self.config,
                    self.manager.current_list.clone(),
                    self.is_alive.clone(),
                    schedule,
                )
                .await
            } else {
                JsonPlaylist::new(self.date.clone(), self.start_sec)
            };
        self.database_playlist_loaded = true;
        self.manager.list_init.store(true, Ordering::SeqCst);
        if self.json_playlist.path.is_none() {
            self.current_node = Media::default();
            self.manager.current_index.store(0, Ordering::SeqCst);
        }
        let date = self.json_playlist.date.clone();
        let changed_date = self.manager.channel.lock().await.last_date.as_ref() != Some(&date);
        if changed_date {
            self.set_status(&Some(date.clone()), 0.0).await;
        }

        self.manager.current_date.lock().await.clone_from(&date);
        self.manager
            .current_list
            .lock()
            .await
            .clone_from(&self.json_playlist.program);
    }

    // Check if day is past and it is time for a new playlist.
    async fn check_for_playlist(&mut self, seek: bool) -> Option<Media> {
        if self.config.playlist.infinit {
            self.load_or_update_playlist().await;
            return None;
        }

        let captured = Instant::now();
        let now = time_in_seconds(&self.config.channel.timezone);
        let (delta, total_delta) = get_delta(&self.config, &now);
        let mut duration = self.current_node.out;
        let node_index = self.current_node.index.unwrap_or_default();
        let mut next_start = self.current_node.begin.unwrap_or_default() - self.start_sec + delta;
        let last_index = self
            .manager
            .current_list
            .lock()
            .await
            .len()
            .saturating_sub(1);

        if node_index > 0 && node_index == last_index {
            if self.current_node.duration >= self.current_node.out {
                duration = self.current_node.duration;
            }

            next_start += NEXT_START_THRESHOLD;
        }

        next_start += duration;

        trace!(
            "delta: {delta} | total_delta: {total_delta}, index: {node_index}, last index: {last_index}, init: {} \n        next_start: {next_start} | length_sec: {} | source {}",
            self.manager.list_init.load(Ordering::SeqCst),
            self.length_sec,
            self.current_node.source
        );

        // Check if we over the target length or we are close to it, if so we load the next playlist.
        if !self.config.playlist.infinit
            && (self.end_padding
                || next_start >= self.length_sec
                || is_close(total_delta, 0.0, IS_CLOSE_THRESHOLD)
                || is_close(total_delta, self.length_sec, IS_CLOSE_THRESHOLD)
                || self.date != self.json_playlist.date)
        {
            let mut date = get_date(seek, self.start_sec, true, &self.config.channel.timezone);
            let index = self.manager.current_index.load(Ordering::SeqCst);

            if !seek
                && self.start_sec == 0.0
                && 86_400.0 - now <= DAY_END_ADJUSTMENT_LIMIT
                && date == self.json_playlist.date
                && let Ok(today) = date.parse::<Date>()
                && let Ok(tomorrow) = today.tomorrow()
            {
                // A fill can be queued before the legacy midnight date window.
                date = tomorrow.to_string();
            }

            if !seek
                && index > 0
                && self.json_playlist.path.is_some()
                && date == self.json_playlist.date
                && is_close(total_delta, self.length_sec, IS_CLOSE_THRESHOLD)
            {
                // A short first clip can finish inside the rollover tolerance.
                self.load_or_update_playlist().await;
                return None;
            }

            if !seek
                && !self.end_padding
                && self.json_playlist.path.is_some()
                && total_delta > 0.0
                && !self.is_past_broadcast_day()
                && self
                    .manager
                    .current_list
                    .lock()
                    .await
                    .iter()
                    .skip(index)
                    .all(|node| node.skip)
            {
                if total_delta > DAY_END_ADJUSTMENT_LIMIT {
                    // Let the normal end-of-list path select configured filler.
                    return None;
                }

                if date > self.json_playlist.date {
                    return Some(self.end_padding(now, total_delta, captured));
                }
            }

            trace!("get next day");
            self.date = date;

            self.json_playlist = read_json(
                &self.manager,
                &mut self.config,
                self.manager.current_list.clone(),
                None,
                self.is_alive.clone(),
                self.date.clone(),
            )
            .await;

            self.database_playlist_loaded = self.config.playlist.database;

            if let Some(file) = &self.json_playlist.path {
                info!(channel = self.channel_id; "Read next playlist: <span class=\"log-addr\">{file}</span>");
            }

            self.manager.list_init.store(false, Ordering::SeqCst);
            self.set_status(&Some(self.json_playlist.date.clone()), 0.0)
                .await;

            self.manager
                .current_list
                .lock()
                .await
                .clone_from(&self.json_playlist.program);
            self.manager.current_index.store(0, Ordering::SeqCst);
            self.end_padding = false;
        } else {
            if is_close(next_start, self.length_sec, IS_CLOSE_THRESHOLD) {
                self.date = get_date(seek, self.start_sec, true, &self.config.channel.timezone);
            }

            self.load_or_update_playlist().await;
        }

        None
    }

    fn end_padding(&mut self, now: f64, remaining: f64, captured: Instant) -> Media {
        // Keep the last media slot for the existing rollover check. The output
        // can queue the padding before the broadcast deadline elapses.
        self.end_padding = true;
        self.manager.list_init.store(false, Ordering::SeqCst);

        Media {
            index: Some(self.manager.current_index.load(Ordering::SeqCst)),
            begin: Some(now),
            duration: remaining,
            out: remaining,
            is_placeholder: true,
            fallback_deadline: Some(captured + Duration::from_secs_f64(remaining)),
            ..Media::default()
        }
    }

    async fn set_status(&mut self, date: &Option<String>, mut shift: f64) {
        {
            let mut channel = self.manager.channel.lock().await;

            if channel.last_date != *date && channel.time_shift != 0.0 {
                shift = 0.0;
                info!(channel = self.channel_id; "Reset playout status");
            }

            if let Some(d) = date {
                self.manager.current_date.lock().await.clone_from(d);
                channel.last_date.clone_from(date);
            }

            channel.time_shift = shift;
        }

        if let Err(e) =
            handles::update_stat(&self.manager.db_pool, self.channel_id, date, shift).await
        {
            error!(channel = self.channel_id; "Unable to write status: {e}");
        };
    }

    // Check if last and/or next clip is a advertisement.
    async fn last_next_ad(&mut self, node: &mut Media) {
        let index = self.manager.current_index.load(Ordering::SeqCst);
        let list = self.manager.current_list.lock().await;
        if list
            .iter()
            .skip(index.saturating_add(1))
            .find(|item| !item.skip)
            .is_some_and(|item| item.ad)
        {
            node.next_ad = true;
        }

        if index < list.len()
            && list
                .iter()
                .take(index)
                .rev()
                .find(|item| !item.skip)
                .is_some_and(|item| item.ad)
        {
            node.last_ad = true;
        }
    }

    // Get current time and when we are before start time,
    // we add full seconds of a day to it.
    fn get_current_time(&self) -> f64 {
        let mut time_sec = time_in_seconds(&self.config.channel.timezone);

        if time_sec < self.start_sec {
            time_sec += 86400.0; // self.config.playlist.length_sec.unwrap();
        }

        time_sec
    }

    // On init or reload we need to seek for the current clip.
    async fn get_current_clip(&mut self) {
        if self.config.playlist.infinit {
            let length = self.json_playlist.length.unwrap_or_default();
            if length.is_finite() && length > 0.0 {
                let now = time_now(&self.config.channel.timezone);
                let phase = infinite_loop_start(&self.config, &self.json_playlist.date)
                    .map(|start| now.timestamp().duration_since(start).as_secs_f64())
                    .unwrap_or_else(|| self.get_current_time() - self.start_sec)
                    .max(0.0)
                    .rem_euclid(length);

                self.set_loop_begin(self.get_current_time() - phase).await;
            }
        }

        let mut time_sec = self.get_current_time();

        let time_shift = if self.config.playlist.infinit {
            0.0
        } else {
            self.manager.channel.lock().await.time_shift
        };

        if time_shift != 0.0 {
            info!(

                channel = self.channel_id;
                "Shift playlist start for <span class=\"log-number\">{time_shift:.3}</span> seconds"
            );
            time_sec += time_shift;
        }

        let playlist = self.manager.current_list.lock().await;

        for (i, item) in playlist.iter().enumerate() {
            if item.skip {
                continue;
            }

            let start = item
                .begin
                .unwrap_or(self.config.playlist.start_sec.unwrap_or_default());

            let end = start + item.out - item.seek;

            if end > time_sec {
                self.manager.list_init.store(false, Ordering::SeqCst);
                self.manager.current_index.store(i, Ordering::SeqCst);
                break;
            }
        }
    }

    // Prepare init clip.
    async fn init_clip(&mut self) -> bool {
        trace!("init_clip");
        self.get_current_clip().await;
        let mut is_filler = false;

        if !self.manager.list_init.load(Ordering::SeqCst) {
            let time_sec = self.get_current_time();
            let index = self.manager.current_index.load(Ordering::SeqCst);
            let nodes = self.manager.current_list.lock().await;
            let last_index = nodes.len() - 1;

            // de-instance node to preserve original values in list
            let mut node_clone = nodes[index].clone();

            // Important! When no manual drop is happen here, lock is still active in handle_list_init
            drop(nodes);

            trace!("Clip from init: {}", node_clone.source);

            let shift = if self.config.playlist.infinit {
                0.0
            } else {
                self.manager.channel.lock().await.time_shift
            };
            let elapsed = time_sec - (node_clone.begin.unwrap() - shift);
            apply_init_seek(&mut node_clone, elapsed);

            self.last_next_ad(&mut node_clone).await;

            self.manager.current_index.fetch_add(1, Ordering::SeqCst);

            self.handle_list_init(node_clone, last_index).await;

            if self
                .current_node
                .source
                .contains(self.config.channel.storage.to_string_lossy().as_ref())
            {
                is_filler = true;
            }
        }

        is_filler
    }

    async fn fill_end(&mut self, total_delta: f64) {
        // Fill end from playlist
        let index = self.manager.current_index.load(Ordering::SeqCst);
        let mut media = Media::new(index, "", false).await;
        media.begin = Some(time_in_seconds(&self.config.channel.timezone));
        media.duration = total_delta;
        media.out = total_delta;

        self.last_next_ad(&mut media).await;
        self.gen_source(media, 0).await;

        self.manager
            .current_list
            .lock()
            .await
            .push(self.current_node.clone());

        self.current_node.last_ad = self.last_node_ad;

        self.manager.current_index.fetch_add(1, Ordering::SeqCst);
    }

    async fn set_loop_begin(&mut self, begin: f64) {
        self.json_playlist.start_sec = Some(begin);
        set_defaults(&self.config, &mut self.json_playlist);
        self.manager
            .current_list
            .lock()
            .await
            .clone_from(&self.json_playlist.program);
    }

    /// Handle init clip, but this clip can be the last one in playlist,
    /// this we have to figure out and calculate the right length.
    async fn handle_list_init(&mut self, mut node: Media, last_index: usize) {
        debug!(channel = self.channel_id; "Playlist init");
        let (_, total_delta) = get_delta(&self.config, &node.begin.unwrap());

        if !self.config.playlist.infinit && node.out - node.seek > total_delta {
            node.out = total_delta + node.seek;
        }

        self.gen_source(node, last_index).await;
    }

    fn is_past_broadcast_day(&self) -> bool {
        let current_day = get_date(true, self.start_sec, false, &self.config.channel.timezone);

        self.json_playlist.date < current_day
    }

    /// Trim the last clip or extend it by at most five seconds using available
    /// source material, avoiding a separate filler for a small day-end gap.
    async fn handle_list_end(&mut self, mut node: Media, total_delta: f64, last_index: usize) {
        debug!(channel = self.channel_id; "Handle last clip from day");

        match last_clip_end(&node, total_delta) {
            LastClipEnd::Adjust {
                scheduled_duration,
                out,
            } => {
                info!(channel = self.channel_id; "Adjust clip duration from <span class=\"log-number\">{scheduled_duration:.2}</span> to <span class=\"log-number\">{total_delta:.2}</span>");
                node.out = out;
            }
            // After rollover, total_delta counts down to the end of the new
            // day. It cannot describe a shortfall in the outgoing playlist.
            LastClipEnd::TooShort { missing_duration } if !self.is_past_broadcast_day() => {
                warn!(channel = self.channel_id; "Playlist is not long enough: <span class=\"log-number\">{missing_duration:.2}</span> seconds needed");
            }
            LastClipEnd::TooShort { .. } | LastClipEnd::Unchanged => {}
        }

        node.skip = false;

        self.gen_source(node, last_index).await;
    }

    /// Prepare input clip:
    ///
    /// - check begin and length from clip
    /// - return clip only if we are in 24 hours time range
    async fn timed_source(&mut self, mut node: Media, last: bool, last_index: usize) {
        let time_shift = self.manager.channel.lock().await.time_shift;
        let current_date = self.manager.current_date.lock().await.clone();
        let last_date = self.manager.channel.lock().await.last_date.clone();
        let (delta, total_delta) = get_delta(&self.config, &node.begin.unwrap());
        let mut shifted_delta = delta;
        let mut shifted_msg = String::new();

        trace!(
            "Node - begin: {} | source: {}",
            node.begin.unwrap(),
            node.source
        );
        trace!(
            "timed source is last: {last} | current_date: {current_date} | last_date: {last_date:?} | time_shift: {time_shift}"
        );

        if self.config.playlist.length.contains(':') {
            if Some(current_date.clone()) == last_date && time_shift != 0.0 {
                shifted_delta = delta - time_shift;
                shifted_msg = format!("shifted: <span class=\"log-number\">{delta:.3}</span>");
            }

            debug!(channel = self.channel_id; "Delta: <span class=\"log-number\">{shifted_delta:.3}</span> {shifted_msg}");

            if self.config.general.stop_threshold > 0.0
                && shifted_delta.abs() > self.config.general.stop_threshold
            {
                // Handle summer/winter time changes: the wall clock of the
                // channel timezone jumped within the last broadcast day, and
                // the playout is off by exactly that amount.
                let clock_change = utc_offset_change(
                    &time_now(&self.config.channel.timezone),
                    SignedDuration::from_hours(24),
                )
                .abs();

                if clock_change > 0.0
                    && is_close(
                        shifted_delta.abs(),
                        clock_change,
                        self.config.general.stop_threshold,
                    )
                {
                    warn!(
                        channel = self.channel_id;
                        "A time change seemed to have occurred, apply time shift: <span class=\"log-number\">{shifted_delta:.3}</span> seconds."
                    );

                    self.set_status(&None, time_shift + shifted_delta).await;
                } else if self.manager.is_alive.load(Ordering::SeqCst) {
                    error!(channel = self.channel_id; "Clip begin out of sync for <span class=\"log-number\">{delta:.3}</span> seconds.");

                    self.set_status(&Some(current_date), 0.0).await;
                    self.manager.list_init.store(true, Ordering::SeqCst);
                    self.manager.current_index.store(0, Ordering::SeqCst);
                    node.skip = true;
                    self.current_node = node;
                    return;
                }
            }
        }

        if (total_delta > node.out - node.seek && !last)
            || node.index.unwrap() < 2
            || !self.config.playlist.length.contains(':')
            || self.config.playlist.infinit
        {
            // when we are in the 24 hour range, get the clip
            self.gen_source(node, last_index).await;

            return;
        } else if total_delta <= 0.0 {
            info!(channel = self.channel_id; "Begin is over play time, skip: {}", node.source);
        } else if total_delta < node.duration - node.seek || last {
            self.handle_list_end(node, total_delta, last_index).await;

            return;
        }

        node.skip = true;
        self.current_node = node;
    }

    /// Generate the source CMD, or when clip not exist, get a dummy.
    async fn gen_source(&mut self, mut node: Media, last_index: usize) {
        let node_index = node.index.unwrap_or_default();
        let duration = node.out - node.seek;

        // A scheduled Infinite slot may have less than a second left after a seek.
        let resumed_infinite_slot = self.config.playlist.infinit && node.graphics_elapsed > 0.0;

        if node.is_short_slot() && !resumed_infinite_slot {
            warn!(
                channel = self.channel_id;
                "Skip clip that is less then one second long (<span class=\"log-number\">{duration:.3}</span>)."
            );

            // INFO:
            // This part has been changed twice, the last time in January 2024.
            // Better case is that it skips the short clip, especially when reloading a playlist,
            // it prevents the last clip from playing again for 1.2 seconds.
            // But the behavior needs to be observed for a longer time to be sure that it has no side effects.

            // duration = 1.2;

            // if node.seek > 1.0 {
            //     node.seek -= 1.2;
            // } else {
            //     node.out = 1.2;
            // }
            node.skip = true;
        }

        trace!("Clip length: {duration}, duration: {}", node.duration);

        if let Err(error) = node.resolve_input_options(&self.config.source) {
            error!(channel = self.channel_id; "Invalid input options on playlist item {}: {error}", node_index + 1);
            node.source.clear();
            node.probe = None;
        }

        if self.config.processing.stream_copy {
            self.current_node = node;

            return;
        }

        if node.probe.is_none()
            && !node.source.is_empty()
            && let Err(e) = node.add_probe(true).await
        {
            trace!("{e}");
        };

        // separate if condition, because of node.add_probe() in last condition
        if node.probe.is_none() && !is_live_source(&node.source) {
            node.input_options = Default::default();
            node.effective_input_options = Default::default();
            trace!("clip index: {node_index} | last index: {last_index}");

            if node_index < last_index && !node.source.is_empty() {
                error!(
                    channel = self.channel_id;
                    "Source not found: <span class=\"log-addr\">{}</span>", node.source
                );
            }

            self.manager.list_init.store(true, Ordering::SeqCst);

            let filler = {
                let fillers = self.manager.filler_list.lock().await;

                if self.config.storage.filler_path.is_dir() && !fillers.is_empty() {
                    let index = self
                        .manager
                        .filler_index
                        .try_update(Ordering::SeqCst, Ordering::SeqCst, |i| {
                            Some(if i + 1 >= fillers.len() { 0 } else { i + 1 })
                        })
                        .unwrap_or(0);
                    trace!("take filler: {}", fillers[index].source);
                    Some(fillers[index].clone())
                } else {
                    None
                }
            };

            if let Some(mut filler_media) = filler {
                if filler_media.probe.is_none()
                    && let Err(e) = filler_media.add_probe(false).await
                {
                    error!(channel = self.channel_id; "{e}");
                };

                node.source = filler_media.source;
                node.seek = 0.0;
                node.out = placeholder_duration(duration, filler_media.duration);
                node.duration = filler_media.duration;
                node.probe = filler_media.probe;
                node.is_placeholder = true;
            } else if self.config.storage.filler_path.is_dir() {
                // A directory is the normal configured filler location. If it
                // currently contains no usable media, generate the built-in
                // black/silence fallback instead of attempting to probe the
                // directory as if it were a media file.
                let mut dummy_duration = 60.0;

                if node.duration > 0.0 && dummy_duration > duration {
                    dummy_duration = duration;
                }

                node.seek = 0.0;
                node.out = dummy_duration;
                node.duration = dummy_duration;
            } else {
                match probe_media(&self.config.storage.filler_path).await {
                    Ok(probe) => {
                        if let Some(filler_duration) = probe.clone().format.duration {
                            // Create placeholder from config filler.
                            node.source = self
                                .config
                                .storage
                                .filler_path
                                .clone()
                                .to_string_lossy()
                                .to_string();
                            node.seek = 0.0;
                            node.out = placeholder_duration(duration, filler_duration);
                            node.duration = filler_duration;
                            node.probe = Some(probe);
                            node.is_placeholder = true;
                        } else {
                            node.source = self
                                .config
                                .storage
                                .filler_path
                                .clone()
                                .to_string_lossy()
                                .to_string();
                            node.seek = 0.0;
                            node.out = duration;
                            node.duration = duration;
                            node.probe = Some(probe);
                            node.is_placeholder = true;
                        }
                    }
                    Err(e) => {
                        error!(channel = self.channel_id; "Filler error: {e}");

                        let mut dummy_duration = 60.0;

                        if node.duration > 0.0 && dummy_duration > duration {
                            dummy_duration = duration;
                        }

                        node.seek = 0.0;
                        node.out = dummy_duration;
                        node.duration = dummy_duration;
                    }
                }
            }

            if node.source.is_empty() {
                info!(
                    channel = self.channel_id;
                    "Generate dummy with <span class=\"log-number\">{:.2}</span> seconds length.",
                    node.out
                );
            } else {
                warn!(
                    channel = self.channel_id;
                    "Generate filler with <span class=\"log-number\">{:.2}</span> seconds length!",
                    node.out
                );
            }
        }

        trace!(
            "return gen_source: {}, seek: {}, out: {}",
            node.source, node.seek, node.out,
        );

        self.current_node = node;
    }
}

/// Build the playlist iterator
impl CurrentProgram {
    pub async fn handle_playlist_init(&mut self) {
        trace!("Init playlist, from next iterator");

        let init_clip_is_filler = match self.json_playlist.path {
            Some(_) => self.init_clip().await,
            None => false,
        };

        if self.manager.list_init.load(Ordering::SeqCst) && !init_clip_is_filler {
            // On init load, playlist could be not long enough, or clips are not found
            // so we fill the gap with a dummy.
            trace!("Init clip is no filler");

            let mut current_time = time_in_seconds(&self.config.channel.timezone);
            let (_, total_delta) = get_delta(&self.config, &current_time);

            if self.start_sec > current_time {
                current_time += self.length_sec + 1.0;
            }

            let length = self.manager.current_list.lock().await.len();
            let last_index = length.saturating_sub(1);

            let mut media = Media::new(length, "", false).await;
            media.begin = Some(current_time);
            media.duration = total_delta;
            media.out = total_delta;

            self.last_next_ad(&mut media).await;
            self.gen_source(media, last_index).await;
        }
    }

    pub async fn next(&mut self) -> Option<Media> {
        self.last_json_path.clone_from(&self.json_playlist.path);
        self.last_node_ad = !self.end_padding && self.current_node.last_ad;

        if self.config.playlist.infinit {
            let target = {
                let control = self.manager.playback_control.lock().await;
                let target = self.manager.navigation_target.lock().await.take();

                // The previous clip may have finished before the engine could
                // consume the interrupt. Do not carry it into the chosen clip.
                if target.is_some() {
                    control.take_navigation();
                }

                target
            };

            if let Some(index) = target {
                let list = self.manager.current_list.lock().await;
                let target = list.get(index).cloned();
                let last_index = list.len().saturating_sub(1);
                drop(list);

                if let Some(mut node) =
                    target.filter(|node| !node.skip && node.is_infinite_slot_playable())
                {
                    self.manager.current_index.store(index, Ordering::SeqCst);
                    self.last_next_ad(&mut node).await;
                    self.gen_source(node, last_index).await;
                    self.manager.current_index.fetch_add(1, Ordering::SeqCst);

                    return Some(self.current_node.clone());
                }
            }
        }

        let list_init = self.manager.list_init.load(Ordering::SeqCst);
        let captured = Instant::now();
        let now = time_in_seconds(&self.config.channel.timezone);
        let (_, remaining) = get_delta(&self.config, &now);
        let short_tail =
            !self.config.playlist.infinit && remaining > 0.0 && remaining < IS_CLOSE_THRESHOLD;
        let new_day_already_queued = short_tail
            && self.json_playlist.path.is_some()
            && self.json_playlist.date
                > get_date(true, self.start_sec, false, &self.config.channel.timezone);

        if !new_day_already_queued {
            if short_tail && !self.end_padding {
                return Some(self.end_padding(now, remaining, captured));
            }

            if let Some(padding) = self.check_for_playlist(list_init).await {
                return Some(padding);
            }
        }

        if list_init || self.manager.list_init.load(Ordering::SeqCst) {
            self.handle_playlist_init().await;
            return Some(self.current_node.clone());
        }

        let current_index = self.manager.current_index.load(Ordering::SeqCst);

        let current_list = self.manager.current_list.lock().await;
        let length = current_list.len();

        let next = current_list
            .iter()
            .enumerate()
            .skip(current_index)
            .find(|(_, item)| !item.skip);

        if let Some((index, node)) = next {
            let mut node = node.clone();
            let is_last = index == length - 1;
            drop(current_list);

            if index != current_index {
                self.manager.current_index.store(index, Ordering::SeqCst);
            }

            self.last_next_ad(&mut node).await;
            if self.config.playlist.infinit {
                self.gen_source(node, length - 1).await;
            } else {
                self.timed_source(node, is_last, length - 1).await;
            }

            self.manager.current_index.fetch_add(1, Ordering::SeqCst);
            return Some(self.current_node.clone());
        }

        drop(current_list);

        let (_, total_delta) = get_delta(&self.config, &self.start_sec);

        if !self.config.playlist.infinit
            && self.last_json_path == self.json_playlist.path
            && total_delta.abs() > 1.0
        {
            // Playlist finished too early — fill with placeholder
            trace!("Total delta on list end: {total_delta}");
            self.fill_end(total_delta).await;
            return Some(self.current_node.clone());
        }

        // Get first clip from next playlist
        if self.config.playlist.infinit {
            self.set_loop_begin(self.get_current_time()).await;
        }

        let (first_index, mut first_node) = {
            let list = self.manager.current_list.lock().await;
            let (index, node) = list.iter().enumerate().find(|(_, item)| !item.skip)?;

            (index, node.clone())
        };

        self.manager
            .current_index
            .store(first_index, Ordering::SeqCst);
        self.last_next_ad(&mut first_node).await;
        first_node.last_ad = self.last_node_ad;

        self.gen_source(first_node, 0).await;
        self.manager
            .current_index
            .store(first_index + 1, Ordering::SeqCst);

        Some(self.current_node.clone())
    }
}

/// Sources without a seekable timeline need special handling when playout
/// starts in the middle of their scheduled slot. Still images keep their first
/// frame for the remaining slot; live transports start at their current edge.
fn apply_init_seek(node: &mut Media, elapsed: f64) {
    node.graphics_elapsed += elapsed.max(0.0);
    if is_live_source(&node.source) || is_image_source(&node.source) {
        node.out = (node.out - node.seek - elapsed).max(0.0);
        node.seek = 0.0;
    } else {
        node.seek += elapsed;
    }
}

#[cfg(test)]
mod tests {
    use super::{LastClipEnd, apply_init_seek, last_clip_end, placeholder_duration};
    use crate::player::utils::Media;

    fn media(seek: f64, out: f64, duration: f64) -> Media {
        Media {
            seek,
            out,
            duration,
            ..Media::default()
        }
    }

    #[tokio::test]
    async fn missing_external_audio_keeps_the_slot_without_playing_a_replacement() {
        use crate::{
            db::{handles::playlists, storage},
            test_support::channel_manager,
        };

        let (manager, pool) = channel_manager().await;
        let root = tempfile::tempdir().unwrap();
        {
            let mut config = manager.config.write().await;
            config.storage.path = root.path().to_owned();
            config.storage.filler_path = root.path().to_owned();
            config.playlist.database = true;
            config.playlist.start_sec = Some(21_600.0);
            config.general.skip_validation = true;
        }
        let mut current = super::CurrentProgram::new(manager).await;
        storage::raw_sql(
            "INSERT INTO media_sources (id, channel_id, path, name) VALUES (10, 1, '.', 'Root');
             INSERT INTO media_files (id, source_id, filename, name, file_hash, missing_since)
             VALUES (11, 10, 'original.mp3', 'Audio', 'hash', 1);",
        )
        .execute(&pool)
        .await
        .unwrap();
        let schedule = serde_json::from_value(serde_json::json!({
            "date": current.date,
            "program": [
                {"source": "one.mp4", "audio": "original.mp3", "audio_file_id": 11, "in": 2, "out": 10, "duration": 12},
                {"source": "two.mp4", "in": 0, "out": 10, "duration": 10}
            ]
        })).unwrap();
        playlists::save(&pool, &current.config, schedule, Default::default())
            .await
            .unwrap();
        tokio::fs::write(root.path().join("original.mp3"), b"replacement")
            .await
            .unwrap();

        let validation = crate::utils::playlist::read_database_playlist_for_validation(
            &pool,
            &current.config,
            current.date.clone(),
        )
        .await
        .unwrap();
        let clip = &validation.program[0];
        let occurrence = clip.occurrence.as_ref().unwrap();
        assert!(occurrence.missing_audio && !occurrence.missing_video);
        assert_eq!(
            clip.audio,
            root.path().join("original.mp3").to_string_lossy()
        );

        current.load_or_update_playlist().await;
        let slot = current.json_playlist.program[0].clone();
        assert!(slot.source.is_empty() && slot.audio.is_empty());
        assert_eq!(current.json_playlist.program[1].begin, Some(21_608.0));
        current.gen_source(slot, 1).await;
        assert_eq!(current.current_node.out, 8.0);
        assert!(current.current_node.source.is_empty());
        let saved = playlists::load(&pool, 1, &current.date)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.program[0].clip.audio, "original.mp3");
        assert_eq!(saved.program[0].clip.source, "one.mp4");
    }

    #[tokio::test]
    async fn database_playlist_reloads_its_revision_on_the_program_clock() {
        use crate::{db::handles::playlists, test_support::channel_manager};

        let (manager, pool) = channel_manager().await;
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("playlist.json");

        {
            let mut config = manager.config.write().await;
            config.channel.playlists = file.clone();
            config.playlist.database = true;
            config.playlist.start_sec = Some(21_600.0);
            config.general.skip_validation = true;
        }

        let mut current = super::CurrentProgram::new(manager.clone()).await;
        let date = current.date.clone();
        let disk_playlist = serde_json::json!({
            "date": date,
            "program": [{"source": "only-on-disk.mp4", "in": 0, "out": 30, "duration": 30}]
        });

        tokio::fs::write(&file, disk_playlist.to_string())
            .await
            .unwrap();
        current.load_or_update_playlist().await;

        assert!(current.json_playlist.path.is_none());
        assert!(current.json_playlist.program[0].source.is_empty());

        let create = serde_json::json!({
            "date": date,
            "program": [
                {"source": "one.mp4", "in": 0.125, "out": 10.25, "duration": 12.0},
                {"source": "two.mp4", "in": 2.0, "out": 8.0, "duration": 8.0}
            ]
        });
        let schedule = serde_json::from_value(create).unwrap();

        playlists::save(&pool, &current.config, schedule, Default::default())
            .await
            .unwrap();
        current.load_or_update_playlist().await;

        assert_eq!(current.json_playlist.program[1].begin, Some(21_610.125));
        assert!(
            current.json_playlist.program[0]
                .source
                .ends_with("/one.mp4")
        );

        let mut edited = playlists::load(&pool, 1, &date).await.unwrap().unwrap();
        edited.program[0].clip.out = 11.25;
        let revision = playlists::save(&pool, &current.config, edited, Default::default())
            .await
            .unwrap();

        current.load_or_update_playlist().await;

        assert_eq!(current.json_playlist.program[1].begin, Some(21_611.125));
        assert_eq!(
            current.json_playlist.modified.as_deref(),
            Some(revision.as_str())
        );

        playlists::delete(&pool, 1, &date, Some(&revision), Default::default())
            .await
            .unwrap();
        current.load_or_update_playlist().await;

        assert!(current.json_playlist.path.is_none());
        assert_eq!(current.manager.current_list.lock().await.len(), 1);
    }

    #[test]
    fn database_playlist_plays_future_edits_on_the_next_clip_boundary() {
        use crate::{
            db::handles::playlists, player::input::source_generator, test_support::channel_manager,
            utils::time_machine::with_mock_time,
        };

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (manager, pool) = runtime.block_on(channel_manager());
        let date = "2026-12-08";
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_sorted/DarkGray_00-00-10.mp4");
        let replacement = fixture.with_file_name("Indigo_00-00-15.mp4");
        let config = runtime.block_on(async {
            let mut config = manager.config.write().await;
            config.channel.timezone = Some(jiff::tz::TimeZone::UTC);
            config.general.skip_validation = true;
            config.playlist.database = true;
            config.playlist.start_sec = Some(36_000.0);
            config.clone()
        });
        let initial = serde_json::from_value(serde_json::json!({
            "date": date,
            "program": [
                {"source": fixture, "title": "On air", "in": 0.0, "out": 10.0, "duration": 10.0},
                {"source": fixture, "title": "Original next", "in": 0.0, "out": 10.0, "duration": 10.0}
            ]
        })).unwrap();
        runtime
            .block_on(playlists::save(&pool, &config, initial, Default::default()))
            .unwrap();

        let mut player = with_mock_time("2026-12-08T10:00:00Z", || {
            runtime.block_on(source_generator(manager.clone()))
        });
        let playing = with_mock_time("2026-12-08T10:00:00Z", || {
            runtime.block_on(player.next()).unwrap()
        });
        assert_eq!(playing.title.as_deref(), Some("On air"));

        runtime.block_on(async {
            let mut update = playlists::load(&pool, 1, date).await.unwrap().unwrap();
            let next = &mut update.program[1].clip;
            next.source = replacement.to_string_lossy().into_owned();
            next.duration = 15.0;
            next.title = Some("Edited next".into());
            next.seek = 2.0;
            next.out = 9.0;
            playlists::save(&pool, &config, update, Default::default())
                .await
                .unwrap();
        });

        let next = with_mock_time("2026-12-08T10:00:10Z", || {
            runtime.block_on(player.next()).unwrap()
        });
        assert!(next.source.ends_with("Indigo_00-00-15.mp4"));
        assert_eq!(next.title.as_deref(), Some("Edited next"));
        assert!((next.seek - 2.0).abs() < 0.1);
        assert_eq!(next.out, 9.0);
        assert!(!next.is_placeholder);
    }

    #[test]
    fn database_playlist_resumes_from_the_current_program_time_after_live() {
        use std::{path::Path, sync::atomic::Ordering};

        use crate::{
            db::handles::playlists, player::input::source_generator, test_support::channel_manager,
            utils::time_machine::with_mock_time,
        };

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (manager, pool) = runtime.block_on(channel_manager());
        let date = "2026-12-08";
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_sorted/DarkGray_00-00-10.mp4");
        let config = runtime.block_on(async {
            let mut config = manager.config.write().await;
            config.channel.timezone = Some(jiff::tz::TimeZone::UTC);
            config.general.skip_validation = true;
            config.playlist.database = true;
            config.playlist.start_sec = Some(21_600.0);
            config.clone()
        });
        let initial = serde_json::from_value(serde_json::json!({
            "date": date,
            "program": [{ "source": fixture, "in": 0.0, "out": 10.0, "duration": 10.0 }]
        }))
        .unwrap();

        runtime
            .block_on(playlists::save(&pool, &config, initial, Default::default()))
            .unwrap();

        let before_live = with_mock_time("2026-12-08T06:00:00Z", || {
            runtime.block_on(async {
                manager.list_init.store(true, Ordering::SeqCst);
                source_generator(manager.clone())
                    .await
                    .next()
                    .await
                    .unwrap()
            })
        });

        assert!(before_live.seek.abs() < 0.1, "{}", before_live.seek);
        assert!(before_live.title.is_none());

        runtime.block_on(async {
            let mut update = playlists::load(&pool, 1, date).await.unwrap().unwrap();
            let first = &mut update.program[0];
            first.clip.out = 3.0;
            let mut second = first.clone();
            second.item_id = None;
            second.clip.title = Some("Program edit during live".into());
            second.clip.seek = 1.0;
            second.clip.out = 10.0;
            update.program.push(second);
            playlists::save(&pool, &config, update, Default::default())
                .await
                .unwrap();
        });

        let after_live = with_mock_time("2026-12-08T06:00:06Z", || {
            runtime.block_on(async {
                // The LiveEnded branch creates a fresh iterator from wall time.
                manager.list_init.store(true, Ordering::SeqCst);
                source_generator(manager.clone())
                    .await
                    .next()
                    .await
                    .unwrap()
            })
        });

        assert_eq!(after_live.index, Some(1));
        assert_eq!(
            after_live.title.as_deref(),
            Some("Program edit during live")
        );
        assert!((after_live.seek - 4.0).abs() < 0.1, "{}", after_live.seek);
        assert!(!after_live.is_placeholder);
    }

    #[test]
    fn short_day_tail_is_black_silence_without_skipping_or_selecting_filler() {
        use std::sync::atomic::Ordering;

        use super::CurrentProgram;
        use crate::{test_support::channel_manager, utils::time_machine::with_mock_time};

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (manager, _pool) = runtime.block_on(channel_manager());
        for (time, start, remaining) in [
            ("2026-11-01T23:59:59.500+00:00", 0.0, 0.5),
            ("2026-11-02T07:59:58.500+00:00", 28_800.0, 1.5),
        ] {
            runtime.block_on(async {
                let mut config = manager.config.write().await;
                config.channel.timezone = Some(jiff::tz::TimeZone::UTC);
                config.playlist.start_sec = Some(start);
                config.playlist.length_sec = Some(86_400.0);
                config.playlist.infinit = false;
                *manager.current_list.lock().await = vec![Media::default(), Media::default()];
                manager.current_index.store(1, Ordering::SeqCst);
                manager.list_init.store(false, Ordering::SeqCst);
            });
            with_mock_time(time, || {
                runtime.block_on(async {
                    let mut program = CurrentProgram::new(manager.clone()).await;
                    let filler_index = manager.filler_index.load(Ordering::SeqCst);
                    let node = program.next().await.unwrap();
                    assert!(node.source.is_empty());
                    assert!(node.audio.is_empty());
                    assert!(node.probe.is_none());
                    assert!(node.is_placeholder);
                    assert!(!node.skip, "sub-second tail must reach the engine");
                    assert_eq!(node.seek, 0.0);
                    assert!((node.out - remaining).abs() < 0.1, "{}", node.out);
                    assert_eq!(node.out, node.duration);
                    assert!(program.end_padding);
                    assert!(node.fallback_deadline.is_some());
                    assert_eq!(manager.current_index.load(Ordering::SeqCst), 1);
                    assert_eq!(manager.current_list.lock().await.len(), 2);
                    assert_eq!(manager.filler_index.load(Ordering::SeqCst), filler_index);
                });
            });
        }
    }

    async fn rollover_program(
        day: &str,
        next_day: &str,
        penultimate_duration: f64,
        separator_duration: f64,
        next_clip_duration: f64,
    ) -> super::CurrentProgram {
        use std::{path::Path, sync::atomic::Ordering};

        use crate::test_support::channel_manager;

        let (manager, _) = channel_manager().await;
        let mut config = manager.config.write().await;

        config.channel.timezone = Some(jiff::tz::TimeZone::get("Europe/Berlin").unwrap());
        config.general.skip_validation = true;
        config.general.stop_threshold = 11.0;
        config.playlist.day_start = "05:59:25".into();
        config.playlist.start_sec = Some(21_565.0);
        config.playlist.length = "24:00:00".into();
        config.playlist.length_sec = Some(86_400.0);
        config.playlist.infinit = false;

        let root = config.channel.playlists.join("2026/12");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_sorted/DarkGray_00-00-10.mp4");
        let next_playlist = serde_json::json!({
            "date": next_day,
            "program": [
                {"source": fixture, "in": 0.0, "out": next_clip_duration, "duration": 10.0},
                {"source": fixture, "in": 0.0, "out": 10.0, "duration": 10.0}
            ]
        });

        drop(config);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join(format!("{next_day}.json")),
            next_playlist.to_string(),
        )
        .unwrap();

        let mut program = super::CurrentProgram::new(manager.clone()).await;
        let early_duration = 86_400.0 - penultimate_duration - separator_duration;
        let mut separator = media(0.0, separator_duration, 60.0);
        separator.source = "separator.mp4".into();
        separator.probe = Some(super::probe_media(&fixture).await.unwrap());

        program.date = day.into();
        program.json_playlist.date = day.into();
        program.json_playlist.path =
            Some(root.join(format!("{day}.json")).to_string_lossy().into());
        program.json_playlist.program = vec![
            media(0.0, early_duration, early_duration),
            media(0.0, penultimate_duration, penultimate_duration),
            separator,
        ];

        super::set_defaults(&program.config, &mut program.json_playlist);

        program.current_node = program.json_playlist.program[1].clone();
        *manager.current_list.lock().await = program.json_playlist.program.clone();
        manager.current_index.store(2, Ordering::SeqCst);
        manager.list_init.store(false, Ordering::SeqCst);

        program
    }

    #[test]
    fn rollover_after_deadline_plays_old_separator_without_warning_about_the_next_day() {
        use super::get_delta;
        use crate::utils::time_machine::with_mock_time;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut program = runtime.block_on(rollover_program(
            "2026-12-07",
            "2026-12-08",
            18.52,
            4.279,
            218.152,
        ));

        assert_eq!(program.json_playlist.length, Some(86_400.0));

        let separator = with_mock_time("2026-12-08T05:59:28.096+01:00", || {
            let last = &program.json_playlist.program[2];
            let (delta, remaining) = get_delta(&program.config, &last.begin.unwrap());
            let LastClipEnd::TooShort { missing_duration } = last_clip_end(last, remaining) else {
                panic!("expected the raw calculation to use the next day");
            };

            assert!((delta + 7.375).abs() < 0.1, "{delta}");
            assert!(
                (missing_duration - 86_392.62).abs() < 0.1,
                "{missing_duration}"
            );
            assert!(program.is_past_broadcast_day());

            runtime.block_on(program.next()).unwrap()
        });

        assert_eq!(program.json_playlist.date, "2026-12-07");
        assert!(separator.source.ends_with("separator.mp4"));
        assert!(!separator.skip);
        assert_eq!(separator.out, 4.279);

        let next = with_mock_time("2026-12-08T05:59:31.928+01:00", || {
            runtime.block_on(program.next()).unwrap()
        });

        assert_eq!(program.json_playlist.date, "2026-12-08");
        assert_eq!(next.index, Some(0));
        assert_eq!(next.out, 218.152);

        with_mock_time("2026-12-08T06:03:03.187+01:00", || {
            let second = runtime.block_on(program.next()).unwrap();
            let (delta, _) = get_delta(&program.config, &second.begin.unwrap());

            assert_eq!(second.index, Some(1));
            assert!(delta.abs() < 0.1, "{delta}");
        });
    }

    #[test]
    fn rollover_before_deadline_trims_separator_and_queues_timed_padding() {
        use crate::utils::time_machine::with_mock_time;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut program = runtime.block_on(rollover_program(
            "2026-12-05",
            "2026-12-06",
            27.32,
            12.04,
            548.2,
        ));

        let separator = with_mock_time("2026-12-06T05:59:16.180+01:00", || {
            runtime.block_on(program.next()).unwrap()
        });

        assert_eq!(program.json_playlist.date, "2026-12-05");
        assert!(separator.source.ends_with("separator.mp4"));
        assert!((separator.out - 8.82).abs() < 0.1, "{}", separator.out);

        let padding = with_mock_time("2026-12-06T05:59:24.215+01:00", || {
            runtime.block_on(program.next()).unwrap()
        });

        assert!(padding.is_placeholder);
        assert!(padding.source.is_empty());
        assert!(padding.fallback_deadline.is_some());
        assert!((padding.out - 0.785).abs() < 0.1, "{}", padding.out);

        // The producer can queue the next clip while the output is still
        // playing the gap. That must not queue a second filler.
        let first = with_mock_time("2026-12-06T05:59:24.220+01:00", || {
            runtime.block_on(program.next()).unwrap()
        });

        assert_eq!(program.json_playlist.date, "2026-12-06");
        assert_eq!(first.index, Some(0));
        assert_eq!(first.seek, 0.0);
        assert_eq!(first.out, 548.2);
        assert!(first.fallback_deadline.is_none());
    }

    #[test]
    fn scheduled_rollover_pads_the_gap_just_above_two_seconds() {
        use crate::utils::time_machine::with_mock_time;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut program = runtime.block_on(rollover_program(
            "2026-12-12",
            "2026-12-13",
            181.6,
            163.0,
            15.04,
        ));

        program.json_playlist.program[0].out -= 0.147;
        program.json_playlist.program[0].duration -= 0.147;
        program.json_playlist.program[2].duration = 163.0;
        super::set_defaults(&program.config, &mut program.json_playlist);
        runtime.block_on(async {
            *program.manager.current_list.lock().await = program.json_playlist.program.clone();
        });

        let last = with_mock_time("2026-12-13T05:56:39.959+01:00", || {
            runtime.block_on(program.next()).unwrap()
        });

        assert_eq!(last.out, 163.0);
        assert!(last.source.ends_with("separator.mp4"));

        let padding = with_mock_time("2026-12-13T05:59:22.952+01:00", || {
            runtime.block_on(program.next()).unwrap()
        });

        assert!(
            padding.is_placeholder && padding.source.is_empty() && padding.audio.is_empty(),
            "expected black and silence, got {}",
            padding.source
        );
        assert!(!padding.skip);
        assert!(padding.fallback_deadline.is_some());
        assert!((padding.out - padding.seek - 2.048).abs() < 0.025);
        assert_eq!(program.json_playlist.date, "2026-12-12");

        // The output may return before the deadline once the gap is queued.
        let first = with_mock_time("2026-12-13T05:59:23.100+01:00", || {
            runtime.block_on(program.next()).unwrap()
        });

        assert_eq!(program.json_playlist.date, "2026-12-13");
        assert_eq!(first.index, Some(0));
        assert_eq!(first.seek, 0.0);
        assert_eq!(first.out, 15.04);
        assert!(!first.is_placeholder);
        assert!(first.fallback_deadline.is_none());

        let second = with_mock_time("2026-12-13T05:59:24.100+01:00", || {
            runtime.block_on(program.next()).unwrap()
        });

        assert_eq!(program.json_playlist.date, "2026-12-13");
        assert_eq!(second.index, Some(1));
        assert!(second.fallback_deadline.is_none());
    }

    #[test]
    fn scheduled_rollover_pads_before_the_midnight_date_window() {
        use std::{fs, path::Path, sync::atomic::Ordering};

        use crate::utils::time_machine::with_mock_time;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut program = runtime.block_on(rollover_program(
            "2026-12-12",
            "2026-12-13",
            20.0,
            10.0,
            15.04,
        ));

        program.start_sec = 0.0;
        program.config.playlist.start_sec = Some(0.0);
        program.config.playlist.day_start = "00:00:00".into();
        program.json_playlist.start_sec = Some(0.0);
        program.json_playlist.program[2].duration = 10.0;
        super::set_defaults(&program.config, &mut program.json_playlist);

        let outgoing = Path::new(program.json_playlist.path.as_deref().unwrap());
        let next = outgoing.with_file_name("2026-12-13.json");
        let outgoing_json = fs::read_to_string(next)
            .unwrap()
            .replace("2026-12-13", "2026-12-12");

        fs::write(outgoing, outgoing_json).unwrap();
        program.current_node = program.json_playlist.program[2].clone();
        program.manager.current_index.store(3, Ordering::SeqCst);
        runtime.block_on(async {
            *program.manager.current_list.lock().await = program.json_playlist.program.clone();
        });

        let padding = with_mock_time("2026-12-12T23:59:57.800+01:00", || {
            runtime.block_on(program.next()).unwrap()
        });

        assert!(padding.source.is_empty() && padding.fallback_deadline.is_some());
        assert!((padding.out - 2.2).abs() < 0.05);

        let first = with_mock_time("2026-12-12T23:59:57.850+01:00", || {
            runtime.block_on(program.next()).unwrap()
        });

        assert_eq!(program.json_playlist.date, "2026-12-13");
        assert_eq!(first.index, Some(0));
        assert_eq!(first.seek, 0.0);
        assert_eq!(first.out, 15.04);
        assert!(first.fallback_deadline.is_none());
    }

    #[test]
    fn scheduled_rollover_uses_configured_filler_for_a_long_gap() {
        use std::{path::Path, sync::atomic::Ordering};

        use crate::utils::time_machine::with_mock_time;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut program = runtime.block_on(rollover_program(
            "2026-12-12",
            "2026-12-13",
            20.0,
            10.0,
            15.04,
        ));
        let filler = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_sorted/DarkGray_00-00-10.mp4");

        program.config.storage.filler_path.clone_from(&filler);
        program.json_playlist.program[0].out -= 120.0;
        program.json_playlist.program[0].duration -= 120.0;
        program.json_playlist.program[2].duration = 140.0;
        super::set_defaults(&program.config, &mut program.json_playlist);
        program.current_node = program.json_playlist.program[2].clone();
        program.manager.current_index.store(3, Ordering::SeqCst);
        runtime.block_on(async {
            *program.manager.current_list.lock().await = program.json_playlist.program.clone();
        });

        let next = with_mock_time("2026-12-13T05:57:25+01:00", || {
            runtime.block_on(program.next()).unwrap()
        });

        assert_eq!(program.json_playlist.date, "2026-12-12");
        assert_eq!(next.source, filler.to_str().unwrap());
        assert!(next.is_placeholder && next.fallback_deadline.is_none());
        assert!((next.out - next.seek - 10.0).abs() < 0.1);
    }

    #[test]
    fn scheduled_rollover_keeps_the_short_tail_and_switches_at_or_just_after_the_deadline() {
        use crate::utils::time_machine::with_mock_time;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        for (database, deadline) in [
            (false, "2026-12-08T05:59:25+01:00"),
            (false, "2026-12-08T05:59:25.500+01:00"),
            (true, "2026-12-08T05:59:25+01:00"),
            (true, "2026-12-08T05:59:25.500+01:00"),
        ] {
            let mut program = runtime.block_on(rollover_program(
                "2026-12-07",
                "2026-12-08",
                18.52,
                4.279,
                1.2,
            ));
            if database {
                use crate::db::handles::playlists;

                program.config.playlist.database = true;
                let pool = &program.manager.db_pool;
                let outgoing = program.json_playlist.clone().into();
                let next_path = program
                    .config
                    .channel
                    .playlists
                    .join("2026/12/2026-12-08.json");
                let incoming = serde_json::from_slice(&std::fs::read(next_path).unwrap()).unwrap();
                let revision = runtime.block_on(async {
                    playlists::save(pool, &program.config, incoming, Default::default())
                        .await
                        .unwrap();
                    playlists::save(pool, &program.config, outgoing, Default::default())
                        .await
                        .unwrap()
                });
                program.json_playlist.path = Some("database:2026-12-07".into());
                program.json_playlist.modified = Some(revision);
                program.database_playlist_loaded = true;
            }

            let separator = with_mock_time("2026-12-08T05:59:20.721+01:00", || {
                runtime.block_on(program.next()).unwrap()
            });

            assert!(separator.source.ends_with("separator.mp4"));

            let padding = with_mock_time("2026-12-08T05:59:24.500+01:00", || {
                runtime.block_on(program.next()).unwrap()
            });

            assert!(padding.is_placeholder);
            assert!((padding.out - 0.5).abs() < 0.1);
            assert_eq!(program.json_playlist.date, "2026-12-07");

            let first = with_mock_time(deadline, || runtime.block_on(program.next()).unwrap());

            assert_eq!(program.json_playlist.date, "2026-12-08");
            assert_eq!(first.index, Some(0));
            assert_eq!(first.begin, Some(21_565.0));
            assert!(!first.is_placeholder);

            let second = with_mock_time("2026-12-08T05:59:26.750+01:00", || {
                runtime.block_on(program.next()).unwrap()
            });

            assert_eq!(second.index, Some(1), "the first clip must not repeat");
        }
    }

    #[test]
    fn scheduled_rollover_fills_a_real_gap_and_handles_a_missing_next_playlist() {
        use std::{fs, path::Path};

        use super::{get_delta, set_defaults};
        use crate::utils::time_machine::with_mock_time;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut program = runtime.block_on(rollover_program(
            "2026-12-07",
            "2026-12-08",
            18.52,
            20.0,
            30.0,
        ));
        let old_path = Path::new(program.json_playlist.path.as_deref().unwrap());
        let next_path = old_path.with_file_name("2026-12-08.json");

        fs::remove_file(next_path).unwrap();

        let last = &mut program.json_playlist.program[2];
        last.out = 10.0;
        last.duration = 10.0;

        set_defaults(&program.config, &mut program.json_playlist);
        runtime.block_on(async {
            *program.manager.current_list.lock().await = program.json_playlist.program.clone();
        });

        let separator = with_mock_time("2026-12-08T05:59:05+01:00", || {
            let last = &program.json_playlist.program[2];
            let (_, remaining) = get_delta(&program.config, &last.begin.unwrap());
            let LastClipEnd::TooShort { missing_duration } = last_clip_end(last, remaining) else {
                panic!("expected the existing warning for a genuinely short playlist");
            };

            assert!((missing_duration - 10.0).abs() < 0.1);
            assert!(!program.is_past_broadcast_day());

            runtime.block_on(program.next()).unwrap()
        });

        assert_eq!(separator.out, 10.0);
        assert_eq!(program.json_playlist.length, Some(86_390.0));

        let filler = with_mock_time("2026-12-08T05:59:15+01:00", || {
            runtime.block_on(program.next()).unwrap()
        });

        assert!(filler.source.is_empty());
        assert!((filler.out - 10.0).abs() < 0.1);
        assert_eq!(program.json_playlist.date, "2026-12-07");

        let fallback = with_mock_time("2026-12-08T05:59:25.500+01:00", || {
            runtime.block_on(program.next()).unwrap()
        });

        assert_eq!(program.json_playlist.date, "2026-12-08");
        assert!(program.json_playlist.path.is_none());
        assert!(fallback.source.is_empty());
        assert!(!fallback.skip);
        assert!(fallback.out > 0.0);

        let next_fallback = with_mock_time("2026-12-08T05:59:35.500+01:00", || {
            runtime.block_on(program.next()).unwrap()
        });

        assert!(next_fallback.source.is_empty());
        assert!(!next_fallback.skip);
        assert_eq!(next_fallback.out, crate::utils::config::DUMMY_LEN);
    }

    #[test]
    fn infinite_playlist_caches_empty_archive_scans_but_detects_today_immediately() {
        use super::{INFINITE_ARCHIVE_SCAN_INTERVAL, Instant};
        use crate::{test_support::channel_manager, utils::time_machine::with_mock_time};

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (manager, pool) = runtime.block_on(channel_manager());
        let (root, storage) = runtime.block_on(async {
            let mut config = manager.config.write().await;
            config.channel.timezone = Some(jiff::tz::TimeZone::UTC);
            config.general.skip_validation = true;
            config.playlist.infinit = true;

            (
                config.channel.playlists.clone(),
                config.channel.storage.clone(),
            )
        });
        let store = |date: &str| {
            let path = root.join("2026/11").join(format!("{date}.json"));
            let contents = format!(
                r#"{{"date":"{date}","program":[{{"source":"{date}.mp4","in":0.0,"out":30.0,"duration":30.0}}]}}"#
            );

            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, contents).unwrap();

            path.to_string_lossy().into_owned()
        };

        with_mock_time("2026-11-28T12:00:00Z", || {
            runtime.block_on(async {
                let mut program = super::CurrentProgram::new(manager.clone()).await;

                program.load_or_update_playlist().await;
                manager
                    .list_init
                    .store(false, std::sync::atomic::Ordering::SeqCst);
                let archived = store("2026-11-27");
                let first_scan = program.infinite_archive_scan.clone();

                program.load_or_update_playlist().await;

                assert!(program.json_playlist.path.is_none());
                assert!(!manager.list_init.load(std::sync::atomic::Ordering::SeqCst));
                assert_eq!(program.infinite_archive_scan, first_scan);

                program.infinite_archive_scan.as_mut().unwrap().1 =
                    Instant::now() - INFINITE_ARCHIVE_SCAN_INTERVAL;
                program.load_or_update_playlist().await;

                assert_eq!(
                    program.json_playlist.path.as_deref(),
                    Some(archived.as_str())
                );

                let today = store("2026-11-28");

                program.load_or_update_playlist().await;

                assert_eq!(program.json_playlist.path.as_deref(), Some(today.as_str()));

                std::fs::remove_file(today).unwrap();
                program.load_or_update_playlist().await;

                assert_eq!(
                    program.json_playlist.path.as_deref(),
                    Some(archived.as_str())
                );
            });
        });

        runtime.block_on(pool.close());
        std::fs::remove_dir_all(storage).unwrap();
    }

    #[test]
    fn infinite_playlist_resumes_and_reloads_across_broadcast_days() {
        use super::{CurrentProgram, Ordering};
        use crate::{
            player::utils::{JsonPlaylist, json_writer},
            test_support::channel_manager,
            utils::{
                control::{PlayerCtl, control_state},
                time_machine::with_mock_time,
            },
        };

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (manager, pool) = runtime.block_on(channel_manager());
        let (root, storage) = runtime.block_on(async {
            let mut config = manager.config.write().await;
            config.channel.timezone = Some(jiff::tz::TimeZone::UTC);
            config.general.skip_validation = true;
            config.playlist.start_sec = Some(21_600.0);
            config.playlist.infinit = true;

            (
                config.channel.playlists.clone(),
                config.channel.storage.clone(),
            )
        });
        let date = "2026-12-31";
        let path = root.join("2026/12/2026-12-31.json");
        let picture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_mix/still.jpg");
        let save = |path: &std::path::Path, date: &str, labels: &[&str]| {
            let playlist = JsonPlaylist {
                date: date.into(),
                program: labels
                    .iter()
                    .flat_map(|label| {
                        [
                            Media {
                                title: Some("short".into()),
                                source: picture.to_string_lossy().into_owned(),
                                out: 0.5,
                                duration: 0.5,
                                ..Media::default()
                            },
                            Media {
                                source: picture.to_string_lossy().into_owned(),
                                title: Some((*label).into()),
                                duration: 15.0,
                                out: 15.0,
                                ..Media::default()
                            },
                        ]
                    })
                    .collect(),
                ..JsonPlaylist::default()
            };

            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            runtime.block_on(json_writer(path, playlist)).unwrap();
        };

        save(&path, date, &["first", "second"]);

        let mut program = with_mock_time("2027-01-01T05:42:21Z", || {
            runtime.block_on(async {
                let mut program = CurrentProgram::new(manager.clone()).await;

                manager.list_init.store(true, Ordering::SeqCst);
                let node = program.next().await.unwrap();

                assert_eq!(node.title.as_deref(), Some("second"));
                assert_eq!(node.index, Some(3));
                assert!((node.out - 9.0).abs() < 0.3, "{}", node.out);
                assert_eq!(*manager.current_date.lock().await, date);

                program
            })
        });

        with_mock_time("2027-01-01T05:42:30Z", || {
            runtime.block_on(async {
                let node = program.next().await.unwrap();

                assert_eq!(node.title.as_deref(), Some("first"));
                assert_eq!(node.index, Some(1));
            });
        });

        with_mock_time("2027-01-01T05:42:32Z", || {
            runtime.block_on(async {
                for (command, title) in [
                    (PlayerCtl::Next, "second"),
                    (PlayerCtl::Back, "first"),
                    (PlayerCtl::Back, "second"),
                    (PlayerCtl::Next, "first"),
                ] {
                    let response = control_state(&pool, &manager, &command).await.unwrap();
                    let node = program.next().await.unwrap();

                    assert_eq!(response["media"]["title"], title);
                    assert_eq!(node.title.as_deref(), Some(title));
                    assert!(!node.skip);
                    assert!(!manager.playback_control.lock().await.take_navigation());
                }
            });
        });

        save(&path, date, &["edited"]);

        with_mock_time("2027-01-01T07:42:35Z", || {
            runtime.block_on(async {
                let node = program.next().await.unwrap();

                assert_eq!(node.title.as_deref(), Some("edited"));
                assert!((node.out - 10.0).abs() < 0.3, "{}", node.out);

                manager.list_init.store(true, Ordering::SeqCst);
                let resumed = program.next().await.unwrap();

                assert_eq!(resumed.title.as_deref(), Some("edited"));
                assert!((resumed.out - node.out).abs() < 0.3);
            });
        });

        with_mock_time("2027-01-01T07:42:44.500Z", || {
            runtime.block_on(async {
                manager.list_init.store(true, Ordering::SeqCst);
                let tail = program.next().await.unwrap();

                assert_eq!(tail.title.as_deref(), Some("edited"));
                assert!(!tail.skip);
                assert!((tail.out - 0.5).abs() < 0.3, "{}", tail.out);
            });
        });

        let newer = root.join("2027/01/2027-01-02.json");
        save(&newer, "2027-01-02", &["new"]);

        with_mock_time("2027-01-02T05:59:55Z", || {
            runtime.block_on(async {
                assert_eq!(
                    program.next().await.unwrap().title.as_deref(),
                    Some("edited")
                );
            });
        });
        with_mock_time("2027-01-02T06:00:05Z", || {
            runtime.block_on(async {
                assert_eq!(program.next().await.unwrap().title.as_deref(), Some("new"));
            });
        });

        runtime.block_on(pool.close());
        std::fs::remove_dir_all(storage).unwrap();
    }

    #[test]
    fn infinite_fixed_playlist_refreshes_the_status_date_and_keeps_elapsed_after_midnight() {
        use tokio::time::{Duration, Instant};

        use super::CurrentProgram;
        use crate::{
            player::utils::{JsonPlaylist, get_data_map, json_writer},
            test_support::channel_manager,
            utils::time_machine::with_mock_time,
        };

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (manager, pool) = runtime.block_on(channel_manager());
        let storage = runtime.block_on(async {
            let mut config = manager.config.write().await;
            config.channel.timezone = Some(jiff::tz::TimeZone::UTC);
            config.general.skip_validation = true;
            config.playlist.start_sec = Some(21_600.0);
            config.playlist.infinit = true;
            config.channel.playlists = config.channel.storage.join("fixed.json");

            config.channel.storage.clone()
        });
        let path = storage.join("fixed.json");
        let save = |date: &str| {
            runtime
                .block_on(json_writer(
                    &path,
                    JsonPlaylist {
                        date: date.into(),
                        program: vec![media(0.0, 30.0, 30.0)],
                        ..JsonPlaylist::default()
                    },
                ))
                .unwrap();
        };

        save("2026-11-27");

        with_mock_time("2026-11-29T02:00:12Z", || {
            let mut program = runtime.block_on(async {
                let mut program = CurrentProgram::new(manager.clone()).await;

                program.load_or_update_playlist().await;

                assert_eq!(*manager.current_date.lock().await, "2026-11-27");

                program
            });

            save("2026-11-28");

            runtime.block_on(async {
                // Force the timestamp comparison independently of filesystem clock precision.
                program.json_playlist.modified = None;
                program.load_or_update_playlist().await;

                let mut node = media(12.0, 30.0, 30.0);
                node.begin = Some(26.0 * 3600.0);
                *manager.current_media.lock().await =
                    Some((node, Instant::now() - Duration::from_secs(3)));

                let status = get_data_map(&manager).await;

                assert_eq!(status["playlist_date"], "2026-11-28");
                assert!((status["elapsed"].as_f64().unwrap() - 15.0).abs() < 0.1);
            });
        });

        runtime.block_on(pool.close());
        std::fs::remove_dir_all(storage).unwrap();
    }

    #[test]
    fn placeholder_never_exceeds_its_natural_duration() {
        assert_eq!(placeholder_duration(30.0, 12.0), 12.0);
    }

    #[test]
    fn placeholder_can_be_trimmed_to_a_shorter_missing_slot() {
        assert_eq!(placeholder_duration(5.0, 12.0), 5.0);
    }

    #[test]
    fn missing_playlist_uses_one_natural_placeholder_duration() {
        assert_eq!(placeholder_duration(86_400.0, 12.0), 12.0);
    }

    #[test]
    fn starting_midway_through_image_keeps_it_at_first_frame() {
        let mut node = Media {
            source: "pray for Indonesia.png".to_string(),
            seek: 0.0,
            out: 10.0,
            ..Media::default()
        };

        apply_init_seek(&mut node, 3.0);

        assert_eq!(node.seek, 0.0);
        assert_eq!(node.out, 7.0);
        assert_eq!(node.graphics_elapsed, 3.0);
    }

    #[test]
    fn starting_midway_through_live_source_does_not_seek_it() {
        let mut node = media(12.0, 60.0, 0.0);
        node.source = "rtmp://example.invalid/live/stream".to_string();

        apply_init_seek(&mut node, 30.0);

        assert_eq!(node.seek, 0.0);
        assert_eq!(node.out, 18.0);
        assert_eq!(node.graphics_elapsed, 30.0);
    }

    #[test]
    fn graphics_clock_offset_is_independent_of_the_media_in_cut() {
        let mut node = media(12.0, 60.0, 120.0);
        apply_init_seek(&mut node, 3.0);
        assert_eq!(node.seek, 15.0);
        assert_eq!(node.graphics_elapsed, 3.0);
        assert_eq!(node.out - node.seek + node.graphics_elapsed, 48.0);
    }

    #[test]
    fn last_clip_is_trimmed_to_the_remaining_playlist_time() {
        let node = media(0.0, 120.0, 120.0);

        assert_eq!(
            last_clip_end(&node, 100.0),
            LastClipEnd::Adjust {
                scheduled_duration: 120.0,
                out: 100.0,
            }
        );
    }

    #[test]
    fn last_clip_preserves_its_seek_offset_when_trimmed() {
        let node = media(10.0, 130.0, 130.0);

        assert_eq!(
            last_clip_end(&node, 100.0),
            LastClipEnd::Adjust {
                scheduled_duration: 120.0,
                out: 110.0,
            }
        );
    }

    #[test]
    fn last_clip_is_not_trimmed_within_duration_tolerance() {
        let node = media(0.0, 100.5, 100.5);

        assert_eq!(last_clip_end(&node, 100.0), LastClipEnd::Unchanged);
    }

    #[test]
    fn last_clip_can_use_its_available_duration_to_fill_the_remaining_time() {
        let node = media(0.0, 95.0, 120.0);

        assert_eq!(
            last_clip_end(&node, 100.0),
            LastClipEnd::Adjust {
                scheduled_duration: 95.0,
                out: 100.0,
            }
        );
    }

    #[test]
    fn last_clip_fills_subsecond_gaps_even_with_a_seek_offset() {
        let node = media(10.0, 26.907, 30.0);
        let remaining = 17.017;

        assert_eq!(
            last_clip_end(&node, remaining),
            LastClipEnd::Adjust {
                scheduled_duration: node.out - node.seek,
                out: node.seek + remaining,
            }
        );
    }

    #[test]
    fn last_clip_does_not_extend_beyond_five_seconds_or_the_source_end() {
        for node in [media(0.0, 94.999, 120.0), media(10.0, 105.0, 109.99)] {
            assert_eq!(
                last_clip_end(&node, 100.0),
                LastClipEnd::TooShort {
                    missing_duration: 100.0 - (node.out - node.seek),
                }
            );
        }
    }

    #[test]
    fn last_clip_is_not_adjusted_for_one_second_or_less() {
        let node = media(0.0, 10.0, 10.0);

        assert_eq!(last_clip_end(&node, 1.0), LastClipEnd::Unchanged);
    }

    #[test]
    fn last_clip_reports_when_it_cannot_fill_the_remaining_time() {
        let node = media(0.0, 90.0, 90.0);

        assert_eq!(
            last_clip_end(&node, 100.0),
            LastClipEnd::TooShort {
                missing_duration: 10.0,
            }
        );
    }
}
