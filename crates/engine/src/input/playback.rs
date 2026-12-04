use std::{
    collections::VecDeque,
    sync::mpsc::TryRecvError,
    thread,
    time::{Duration, Instant},
};

use anyhow::Result;
use ffmpeg_next::{Rational, Rescale, Rounding, frame};
use log::{debug, info, warn};

use crate::{
    PlaybackControl, ProgramAudioLayout,
    audio_mixer::{LiveLoudnessProcessor, TRUE_PEAK_FUTURE_SAMPLES, lookahead_samples},
    output::FrameOutput,
    playout::check_playback_control,
    utils::ffmpeg::{
        make_audio_frame_writable, reference_audio_frame, reference_video_frame, silent_audio,
    },
};

use super::delay::collect_audio_preview;
use super::live::{
    LIVE_AUDIO_GRACE_SECONDS, LIVE_AUDIO_PTS_JITTER_SECONDS, LIVE_SEND_RETRY_INTERVAL,
    LIVE_STARTUP_TIMEOUT, LiveEnded, LiveEvent, LiveReceiver, MAX_LIVE_GAP_SECONDS,
    MAX_PENDING_AUDIO_FRAMES, trim_audio_start,
};
use super::timestamps::{AudioRecoveryAction, LateAudioRecovery};

pub(crate) struct LiveOverrideOutput<'a, O: FrameOutput> {
    pub(super) output: &'a mut O,
    pub(super) live: &'a mut LiveReceiver,
    file_texts: crate::graphics::text_adapter::TextOverlays,
    playback_control: PlaybackControl,
    allow_live_activation: bool,
    preview: Vec<[f32; 2]>,
}

impl<'a, O: FrameOutput> LiveOverrideOutput<'a, O> {
    pub(crate) fn new(
        output: &'a mut O,
        live: &'a mut LiveReceiver,
        playback_control: &PlaybackControl,
    ) -> Self {
        Self {
            output,
            live,
            file_texts: Default::default(),
            playback_control: playback_control.clone(),
            allow_live_activation: true,
            preview: Vec::new(),
        }
    }

    pub(super) fn pump_live(&mut self) -> Result<bool> {
        let mut received_event = false;
        self.live.delay.set_audio_lookahead(
            !self.output.handles_loudness() && self.live.loudness_control.settings().enabled,
        );

        loop {
            // Check every event too: a busy live queue may never become empty.
            check_playback_control(&self.playback_control)?;
            if self.live.active && !self.live.selection_current() {
                self.end_live_session(false)?;

                return Ok(received_event);
            }

            let event = self
                .live
                .pending_event
                .take()
                .map(Ok)
                .unwrap_or_else(|| self.live.delay.next_event(&self.live.rx, Instant::now()));
            if matches!(
                event,
                Ok(LiveEvent::Started { .. } | LiveEvent::Video(..) | LiveEvent::Audio(..))
            ) && !self.live.selection_current()
            {
                continue;
            }

            match event {
                Ok(LiveEvent::Selection(revision)) => {
                    if self.live.active && self.live.selection_revision != Some(revision) {
                        self.live.pending_event = Some(LiveEvent::Selection(revision));
                        self.end_live_session(false)?;

                        return Ok(received_event);
                    }
                    self.live.selection_revision = Some(revision);
                }
                Ok(LiveEvent::Started {
                    session_id,
                    has_audio,
                    listener_id,
                }) => {
                    self.live.session_id = session_id;
                    self.live.listener_id = listener_id;
                    if let Some(timeout) = self
                        .live
                        .selection_control
                        .as_ref()
                        .and_then(|control| control.idle_timeout(listener_id))
                        .or_else(|| self.live.listener_idle_timeouts.get(&listener_id).cloned())
                    {
                        self.live.idle_timeout = timeout;
                    }

                    self.live.session_output_start_seconds = None;
                    self.live.session_source_start_seconds = None;
                    self.clear_pending_audio();
                    self.live.last_media_at = Some(Instant::now());
                    self.live.last_audio_at = None;
                    self.live.active = false;
                    self.live.live_session = None;
                    self.live.connecting = true;
                    self.live.source_has_audio = has_audio;
                    self.live.loudness = None;
                    debug!(channel = self.live.channel_id; "live listener #{} connected; waiting for first video frame", self.live.listener_id);
                }
                Ok(LiveEvent::Video(session_id, frame, texts)) => {
                    if session_id == self.live.session_id {
                        self.live.texts = texts.clone();
                        if !self.live.active {
                            let Some(session) = self
                                .allow_live_activation
                                .then(|| {
                                    self.playback_control
                                        .try_activate_live_for_listener(self.live.listener_id)
                                })
                                .flatten()
                            else {
                                // Preserve the first frame while a previously accepted
                                // navigation command finishes updating playlist state.
                                self.live.pending_event =
                                    Some(LiveEvent::Video(session_id, frame, texts));

                                return Ok(received_event);
                            };
                            self.live.live_session = Some(session);
                            info!(channel = self.live.channel_id; "First video frame from live listener #{} received; switching to live input", self.live.listener_id);
                            self.live.active = true;
                            self.live.connecting = false;
                            self.live.last_audio_at = Some(Instant::now());
                            self.start_live_session(video_seconds(
                                self.live.fps,
                                frame.pts().unwrap_or(0),
                            ));
                        }

                        received_event = true;
                        self.encode_live_video_frame(frame)?;
                        self.flush_pending_audio()?;
                        self.live.last_media_at = Some(Instant::now());
                    }
                }
                Ok(LiveEvent::Audio(session_id, frame)) => {
                    if session_id == self.live.session_id {
                        received_event = true;
                        self.live.last_media_at = Some(Instant::now());

                        if self.live.active {
                            self.encode_live_audio_frame(frame)?;
                        } else if self.live.connecting {
                            let limit = (self.live.sample_rate as usize)
                                .saturating_mul(LIVE_STARTUP_TIMEOUT.as_secs() as usize);
                            let frame = if frame.samples() > limit {
                                trim_audio_start(&frame, frame.samples() - limit)?
                            } else {
                                frame
                            };

                            while !self.live.pending_audio.is_empty()
                                && (self
                                    .live
                                    .pending_audio_samples
                                    .saturating_add(frame.samples())
                                    > limit
                                    || self.live.pending_audio.len() >= MAX_PENDING_AUDIO_FRAMES)
                            {
                                let old = self.live.pending_audio.pop_front().unwrap();
                                self.live.pending_audio_samples -= old.samples();
                            }

                            self.live.pending_audio_samples += frame.samples();
                            self.live.pending_audio.push_back(frame);
                        }
                    }
                }
                Ok(LiveEvent::Ended(session_id)) => {
                    if session_id == self.live.session_id {
                        debug!(channel = self.live.channel_id; "live listener #{} ended; switching back to file playback", self.live.listener_id);
                        self.end_live_session(true)?;

                        return Ok(received_event);
                    }
                }
                Err(TryRecvError::Empty) => return Ok(received_event),
                Err(TryRecvError::Disconnected) => {
                    if self.live.active {
                        self.fill_live_gap_since_last_media()?;
                        self.align_live_pts_to_common_time();
                        self.prepare_file_resume();
                        self.live.returned_to_file = true;
                    }

                    self.live.active = false;
                    self.live.live_session = None;
                    self.live.connecting = false;
                    self.live.last_audio_at = None;
                    self.clear_pending_audio();

                    return Ok(received_event);
                }
            }
        }
    }

    /// Blocks file playback while a live session is active. While the live
    /// input is merely *connecting* (waiting for its first video frame), file
    /// playback keeps running so the output never stalls; the switch happens
    /// as soon as the first live video frame arrives.
    pub(super) fn wait_for_file_playback(&mut self) -> Result<()> {
        self.pump_live()?;

        while self.live.active {
            thread::sleep(Duration::from_millis(10));
            self.pump_live()?;
            self.pad_missing_live_audio()?;
            let idle_for = self
                .live
                .last_media_at
                .map(|last_media_at| last_media_at.elapsed())
                .unwrap_or_default();
            let idle_timeout = self.live.idle_timeout.duration();

            if self.live.active && self.live.delay.is_empty() && idle_for >= idle_timeout {
                info!(channel = self.live.channel_id; "live listener #{} idle; switching back to file playback (idle={} ms, timeout={} ms)", self.live.listener_id, idle_for.as_millis(), idle_timeout.as_millis());
                self.fill_live_gap(idle_for)?;
                self.align_live_pts_to_common_time();
                self.prepare_file_resume();
                self.live.returned_to_file = true;
                self.live.active = false;
                self.live.live_session = None;
                self.live.connecting = false;
                self.live.last_audio_at = None;
                self.clear_pending_audio();
            }
        }

        if self.live.returned_to_file {
            self.live.returned_to_file = false;

            return Err(LiveEnded.into());
        }

        Ok(())
    }

    fn clear_pending_audio(&mut self) {
        self.live.pending_audio = VecDeque::new();
        self.live.pending_audio_samples = 0;
    }

    fn end_live_session(&mut self, fill_gap: bool) -> Result<()> {
        if self.live.active {
            if fill_gap {
                self.fill_live_gap_since_last_media()?;
            }
            self.align_live_pts_to_common_time();
            self.prepare_file_resume();
            self.live.returned_to_file = true;
        }
        self.live.active = false;
        self.live.live_session = None;
        self.live.connecting = false;
        self.live.last_audio_at = None;
        self.clear_pending_audio();

        Ok(())
    }

    /// For streams that announced an audio track, wait for actual audio
    /// frames instead of inserting silence for every video frame. That avoids
    /// repeatedly trimming valid audio merely because the muxer interleaves
    /// video ahead of it. A sustained audio dropout is still padded.
    pub(super) fn pad_missing_live_audio(&mut self) -> Result<()> {
        if !self.live.active
            || !self.live.source_has_audio
            || self
                .live
                .delay
                .has_waiting_audio(self.live.session_id, Instant::now())
        {
            return Ok(());
        }

        if self
            .live
            .last_audio_at
            .is_none_or(|since| since.elapsed() < Duration::from_secs_f64(LIVE_AUDIO_GRACE_SECONDS))
        {
            return Ok(());
        }
        self.pad_audio_until(seconds_to_audio_pts(
            self.live.sample_rate,
            video_seconds(self.live.fps, self.live.video_pts),
        ))
    }

    fn fill_live_gap_since_last_media(&mut self) -> Result<()> {
        if let Some(last_media_at) = self.live.last_media_at {
            self.fill_live_gap(last_media_at.elapsed())?;
        }

        Ok(())
    }

    fn fill_live_gap(&mut self, duration: Duration) -> Result<()> {
        // The gap is measured with a wall clock; if the consumer was not
        // pumping for a while (e.g. between clips) it can be arbitrarily
        // large. Cap it so the output never gets stuck writing filler.
        let duration = duration.min(Duration::from_secs_f64(MAX_LIVE_GAP_SECONDS));
        let video_frames = (duration.as_secs_f64() * f64::from(self.live.fps)).ceil() as i64;

        let video_end = self.live.video_pts + video_frames;
        let audio_end = self.live.audio_pts
            + (duration.as_secs_f64() * f64::from(self.live.sample_rate)).ceil() as i64;
        let last_video_frame = self
            .live
            .last_video_frame
            .as_ref()
            .map(reference_video_frame)
            .transpose()?;
        let frame_size = self.output.audio_frame_size().max(1) as i64;
        let video_start = self.live.video_pts;
        let audio_start = self.live.audio_pts;
        let catch_up_start = self.output.playout_clock().map(|_| Instant::now());

        if last_video_frame.is_none() {
            self.live.video_pts = video_end;
        }

        // Submit both tracks in timestamp order. Sending seconds of video
        // before audio creates an artificial queue span and leaves paced muxers
        // waiting for the audio which the producer has not submitted yet.
        while self.live.video_pts < video_end || self.live.audio_pts < audio_end {
            check_playback_control(&self.playback_control)?;
            let video_sample = seconds_to_audio_pts(
                self.live.sample_rate,
                video_seconds(self.live.fps, self.live.video_pts),
            );
            let send_video = self.live.video_pts < video_end
                && (self.live.audio_pts >= audio_end || video_sample <= self.live.audio_pts);

            if let Some(started) = catch_up_start {
                let seconds = if send_video {
                    video_seconds(self.live.fps, self.live.video_pts - video_start)
                } else {
                    audio_seconds(self.live.sample_rate, self.live.audio_pts - audio_start)
                };
                // After an outage the timestamps are already due on the program
                // clock. Limit filler catch-up to twice realtime so one encoder
                // cannot lose its branch to a multi-second burst.
                let deadline = Duration::from_secs_f64(seconds / 2.0);

                thread::sleep(deadline.saturating_sub(started.elapsed()));
            }

            if send_video {
                if let Some(last_video_frame) = &last_video_frame {
                    let mut frame = reference_video_frame(last_video_frame)?;
                    frame.set_pts(Some(self.live.video_pts));
                    self.apply_frame_texts(&mut frame, self.live.last_video_texts.clone())?;
                    self.output.set_clip_graphics_visible(false);
                    self.output.encode_video(&frame)?;
                    self.remember_video_frame(frame, self.live.video_pts);
                }
                self.live.video_pts += 1;
            } else {
                self.fill_audio_until((self.live.audio_pts + frame_size).min(audio_end))?;
            }
        }

        self.live.last_media_at = Some(Instant::now());

        Ok(())
    }

    fn fill_video_until(&mut self, next_pts: i64) -> Result<()> {
        let Some(mut fill_pts) = self.live.last_video_output_pts.map(|pts| pts + 1) else {
            return Ok(());
        };
        let Some(last_video_frame) = self.live.last_video_frame.as_ref() else {
            return Ok(());
        };
        let last_video_frame = reference_video_frame(last_video_frame)?;

        while fill_pts < next_pts {
            let mut frame = reference_video_frame(&last_video_frame)?;
            frame.set_pts(Some(fill_pts));
            self.apply_frame_texts(&mut frame, self.live.last_video_texts.clone())?;
            self.output.set_clip_graphics_visible(false);
            self.output.encode_video(&frame)?;
            self.remember_video_frame(frame, fill_pts);
            fill_pts += 1;
        }

        Ok(())
    }

    fn fill_audio_until(&mut self, next_pts: i64) -> Result<()> {
        let mut fill_pts = self
            .live
            .last_audio_output_end_pts
            .unwrap_or(self.live.audio_pts);
        if fill_pts >= next_pts {
            return Ok(());
        }

        let frame_size = self.output.audio_frame_size().max(1);

        while fill_pts < next_pts {
            let samples = (next_pts - fill_pts).min(frame_size as i64) as usize;
            let frame = silent_audio(
                self.live.sample_rate,
                self.live.audio_layout.ffmpeg(),
                samples,
                fill_pts,
            );

            if self.live.active {
                self.output.encode_live_audio(&frame)?;
            } else {
                self.output.encode_audio(&frame)?;
            }
            fill_pts += samples as i64;
            self.remember_audio_frame_end(fill_pts);
        }

        Ok(())
    }

    /// Account for an already elapsed audio gap without synchronously pushing
    /// seconds of silence through a realtime desktop queue. Encoded outputs
    /// decline this shortcut and still receive timestamped silence frames.
    fn pad_audio_until(&mut self, next_pts: i64) -> Result<()> {
        let fill_pts = self
            .live
            .last_audio_output_end_pts
            .unwrap_or(self.live.audio_pts);
        let samples = next_pts.saturating_sub(fill_pts);

        if samples > 0
            && self.live.audio_layout == ProgramAudioLayout::Stereo
            && self.output.pad_audio(samples)?
        {
            self.remember_audio_frame_end(next_pts);

            return Ok(());
        }
        self.fill_audio_until(next_pts)
    }

    fn apply_frame_texts(
        &mut self,
        frame: &mut frame::Video,
        texts: crate::graphics::text_adapter::TextOverlays,
    ) -> Result<()> {
        if !self.output.retains_text_overlays() && texts.iter().any(Option::is_some) {
            crate::utils::ffmpeg::make_video_frame_writable(frame)?;
        }
        self.output.apply_text_overlays(frame, texts);

        Ok(())
    }

    fn remember_video_frame(&mut self, frame: frame::Video, pts: i64) {
        self.live.last_video_frame = Some(frame);
        self.live.last_video_output_pts = Some(pts);
    }

    fn remember_audio_frame_end(&mut self, end_pts: i64) {
        self.live.audio_pts = end_pts;
        self.live.last_audio_output_end_pts = Some(end_pts);
    }

    pub(super) fn start_live_session(&mut self, source_start_seconds: f64) {
        let output_start_seconds = self.common_live_seconds();
        self.live.video_pts = self
            .live
            .video_pts
            .max(seconds_to_video_pts(self.live.fps, output_start_seconds));
        self.live.audio_pts = self.live.audio_pts.max(seconds_to_audio_pts(
            self.live.sample_rate,
            output_start_seconds,
        ));
        self.live.session_output_start_seconds = Some(output_start_seconds);
        self.live.session_source_start_seconds = Some(source_start_seconds);
        self.live
            .video_timestamps
            .seed(seconds_to_video_pts(self.live.fps, source_start_seconds));
        self.live.audio_timestamps.seed(seconds_to_audio_pts(
            self.live.sample_rate,
            source_start_seconds,
        ));
        self.live.audio_recovery = LateAudioRecovery::default();
        self.live.audio_output_offset_pts = 0;
    }

    fn common_live_seconds(&self) -> f64 {
        let video_audio_pts = self.live.video_pts.rescale_with(
            self.live.fps.invert(),
            Rational(1, self.live.sample_rate as i32),
            Rounding::Up,
        );

        // An audio endpoint rounded up to the nearest sample already covers this frame.
        // Advancing the video by a whole frame here would add a gap at every takeover.
        if self.live.audio_pts <= video_audio_pts {
            video_seconds(self.live.fps, self.live.video_pts)
        } else {
            audio_seconds(self.live.sample_rate, self.live.audio_pts)
        }
    }

    fn live_output_pts(&self, rate: f64, source_pts: i64) -> i64 {
        let output_start = self
            .live
            .session_output_start_seconds
            .unwrap_or_else(|| self.common_live_seconds());
        let source_start = self
            .live
            .session_source_start_seconds
            .map(|seconds| seconds_to_pts(rate, seconds))
            .unwrap_or(source_pts);
        // Subtract anchors in ticks. Subtracting large floating-point seconds
        // can otherwise turn audio ending exactly at takeover into one sample
        // of overlapping audio after rounding.
        seconds_to_pts(rate, output_start).saturating_add(source_pts.saturating_sub(source_start))
    }

    pub(super) fn encode_live_video_frame(&mut self, mut frame: frame::Video) -> Result<()> {
        let source_pts = frame.pts().unwrap_or(0);
        let reference_pts = self.live.audio_timestamps.next_pts().map(|pts| {
            seconds_to_video_pts(self.live.fps, audio_seconds(self.live.sample_rate, pts))
        });
        let update = self.live.video_timestamps.normalize_with_reference(
            source_pts,
            1,
            f64::from(self.live.fps),
            reference_pts,
            Instant::now(),
        );
        update.log_correction(
            "playout",
            "video",
            source_pts,
            f64::from(self.live.fps),
            self.live.channel_id,
        );
        let pts = self.live_output_pts(f64::from(self.live.fps), update.pts);

        let pts = pts.max(self.live.video_pts);
        self.fill_video_until(pts)?;
        frame.set_pts(Some(pts));
        self.live.last_video_texts = self.live.texts.clone();
        self.apply_frame_texts(&mut frame, self.live.last_video_texts.clone())?;

        loop {
            check_playback_control(&self.playback_control)?;
            self.pad_missing_live_audio()?;

            self.output.set_logo_opacity(1.0);
            self.output.set_clip_graphics_visible(false);
            if self.output.try_encode_video(&frame)? {
                break;
            }
            thread::sleep(LIVE_SEND_RETRY_INTERVAL);
        }
        self.remember_video_frame(frame, pts);
        self.live.video_pts = pts + 1;

        if !self.live.source_has_audio {
            self.fill_audio_until(seconds_to_audio_pts(
                self.live.sample_rate,
                video_seconds(self.live.fps, self.live.video_pts),
            ))?;
        }

        Ok(())
    }

    pub(super) fn encode_live_audio_frame(&mut self, mut frame: frame::Audio) -> Result<()> {
        let source_pts = frame.pts().unwrap_or(0);
        let preview_start_pts = source_pts + frame.samples() as i64;
        let now = Instant::now();
        // Establish the audio clock from its first frame. Buffered startup
        // audio may precede or follow the first video; preserve that offset
        // on the shared timeline rather than treating it as a clock jump.
        if !self.live.audio_timestamps.has_received_frame() {
            self.live.audio_timestamps.seed(source_pts);
        }

        let reference_pts = self.live.video_timestamps.next_pts().map(|pts| {
            seconds_to_audio_pts(self.live.sample_rate, video_seconds(self.live.fps, pts))
        });
        let update = self.live.audio_timestamps.normalize_with_reference(
            source_pts,
            frame.samples() as i64,
            f64::from(self.live.sample_rate),
            reference_pts,
            now,
        );
        update.log_correction(
            "playout",
            "audio",
            source_pts,
            f64::from(self.live.sample_rate),
            self.live.channel_id,
        );
        let mut pts = self
            .live_output_pts(f64::from(self.live.sample_rate), update.pts)
            .saturating_add(self.live.audio_output_offset_pts);

        let jitter_tolerance =
            seconds_to_audio_pts(self.live.sample_rate, LIVE_AUDIO_PTS_JITTER_SECONDS);
        if pts.abs_diff(self.live.audio_pts) <= jitter_tolerance as u64 {
            pts = self.live.audio_pts;
        }
        // Silence already emitted (or audio preceding the first video) must
        // never shift late samples into the future and introduce A/V drift.
        let mut overlap = self.live.audio_pts.saturating_sub(pts).max(0) as usize;

        if overlap >= frame.samples() {
            let action = self.live.audio_recovery.observe(
                update.pts,
                overlap as i64,
                self.live.sample_rate,
                self.live.last_audio_at,
                now,
            );

            if action == AudioRecoveryAction::Report {
                warn!(channel = self.live.channel_id;
                    "live audio is arriving but remains {:.3} s behind output; tracking timestamp recovery",
                    audio_seconds(self.live.sample_rate, overlap as i64)
                );
            }

            // Recover only a broken output mapping. Real audio delivered far
            // behind the video source must not be shifted into the future.
            let source_tolerance =
                (2.0 * f64::from(self.live.sample_rate) / f64::from(self.live.fps)).ceil() as i64
                    + jitter_tolerance;
            let source_tracks_agree = reference_pts.is_some_and(|video_source_pts| {
                update.pts.abs_diff(video_source_pts) <= source_tolerance as u64
            });

            if action != AudioRecoveryAction::Rebase || !source_tracks_agree {
                return Ok(());
            }

            let output_seconds = self.common_live_seconds();
            let target_pts = seconds_to_audio_pts(self.live.sample_rate, output_seconds);
            self.live.audio_output_offset_pts = self
                .live
                .audio_output_offset_pts
                .saturating_add(target_pts.saturating_sub(pts));
            warn!(channel = self.live.channel_id;
                "recovering live audio after {} discarded frames; correcting {:.3} s of persistent timestamp lag",
                self.live.audio_recovery.discarded_frames,
                audio_seconds(self.live.sample_rate, overlap as i64)
            );
            pts = target_pts;
            overlap = 0;
        }

        if overlap > 0 {
            frame = trim_audio_start(&frame, overlap)?;
            pts += overlap as i64;
        }

        let samples = frame.samples() as i64;
        self.pad_audio_until(pts)?;
        frame.set_pts(Some(pts));
        if !self.output.handles_loudness() {
            self.sync_loudness_processor();
        }

        if !self.output.handles_loudness()
            && let Some(loudness) = &mut self.live.loudness
        {
            collect_audio_preview(
                &mut self.preview,
                self.live
                    .pending_audio
                    .iter()
                    .chain(self.live.delay.future_audio(self.live.session_id)),
                preview_start_pts,
                self.live.sample_rate,
                lookahead_samples(self.live.sample_rate) + TRUE_PEAK_FUTURE_SAMPLES,
            );
            make_audio_frame_writable(&mut frame)?;
            loudness.process_with_lookahead(&mut frame, &self.preview)?;
            self.live.loudness_control.set_metrics(loudness.metrics());
        }
        self.output.encode_live_audio(&frame)?;
        self.remember_audio_frame_end(pts + samples);
        self.live.last_audio_at = Some(Instant::now());
        self.live.audio_recovery = LateAudioRecovery::default();

        Ok(())
    }

    fn flush_pending_audio(&mut self) -> Result<()> {
        while let Some(frame) = self.live.pending_audio.pop_front() {
            self.live.pending_audio_samples -= frame.samples();
            self.encode_live_audio_frame(frame)?;
        }

        Ok(())
    }

    fn sync_loudness_processor(&mut self) {
        let settings = self.live.loudness_control.settings();

        if !settings.enabled {
            self.live.loudness = None;

            return;
        }

        if let Some(processor) = &mut self.live.loudness {
            if processor.config() != settings.config {
                processor.update_config(settings.config);
            }
        } else {
            let channel_id = self.live.channel_id;
            self.live.loudness = LiveLoudnessProcessor::new(self.live.sample_rate, settings.config)
                .map_err(|error| {
                    warn!(channel = channel_id; "live loudness normalization disabled: {error}");
                    error
                })
                .ok();
        }
    }

    fn align_live_pts_to_common_time(&mut self) {
        let common_seconds = self.common_live_seconds();
        self.live.video_pts = self
            .live
            .video_pts
            .max(seconds_to_video_pts(self.live.fps, common_seconds));
        self.live.audio_pts = self
            .live
            .audio_pts
            .max(seconds_to_audio_pts(self.live.sample_rate, common_seconds));
    }

    fn prepare_file_resume(&mut self) {
        self.live.file_resume_at_seconds = Some(self.common_live_seconds());
        self.live.file_resume_shift_seconds = None;
    }

    fn file_video_pts(&mut self, source_pts: i64) -> i64 {
        resume_pts(
            f64::from(self.live.fps),
            self.live.file_resume_at_seconds,
            &mut self.live.file_resume_shift_seconds,
            source_pts,
            self.live.video_pts,
        )
    }

    fn file_audio_pts(&mut self, source_pts: i64) -> i64 {
        resume_pts(
            f64::from(self.live.sample_rate),
            self.live.file_resume_at_seconds,
            &mut self.live.file_resume_shift_seconds,
            source_pts,
            self.live.audio_pts,
        )
    }
}

/// Shared resume-pts computation for both video and audio.
///
/// `resume_shift_seconds` is intentionally a single value shared between the
/// video and audio streams: whichever stream resumes first fixes the shift,
/// and the other stream reuses it so both tracks stay aligned to the same
/// point in the file.
pub(super) fn resume_pts(
    rate: f64,
    resume_at_seconds: Option<f64>,
    resume_shift_seconds: &mut Option<f64>,
    source_pts: i64,
    floor_pts: i64,
) -> i64 {
    if let Some(resume_seconds) = resume_at_seconds {
        let source_seconds = source_pts as f64 / rate;
        let shift_seconds = *resume_shift_seconds.get_or_insert(resume_seconds - source_seconds);
        ((source_seconds + shift_seconds) * rate).round() as i64
    } else {
        source_pts.max(floor_pts)
    }
    .max(floor_pts)
}

fn video_seconds(fps: Rational, pts: i64) -> f64 {
    pts as f64 / f64::from(fps)
}

fn audio_seconds(sample_rate: u32, pts: i64) -> f64 {
    pts as f64 / f64::from(sample_rate)
}

fn seconds_to_video_pts(fps: Rational, seconds: f64) -> i64 {
    seconds_to_pts(f64::from(fps), seconds)
}

fn seconds_to_audio_pts(sample_rate: u32, seconds: f64) -> i64 {
    seconds_to_pts(f64::from(sample_rate), seconds)
}

pub(super) fn seconds_to_pts(rate: f64, seconds: f64) -> i64 {
    let ticks = seconds * rate;
    let nearest = ticks.round();
    // Preserve exact ticks after a floating-point seconds round trip. Plain
    // ceil can turn e.g. frame 7 into frame 8 and permanently advance video.
    if (ticks - nearest).abs() <= f64::EPSILON * ticks.abs().max(1.0) * 4.0 {
        nearest as i64
    } else {
        ticks.ceil() as i64
    }
}

impl<O: FrameOutput> FrameOutput for LiveOverrideOutput<'_, O> {
    fn retains_text_overlays(&self) -> bool {
        true
    }

    fn apply_text_overlays(
        &mut self,
        _: &mut frame::Video,
        overlays: crate::graphics::text_adapter::TextOverlays,
    ) {
        self.file_texts = overlays;
    }

    fn set_logo_opacity(&mut self, opacity: f64) {
        self.output.set_logo_opacity(opacity);
    }

    fn playout_clock(&self) -> Option<crate::clock::SharedPlayoutClock> {
        self.output.playout_clock()
    }

    fn audio_frame_size(&self) -> usize {
        self.output.audio_frame_size()
    }

    fn encode_video(&mut self, frame: &frame::Video) -> Result<()> {
        if !self.live.active
            && let Some(pts) = frame.pts()
        {
            self.live.video_pts = self.live.video_pts.max(pts);
        }
        self.wait_for_file_playback()?;

        let mut frame = reference_video_frame(frame)?;
        let pts = self.file_video_pts(frame.pts().unwrap_or(self.live.video_pts));
        self.fill_video_until(pts)?;
        frame.set_pts(Some(pts));
        self.live.last_video_texts = self.file_texts.clone();
        self.apply_frame_texts(&mut frame, self.live.last_video_texts.clone())?;
        self.output.set_clip_graphics_visible(true);
        self.output.encode_video(&frame)?;
        self.remember_video_frame(frame, pts);
        self.live.video_pts = pts + 1;

        Ok(())
    }

    fn encode_audio(&mut self, frame: &frame::Audio) -> Result<()> {
        self.encode_audio_with_gain_hold(frame, false)
    }

    fn encode_audio_with_gain_hold(&mut self, frame: &frame::Audio, hold: bool) -> Result<()> {
        if !self.live.active
            && let Some(pts) = frame.pts()
        {
            self.live.audio_pts = self.live.audio_pts.max(pts);
        }
        self.wait_for_file_playback()?;

        let mut frame = reference_audio_frame(frame)?;
        let samples = frame.samples() as i64;
        let pts = self.file_audio_pts(frame.pts().unwrap_or(self.live.audio_pts));
        self.fill_audio_until(pts)?;
        frame.set_pts(Some(pts));
        self.output.encode_audio_with_gain_hold(&frame, hold)?;
        self.remember_audio_frame_end(pts + samples);

        Ok(())
    }

    fn reset_after_skip(&mut self, _video_pts: i64, _audio_pts: i64) -> Result<bool> {
        // Finish skip cleanup before allowing a new live takeover. Otherwise
        // cleanup padding itself could enter the live wait loop.
        self.allow_live_activation = false;
        // The suspended playlist timeline is not being sent to the output.
        // Padding it would enter wait_for_file_playback again after the skip
        // flag was consumed, preventing shutdown until the live source ends.
        if self.live.active {
            return Ok(true);
        }

        let common_seconds = self.common_live_seconds();
        let video_pts = seconds_to_video_pts(self.live.fps, common_seconds);
        let audio_pts = seconds_to_audio_pts(self.live.sample_rate, common_seconds);

        if !self.output.reset_after_skip(video_pts, audio_pts)? {
            return Ok(false);
        }

        self.live.video_pts = video_pts;
        self.live.audio_pts = audio_pts;
        self.live.last_video_frame = None;
        self.live.last_video_output_pts = None;
        self.live.last_audio_output_end_pts = Some(audio_pts);

        Ok(true)
    }

    fn set_video_end(&mut self, video_end_pts: Option<i64>) -> Result<()> {
        self.output.set_video_end(video_end_pts)
    }

    fn video_decoded(&mut self) -> Result<()> {
        self.output.video_decoded()
    }

    fn video_finished(&mut self) -> Result<()> {
        self.output.video_finished()
    }

    fn write_vtt_subtitles(
        &mut self,
        media_path: &str,
        output_start_ms: i64,
        source_start_ms: i64,
        source_end_ms: Option<i64>,
    ) -> Result<()> {
        self.output
            .write_vtt_subtitles(media_path, output_start_ms, source_start_ms, source_end_ms)
    }

    fn clear_vtt_subtitles(&mut self) -> Result<()> {
        self.output.clear_vtt_subtitles()
    }

    fn advance_vtt_subtitles(&mut self, output_position_ms: i64) -> Result<()> {
        self.output.advance_vtt_subtitles(output_position_ms)
    }
}
