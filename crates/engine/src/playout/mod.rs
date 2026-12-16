use std::{
    error::Error,
    fmt,
    sync::{Arc, PoisonError},
    time::Instant,
};

use anyhow::{Context, Result, anyhow, ensure};
use ffmpeg_next::{
    Packet, Rational, Rescale, Rounding, codec, format, frame, media, rescale,
    software::{resampling, scaling},
    util::{channel_layout::ChannelLayout, format::pixel::Pixel, format::sample::Sample},
};
use log::{debug, trace, warn};

mod decode;
mod pipeline;
mod seek;

use crate::{
    LogoFade, PlaybackControl,
    benchmark::{self, Stage},
    graphics::text_adapter::{AsyncTextOverlay, TextPreparation, TextTiming},
    input::timestamps::LiveTimestampTracker,
    output::FrameOutput,
    utils::{
        config::{OutputConfig, TextOverlayState},
        ffmpeg::{
            make_video_frame_writable, mark_stereo_source, reference_video_frame, silent_audio,
            trim_audio_start,
        },
        helper::{even, is_live_input, open_playback_input},
        pipeline_queue::{PipelineControl, PipelineQueue, QueueLimits},
    },
};

pub(crate) use self::decode::DecodeRecovery;

const LOGO_FADE_SECONDS: f64 = 1.0;
const MEDIA_FADE_SECONDS: f64 = 1.0;
const MEDIA_DURATION_TOLERANCE_US: i64 = 500_000;
const MIN_LOOP_REMAINING_SECONDS: f64 = 3.0;

#[derive(Debug)]
pub(crate) struct PlaybackSkipped;

impl fmt::Display for PlaybackSkipped {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("playback skipped")
    }
}

impl Error for PlaybackSkipped {}

#[derive(Debug)]
pub(crate) struct PlaybackRestart;

impl fmt::Display for PlaybackRestart {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("playout restart requested")
    }
}

impl Error for PlaybackRestart {}

pub(crate) fn check_playback_control(playback_control: &PlaybackControl) -> Result<()> {
    if playback_control.is_shutdown() || playback_control.take_restart() {
        return Err(PlaybackRestart.into());
    }

    if playback_control.take_skip_current()
        || playback_control.take_navigation()
        || playback_control.copy_input_expired()
    {
        return Err(PlaybackSkipped.into());
    }

    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) struct Timeline {
    video_pts: i64,
    audio_pts: i64,
    text_pts: i64,
    logo_opacity: f64,
    // Live ingest preserves source PTS until the receiver maps both tracks
    // onto the continuous playout timeline. File playback always uses the
    // normal monotonically increasing timeline values.
    source_timestamp_mode: bool,
    live_audio_source_us: Option<i64>,
    live_video_source_us: Option<i64>,
}

impl Timeline {
    pub(crate) fn new() -> Self {
        Self {
            video_pts: 0,
            audio_pts: 0,
            text_pts: 0,
            logo_opacity: 1.0,
            source_timestamp_mode: false,
            live_audio_source_us: None,
            live_video_source_us: None,
        }
    }

    pub(crate) fn video_pts(&self) -> i64 {
        self.video_pts
    }

    /// Move the persistent playout timeline to an externally produced media
    /// position. Live ingest advances outside the suspended playlist decoder;
    /// the next playlist clip must start from that actual output position.
    pub(crate) fn reanchor(&mut self, video_pts: i64, audio_pts: i64) {
        self.video_pts = video_pts;
        self.audio_pts = audio_pts;
        self.text_pts = video_pts;
        self.source_timestamp_mode = false;
        self.live_audio_source_us = None;
        self.live_video_source_us = None;
    }

    pub(crate) fn finish_logo_fade(&mut self, fade: LogoFade) {
        if fade.fade_out {
            self.logo_opacity = 0.0;
        } else if fade.fade_in {
            self.logo_opacity = 1.0;
        }
    }
}

/// Plays one file into the continuous output timeline.
///
/// Input PTS are replaced with continuous timeline PTS. If only one media type
/// exists, the missing counterpart is synthesized.
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub(crate) fn play_clip<O: FrameOutput>(
    path: &str,
    cfg: &OutputConfig,
    timeline: &mut Timeline,
    output: &mut O,
    seek_seconds: Option<f64>,
    duration_seconds: Option<f64>,
    subtitles_media_path: Option<&str>,
    logo_fade: LogoFade,
    playback_control: &PlaybackControl,
) -> Result<()> {
    play_clip_with_external_audio(
        path,
        None,
        cfg,
        timeline,
        output,
        seek_seconds,
        duration_seconds,
        subtitles_media_path,
        logo_fade,
        playback_control,
    )
}

/// Plays a video source with an optional external audio source. The audio input
/// is decoded on demand while video advances, so encoded outputs receive
/// timestamp-interleaved audio/video packets.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn play_clip_with_external_audio<O: FrameOutput>(
    path: &str,
    external_audio_path: Option<&str>,
    cfg: &OutputConfig,
    timeline: &mut Timeline,
    output: &mut O,
    seek_seconds: Option<f64>,
    duration_seconds: Option<f64>,
    subtitles_media_path: Option<&str>,
    logo_fade: LogoFade,
    playback_control: &PlaybackControl,
) -> Result<()> {
    play_clip_with_source_options(
        path,
        external_audio_path,
        &Default::default(),
        cfg,
        timeline,
        output,
        seek_seconds,
        duration_seconds,
        subtitles_media_path,
        logo_fade,
        playback_control,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn play_clip_with_source_options<O: FrameOutput>(
    path: &str,
    external_audio_path: Option<&str>,
    input_options: &crate::SourceInputOptions,
    cfg: &OutputConfig,
    timeline: &mut Timeline,
    output: &mut O,
    seek_seconds: Option<f64>,
    duration_seconds: Option<f64>,
    subtitles_media_path: Option<&str>,
    logo_fade: LogoFade,
    playback_control: &PlaybackControl,
) -> Result<()> {
    play_clip_with_audio_track(
        path,
        external_audio_path,
        input_options,
        cfg,
        timeline,
        output,
        seek_seconds,
        duration_seconds,
        subtitles_media_path,
        logo_fade,
        playback_control,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn play_clip_with_audio_track<O: FrameOutput>(
    path: &str,
    external_audio_path: Option<&str>,
    input_options: &crate::SourceInputOptions,
    cfg: &OutputConfig,
    timeline: &mut Timeline,
    output: &mut O,
    seek_seconds: Option<f64>,
    duration_seconds: Option<f64>,
    subtitles_media_path: Option<&str>,
    logo_fade: LogoFade,
    playback_control: &PlaybackControl,
    audio_track: Option<usize>,
) -> Result<()> {
    let source_is_live = is_live_input(path);
    // Playlist timing can carry a source offset. Live transports have no
    // stable timeline to seek in, so always begin at their current edge.
    let source_seek_seconds = (!source_is_live).then_some(seek_seconds).flatten();
    let logo_fade_plan = LogoFadePlan::new(timeline.video_pts, duration_seconds, cfg, logo_fade);
    let copy_audio_path = external_audio_path
        .filter(|_| audio_track.is_some() && should_loop_input(source_is_live, duration_seconds));
    let mut external_audio = external_audio_path
        .filter(|_| copy_audio_path.is_none())
        .map(|audio_path| {
            ExternalAudioInput::open(
                audio_path,
                cfg,
                timeline,
                seek_seconds,
                duration_seconds,
                playback_control,
                audio_track,
                None,
                None,
            )
            .with_context(|| format!("failed to open external audio {audio_path} for {path}"))
        })
        .transpose()?;

    let result = if should_loop_input(source_is_live, duration_seconds) {
        let duration_seconds = duration_seconds.expect("checked by should_loop_input");
        play_looped_clip(
            path,
            input_options,
            cfg,
            timeline,
            output,
            source_seek_seconds,
            duration_seconds,
            subtitles_media_path,
            logo_fade_plan,
            playback_control,
            external_audio.as_mut(),
            copy_audio_path,
            audio_track,
        )
    } else {
        let ictx = input_options.open(path, Some(playback_control))?;
        play_opened_input(
            path,
            ictx,
            cfg,
            timeline,
            output,
            InputPlaybackOptions {
                input_options: Some(input_options),
                seek_seconds: source_seek_seconds,
                duration_seconds,
                subtitles_media_path,
                logo_fade_plan,
                playback_control,
                preserve_source_timestamps: false,
                audio_track,
            },
            external_audio.as_mut(),
        )
    };

    if result.is_ok() {
        logo_fade_plan.finish(timeline);
    }

    result
}

fn selected_video_stream(
    input: &format::context::Input,
    copy: bool,
) -> Option<format::stream::Stream<'_>> {
    if copy {
        input
            .streams()
            .find(|stream| stream.parameters().medium() == media::Type::Video)
    } else {
        input.streams().best(media::Type::Video)
    }
}

fn should_loop_input(source_is_live: bool, duration_seconds: Option<f64>) -> bool {
    !source_is_live && duration_seconds.is_some_and(|duration| duration > 0.0)
}

#[allow(clippy::too_many_arguments)]
fn play_looped_clip<O: FrameOutput>(
    path: &str,
    input_options: &crate::SourceInputOptions,
    cfg: &OutputConfig,
    timeline: &mut Timeline,
    output: &mut O,
    seek_seconds: Option<f64>,
    duration_seconds: f64,
    subtitles_media_path: Option<&str>,
    logo_fade_plan: LogoFadePlan,
    playback_control: &PlaybackControl,
    mut external_audio: Option<&mut ExternalAudioInput>,
    copy_audio_path: Option<&str>,
    audio_track: Option<usize>,
) -> Result<()> {
    if !duration_seconds.is_finite() {
        return Err(anyhow!("clip duration must be a finite number"));
    }

    let mut remaining = duration_seconds;
    let mut first_iteration = true;
    let mut iterations = 0_u32;
    let minimum_progress =
        (1.0 / f64::from(cfg.frame_rate())).min(1.0 / f64::from(cfg.sample_rate));

    while should_play_loop_iteration(first_iteration, remaining, minimum_progress) {
        check_playback_control(playback_control)?;
        let before_video_pts = timeline.video_pts;
        let before_audio_pts = timeline.audio_pts;
        let ictx = input_options.open(path, Some(playback_control))?;
        let seek = first_iteration.then_some(seek_seconds).flatten();
        let mut copy_audio = copy_audio_path
            .map(|audio_path| {
                let origin = selected_video_stream(&ictx, true)
                    .as_ref()
                    .and_then(pipeline::stream_start_us)
                    .unwrap_or(0);

                ExternalAudioInput::open(
                    audio_path,
                    cfg,
                    timeline,
                    seek,
                    Some(remaining),
                    playback_control,
                    audio_track,
                    Some(origin),
                    Some(input_options),
                )
                .with_context(|| format!("failed to open HLS audio {audio_path} for {path}"))
            })
            .transpose()?;

        play_opened_input(
            path,
            ictx,
            cfg,
            timeline,
            output,
            InputPlaybackOptions {
                input_options: Some(input_options),
                seek_seconds: seek,
                duration_seconds: Some(remaining),
                subtitles_media_path: first_iteration.then_some(subtitles_media_path).flatten(),
                logo_fade_plan,
                playback_control,
                preserve_source_timestamps: false,
                audio_track,
            },
            copy_audio.as_mut().or(external_audio.as_deref_mut()),
        )?;

        let elapsed = elapsed_timeline_seconds(cfg, timeline, before_video_pts, before_audio_pts);

        if elapsed <= minimum_progress {
            return Err(anyhow!(
                "{path} did not advance the playout timeline while looping to the requested duration"
            ));
        }

        remaining -= elapsed;
        first_iteration = false;
        iterations += 1;

        if remaining >= MIN_LOOP_REMAINING_SECONDS {
            debug!(
                channel = cfg.channel_id.unwrap_or_default();
                "looping {path} to fill requested duration; iteration {iterations}, remaining {:.6} s",
                remaining
            );
        }
    }

    Ok(())
}

fn should_play_loop_iteration(
    first_iteration: bool,
    remaining: f64,
    minimum_progress: f64,
) -> bool {
    if first_iteration {
        remaining > minimum_progress
    } else {
        remaining >= MIN_LOOP_REMAINING_SECONDS
    }
}

fn elapsed_timeline_seconds(
    cfg: &OutputConfig,
    timeline: &Timeline,
    before_video_pts: i64,
    before_audio_pts: i64,
) -> f64 {
    let video_elapsed =
        (timeline.video_pts - before_video_pts).max(0) as f64 / f64::from(cfg.frame_rate());
    let audio_elapsed =
        (timeline.audio_pts - before_audio_pts).max(0) as f64 / f64::from(cfg.sample_rate);

    video_elapsed.max(audio_elapsed)
}

fn selected_audio_stream(
    input: &format::context::Input,
    ordinal: Option<usize>,
) -> Option<format::stream::Stream<'_>> {
    match ordinal {
        Some(ordinal) => input
            .streams()
            .filter(|stream| stream.parameters().medium() == media::Type::Audio)
            .nth(ordinal),
        None => input.streams().best(media::Type::Audio),
    }
}

pub(crate) struct InputPlaybackOptions<'a> {
    pub(crate) input_options: Option<&'a crate::SourceInputOptions>,
    pub(crate) seek_seconds: Option<f64>,
    pub(crate) duration_seconds: Option<f64>,
    pub(crate) subtitles_media_path: Option<&'a str>,
    pub(crate) logo_fade_plan: LogoFadePlan,
    pub(crate) playback_control: &'a PlaybackControl,
    pub(crate) preserve_source_timestamps: bool,
    pub(crate) audio_track: Option<usize>,
}

#[derive(Clone, Copy, Default)]
struct MediaFadePlan {
    video_end_pts: Option<i64>,
    audio_end_pts: Option<i64>,
    video_frames: i64,
    audio_samples: i64,
}

impl MediaFadePlan {
    fn for_trimmed_clip(
        requested_duration_us: Option<i64>,
        seek_us: i64,
        source_duration_us: Option<i64>,
        timeline: &Timeline,
        cfg: &OutputConfig,
    ) -> Self {
        let Some(requested_duration_us) = requested_duration_us else {
            return Self::default();
        };
        let Some(source_duration_us) = source_duration_us else {
            return Self::default();
        };

        let scheduled_out_us = seek_us.saturating_add(requested_duration_us);

        if (scheduled_out_us - source_duration_us).abs() <= MEDIA_DURATION_TOLERANCE_US {
            return Self::default();
        }

        Self {
            video_end_pts: Some(
                timeline.video_pts
                    + requested_duration_us.rescale_with(
                        Rational(1, 1_000_000),
                        cfg.video_time_base,
                        Rounding::Up,
                    ),
            ),
            audio_end_pts: Some(
                timeline.audio_pts
                    + div_ceil(
                        i128::from(requested_duration_us) * i128::from(cfg.sample_rate),
                        1_000_000,
                    ) as i64,
            ),
            video_frames: (MEDIA_FADE_SECONDS * f64::from(cfg.frame_rate()))
                .round()
                .max(1.0) as i64,
            audio_samples: (MEDIA_FADE_SECONDS * f64::from(cfg.sample_rate))
                .round()
                .max(1.0) as i64,
        }
    }

    fn video_opacity_at(self, pts: i64) -> f32 {
        self.video_end_pts.map_or(1.0, |end_pts| {
            ((end_pts - pts).max(0) as f64 / self.video_frames as f64).clamp(0.0, 1.0) as f32
        })
    }

    fn audio_gain_at(self, pts: i64) -> f32 {
        self.audio_end_pts.map_or(1.0, |end_pts| {
            ((end_pts - pts).max(0) as f64 / self.audio_samples as f64).clamp(0.0, 1.0) as f32
        })
    }

    fn for_external_audio_trim(
        requested_duration_us: Option<i64>,
        seek_us: i64,
        source_duration_us: Option<i64>,
        timeline: &Timeline,
        cfg: &OutputConfig,
    ) -> Self {
        let (Some(requested_duration_us), Some(source_duration_us)) =
            (requested_duration_us, source_duration_us)
        else {
            return Self::default();
        };

        let scheduled_out_us = seek_us.saturating_add(requested_duration_us);

        if scheduled_out_us.saturating_add(MEDIA_DURATION_TOLERANCE_US) >= source_duration_us {
            return Self::default();
        }

        Self {
            audio_end_pts: Some(
                timeline.audio_pts
                    + div_ceil(
                        i128::from(requested_duration_us) * i128::from(cfg.sample_rate),
                        1_000_000,
                    ) as i64,
            ),
            audio_samples: (MEDIA_FADE_SECONDS * f64::from(cfg.sample_rate))
                .round()
                .max(1.0) as i64,
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct LogoFadePlan {
    fade_in: bool,
    fade_out: bool,
    start_pts: i64,
    end_pts: Option<i64>,
    frames: i64,
}

impl LogoFadePlan {
    pub(crate) fn none(start_pts: i64, cfg: &OutputConfig) -> Self {
        Self::new(start_pts, None, cfg, LogoFade::default())
    }

    fn new(
        start_pts: i64,
        duration_seconds: Option<f64>,
        cfg: &OutputConfig,
        fade: LogoFade,
    ) -> Self {
        let end_pts = duration_seconds
            .filter(|duration| duration.is_finite() && *duration > 0.0)
            .map(|duration| start_pts + (duration * f64::from(cfg.frame_rate())).ceil() as i64);

        Self {
            fade_in: fade.fade_in,
            fade_out: fade.fade_out,
            start_pts,
            end_pts,
            frames: (LOGO_FADE_SECONDS * f64::from(cfg.frame_rate()))
                .round()
                .max(1.0) as i64,
        }
    }

    fn with_end_pts(mut self, end_pts: Option<i64>) -> Self {
        if self.end_pts.is_none() {
            self.end_pts = end_pts;
        }
        self
    }

    fn opacity_at(self, pts: i64, current_opacity: f64) -> f64 {
        let mut opacity = current_opacity;

        if self.fade_in {
            let elapsed = (pts - self.start_pts).max(0);
            opacity = (elapsed as f64 / self.frames as f64).clamp(0.0, 1.0);
        }

        if self.fade_out
            && let Some(end_pts) = self.end_pts
        {
            let remaining = (end_pts - pts).max(0);
            opacity = opacity.min((remaining as f64 / self.frames as f64).clamp(0.0, 1.0));
        }

        opacity
    }

    fn finish(self, timeline: &mut Timeline) {
        timeline.finish_logo_fade(LogoFade {
            fade_in: self.fade_in,
            fade_out: self.fade_out,
        });
    }
}

pub(crate) fn play_opened_input<O: FrameOutput>(
    label: &str,
    mut ictx: format::context::Input,
    cfg: &OutputConfig,
    timeline: &mut Timeline,
    output: &mut O,
    options: InputPlaybackOptions<'_>,
    external_audio: Option<&mut ExternalAudioInput>,
) -> Result<()> {
    timeline.source_timestamp_mode = options.preserve_source_timestamps;
    timeline.live_audio_source_us = None;
    timeline.live_video_source_us = None;
    let seek_seconds = (!is_live_input(label))
        .then_some(options.seek_seconds)
        .flatten();
    let seek_us = seek_seconds.map(seconds_to_microseconds).unwrap_or(0);
    let (has_video, embedded_audio, video_has_invalid_time_base, audio_has_invalid_time_base) = {
        let video_stream = selected_video_stream(&ictx, options.audio_track.is_some());
        let audio_stream = selected_audio_stream(&ictx, options.audio_track);
        let video_has_invalid_time_base = video_stream
            .as_ref()
            .is_some_and(|stream| !has_valid_time_base(stream.time_base()));
        let audio_has_invalid_time_base = audio_stream
            .as_ref()
            .is_some_and(|stream| !has_valid_time_base(stream.time_base()));
        (
            video_stream.is_some(),
            audio_stream.is_some(),
            video_has_invalid_time_base,
            audio_has_invalid_time_base,
        )
    };
    let has_audio = embedded_audio || external_audio.is_some();
    // An external track replaces the embedded one, so only its own decoder
    // needs a valid audio time base. Do not reject a valid video because an
    // unused embedded audio stream is malformed.
    let has_invalid_time_base =
        video_has_invalid_time_base || (external_audio.is_none() && audio_has_invalid_time_base);
    if !has_video && !has_audio {
        return Err(anyhow!("{label} contains no audio or video stream"));
    }

    let selected_video_index = options
        .audio_track
        .and_then(|_| selected_video_stream(&ictx, true))
        .map(|stream| stream.index());
    let selected_audio_index =
        selected_audio_stream(&ictx, options.audio_track).map(|stream| stream.index());
    let source_origin_us = if timeline.source_timestamp_mode {
        0
    } else {
        ictx.streams()
            .filter(|stream| {
                matches!(
                    stream.parameters().medium(),
                    media::Type::Video | media::Type::Audio
                )
            })
            .filter(|stream| {
                if stream.parameters().medium() == media::Type::Video {
                    return selected_video_index.is_none_or(|index| stream.index() == index);
                }

                external_audio.is_none()
                    && (options.audio_track.is_none()
                        || selected_audio_index == Some(stream.index()))
            })
            .filter_map(|stream| pipeline::stream_start_us(&stream))
            .min()
            .unwrap_or(0)
    };

    let prefetched = if let Some(seek_seconds) = seek_seconds {
        if has_invalid_time_base {
            return Err(anyhow!(
                "cannot seek {label}: its selected stream has an invalid time base"
            ));
        }
        seek::prepare(
            &mut ictx,
            label,
            seek_seconds,
            source_origin_us,
            selected_audio_index.filter(|_| external_audio.is_none()),
            options.playback_control,
            options.input_options,
        )?
    } else {
        Vec::new()
    };

    let video_stream = selected_video_stream(&ictx, options.audio_track.is_some());
    let audio_stream = selected_audio_stream(&ictx, options.audio_track);

    let duration_us = options.duration_seconds.map(seconds_to_microseconds);
    let video_limit_pts = duration_us.map(|duration_us| {
        timeline.video_pts
            + duration_us.rescale_with(Rational(1, 1_000_000), cfg.video_time_base, Rounding::Up)
    });
    let audio_limit_pts = duration_us.map(|duration_us| {
        timeline.audio_pts
            + div_ceil(
                i128::from(duration_us) * i128::from(cfg.sample_rate),
                1_000_000,
            ) as i64
    });

    let video_duration_us = video_stream.as_ref().and_then(|stream| {
        stream_duration_us(stream).map(|duration| {
            duration.saturating_add(
                pipeline::stream_start_us(stream)
                    .unwrap_or(source_origin_us)
                    .saturating_sub(source_origin_us),
            )
        })
    });
    // HLS often only reports the duration on the playlist. Bound the
    // separate audio decoder to this iteration so EOF padding cannot
    // consume the remainder of a repeated video slot.
    let video_duration_us = video_duration_us.or_else(|| {
        (options.audio_track.is_some()
            && external_audio.is_some()
            && has_video
            && ictx.duration() > 0)
            .then(|| ictx.duration())
    });
    let audio_duration_us = audio_stream.as_ref().and_then(|stream| {
        stream_duration_us(stream).map(|duration| {
            duration.saturating_add(
                pipeline::stream_start_us(stream)
                    .unwrap_or(source_origin_us)
                    .saturating_sub(source_origin_us),
            )
        })
    });
    let declared_subtitle_duration_us = if video_stream.is_some() {
        video_duration_us
    } else {
        audio_duration_us
    }
    .or_else(|| (ictx.duration() > 0).then(|| ictx.duration()));
    let subtitle_end_ms =
        subtitle_source_end_ms(seek_us, duration_us, declared_subtitle_duration_us);
    let video_end_pts = video_duration_us.map(|duration_us| {
        let duration_us = duration_us.saturating_sub(seek_us);
        timeline.video_pts
            + duration_us.rescale_with(Rational(1, 1_000_000), cfg.video_time_base, Rounding::Up)
    });
    let audio_end_pts = (external_audio.is_none())
        .then_some(audio_duration_us)
        .flatten()
        .map(|duration_us| {
            let duration_us = duration_us.saturating_sub(seek_us);
            timeline.audio_pts
                + div_ceil(
                    i128::from(duration_us) * i128::from(cfg.sample_rate),
                    1_000_000,
                ) as i64
        });
    let audio_padding_end_pts = match (video_duration_us, audio_duration_us) {
        (Some(video_duration), Some(audio_duration))
            if audio_duration.saturating_add(MEDIA_DURATION_TOLERANCE_US) < video_duration =>
        {
            audio_end_pts
        }
        _ => None,
    }
    .filter(|_| !timeline.source_timestamp_mode);
    let video_padding_end_pts = if !has_video && embedded_audio {
        Some(timeline.video_pts)
    } else {
        match (video_duration_us, audio_duration_us) {
            (Some(video_duration), Some(audio_duration))
                if video_duration.saturating_add(MEDIA_DURATION_TOLERANCE_US) < audio_duration =>
            {
                video_end_pts
            }
            _ => None,
        }
    };
    let logo_fade_plan = options
        .logo_fade_plan
        .with_end_pts(video_limit_pts.or(video_end_pts));
    let media_fade_plan = MediaFadePlan::for_trimmed_clip(
        duration_us,
        seek_us,
        video_duration_us.or(audio_duration_us),
        timeline,
        cfg,
    );

    let video = video_stream.as_ref().map(pipeline::StreamSpec::new);
    let audio = audio_stream
        .as_ref()
        .filter(|_| external_audio.is_none())
        .map(pipeline::StreamSpec::new);

    pipeline::play(
        label,
        ictx,
        cfg,
        timeline,
        output,
        options,
        external_audio,
        pipeline::Plan {
            video,
            audio,
            has_audio,
            seek_us,
            source_origin_us,
            subtitle_end_ms,
            video_limit_pts,
            audio_limit_pts,
            video_end_pts,
            audio_end_pts,
            audio_padding_end_pts,
            video_padding_end_pts,
            logo_fade_plan,
            media_fade_plan,
        },
        prefetched,
    )
}

/// Use the earlier source boundary, independently of rounded output frame rates.
fn subtitle_source_end_ms(
    seek_us: i64,
    requested_duration_us: Option<i64>,
    declared_duration_us: Option<i64>,
) -> Option<i64> {
    let requested_end = requested_duration_us.map(|duration| seek_us.saturating_add(duration));
    let end_us = match (requested_end, declared_duration_us) {
        (Some(requested), Some(declared)) => Some(requested.min(declared)),
        (requested, declared) => requested.or(declared),
    };

    end_us.map(|end| end.max(0) / 1_000)
}

fn seek_input_at(
    ictx: &mut format::context::Input,
    seek_seconds: f64,
    origin_us: i64,
) -> Result<()> {
    if !seek_seconds.is_finite() || seek_seconds < 0.0 {
        return Err(anyhow!("seek position must be a non-negative number"));
    }

    let seek_ts = seconds_to_microseconds(seek_seconds).saturating_add(origin_us);
    ictx.seek(seek_ts, ..seek_ts)
        .or_else(|_| ictx.seek(seek_ts, ..))
        .with_context(|| format!("failed to seek first input to {seek_seconds:.3} seconds"))
}

fn seconds_to_microseconds(seconds: f64) -> i64 {
    (seconds * 1_000_000.0).round().max(0.0) as i64
}

#[allow(clippy::too_many_arguments)]
fn finish_video<O: FrameOutput>(
    cfg: &OutputConfig,
    audio_padding_end_pts: Option<i64>,
    video: &mut Option<VideoDecoder>,
    timeline: &mut Timeline,
    output: &mut O,
    decoded_frames: &mut i64,
    decoded_audio_samples: &mut i64,
    finished: &mut bool,
    limit_pts: Option<i64>,
    logo_fade_plan: LogoFadePlan,
    media_fade_plan: MediaFadePlan,
    playback_control: &PlaybackControl,
    synthesize_silence: bool,
    mut external_audio: Option<&mut ExternalAudioInput>,
) -> Result<()> {
    if *finished {
        return Ok(());
    }

    if let Some(video) = video.as_mut() {
        video.recovery.start_drain(&mut video.decoder)?;
        receive_video_frames(
            cfg,
            audio_padding_end_pts,
            video,
            timeline,
            output,
            decoded_frames,
            limit_pts,
            logo_fade_plan,
            media_fade_plan,
            playback_control,
        )?;

        if synthesize_silence {
            synchronize_silence_to_video(cfg, timeline, output, playback_control)?;
        } else if let Some(external_audio) = external_audio.as_deref_mut() {
            external_audio.decode_until(
                cfg,
                timeline,
                output,
                Some(audio_pts_for_video_position(cfg, timeline, None)),
                decoded_audio_samples,
                playback_control,
            )?;
        }
    }
    repeat_single_video_frame_to_limit(
        cfg,
        audio_padding_end_pts,
        video,
        timeline,
        output,
        decoded_frames,
        decoded_audio_samples,
        limit_pts,
        logo_fade_plan,
        media_fade_plan,
        playback_control,
        synthesize_silence,
        external_audio,
    )?;
    output.video_decoded()?;
    *finished = true;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn repeat_single_video_frame_to_limit<O: FrameOutput>(
    cfg: &OutputConfig,
    audio_padding_end_pts: Option<i64>,
    video: &mut Option<VideoDecoder>,
    timeline: &mut Timeline,
    output: &mut O,
    decoded_frames: &mut i64,
    decoded_audio_samples: &mut i64,
    limit_pts: Option<i64>,
    logo_fade_plan: LogoFadePlan,
    media_fade_plan: MediaFadePlan,
    playback_control: &PlaybackControl,
    synthesize_silence: bool,
    mut external_audio: Option<&mut ExternalAudioInput>,
) -> Result<()> {
    let Some(limit_pts) = limit_pts else {
        return Ok(());
    };
    let Some(video) = video.as_mut() else {
        return Ok(());
    };
    let repeat_frames = single_frame_repeat_frames(*decoded_frames, timeline.video_pts, limit_pts);

    if repeat_frames == 0 {
        return Ok(());
    }

    let Some(frame) = video.last_output_frame.as_ref() else {
        return Ok(());
    };
    let pristine = reference_video_frame(frame)?;

    debug!(
        channel = cfg.channel_id.unwrap_or_default();
        "holding single decoded video frame for {repeat_frames} frame(s) ({:.6} s)",
        repeat_frames as f64 / f64::from(video.output_fps)
    );

    while timeline.video_pts < limit_pts {
        check_playback_control(playback_control)?;
        let frame = reference_video_frame(&pristine)?;
        encode_composited_frame(
            frame,
            video,
            timeline,
            media_fade_plan,
            logo_fade_plan,
            output,
            decoded_frames,
            None,
        )?;

        synchronize_finished_audio(
            cfg,
            timeline,
            output,
            audio_padding_end_pts,
            playback_control,
        )?;

        if synthesize_silence {
            synchronize_silence_to_video(cfg, timeline, output, playback_control)?;
        } else if let Some(external_audio) = external_audio.as_deref_mut() {
            external_audio.decode_until(
                cfg,
                timeline,
                output,
                Some(audio_pts_for_video_position(cfg, timeline, None)),
                decoded_audio_samples,
                playback_control,
            )?;
        }
    }

    Ok(())
}

fn single_frame_repeat_frames(decoded_frames: i64, video_pts: i64, limit_pts: i64) -> i64 {
    if decoded_frames == 1 && video_pts < limit_pts {
        limit_pts - video_pts
    } else {
        0
    }
}

/// Returns the audio position that matches the current video frame. An
/// external audio track must only be decoded this far while video advances;
/// decoding it up to the clip end first lets desktop audio outrun the image.
fn audio_pts_for_video_position(
    cfg: &OutputConfig,
    timeline: &Timeline,
    limit_pts: Option<i64>,
) -> i64 {
    let position =
        timeline
            .video_pts
            .rescale_with(cfg.video_time_base, cfg.audio_time_base, Rounding::Up);
    limit_pts.map_or(position, |limit| position.min(limit))
}

fn stream_duration_us(stream: &format::stream::Stream) -> Option<i64> {
    if stream.duration() > 0 && has_valid_time_base(stream.time_base()) {
        return Some(
            stream
                .duration()
                .rescale(stream.time_base(), Rational(1, 1_000_000)),
        );
    }

    let metadata = stream.metadata();
    metadata
        .get("DURATION")
        .or_else(|| metadata.get("duration"))
        .and_then(parse_duration_us)
}

fn parse_duration_us(duration: &str) -> Option<i64> {
    let mut parts = duration.split(':');
    let hours = parts.next()?.parse::<f64>().ok()?;
    let minutes = parts.next()?.parse::<f64>().ok()?;
    let seconds = parts.next()?.parse::<f64>().ok()?;

    if parts.next().is_some() {
        return None;
    }

    let duration_us = ((hours * 3_600.0 + minutes * 60.0 + seconds) * 1_000_000.0).round();
    (duration_us > 0.0).then_some(duration_us as i64)
}

#[allow(clippy::too_many_arguments)]
fn receive_video_frames<O: FrameOutput>(
    cfg: &OutputConfig,
    audio_padding_end_pts: Option<i64>,
    video: &mut VideoDecoder,
    timeline: &mut Timeline,
    output: &mut O,
    decoded_frames: &mut i64,
    limit_pts: Option<i64>,
    logo_fade_plan: LogoFadePlan,
    media_fade_plan: MediaFadePlan,
    playback_control: &PlaybackControl,
) -> Result<()> {
    let mut raw = frame::Video::empty();

    while video.recovery.receive(&mut video.decoder, &mut raw)? {
        if let Some(diagnostics) = output.input_diagnostics() {
            diagnostics.video_decoded();
        }

        check_playback_control(playback_control)?;

        if limit_pts.is_some_and(|limit| timeline.video_pts >= limit) {
            return Ok(());
        }

        if is_before_trim_start(
            raw.timestamp().or_else(|| raw.pts()),
            video.frame_rate_converter.input_time_base,
            video.trim_start_us,
        ) {
            continue;
        }

        let timestamp = raw.timestamp().or_else(|| raw.pts());
        // Repair discontinuities before frame-rate conversion can expand one
        // bad timestamp into seconds of duplicate frames and discard the tail.
        let timestamp =
            if timeline.source_timestamp_mode && video.frame_rate_converter.timestamps_reliable {
                let normalized = video.normalize_live_timestamp(
                    timestamp,
                    timeline.live_audio_source_us,
                    cfg.channel_id.unwrap_or_default(),
                );
                timeline.live_video_source_us = normalized.map(|pts| {
                    pts.rescale(
                        video.frame_rate_converter.input_time_base,
                        Rational(1, 1_000_000),
                    )
                    .saturating_add(video.source_frame_duration_us)
                });

                normalized
            } else {
                timestamp
            };
        let source_pts = timestamp.map(|pts| {
            pts.rescale(
                video.frame_rate_converter.input_time_base,
                video.output_fps.invert(),
            )
        });
        if !timeline.source_timestamp_mode
            && video.recovery.errors() != 0
            && video.frame_rate_converter.first_timestamp.is_none()
        {
            // A damaged first frame must not move the origin of the file.
            video.frame_rate_converter.first_timestamp = video
                .file_start_pts
                .zip(timestamp)
                .map(|(start, pts)| start.min(pts));
        }

        let output_frames = video.frame_rate_converter.output_frames(timestamp);
        if output_frames == 0 {
            continue;
        }

        let pristine = benchmark::measure(Stage::Scale, || {
            video
                .scale_frame(&raw, cfg)
                .map(|scaled| video.scale.letterbox(scaled))
        })?;
        // Only the first decoded frame can become the single-frame repeat
        // source. Keep its pristine buffer referenced; copy-on-write below
        // allocates another buffer only if compositing changes its pixels.
        if *decoded_frames == 0 {
            video.last_output_frame = Some(reference_video_frame(&pristine)?);
        }

        if output_frames == 1 {
            // Pass the scaler result directly. The compositing helper keeps
            // it shared when possible and handles copy-on-write when the
            // single-frame repeat source or another owner aliases it.
            check_playback_control(playback_control)?;

            if limit_pts.is_some_and(|limit| timeline.video_pts >= limit) {
                return Ok(());
            }
            encode_composited_frame(
                pristine,
                video,
                timeline,
                media_fade_plan,
                logo_fade_plan,
                output,
                decoded_frames,
                source_pts,
            )?;
            synchronize_finished_audio(
                cfg,
                timeline,
                output,
                audio_padding_end_pts,
                playback_control,
            )?;
        } else {
            // Frame-rate up-conversion can share the pristine pixels. The
            // compositing helper requests a writable buffer only when an
            // active effect actually changes them.
            for index in 0..output_frames {
                check_playback_control(playback_control)?;

                if limit_pts.is_some_and(|limit| timeline.video_pts >= limit) {
                    return Ok(());
                }

                let frame = reference_video_frame(&pristine)?;
                encode_composited_frame(
                    frame,
                    video,
                    timeline,
                    media_fade_plan,
                    logo_fade_plan,
                    output,
                    decoded_frames,
                    source_pts.map(|pts| pts - (output_frames - 1 - index)),
                )?;
                synchronize_finished_audio(
                    cfg,
                    timeline,
                    output,
                    audio_padding_end_pts,
                    playback_control,
                )?;
            }
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn encode_composited_frame<O: FrameOutput>(
    mut frame: frame::Video,
    video: &mut VideoDecoder,
    timeline: &mut Timeline,
    media_fade_plan: MediaFadePlan,
    logo_fade_plan: LogoFadePlan,
    output: &mut O,
    decoded_frames: &mut i64,
    source_pts: Option<i64>,
) -> Result<()> {
    video
        .runtime_text
        .update(timeline.video_pts, timeline.text_pts);
    let video_opacity = media_fade_plan.video_opacity_at(timeline.video_pts);
    let changes_pixels = video_frame_needs_write(
        video_opacity,
        false,
        !output.retains_text_overlays() && video.text.is_some(),
        !output.retains_text_overlays() && video.runtime_text.overlay.is_some(),
    );

    if changes_pixels {
        make_video_frame_writable(&mut frame)?;
    }
    apply_video_fade(&mut frame, video_opacity);
    apply_overlays(&mut frame, video, timeline, logo_fade_plan, output);
    frame.set_pts(Some(if timeline.source_timestamp_mode {
        source_pts.unwrap_or(timeline.video_pts)
    } else {
        timeline.video_pts
    }));
    output.set_frame_timeline(timeline);
    output.encode_video(&frame)?;
    let output_position_ms = frame.pts().unwrap_or(timeline.video_pts).rescale_with(
        video.output_fps.invert(),
        Rational(1, 1_000),
        Rounding::Zero,
    );
    output.advance_vtt_subtitles(output_position_ms)?;
    video.last_composited_frame = Some(frame);
    timeline.video_pts += 1;
    *decoded_frames += 1;
    Ok(())
}

fn video_frame_needs_write(
    opacity: f32,
    has_logo: bool,
    has_static_text: bool,
    has_runtime_text: bool,
) -> bool {
    opacity < 1.0 || has_logo || has_static_text || has_runtime_text
}

fn apply_overlays(
    frame: &mut frame::Video,
    video: &mut VideoDecoder,
    timeline: &mut Timeline,
    logo_fade_plan: LogoFadePlan,
    output: &mut impl FrameOutput,
) {
    let opacity = logo_fade_plan.opacity_at(timeline.video_pts, timeline.logo_opacity);
    timeline.logo_opacity = opacity;

    output.set_logo_opacity(opacity);

    output.apply_text_overlays(
        frame,
        [
            video.text.snapshot(timeline.video_pts, timeline.text_pts),
            video
                .runtime_text
                .overlay
                .snapshot(timeline.video_pts, timeline.text_pts),
        ],
    );

    timeline.text_pts += 1;
}

/// Fades the decoded video toward limited-range YUV black before overlays are
/// blended, so logos and text remain fully visible during a clipped end.
fn apply_video_fade(frame: &mut frame::Video, opacity: f32) {
    if opacity >= 1.0 {
        return;
    }

    for plane in 0..frame.planes() {
        let target = if plane == 0 { 16.0 } else { 128.0 };
        let width = if plane == 0 {
            frame.width()
        } else {
            frame.width() / 2
        } as usize;
        let height = if plane == 0 {
            frame.height()
        } else {
            frame.height() / 2
        } as usize;
        let stride = frame.stride(plane);
        let data = frame.data_mut(plane);

        for row in data.chunks_mut(stride).take(height) {
            for sample in &mut row[..width] {
                *sample = (*sample as f32 * opacity + target * (1.0 - opacity)).round() as u8;
            }
        }
    }
}

fn apply_audio_fade(frame: &mut frame::Audio, start_pts: i64, fade: MediaFadePlan) {
    if fade.audio_end_pts.is_none() {
        return;
    }

    for plane in 0..frame.planes() {
        for (sample_index, sample) in frame.plane_mut::<f32>(plane).iter_mut().enumerate() {
            *sample *= fade.audio_gain_at(start_pts + sample_index as i64);
        }
    }
}

fn receive_audio_frames<O: FrameOutput>(
    audio: &mut AudioDecoder,
    timeline: &mut Timeline,
    output: &mut O,
    decoded_samples: &mut i64,
    limit_pts: Option<i64>,
    media_fade_plan: MediaFadePlan,
    playback_control: &PlaybackControl,
) -> Result<()> {
    let mut raw = frame::Audio::empty();

    loop {
        check_playback_control(playback_control)?;
        if limit_pts.is_some_and(|limit| timeline.audio_pts >= limit) {
            return Ok(());
        }
        let Some((mut converted, source_pts)) = audio.next_output_frame(
            &mut raw,
            output,
            timeline.source_timestamp_mode,
            playback_control,
        )?
        else {
            break;
        };

        if audio.recovery_padding > 0 {
            let padding = limit_pts.map_or(audio.recovery_padding, |limit| {
                audio
                    .recovery_padding
                    .min(limit.saturating_sub(timeline.audio_pts))
            });
            write_silence(
                converted.rate(),
                converted.channel_layout(),
                timeline,
                output,
                padding,
            )?;
            audio.recovery_padding -= padding;

            if limit_pts.is_some_and(|limit| timeline.audio_pts >= limit) {
                audio.pending_output = Some((converted, source_pts));

                return Ok(());
            }
        }

        let samples = retain_audio_tail(
            audio,
            &mut converted,
            timeline.audio_pts,
            limit_pts,
            source_pts,
        )?;
        let source_pts = if timeline.source_timestamp_mode {
            source_pts.map(|pts| {
                let rate = i64::from(converted.rate());
                let reference_pts = timeline.live_video_source_us.map(|pts| {
                    pts.rescale(Rational(1, 1_000_000), Rational(1, converted.rate() as i32))
                });
                let update = audio.live_timestamps.normalize_with_reference(
                    pts,
                    samples,
                    rate as f64,
                    reference_pts,
                    Instant::now(),
                );
                update.log_correction(
                    "decode",
                    "audio",
                    pts,
                    f64::from(converted.rate()),
                    audio.channel_id,
                );
                timeline.live_audio_source_us = Some(
                    update
                        .pts
                        .saturating_add(samples)
                        .rescale(Rational(1, converted.rate() as i32), Rational(1, 1_000_000)),
                );

                update.pts
            })
        } else {
            source_pts
        };
        apply_audio_fade(&mut converted, timeline.audio_pts, media_fade_plan);
        converted.set_pts(Some(if timeline.source_timestamp_mode {
            source_pts
                .or(audio.source_next_pts)
                .unwrap_or(timeline.audio_pts)
        } else {
            timeline.audio_pts
        }));

        if let Some(callback) = &audio.audio_frame_callback {
            callback.emit(&converted);
        }
        output.set_frame_timeline(timeline);
        output.encode_audio_with_gain_hold(
            &converted,
            media_fade_plan.audio_gain_at(timeline.audio_pts + samples) < 1.0,
        )?;
        audio.source_next_pts = converted.pts().map(|pts| pts + samples);
        if !timeline.source_timestamp_mode && audio.timestamps_reliable {
            audio.file_next_pts = source_pts
                .or(audio.file_next_pts)
                .map(|pts| pts.saturating_add(samples));
        }
        timeline.audio_pts += samples;
        *decoded_samples += samples;
    }

    Ok(())
}

/// Clip limits are sample positions, not codec frame boundaries. Keeping a
/// complete final AAC frame here makes the end synchronizer add another video
/// frame, extending every trimmed playlist clip.
fn limit_audio_samples(frame: &mut frame::Audio, start_pts: i64, limit_pts: Option<i64>) -> i64 {
    let samples = frame.samples() as i64;
    let samples = limit_pts.map_or(samples, |limit| {
        samples.min(limit.saturating_sub(start_pts).max(0))
    });
    frame.set_samples(samples as usize);

    samples
}

/// Keep a split codec frame for the next request. External audio spans video
/// loop iterations, so a scheduler boundary must never discard its samples.
fn retain_audio_tail(
    audio: &mut AudioDecoder,
    frame: &mut frame::Audio,
    start_pts: i64,
    limit_pts: Option<i64>,
    source_pts: Option<i64>,
) -> Result<i64> {
    let original = frame.samples();
    let keep = limit_pts.map_or(original, |limit| {
        original.min(limit.saturating_sub(start_pts).max(0) as usize)
    });
    if keep < original {
        audio.pending_output = Some((
            trim_audio_start(frame, keep)?,
            source_pts.map(|pts| pts.saturating_add(keep as i64)),
        ));
    }

    Ok(limit_audio_samples(frame, start_pts, limit_pts))
}

pub(crate) fn resample_audio_frame(
    resampler: &mut resampling::Context,
    input: &frame::Audio,
) -> Result<frame::Audio> {
    let input_samples = i32::try_from(input.samples()).context("audio frame is too large")?;
    // SAFETY: the context is initialized and owned by `resampler`; the input
    // sample count was checked to fit FFmpeg's API type above.
    let output_capacity =
        unsafe { ffmpeg_next::ffi::swr_get_out_samples(resampler.as_mut_ptr(), input_samples) };
    if output_capacity < 0 {
        return Err(ffmpeg_next::Error::from(output_capacity))
            .context("calculating audio resampler output capacity");
    }

    let output = *resampler.output();
    let mut converted = frame::Audio::new(
        output.format,
        output_capacity.max(1) as usize,
        output.channel_layout,
    );
    converted.set_rate(output.rate);
    resampler.run(input, &mut converted)?;

    Ok(converted)
}

/// Drains samples still buffered inside the resampler after decoder EOF;
/// without this, sample-rate conversion silently truncates a few milliseconds
/// of audio at the end of every clip.
fn flush_audio_resampler<O: FrameOutput>(
    audio: &mut AudioDecoder,
    timeline: &mut Timeline,
    output: &mut O,
    decoded_samples: &mut i64,
    limit_pts: Option<i64>,
    media_fade_plan: MediaFadePlan,
) -> Result<()> {
    loop {
        if limit_pts.is_some_and(|limit| timeline.audio_pts >= limit) {
            return Ok(());
        }

        let target = *audio.resampler.output();
        let mut converted = frame::Audio::new(
            target.format,
            output.audio_frame_size().max(1),
            target.channel_layout,
        );
        converted.set_rate(target.rate);

        let delay = benchmark::measure(Stage::AudioProcess, || {
            audio.resampler.flush(&mut converted)
        })?;
        if audio.input_channel_layout == ChannelLayout::STEREO
            && target.channel_layout == ChannelLayout::_5POINT1_BACK
        {
            mark_stereo_source(&mut converted);
        }
        let samples = retain_audio_tail(
            audio,
            &mut converted,
            timeline.audio_pts,
            limit_pts,
            audio.source_next_pts,
        )?;

        if samples == 0 {
            return Ok(());
        }

        apply_audio_fade(&mut converted, timeline.audio_pts, media_fade_plan);
        converted.set_pts(Some(if timeline.source_timestamp_mode {
            audio.source_next_pts.unwrap_or(timeline.audio_pts)
        } else {
            timeline.audio_pts
        }));
        output.set_frame_timeline(timeline);
        output.encode_audio_with_gain_hold(
            &converted,
            media_fade_plan.audio_gain_at(timeline.audio_pts + samples) < 1.0,
        )?;
        audio.source_next_pts = converted.pts().map(|pts| pts + samples);
        timeline.audio_pts += samples;
        *decoded_samples += samples;

        if delay.is_none() {
            return Ok(());
        }
    }
}

fn is_before_trim_start(
    timestamp: Option<i64>,
    time_base: Rational,
    trim_start_us: Option<i64>,
) -> bool {
    let Some(trim_start_us) = trim_start_us else {
        return false;
    };
    let Some(timestamp) = timestamp else {
        return false;
    };

    timestamp.rescale(time_base, Rational(1, 1_000_000)) < trim_start_us
}

fn has_valid_time_base(time_base: Rational) -> bool {
    time_base.numerator() > 0 && time_base.denominator() > 0
}

fn has_valid_frame_rate(frame_rate: Rational) -> bool {
    frame_rate.numerator() > 0 && frame_rate.denominator() > 0
}

fn video_decoder_threads(
    average_frame_rate: Rational,
    frame_rate: Rational,
    output_fps: Rational,
) -> usize {
    let input_fps = [average_frame_rate, frame_rate]
        .into_iter()
        .find(|rate| has_valid_frame_rate(*rate))
        .map_or(f64::from(output_fps), f64::from);

    ((input_fps * 0.16) as usize).clamp(1, 4)
}

fn fallback_video_time_base(
    average_frame_rate: Rational,
    frame_rate: Rational,
    output_fps: Rational,
) -> Result<Rational> {
    let frame_rate = [average_frame_rate, frame_rate]
        .into_iter()
        .find(|frame_rate| has_valid_frame_rate(*frame_rate))
        .unwrap_or(output_fps);

    Ok(Rational(frame_rate.denominator(), frame_rate.numerator()))
}

fn prepare_static_text(
    cfg: &OutputConfig,
    label: &str,
    start_pts: i64,
    end_pts: Option<i64>,
) -> Result<AsyncTextOverlay> {
    let mut overlay = AsyncTextOverlay::default();
    if cfg.text.is_some() {
        overlay.request(
            &cfg.graphics_preparation,
            cfg.text.as_ref(),
            label,
            TextPreparation {
                canvas_width: cfg.width,
                canvas_height: cfg.height,
                frames_per_second: f64::from(cfg.frame_rate()),
                timing: TextTiming {
                    fade_start_frame: start_pts,
                    scroll_start_frame: 0,
                    end_frame: end_pts,
                },
            },
        )?;
    }

    Ok(overlay)
}

struct RuntimeTextOverlay {
    state: TextOverlayState,
    revision: u64,
    overlay: AsyncTextOverlay,
    preparation: ff_graphics::preparation::PreparationService,
    label: String,
    width: u32,
    height: u32,
    fps: Rational,
    channel_id: i32,
    context: &'static str,
}

impl RuntimeTextOverlay {
    fn new(
        label: &str,
        cfg: &OutputConfig,
        start_pts: i64,
        scroll_pts: i64,
        context: &'static str,
    ) -> Result<Self> {
        let snapshot = cfg.text_overlay_state.snapshot_at(scroll_pts);
        let preparation = cfg.graphics_preparation.clone();
        let mut overlay = AsyncTextOverlay::default();
        overlay.request(
            &preparation,
            snapshot.config.as_ref(),
            label,
            TextPreparation {
                canvas_width: cfg.width,
                canvas_height: cfg.height,
                frames_per_second: f64::from(cfg.frame_rate()),
                timing: TextTiming {
                    fade_start_frame: start_pts,
                    scroll_start_frame: snapshot.start_pts.unwrap_or(scroll_pts),
                    end_frame: None,
                },
            },
        )?;

        Ok(Self {
            state: cfg.text_overlay_state.clone(),
            revision: snapshot.revision,
            overlay,
            preparation,
            label: label.to_string(),
            width: cfg.width,
            height: cfg.height,
            fps: cfg.frame_rate(),
            channel_id: cfg.channel_id.unwrap_or_default(),
            context,
        })
    }

    fn update(&mut self, pts: i64, scroll_pts: i64) {
        let snapshot = self.state.snapshot_at(scroll_pts);

        if snapshot.revision == self.revision {
            return;
        }

        self.revision = snapshot.revision;
        if let Err(error) = self.overlay.request(
            &self.preparation,
            snapshot.config.as_ref(),
            &self.label,
            TextPreparation {
                canvas_width: self.width,
                canvas_height: self.height,
                frames_per_second: f64::from(self.fps),
                timing: TextTiming {
                    fade_start_frame: pts,
                    scroll_start_frame: snapshot.start_pts.unwrap_or(scroll_pts),
                    end_frame: None,
                },
            },
        ) {
            debug!(channel = self.channel_id; "failed to schedule {}: {error:#}", self.context);
        }
    }
}

struct VideoDecoder {
    decoder: codec::decoder::Video,
    recovery: DecodeRecovery,
    file_start_pts: Option<i64>,
    scaler: Option<scaling::Context>,
    scale: VideoScale,
    text: AsyncTextOverlay,
    runtime_text: RuntimeTextOverlay,
    frame_rate_converter: FrameRateConverter,
    live_timestamps: LiveTimestampTracker,
    source_frame_duration_us: i64,
    output_fps: Rational,
    trim_start_us: Option<i64>,
    last_output_frame: Option<frame::Video>,
    last_composited_frame: Option<frame::Video>,
}

impl VideoDecoder {
    #[cfg(test)]
    fn new(
        stream: &format::stream::Stream,
        cfg: &OutputConfig,
        label: &str,
        trim_start_us: Option<i64>,
        start_pts: i64,
        scroll_pts: i64,
        end_pts: Option<i64>,
    ) -> Result<Self> {
        Self::from_spec(
            &pipeline::StreamSpec::new(stream),
            cfg,
            label,
            trim_start_us,
            start_pts,
            scroll_pts,
            end_pts,
        )
    }

    fn from_spec(
        stream: &pipeline::StreamSpec,
        cfg: &OutputConfig,
        label: &str,
        trim_start_us: Option<i64>,
        start_pts: i64,
        scroll_pts: i64,
        end_pts: Option<i64>,
    ) -> Result<Self> {
        let mut ctx = codec::context::Context::from_parameters(stream.parameters())?;
        // Automatic frame threading can retain enough video to exhaust the
        // bounded A/V read-ahead while the demuxer is feeding audio. Keep its
        // pipeline below roughly 160 ms, including on machines with many cores.
        let threads =
            video_decoder_threads(stream.avg_frame_rate(), stream.rate(), cfg.frame_rate());
        let mut threading = codec::threading::Config::kind(codec::threading::Type::Frame);
        threading.count = threads;
        ctx.set_threading(threading);
        let decoder = ctx.decoder().video()?;
        let stream_time_base = stream.time_base();
        let timestamps_reliable = has_valid_time_base(stream_time_base);
        let input_time_base = if timestamps_reliable {
            stream_time_base
        } else {
            let fallback =
                fallback_video_time_base(stream.avg_frame_rate(), stream.rate(), cfg.frame_rate())?;
            warn!(
                channel = cfg.channel_id.unwrap_or_default();
                "{label}: video stream has invalid time base {stream_time_base}; using {fallback} derived from frame rate"
            );
            fallback
        };
        let runtime_text =
            RuntimeTextOverlay::new(label, cfg, start_pts, scroll_pts, "runtime text overlay")?;
        Ok(Self {
            decoder,
            recovery: DecodeRecovery::new(
                Stage::VideoDecode,
                "video",
                cfg.channel_id.unwrap_or_default(),
            ),
            file_start_pts: stream
                .start_us
                .max(trim_start_us)
                .filter(|_| timestamps_reliable)
                .map(|pts| pts.rescale(rescale::TIME_BASE, input_time_base)),
            scaler: None,
            scale: VideoScale::new(cfg.width, cfg.height, cfg)?,
            text: prepare_static_text(cfg, label, start_pts, end_pts)?,
            runtime_text,
            frame_rate_converter: FrameRateConverter::new(
                input_time_base,
                cfg.frame_rate(),
                timestamps_reliable,
            ),
            live_timestamps: LiveTimestampTracker::default(),
            source_frame_duration_us: 1_i64
                .rescale(
                    fallback_video_time_base(
                        stream.avg_frame_rate(),
                        stream.rate(),
                        cfg.frame_rate(),
                    )?,
                    Rational(1, 1_000_000),
                )
                .max(1),
            output_fps: cfg.frame_rate(),
            trim_start_us: timestamps_reliable.then_some(trim_start_us).flatten(),
            last_output_frame: None,
            last_composited_frame: None,
        })
    }

    fn scale_frame(&mut self, raw: &frame::Video, cfg: &OutputConfig) -> Result<frame::Video> {
        // SAFETY: the borrowed frame owns a valid AVFrame; this only checks
        // whether its first pixel-plane pointer is null.
        let no_pixels = unsafe { raw.is_empty() };
        ensure!(
            raw.width() > 0 && raw.height() > 0 && raw.format() != Pixel::None && !no_pixels,
            "decoded video frame has no usable dimensions, format or pixels"
        );
        if self.scaler.as_ref().is_none_or(|scaler| {
            let input = scaler.input();
            input.format != raw.format()
                || input.width != raw.width()
                || input.height != raw.height()
        }) {
            // Ingest can update its SPS/colour range after the decoder opened.
            // The received frame, rather than the initial stream metadata,
            // defines the scaler input and the letterboxing geometry.
            let scale = VideoScale::new(raw.width(), raw.height(), cfg)?;
            let scaler = scaling::Context::get(
                raw.format(),
                raw.width(),
                raw.height(),
                Pixel::YUV420P,
                scale.scaled_width,
                scale.scaled_height,
                scaling::flag::Flags::BILINEAR,
            )?;
            self.scaler = Some(scaler);
            self.scale = scale;
        }
        let mut scaled = frame::Video::empty();
        self.scaler
            .as_mut()
            .context("video scaler is not initialized")?
            .run(raw, &mut scaled)?;

        Ok(scaled)
    }

    fn normalize_live_timestamp(
        &mut self,
        timestamp: Option<i64>,
        reference_us: Option<i64>,
        channel_id: i32,
    ) -> Option<i64> {
        let timestamp = timestamp?;
        let time_base = self.frame_rate_converter.input_time_base;
        let source_us = timestamp.rescale(time_base, Rational(1, 1_000_000));
        let update = self.live_timestamps.normalize_with_reference(
            source_us,
            self.source_frame_duration_us,
            1_000_000.0,
            reference_us,
            Instant::now(),
        );
        update.log_correction("decode", "video", source_us, 1_000_000.0, channel_id);

        Some(if update.pts == source_us {
            timestamp
        } else {
            update.pts.rescale(Rational(1, 1_000_000), time_base)
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct VideoScale {
    output_width: u32,
    output_height: u32,
    pub(crate) scaled_width: u32,
    pub(crate) scaled_height: u32,
    x_offset: u32,
    y_offset: u32,
}

impl VideoScale {
    pub(crate) fn new(input_width: u32, input_height: u32, cfg: &OutputConfig) -> Result<Self> {
        let (scaled_width, scaled_height) =
            fit_dimensions(cfg.width, cfg.height, input_width, input_height)?;
        let x_offset = even((cfg.width.saturating_sub(scaled_width)) / 2);
        let y_offset = even((cfg.height.saturating_sub(scaled_height)) / 2);

        Ok(Self {
            output_width: cfg.width,
            output_height: cfg.height,
            scaled_width,
            scaled_height,
            x_offset,
            y_offset,
        })
    }

    fn needs_padding(self) -> bool {
        (self.scaled_width, self.scaled_height) != (self.output_width, self.output_height)
    }

    pub(crate) fn letterbox(self, scaled: frame::Video) -> frame::Video {
        if !self.needs_padding() {
            return scaled;
        }

        let mut padded = black_video_frame(self.output_width, self.output_height);

        copy_video_frame(
            &scaled,
            &mut padded,
            self.x_offset,
            self.y_offset,
            self.scaled_width,
            self.scaled_height,
        );

        padded
    }
}

fn fit_dimensions(
    max_width: u32,
    max_height: u32,
    aspect_width: u32,
    aspect_height: u32,
) -> Result<(u32, u32)> {
    ensure!(
        aspect_width > 0 && aspect_height > 0,
        "video input dimensions must be greater than zero"
    );
    let max_width = max_width.max(2);
    let max_height = max_height.max(2);
    let width_limited_height =
        ((u64::from(max_width) * u64::from(aspect_height)) / u64::from(aspect_width)) as u32;
    if width_limited_height <= max_height {
        Ok((even(max_width).max(2), even(width_limited_height).max(2)))
    } else {
        let height_limited_width =
            ((u64::from(max_height) * u64::from(aspect_width)) / u64::from(aspect_height)) as u32;
        Ok((even(height_limited_width).max(2), even(max_height).max(2)))
    }
}

struct FrameRateConverter {
    input_time_base: Rational,
    output_time_base: Rational,
    timestamps_reliable: bool,
    first_timestamp: Option<i64>,
    next_output_frame: i64,
    next_synthetic_timestamp: i64,
}

impl FrameRateConverter {
    fn new(input_time_base: Rational, output_fps: Rational, timestamps_reliable: bool) -> Self {
        Self {
            input_time_base,
            output_time_base: output_fps.invert(),
            timestamps_reliable,
            first_timestamp: None,
            next_output_frame: 0,
            next_synthetic_timestamp: 0,
        }
    }

    fn output_frames(&mut self, timestamp: Option<i64>) -> i64 {
        let timestamp = if self.timestamps_reliable {
            timestamp
        } else {
            let timestamp = self.next_synthetic_timestamp;
            self.next_synthetic_timestamp += 1;
            Some(timestamp)
        };
        let Some(timestamp) = timestamp else {
            self.next_output_frame += 1;

            return 1;
        };

        let first_timestamp = *self.first_timestamp.get_or_insert(timestamp);
        let relative_timestamp = timestamp.saturating_sub(first_timestamp).max(0);
        let target_frame = relative_timestamp
            .rescale(self.input_time_base, self.output_time_base)
            .max(0);
        let output_frames = (target_frame + 1 - self.next_output_frame).max(0);
        self.next_output_frame += output_frames;
        output_frames
    }
}

struct AudioRecoveryFrame {
    frame: frame::Audio,
    pts: i64,
    decode_errors: u64,
}

struct AudioDecoder {
    audio_frame_callback: Option<crate::AudioFrameCallback>,
    source_next_pts: Option<i64>,
    pending_output: Option<(frame::Audio, Option<i64>)>,
    live_timestamps: LiveTimestampTracker,
    channel_id: i32,
    decoder: codec::decoder::Audio,
    recovery: DecodeRecovery,
    synchronized_decode_errors: u64,
    recovery_frame: Option<AudioRecoveryFrame>,
    recovery_lookahead: Option<(frame::Audio, Option<i64>)>,
    recovery_padding: i64,
    draining: bool,
    timestamps_reliable: bool,
    file_next_pts: Option<i64>,
    resampler: resampling::Context,
    input_channel_layout: ChannelLayout,
    input_time_base: Rational,
    trim_start_us: Option<i64>,
}

pub(crate) type AudioRoute = (usize, Arc<PipelineQueue<Packet>>);

enum AudioSource {
    Separate(format::context::Input),
    Embedded(Arc<PipelineQueue<Packet>>),
}

pub(crate) struct ExternalAudioInput {
    input: AudioSource,
    stream_index: usize,
    fade_plan: MediaFadePlan,
    decoder: AudioDecoder,
    eof: bool,
    leading_silence: i64,
}

// SAFETY: the input, decoder and resampler are exclusively owned. The cached
// channel layout borrows decoder-owned storage, which moves with it and is
// never accessed concurrently. Scoped workers finish before that borrow ends.
unsafe impl Send for ExternalAudioInput {}

impl ExternalAudioInput {
    #[allow(clippy::too_many_arguments)]
    fn open(
        path: &str,
        cfg: &OutputConfig,
        timeline: &Timeline,
        seek_seconds: Option<f64>,
        duration_seconds: Option<f64>,
        playback_control: &PlaybackControl,
        audio_track: Option<usize>,
        shared_origin_us: Option<i64>,
        input_options: Option<&crate::SourceInputOptions>,
    ) -> Result<Self> {
        let input = match input_options {
            Some(options) => options.open(path, Some(playback_control))?,
            None => open_playback_input(path, playback_control)?,
        };

        Self::from_input(
            input,
            path,
            cfg,
            timeline,
            seek_seconds,
            duration_seconds,
            audio_track,
            shared_origin_us,
        )
    }

    pub(crate) fn embedded(
        input: &format::context::Input,
        ordinal: usize,
        cfg: &OutputConfig,
        timeline: &Timeline,
        (origin_us, seek_us, duration): (i64, i64, Option<f64>),
        routes: &mut Vec<AudioRoute>,
    ) -> Result<Option<Self>> {
        let Some(stream) = selected_audio_stream(input, Some(ordinal)) else {
            return Ok(None);
        };
        let queue = PipelineQueue::new(
            QueueLimits {
                items: 512,
                bytes: 4 * 1024 * 1024,
                duration_us: i64::MAX,
            },
            Arc::new(PipelineControl::default()),
        );
        let trim_us = origin_us.saturating_add(seek_us);
        let decoder = AudioDecoder::new(&stream, cfg, "embedded copy audio", Some(trim_us))?;
        let leading_silence = pipeline::stream_start_us(&stream).map_or(0, |start| {
            start
                .saturating_sub(trim_us)
                .max(0)
                .rescale(rescale::TIME_BASE, cfg.audio_time_base)
        });

        routes.push((stream.index(), queue.clone()));

        Ok(Some(Self {
            input: AudioSource::Embedded(queue),
            stream_index: stream.index(),
            fade_plan: MediaFadePlan::for_external_audio_trim(
                duration.map(seconds_to_microseconds),
                seek_us,
                stream_duration_us(&stream)
                    .or_else(|| (input.duration() > 0).then(|| input.duration())),
                timeline,
                cfg,
            ),
            decoder,
            eof: false,
            leading_silence,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_input(
        mut input: format::context::Input,
        path: &str,
        cfg: &OutputConfig,
        timeline: &Timeline,
        seek_seconds: Option<f64>,
        duration_seconds: Option<f64>,
        audio_track: Option<usize>,
        shared_origin_us: Option<i64>,
    ) -> Result<Self> {
        let container_duration_us = (input.duration() > 0).then_some(input.duration());
        let seek_seconds = (!is_live_input(path)).then_some(seek_seconds).flatten();

        let relative_trim_us = seek_seconds.map(seconds_to_microseconds).unwrap_or(0);
        // A seek in an audio-only HLS rendition can discard the initial PES
        // timestamp. Decode the shared rendition up to the absolute trim
        // while its original timestamps are still available.
        if shared_origin_us.is_none()
            && let Some(seek_seconds) = seek_seconds
        {
            seek_input_at(&mut input, seek_seconds, 0)
                .with_context(|| format!("failed to seek external audio {path}"))?;
        }

        let stream = selected_audio_stream(&input, audio_track)
            .ok_or_else(|| anyhow!("{path} contains no audio stream"))?;
        let stream_index = stream.index();
        let duration_us = stream_duration_us(&stream).or(container_duration_us);
        let trim_start_us = shared_origin_us
            .map(|origin| origin.saturating_add(relative_trim_us))
            .or_else(|| (relative_trim_us > 0).then_some(relative_trim_us));
        let leading_silence = shared_origin_us
            .zip(pipeline::stream_start_us(&stream))
            .map_or(0, |(origin, start)| {
                start
                    .saturating_sub(origin.saturating_add(relative_trim_us))
                    .max(0)
                    .rescale(rescale::TIME_BASE, Rational(1, cfg.sample_rate as i32))
            });
        let decoder = AudioDecoder::new(&stream, cfg, path, trim_start_us)?;
        let fade_plan = MediaFadePlan::for_external_audio_trim(
            duration_seconds.map(seconds_to_microseconds),
            relative_trim_us,
            duration_us,
            timeline,
            cfg,
        );

        Ok(Self {
            input: AudioSource::Separate(input),
            stream_index,
            fade_plan,
            decoder,
            eof: false,
            leading_silence,
        })
    }

    pub(crate) fn advance_copy_track<O: FrameOutput>(
        input: Option<&mut Self>,
        cfg: &OutputConfig,
        timeline: &mut Timeline,
        output: &mut O,
        target: i64,
        control: &PlaybackControl,
    ) -> Result<()> {
        if let Some(input) = input {
            input.decode_until(cfg, timeline, output, Some(target), &mut 0, control)
        } else {
            let samples = target.saturating_sub(timeline.audio_pts);
            write_silence(
                cfg.sample_rate,
                cfg.program_audio_layout.ffmpeg(),
                timeline,
                output,
                samples,
            )
        }
    }

    fn decode_until<O: FrameOutput>(
        &mut self,
        cfg: &OutputConfig,
        timeline: &mut Timeline,
        output: &mut O,
        target_audio_pts: Option<i64>,
        decoded_samples: &mut i64,
        playback_control: &PlaybackControl,
    ) -> Result<()> {
        if self.leading_silence > 0 {
            let samples = target_audio_pts.map_or(self.leading_silence, |target| {
                self.leading_silence
                    .min(target.saturating_sub(timeline.audio_pts).max(0))
            });
            if samples > 0 {
                write_silence(
                    cfg.sample_rate,
                    cfg.program_audio_layout.ffmpeg(),
                    timeline,
                    output,
                    samples,
                )?;
                self.leading_silence -= samples;
                *decoded_samples += samples;
            }
            if self.leading_silence > 0
                || target_audio_pts.is_some_and(|target| timeline.audio_pts >= target)
            {
                return Ok(());
            }
        }

        receive_audio_frames(
            &mut self.decoder,
            timeline,
            output,
            decoded_samples,
            target_audio_pts,
            self.fade_plan,
            playback_control,
        )?;
        if self.eof {
            flush_audio_resampler(
                &mut self.decoder,
                timeline,
                output,
                decoded_samples,
                target_audio_pts,
                self.fade_plan,
            )?;
        }
        while !self.eof && target_audio_pts.is_none_or(|target| timeline.audio_pts < target) {
            check_playback_control(playback_control)?;
            let packet = match &mut self.input {
                AudioSource::Separate(input) => input
                    .packets()
                    .find(|(stream, _)| stream.index() == self.stream_index)
                    .map(|(_, packet)| packet),
                AudioSource::Embedded(queue) => match queue.try_recv()? {
                    Some(packet) => Some(packet),
                    None if queue.closed() => None,
                    None => {
                        // Never block the coordinator waiting for the demuxer it
                        // must drain. A short track may end well before the video.
                        if let Some(target) = target_audio_pts {
                            let lag = target - timeline.audio_pts - i64::from(cfg.sample_rate) / 2;

                            if lag > 0 {
                                write_silence(
                                    cfg.sample_rate,
                                    cfg.program_audio_layout.ffmpeg(),
                                    timeline,
                                    output,
                                    lag,
                                )?;
                                *decoded_samples += lag;
                            }
                        }

                        return Ok(());
                    }
                },
            };

            let Some(packet) = packet else {
                self.eof = true;
                self.decoder.start_drain()?;
                receive_audio_frames(
                    &mut self.decoder,
                    timeline,
                    output,
                    decoded_samples,
                    target_audio_pts,
                    self.fade_plan,
                    playback_control,
                )?;
                flush_audio_resampler(
                    &mut self.decoder,
                    timeline,
                    output,
                    decoded_samples,
                    target_audio_pts,
                    self.fade_plan,
                )?;
                break;
            };

            self.decoder
                .recovery
                .send(&mut self.decoder.decoder, &packet)?;
            receive_audio_frames(
                &mut self.decoder,
                timeline,
                output,
                decoded_samples,
                target_audio_pts,
                self.fade_plan,
                playback_control,
            )?;
        }

        if self.eof
            && let Some(target_audio_pts) = target_audio_pts
        {
            let silence_samples = target_audio_pts.saturating_sub(timeline.audio_pts);

            if silence_samples > 0 {
                write_silence(
                    cfg.sample_rate,
                    cfg.program_audio_layout.ffmpeg(),
                    timeline,
                    output,
                    silence_samples,
                )?;
                *decoded_samples += silence_samples;
            }
        }

        Ok(())
    }
}

impl AudioDecoder {
    fn start_drain(&mut self) -> Result<()> {
        self.recovery.start_drain(&mut self.decoder)?;
        self.draining = true;

        Ok(())
    }

    fn next_output_frame<O: FrameOutput>(
        &mut self,
        raw: &mut frame::Audio,
        output: &O,
        preserve_source_timestamps: bool,
        playback_control: &PlaybackControl,
    ) -> Result<Option<(frame::Audio, Option<i64>)>> {
        if let Some(pending) = self.pending_output.take() {
            return Ok(Some(pending));
        }

        loop {
            check_playback_control(playback_control)?;

            let next = match self.recovery_lookahead.take() {
                Some(frame) => Some(frame),
                None => self.decode_frame(raw, output)?,
            };
            let Some((mut converted, mut pts)) = next else {
                return Ok(if self.draining {
                    // Without another timestamp, keep the final samples at
                    // the next output position and leave EOF padding to playout.
                    self.recovery_frame
                        .take()
                        .map(|candidate| (candidate.frame, self.file_next_pts))
                } else {
                    None
                });
            };

            let time_base = Rational(1, converted.rate() as i32);
            let timestamp_tolerance = 1_i64.rescale(self.input_time_base, time_base).max(1);
            if let Some((start_us, source_pts)) = self.trim_start_us.zip(pts) {
                let start = start_us.rescale(rescale::TIME_BASE, time_base);
                let skip = start.saturating_sub(source_pts).max(0) as usize;

                if skip >= converted.samples() {
                    continue;
                }

                if skip > 0 {
                    converted = trim_audio_start(&converted, skip)?;
                    pts = Some(source_pts.saturating_add(skip as i64));
                }
            }

            let decode_errors = self.recovery.errors();
            if let Some(candidate) = self.recovery_frame.take() {
                let expected = self.file_next_pts.unwrap_or(candidate.pts);
                let samples = candidate.frame.samples() as i64;
                let intervening_error = decode_errors != candidate.decode_errors;
                let recovered_pts = pts.map_or(expected, |next_pts| {
                    let contiguous_start = next_pts.saturating_sub(samples);
                    let earliest = expected.saturating_sub(timestamp_tolerance);

                    if intervening_error {
                        // The next frame can bound this frame's position, but
                        // it can no longer establish that they are adjacent.
                        if candidate.pts <= contiguous_start.saturating_add(timestamp_tolerance) {
                            candidate.pts
                        } else {
                            expected
                        }
                    } else if candidate.pts < earliest {
                        contiguous_start
                    } else if contiguous_start < earliest {
                        candidate.pts
                    } else {
                        candidate.pts.min(contiguous_start)
                    }
                    .max(expected)
                });
                self.recovery_padding = recovered_pts.saturating_sub(expected);
                self.synchronized_decode_errors = candidate.decode_errors;
                let next_pts = if intervening_error {
                    pts
                } else {
                    Some(recovered_pts.saturating_add(samples))
                };
                self.recovery_lookahead = Some((converted, next_pts));

                return Ok(Some((candidate.frame, Some(recovered_pts))));
            }

            if !preserve_source_timestamps
                && self.timestamps_reliable
                && decode_errors != self.synchronized_decode_errors
                && let Some((pts, expected)) = pts.zip(self.file_next_pts)
                && pts.abs_diff(expected) > timestamp_tolerance as u64
            {
                self.recovery_frame = Some(AudioRecoveryFrame {
                    frame: converted,
                    pts,
                    decode_errors,
                });
            } else {
                return Ok(Some((converted, pts)));
            }
        }
    }

    fn decode_frame<O: FrameOutput>(
        &mut self,
        raw: &mut frame::Audio,
        output: &O,
    ) -> Result<Option<(frame::Audio, Option<i64>)>> {
        if !self.recovery.receive(&mut self.decoder, raw)? {
            return Ok(None);
        }

        if let Some(diagnostics) = output.input_diagnostics() {
            diagnostics.audio_decoded();
        }

        if raw.channel_layout().is_empty() {
            raw.set_channel_layout(self.input_channel_layout);
        }

        let buffered = self.resampler.delay().map_or(0, |delay| delay.output);
        let mut converted = benchmark::measure(Stage::AudioProcess, || {
            resample_audio_frame(&mut self.resampler, raw)
        })?;
        if raw.channel_layout() == ChannelLayout::STEREO
            && converted.channel_layout() == ChannelLayout::_5POINT1_BACK
        {
            mark_stereo_source(&mut converted);
        }
        let time_base = Rational(1, converted.rate() as i32);
        let pts = raw.timestamp().or_else(|| raw.pts()).map(|pts| {
            pts.rescale(self.input_time_base, time_base)
                .saturating_sub(buffered)
        });

        Ok(Some((converted, pts)))
    }

    fn new(
        stream: &format::stream::Stream,
        cfg: &OutputConfig,
        label: &str,
        trim_start_us: Option<i64>,
    ) -> Result<Self> {
        Self::from_spec(
            &pipeline::StreamSpec::new(stream),
            cfg,
            label,
            trim_start_us,
        )
    }

    fn from_spec(
        stream: &pipeline::StreamSpec,
        cfg: &OutputConfig,
        label: &str,
        trim_start_us: Option<i64>,
    ) -> Result<Self> {
        let ctx = codec::context::Context::from_parameters(stream.parameters())?;
        let mut decoder = ctx.decoder().audio()?;
        let stream_time_base = stream.time_base();
        let timestamps_reliable = has_valid_time_base(stream_time_base);
        let input_time_base = if timestamps_reliable {
            stream_time_base
        } else {
            let sample_rate =
                i32::try_from(decoder.rate()).context("audio sample rate exceeds FFmpeg limits")?;
            if sample_rate <= 0 {
                return Err(anyhow!(
                    "{label}: audio stream has an invalid time base and no sample rate"
                ));
            }

            let fallback = Rational(1, sample_rate);
            warn!(
                channel = cfg.channel_id.unwrap_or_default();
                "{label}: audio stream has invalid time base {stream_time_base}; using {fallback} derived from sample rate"
            );
            fallback
        };
        decoder.set_packet_time_base(input_time_base);
        let channel_layout = audio_channel_layout(&decoder);
        let resampler =
            program_audio_resampler(decoder.format(), channel_layout, decoder.rate(), cfg)?;
        Ok(Self {
            audio_frame_callback: cfg.audio_frame_callback.clone(),
            decoder,
            resampler,
            source_next_pts: None,
            pending_output: None,
            live_timestamps: LiveTimestampTracker::default(),
            channel_id: cfg.channel_id.unwrap_or_default(),
            recovery: DecodeRecovery::new(
                Stage::AudioDecode,
                "audio",
                cfg.channel_id.unwrap_or_default(),
            ),
            synchronized_decode_errors: 0,
            recovery_frame: None,
            recovery_lookahead: None,
            recovery_padding: 0,
            draining: false,
            timestamps_reliable,
            file_next_pts: stream
                .start_us
                .max(trim_start_us)
                .filter(|_| timestamps_reliable)
                .map(|pts| pts.rescale(rescale::TIME_BASE, Rational(1, cfg.sample_rate as i32))),
            input_channel_layout: channel_layout,
            input_time_base,
            trim_start_us: timestamps_reliable.then_some(trim_start_us).flatten(),
        })
    }
}

pub(crate) fn program_audio_resampler(
    input_format: Sample,
    input_layout: ChannelLayout,
    input_rate: u32,
    cfg: &OutputConfig,
) -> Result<resampling::Context> {
    // FFmpeg maps named speakers, including side-to-rear surround when the
    // program uses the AAC-compatible 5.1 layout with rear speakers.
    Ok(resampling::Context::get(
        input_format,
        input_layout,
        input_rate,
        Sample::F32(format::sample::Type::Planar),
        cfg.program_audio_layout.ffmpeg(),
        cfg.sample_rate,
    )?)
}

fn audio_channel_layout(decoder: &codec::decoder::Audio) -> ChannelLayout {
    let channel_layout = decoder.channel_layout();

    if channel_layout.is_empty() {
        ChannelLayout::default(i32::from(decoder.channels()).max(1))
    } else {
        channel_layout
    }
}

pub(crate) fn write_fallback<O: FrameOutput>(
    label: &str,
    cfg: &OutputConfig,
    timeline: &mut Timeline,
    output: &mut O,
    start: Timeline,
    duration: f64,
    playback_control: &PlaybackControl,
) -> Result<()> {
    // Keep the original per-track boundaries after a partially written clip.
    // Adding the requested duration to the current timeline extends its slot.
    let video_end = start
        .video_pts
        .saturating_add((duration * f64::from(cfg.frame_rate())).ceil() as i64);
    let audio_end = start
        .audio_pts
        .saturating_add((duration * f64::from(cfg.sample_rate)).ceil() as i64);
    write_fallback_to(
        label,
        cfg,
        timeline,
        output,
        video_end,
        audio_end,
        playback_control,
    )
}

#[derive(Clone, Copy)]
pub(crate) enum FallbackEnd {
    Deadline(Instant),
    #[cfg(feature = "desktop-base")]
    ProgramTimeUs(i64),
}

pub(crate) fn write_fallback_until<O: FrameOutput>(
    cfg: &OutputConfig,
    timeline: &mut Timeline,
    output: &mut O,
    end: FallbackEnd,
    playback_control: &PlaybackControl,
) -> Result<()> {
    let target_us = match end {
        #[cfg(feature = "desktop-base")]
        FallbackEnd::ProgramTimeUs(target_us) => target_us,
        FallbackEnd::Deadline(deadline) => {
            let target_us = output.playout_clock().and_then(|clock| {
                clock
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .media_time_at(deadline)
            });
            let Some(target_us) = target_us else {
                let duration = deadline.saturating_duration_since(Instant::now());

                if duration.is_zero() {
                    return Ok(());
                }

                return write_fallback(
                    "",
                    cfg,
                    timeline,
                    output,
                    *timeline,
                    duration.as_secs_f64(),
                    playback_control,
                );
            };

            target_us
        }
    };
    let video_end = target_us.rescale_with(rescale::TIME_BASE, cfg.video_time_base, Rounding::Up);

    if video_end <= timeline.video_pts {
        return Ok(());
    }

    let audio_end = video_end.rescale_with(cfg.video_time_base, cfg.audio_time_base, Rounding::Up);

    write_fallback_to(
        "",
        cfg,
        timeline,
        output,
        video_end,
        audio_end,
        playback_control,
    )
}

fn write_fallback_to<O: FrameOutput>(
    label: &str,
    cfg: &OutputConfig,
    timeline: &mut Timeline,
    output: &mut O,
    video_end: i64,
    audio_end: i64,
    playback_control: &PlaybackControl,
) -> Result<()> {
    let mut overlays = FallbackOverlays::new(
        label,
        cfg,
        timeline.video_pts,
        timeline.text_pts,
        Some(video_end),
    )?;

    while timeline.video_pts < video_end || timeline.audio_pts < audio_end {
        check_playback_control(playback_control)?;
        let video_time = timeline.video_pts as f64 / f64::from(cfg.frame_rate());
        let audio_time = timeline.audio_pts as f64 / f64::from(cfg.sample_rate);

        if timeline.video_pts < video_end
            && (timeline.audio_pts >= audio_end || video_time <= audio_time)
        {
            write_black_frames(cfg, timeline, output, 1, Some(&mut overlays))?;
        } else {
            let remaining = (audio_end - timeline.audio_pts) as usize;
            let samples = remaining.min(output.audio_frame_size().max(1));
            write_silence_frame(
                cfg.sample_rate,
                cfg.program_audio_layout.ffmpeg(),
                timeline,
                output,
                samples,
            )?;
        }
    }

    synchronize_timeline(cfg, timeline, output, None)
}

fn synchronize_timeline<O: FrameOutput>(
    cfg: &OutputConfig,
    timeline: &mut Timeline,
    output: &mut O,
    last_video_frame: Option<&frame::Video>,
) -> Result<()> {
    let (video_frames, audio_samples) = padding_to_sync(
        timeline.video_pts,
        timeline.audio_pts,
        cfg.frame_rate(),
        cfg.sample_rate,
    )?;

    if video_frames > 0 {
        trace!(
            channel = cfg.channel_id.unwrap_or_default();
            "padding video with {video_frames} frame(s) ({:.6} s) to synchronize the timeline",
            video_frames as f64 / f64::from(cfg.frame_rate())
        );
    }
    write_padding_video_frames(cfg, timeline, output, video_frames, last_video_frame)?;

    if audio_samples > 0 {
        trace!(
            channel = cfg.channel_id.unwrap_or_default();
            "padding audio with {audio_samples} silent sample(s) ({:.6} s) to synchronize the timeline",
            audio_samples as f64 / f64::from(cfg.sample_rate)
        );
    }
    write_silence(
        cfg.sample_rate,
        cfg.program_audio_layout.ffmpeg(),
        timeline,
        output,
        audio_samples,
    )
}

/// Keep audio packets interleaved with video for video-only inputs. Deferring
/// all silence until EOF puts its timestamps behind already-muxed video and
/// can make a realtime muxer wait indefinitely for an interleavable packet.
fn synchronize_silence_to_video<O: FrameOutput>(
    cfg: &OutputConfig,
    timeline: &mut Timeline,
    output: &mut O,
    playback_control: &PlaybackControl,
) -> Result<()> {
    check_playback_control(playback_control)?;
    let target_audio_pts =
        timeline
            .video_pts
            .rescale_with(cfg.video_time_base, cfg.audio_time_base, Rounding::Up);
    let samples = target_audio_pts.saturating_sub(timeline.audio_pts);

    if samples > 0 {
        write_silence(
            cfg.sample_rate,
            cfg.program_audio_layout.ffmpeg(),
            timeline,
            output,
            samples,
        )?;
    }
    check_playback_control(playback_control)
}

/// The decoder may release several buffered video frames at EOF or during
/// frame-rate conversion. Fill the ended audio track between those frames,
/// rather than waiting until the entire decoded batch has been emitted.
fn synchronize_finished_audio<O: FrameOutput>(
    cfg: &OutputConfig,
    timeline: &mut Timeline,
    output: &mut O,
    audio_end_pts: Option<i64>,
    playback_control: &PlaybackControl,
) -> Result<()> {
    // Decoder priming and end padding can make the decoded sample count end
    // slightly before the container duration. Two codec frames cover AAC's
    // usual priming plus the final partial frame without masking a real gap.
    let audio_end_tolerance = (output.audio_frame_size().max(1) as i64).saturating_mul(2);
    let audio_end_reached = audio_end_pts.is_some_and(|end_pts| {
        timeline.audio_pts >= end_pts
            || (timeline.audio_pts >= end_pts.saturating_sub(audio_end_tolerance)
                && timeline.video_pts.rescale_with(
                    cfg.video_time_base,
                    cfg.audio_time_base,
                    Rounding::Down,
                ) >= end_pts)
    });

    if audio_end_reached {
        synchronize_silence_to_video(cfg, timeline, output, playback_control)?;
    }

    Ok(())
}

/// Keep streams interleaved once one embedded track reaches its declared end.
/// FFmpeg only reports container EOF, so without this guard a short track is
/// padded all at once after packets from the longer track have already been
/// muxed far into the future.
fn synchronize_declared_stream_ends<O: FrameOutput>(
    cfg: &OutputConfig,
    timeline: &mut Timeline,
    output: &mut O,
    video_end_pts: Option<i64>,
    audio_end_pts: Option<i64>,
    last_video_frame: Option<&frame::Video>,
    playback_control: &PlaybackControl,
) -> Result<()> {
    check_playback_control(playback_control)?;

    synchronize_finished_audio(cfg, timeline, output, audio_end_pts, playback_control)?;

    let video_end_reached = video_end_pts.is_some_and(|end_pts| {
        timeline.video_pts >= end_pts
            || (timeline.video_pts >= end_pts.saturating_sub(1)
                && timeline.audio_pts.rescale_with(
                    cfg.audio_time_base,
                    cfg.video_time_base,
                    Rounding::Down,
                ) >= end_pts)
    });

    if video_end_reached {
        let (video_frames, _) = padding_to_sync(
            timeline.video_pts,
            timeline.audio_pts,
            cfg.frame_rate(),
            cfg.sample_rate,
        )?;

        if video_frames > 0 {
            write_padding_video_frames(cfg, timeline, output, video_frames, last_video_frame)?;
        }
    }

    check_playback_control(playback_control)
}

fn synchronize_after_skip<O: FrameOutput>(
    cfg: &OutputConfig,
    timeline: &mut Timeline,
    output: &mut O,
    last_video_frame: Option<&frame::Video>,
) -> Result<()> {
    let (video_frames, audio_samples) = padding_to_sync(
        timeline.video_pts,
        timeline.audio_pts,
        cfg.frame_rate(),
        cfg.sample_rate,
    )?;
    let target_video_pts = timeline.video_pts + video_frames;
    let target_audio_pts = timeline.audio_pts + audio_samples;

    if output.reset_after_skip(target_video_pts, target_audio_pts)? {
        timeline.video_pts = target_video_pts;
        timeline.audio_pts = target_audio_pts;

        return Ok(());
    }

    synchronize_timeline(cfg, timeline, output, last_video_frame)
}

fn padding_to_sync(
    video_pts: i64,
    audio_pts: i64,
    fps: Rational,
    sample_rate: u32,
) -> Result<(i64, i64)> {
    if !has_valid_frame_rate(fps) || sample_rate == 0 {
        return Err(anyhow!("fps and sample rate must be greater than zero"));
    }

    let sample_rate = i128::from(sample_rate) * i128::from(fps.denominator());
    let fps = i128::from(fps.numerator());
    let mut video_end = i128::from(video_pts);
    let audio_end = i128::from(audio_pts);
    let mut video_padding = 0_i128;
    // Audio rounded up to the nearest sample already covers the final video
    // interval. Padding again would add a frame at every fractional clip boundary.
    if audio_end > div_ceil(video_end * sample_rate, fps) {
        let target = div_ceil(audio_end * fps, sample_rate);
        video_padding = target - video_end;
        video_end = target;
    }

    let audio_padding = (div_ceil(video_end * sample_rate, fps) - audio_end).max(0);
    let video_padding =
        i64::try_from(video_padding).map_err(|_| anyhow!("video padding exceeds i64"))?;
    let audio_padding =
        i64::try_from(audio_padding).map_err(|_| anyhow!("audio padding exceeds i64"))?;

    Ok((video_padding, audio_padding))
}

fn div_ceil(numerator: i128, denominator: i128) -> i128 {
    (numerator + denominator - 1) / denominator
}

fn write_black_frames<O: FrameOutput>(
    cfg: &OutputConfig,
    timeline: &mut Timeline,
    output: &mut O,
    frames: i64,
    mut overlays: Option<&mut FallbackOverlays>,
) -> Result<()> {
    for _ in 0..frames {
        let mut black = black_video_frame_for_config(cfg);

        if let Some(overlays) = overlays.as_mut() {
            overlays.apply(&mut black, timeline, output);
        }
        black.set_pts(Some(timeline.video_pts));
        output.set_frame_timeline(timeline);
        output.encode_video(&black)?;
        timeline.video_pts += 1;
    }

    Ok(())
}

struct FallbackOverlays {
    text: AsyncTextOverlay,
    runtime_text: RuntimeTextOverlay,
}

impl FallbackOverlays {
    fn new(
        label: &str,
        cfg: &OutputConfig,
        fade_start_pts: i64,
        scroll_pts: i64,
        end_pts: Option<i64>,
    ) -> Result<Self> {
        let runtime_text = RuntimeTextOverlay::new(
            label,
            cfg,
            fade_start_pts,
            scroll_pts,
            "fallback runtime text overlay",
        )?;

        Ok(Self {
            text: prepare_static_text(cfg, label, fade_start_pts, end_pts)?,
            runtime_text,
        })
    }

    fn apply<O: FrameOutput>(
        &mut self,
        frame: &mut frame::Video,
        timeline: &mut Timeline,
        output: &mut O,
    ) {
        self.runtime_text
            .update(timeline.video_pts, timeline.text_pts);
        output.apply_text_overlays(
            frame,
            [
                self.text.snapshot(timeline.video_pts, timeline.text_pts),
                self.runtime_text
                    .overlay
                    .snapshot(timeline.video_pts, timeline.text_pts),
            ],
        );

        timeline.text_pts += 1;
    }
}

fn write_padding_video_frames<O: FrameOutput>(
    cfg: &OutputConfig,
    timeline: &mut Timeline,
    output: &mut O,
    frames: i64,
    last_video_frame: Option<&frame::Video>,
) -> Result<()> {
    if let Some(last_video_frame) = last_video_frame {
        for _ in 0..frames {
            // Retained text placement stays frozen while the program logo continues
            // on the output timeline. Duplicates share the source pixel buffer.
            let mut frame = reference_video_frame(last_video_frame)?;
            frame.set_pts(Some(timeline.video_pts));
            output.set_frame_timeline(timeline);
            output.encode_video(&frame)?;
            timeline.video_pts += 1;
        }

        Ok(())
    } else {
        write_black_frames(cfg, timeline, output, frames, None)
    }
}

fn black_video_frame_for_config(cfg: &OutputConfig) -> frame::Video {
    black_video_frame(cfg.width, cfg.height)
}

fn black_video_frame(width: u32, height: u32) -> frame::Video {
    let mut frame = frame::Video::new(Pixel::YUV420P, width, height);
    fill_plane(&mut frame, 0, 16);
    fill_plane(&mut frame, 1, 128);
    fill_plane(&mut frame, 2, 128);
    frame
}

fn fill_plane(frame: &mut frame::Video, plane: usize, value: u8) {
    let height = if plane == 0 {
        frame.height()
    } else {
        frame.height() / 2
    } as usize;
    let width = if plane == 0 {
        frame.width()
    } else {
        frame.width() / 2
    } as usize;
    let stride = frame.stride(plane);
    let data = frame.data_mut(plane);

    for y in 0..height {
        let start = y * stride;
        data[start..start + width].fill(value);
    }
}

fn copy_video_frame(
    source: &frame::Video,
    target: &mut frame::Video,
    x_offset: u32,
    y_offset: u32,
    width: u32,
    height: u32,
) {
    for plane in 0..target.planes() {
        let chroma = if plane == 0 { 1 } else { 2 };
        let plane_x = (x_offset / chroma) as usize;
        let plane_y = (y_offset / chroma) as usize;
        let plane_width = (width / chroma) as usize;
        let plane_height = (height / chroma) as usize;
        let source_stride = source.stride(plane);
        let target_stride = target.stride(plane);
        let source_data = source.data(plane);
        let target_data = target.data_mut(plane);

        for y in 0..plane_height {
            let source_start = y * source_stride;
            let target_start = (plane_y + y) * target_stride + plane_x;
            target_data[target_start..target_start + plane_width]
                .copy_from_slice(&source_data[source_start..source_start + plane_width]);
        }
    }
}

fn write_silence_frame<O: FrameOutput>(
    sample_rate: u32,
    layout: ChannelLayout,
    timeline: &mut Timeline,
    output: &mut O,
    samples: usize,
) -> Result<()> {
    let frame = silent_audio(sample_rate, layout, samples, timeline.audio_pts);

    output.set_frame_timeline(timeline);
    output.encode_audio(&frame)?;
    timeline.audio_pts += samples as i64;

    Ok(())
}

fn write_silence<O: FrameOutput>(
    sample_rate: u32,
    layout: ChannelLayout,
    timeline: &mut Timeline,
    output: &mut O,
    mut samples: i64,
) -> Result<()> {
    if samples > 0 && layout == ChannelLayout::STEREO && output.pad_audio(samples)? {
        timeline.audio_pts += samples;

        return Ok(());
    }

    let frame_samples = output.audio_frame_size().max(1);

    while samples > 0 {
        let current_samples = samples.min(frame_samples as i64) as usize;
        write_silence_frame(sample_rate, layout, timeline, output, current_samples)?;
        samples -= current_samples as i64;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        path::Path,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use anyhow::Result;
    use ffmpeg_next::{Rescale, Rounding, codec, frame, media, util::format::pixel::Pixel};

    use crate::{
        AudioFrameCallback, ProgramAudioLayout,
        output::FrameOutput,
        utils::{config::OutputConfig, helper::open_media_input},
    };

    use super::{
        AudioDecoder, FrameRateConverter, InputPlaybackOptions, LogoFade, LogoFadePlan,
        MediaFadePlan, PlaybackControl, Rational, Timeline, VideoDecoder, apply_audio_fade,
        fallback_video_time_base, fit_dimensions, has_valid_time_base, padding_to_sync,
        parse_duration_us, play_clip, play_clip_with_external_audio, play_opened_input,
        resample_audio_frame, should_loop_input, should_play_loop_iteration,
        single_frame_repeat_frames, synchronize_after_skip, synchronize_declared_stream_ends,
        video_frame_needs_write, write_padding_video_frames,
    };

    #[test]
    fn subtitles_end_at_the_earlier_out_point_or_source_duration() {
        assert_eq!(
            super::subtitle_source_end_ms(2_000_000, Some(3_000_000), Some(10_000_000)),
            Some(5_000)
        );
        assert_eq!(
            super::subtitle_source_end_ms(2_000_000, Some(30_000_000), Some(10_000_000)),
            Some(10_000)
        );
        assert_eq!(
            super::subtitle_source_end_ms(2_000_000, None, Some(10_000_999)),
            Some(10_000)
        );
        assert_eq!(
            super::subtitle_source_end_ms(2_000_000, Some(3_000_000), None),
            Some(5_000)
        );
        assert_eq!(super::subtitle_source_end_ms(2_000_000, None, None), None);
    }

    #[test]
    fn decoded_audio_callback_receives_normalized_frames() {
        let received_samples = Arc::new(AtomicUsize::new(0));
        let callback_samples = Arc::clone(&received_samples);
        let mut cfg = OutputConfig::new(320, 240, 25, 48_000);
        cfg.audio_frame_callback = Some(AudioFrameCallback::new(move |frame| {
            assert_eq!(frame.rate(), 48_000);
            assert_eq!(frame.channels(), 2);
            callback_samples.fetch_add(frame.samples(), Ordering::Relaxed);
        }));
        let mut timeline = Timeline::new();
        let mut output = RecordingOutput::default();

        play_clip(
            &media_mix_asset("av_sync.mp4"),
            &cfg,
            &mut timeline,
            &mut output,
            None,
            Some(0.25),
            None,
            LogoFade::default(),
            &PlaybackControl::default(),
        )
        .unwrap();

        assert!(received_samples.load(Ordering::Relaxed) > 0);
    }

    #[test]
    fn copy_transcode_selects_the_first_audio_track_over_the_default() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("audio-selection.mkv");
        let Ok(result) = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=size=64x64:rate=25",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000:cl=stereo",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=1000:sample_rate=48000",
                "-t",
                "1",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-map",
                "2:a",
                "-c:v",
                "ffv1",
                "-c:a",
                "pcm_s16le",
                "-disposition:a:0",
                "0",
                "-disposition:a:1",
                "default",
            ])
            .arg(&source)
            .output()
        else {
            return;
        };
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let samples = Arc::new(AtomicUsize::new(0));
        let received = Arc::clone(&samples);
        let config = OutputConfig::new(64, 64, 25, 48_000).with_audio_frame_callback(Some(
            AudioFrameCallback::new(move |frame| {
                assert!(
                    frame
                        .plane::<f32>(0)
                        .iter()
                        .all(|sample| sample.abs() < 0.0001)
                );
                received.fetch_add(frame.samples(), Ordering::Relaxed);
            }),
        ));
        super::play_clip_with_audio_track(
            source.to_str().unwrap(),
            None,
            &Default::default(),
            &config,
            &mut Timeline::new(),
            &mut RecordingOutput::default(),
            Some(0.2),
            Some(0.4),
            None,
            LogoFade::default(),
            &PlaybackControl::default(),
            Some(0),
        )
        .unwrap();

        assert!(samples.load(Ordering::Relaxed) > 0);
    }

    #[test]
    fn shared_transport_audio_trims_on_the_video_clock() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("audio.m3u8");
        // The first half-second is silent. The selected interval must start in
        // the tone even though MPEG-TS timestamps start well after zero.
        let Ok(result) = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "aevalsrc=if(lt(t\\,0.5)\\,0\\,0.5*sin(2*PI*1000*t)):s=48000:d=2",
                "-c:a",
                "aac",
                "-f",
                "hls",
                "-hls_time",
                "2",
            ])
            .arg(&source)
            .output()
        else {
            return;
        };
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let input = ffmpeg_next::format::input(&source).unwrap();
        let audio_stream = input.streams().best(media::Type::Audio).unwrap();
        let origin = super::pipeline::stream_start_us(&audio_stream).unwrap();
        assert!(origin >= 1_000_000);

        let peak = Arc::new(AtomicUsize::new(0));
        let capture = Arc::clone(&peak);
        let config = OutputConfig::new(64, 64, 25, 48_000).with_audio_frame_callback(Some(
            AudioFrameCallback::new(move |frame| {
                for sample in frame.plane::<f32>(0) {
                    capture.fetch_max((sample.abs() * 1000.0) as usize, Ordering::Relaxed);
                }
            }),
        ));
        let control = PlaybackControl::default();
        let mut timeline = Timeline::new();
        let mut input = super::ExternalAudioInput::open(
            source.to_str().unwrap(),
            &config,
            &timeline,
            Some(0.65),
            None,
            &control,
            Some(0),
            Some(origin),
            None,
        )
        .unwrap();

        input
            .decode_until(
                &config,
                &mut timeline,
                &mut RecordingOutput::default(),
                Some(4_800),
                &mut 0,
                &control,
            )
            .unwrap();
        assert!(peak.load(Ordering::Relaxed) > 100);
    }

    #[derive(Default)]
    struct RecordingOutput {
        video_frames: Vec<(u32, u32, i64)>,
        video_data_ptrs: Vec<usize>,
        audio_samples: usize,
        audio_frame_samples: Vec<usize>,
        audio_pts: Vec<i64>,
        stereo_source_samples: usize,
        expected_audio_layout: Option<ffmpeg_next::ChannelLayout>,
        audio_waveform: Option<Vec<f32>>,
        events: Vec<&'static str>,
        reset_on_skip: bool,
        skip_target: Option<(i64, i64)>,
    }

    #[test]
    fn surround_program_maps_sources_to_the_correct_speakers() {
        use ffmpeg_next::{
            ChannelLayout,
            format::sample::{Sample, Type},
        };

        let mut cfg = OutputConfig::new(64, 36, 25, 48_000);
        cfg.program_audio_layout = ProgramAudioLayout::Surround51;
        let sample_format = Sample::F32(Type::Planar);

        for (layout, samples, expected) in [
            (
                ChannelLayout::MONO,
                &[0.3][..],
                [0.0, 0.0, 0.3, 0.0, 0.0, 0.0],
            ),
            (
                ChannelLayout::STEREO,
                &[0.1, 0.2][..],
                [0.1, 0.2, 0.0, 0.0, 0.0, 0.0],
            ),
            (
                ChannelLayout::_5POINT1,
                &[0.1, 0.2, 0.3, 0.4, 0.5, 0.6][..],
                [0.1, 0.2, 0.3, 0.4, 0.5, 0.6],
            ),
        ] {
            let mut input = frame::Audio::new(sample_format, 1_024, layout);

            input.set_rate(48_000);

            for (index, value) in samples.iter().enumerate() {
                input.plane_mut::<f32>(index).fill(*value);
            }

            let mut resampler =
                super::program_audio_resampler(sample_format, layout, 48_000, &cfg).unwrap();
            let output = resample_audio_frame(&mut resampler, &input).unwrap();

            assert_eq!(output.channel_layout(), ChannelLayout::_5POINT1_BACK);
            assert_eq!(output.samples(), 1_024);

            for (index, value) in expected.into_iter().enumerate() {
                assert_eq!(
                    output.plane::<f32>(index)[0],
                    value,
                    "incorrect sample for {layout:?} on channel {index}"
                );
            }
        }
    }

    #[test]
    fn clip_and_fallback_stay_synchronized_in_each_program_audio_layout() {
        for layout in [
            ProgramAudioLayout::Mono,
            ProgramAudioLayout::Stereo,
            ProgramAudioLayout::Surround51,
        ] {
            let mut cfg = OutputConfig::new(64, 36, 25, 48_000);
            cfg.program_audio_layout = layout;
            let mut timeline = Timeline::new();
            let control = PlaybackControl::default();
            let mut output = RecordingOutput {
                expected_audio_layout: Some(layout.ffmpeg()),
                ..Default::default()
            };

            play_clip(
                &media_mix_asset("av_sync.mp4"),
                &cfg,
                &mut timeline,
                &mut output,
                None,
                Some(0.4),
                None,
                LogoFade::default(),
                &control,
            )
            .unwrap();

            assert_eq!(timeline.video_pts, 10);
            assert_eq!(timeline.audio_pts, 19_200);
            assert_eq!(output.audio_samples, 19_200);
            let stereo_source_samples = output.stereo_source_samples;
            assert_eq!(
                stereo_source_samples > 0,
                layout == ProgramAudioLayout::Surround51
            );

            let start = timeline;

            super::write_fallback(
                "missing.ts",
                &cfg,
                &mut timeline,
                &mut output,
                start,
                0.4,
                &control,
            )
            .unwrap();

            assert_eq!(timeline.video_pts, 20);
            assert_eq!(timeline.audio_pts, 38_400);
            assert_eq!(output.audio_samples, 38_400);
            assert_eq!(output.stereo_source_samples, stereo_source_samples);
            assert_eq!(
                output.audio_pts,
                output
                    .audio_frame_samples
                    .iter()
                    .scan(0, |pts, samples| {
                        let current = *pts;
                        *pts += *samples as i64;
                        Some(current)
                    })
                    .collect::<Vec<_>>(),
            );
        }
    }

    #[test]
    fn fallback_fills_only_the_remaining_part_of_each_track() {
        let cfg = OutputConfig::new(64, 36, 25, 48_000);
        let mut start = Timeline::new();
        start.reanchor(250, 480_000);
        for (video, audio) in [(5, 19_200), (25, 48_000), (10, 0), (0, 24_000)] {
            let mut timeline = start;
            timeline.video_pts += video;
            timeline.audio_pts += audio;
            let mut output = RecordingOutput::default();
            super::write_fallback(
                "broken.ts",
                &cfg,
                &mut timeline,
                &mut output,
                start,
                1.0,
                &PlaybackControl::default(),
            )
            .unwrap();
            assert_eq!((timeline.video_pts, timeline.audio_pts), (275, 528_000));
            assert_eq!(output.video_frames.len(), (25 - video) as usize);
            assert_eq!(output.audio_samples, (48_000 - audio) as usize);
        }
    }

    #[test]
    fn live_transports_are_never_looped_to_fill_a_playlist_slot() {
        assert!(!should_loop_input(true, Some(60.0)));
        assert!(should_loop_input(false, Some(60.0)));
    }

    #[test]
    fn reanchoring_after_live_updates_all_persistent_timeline_clocks() {
        let mut timeline = Timeline::new();
        timeline.text_pts = 12;
        timeline.source_timestamp_mode = true;

        timeline.reanchor(250, 480_000);

        assert_eq!(timeline.video_pts, 250);
        assert_eq!(timeline.audio_pts, 480_000);
        assert_eq!(timeline.text_pts, 250);
        assert!(!timeline.source_timestamp_mode);
    }

    impl FrameOutput for RecordingOutput {
        fn audio_frame_size(&self) -> usize {
            1024
        }

        fn encode_video(&mut self, frame: &frame::Video) -> Result<()> {
            self.video_data_ptrs.push(frame.data(0).as_ptr() as usize);
            self.video_frames.push((
                frame.width(),
                frame.height(),
                frame.pts().unwrap_or_default(),
            ));
            self.events.push("video");

            Ok(())
        }

        fn encode_audio(&mut self, frame: &frame::Audio) -> Result<()> {
            if let Some(expected) = self.expected_audio_layout {
                assert_eq!(frame.channel_layout(), expected);
            }

            crate::utils::ffmpeg::for_stereo_source_range(frame, |range| {
                self.stereo_source_samples += range.len();
            });
            self.audio_samples += frame.samples();
            self.audio_frame_samples.push(frame.samples());
            self.audio_pts.push(frame.pts().unwrap_or_default());
            if let Some(waveform) = &mut self.audio_waveform {
                waveform.extend_from_slice(frame.plane::<f32>(0));
            }
            self.events.push("audio");

            Ok(())
        }

        fn video_finished(&mut self) -> Result<()> {
            self.events.push("video_finished");

            Ok(())
        }

        fn reset_after_skip(&mut self, video_pts: i64, audio_pts: i64) -> Result<bool> {
            self.skip_target = Some((video_pts, audio_pts));

            Ok(self.reset_on_skip)
        }
    }

    #[test]
    fn video_frame_only_needs_write_for_active_pixel_effects() {
        assert!(!video_frame_needs_write(1.0, false, false, false));
        assert!(video_frame_needs_write(0.5, false, false, false));
        assert!(video_frame_needs_write(1.0, true, false, false));
        assert!(video_frame_needs_write(1.0, false, true, false));
        assert!(video_frame_needs_write(1.0, false, false, true));
    }

    fn media_mix_asset(name: &str) -> String {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_mix")
            .join(name)
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn damaged_file_preserves_av_clock_with_embedded_or_external_audio() {
        // MPEG-4 Part 2 with one zeroed video packet and MP3 with one damaged
        // frame header. FFmpeg resumes MP3 output at 0.940 s after the gap.
        let path = media_mix_asset("corrupt_av.avi");
        let cfg = OutputConfig::new(320, 240, 25, 48_000);

        for external_audio in [None, Some(path.as_str())] {
            let mut timeline = Timeline::new();
            let mut output = RecordingOutput {
                audio_waveform: Some(Vec::new()),
                ..RecordingOutput::default()
            };

            super::play_clip_with_external_audio(
                &path,
                external_audio,
                &cfg,
                &mut timeline,
                &mut output,
                None,
                Some(2.0),
                None,
                LogoFade::default(),
                &PlaybackControl::default(),
            )
            .unwrap();

            assert_eq!((timeline.video_pts, timeline.audio_pts), (50, 96_000));
            assert!(output.video_frames.iter().map(|frame| frame.2).eq(0..50));
            assert!(
                output
                    .audio_pts
                    .iter()
                    .copied()
                    .eq(output.audio_frame_samples.iter().scan(0, |pts, &samples| {
                        let start = *pts;
                        *pts += samples as i64;
                        Some(start)
                    }))
            );
            let waveform = output.audio_waveform.unwrap();

            assert_eq!(waveform.len(), 96_000);
            assert!(waveform[43_200..44_640].iter().all(|sample| *sample == 0.0));
            assert!(
                waveform[46_080..47_040]
                    .iter()
                    .any(|sample| sample.abs() > 0.01)
            );
        }
    }

    #[test]
    fn damaged_audio_recovers_at_source_positions() {
        let cfg = OutputConfig::new(320, 240, 25, 48_000);

        // All four clips lose audio at 0.888–0.927 s. The first three
        // shift a rejected or resumed packet's PTS. The fourth rejects
        // another packet after one clean frame, opening a second gap.
        for (fixture, second_loss) in [
            ("corrupt_audio_packet_pts.mkv", false),
            ("corrupt_audio_resume_pts.mkv", false),
            ("corrupt_audio_resume_backwards_pts.mkv", false),
            ("corrupt_audio_two_losses.mkv", true),
        ] {
            let path = media_mix_asset(fixture);

            for external_audio in [None, Some(path.as_str())] {
                let mut timeline = Timeline::new();
                let mut output = RecordingOutput {
                    audio_waveform: Some(Vec::new()),
                    ..RecordingOutput::default()
                };

                super::play_clip_with_external_audio(
                    &path,
                    external_audio,
                    &cfg,
                    &mut timeline,
                    &mut output,
                    None,
                    Some(2.0),
                    None,
                    LogoFade::default(),
                    &PlaybackControl::default(),
                )
                .unwrap();

                let waveform = output.audio_waveform.unwrap();

                assert_eq!((timeline.video_pts, timeline.audio_pts), (50, 96_000));
                assert_eq!(waveform.len(), 96_000);
                assert!(
                    waveform[43_000..44_200].iter().all(|sample| *sample == 0.0),
                    "{fixture}: the missing audio must be replaced in place"
                );
                assert!(
                    waveform[45_000..46_000]
                        .iter()
                        .any(|sample| sample.abs() > 0.01),
                    "{fixture}: the recovered audio must resume at the source position"
                );

                if second_loss {
                    assert!(
                        waveform[46_000..48_100].iter().all(|sample| *sample == 0.0),
                        "{fixture}: the second gap must remain after the recovered frame"
                    );
                    assert!(
                        waveform[48_500..49_000]
                            .iter()
                            .any(|sample| sample.abs() > 0.01),
                        "{fixture}: audio must resume after the second gap"
                    );
                }
            }
        }
    }

    #[test]
    fn damaged_input_preserves_live_source_timestamps() {
        let path = media_mix_asset("corrupt_av.avi");
        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let mut timeline = Timeline::new();
        let mut output = RecordingOutput::default();

        play_opened_input(
            &path,
            open_media_input(&path).unwrap(),
            &cfg,
            &mut timeline,
            &mut output,
            InputPlaybackOptions {
                input_options: None,
                seek_seconds: None,
                duration_seconds: None,
                subtitles_media_path: None,
                logo_fade_plan: LogoFadePlan::none(0, &cfg),
                playback_control: &PlaybackControl::default(),
                preserve_source_timestamps: true,
                audio_track: None,
            },
            None,
        )
        .unwrap();

        let video_end = output.video_frames.last().unwrap().2 + 1;
        let audio_end =
            output.audio_pts.last().unwrap() + *output.audio_frame_samples.last().unwrap() as i64;

        assert!(video_end >= 50);
        assert!(
            output
                .video_frames
                .windows(2)
                .all(|frames| frames[0].2 < frames[1].2)
        );
        assert!(output.audio_pts.windows(2).all(|pts| pts[0] < pts[1]));
        assert!(
            output
                .audio_pts
                .windows(2)
                .zip(&output.audio_frame_samples)
                .any(|(pts, &samples)| pts[1] - pts[0] - samples as i64 >= 2_000)
        );
        assert!(audio_end.abs_diff(video_end * 1_920) <= 1_920);
    }

    #[test]
    fn pads_short_audio_to_video_duration() {
        assert_eq!(
            padding_to_sync(50, 95_000, Rational(25, 1), 48_000).unwrap(),
            (0, 1_000)
        );
    }

    #[test]
    fn pads_short_video_to_audio_duration() {
        assert_eq!(
            padding_to_sync(49, 96_000, Rational(25, 1), 48_000).unwrap(),
            (1, 0)
        );
    }

    #[test]
    fn fractional_clip_boundary_padding_does_not_add_a_frame_for_sample_rounding() {
        let rate = Rational(30_000, 1001);
        let frame = 2_500_001;
        let audio_base = Rational(1, 48_000);
        let audio = frame.rescale_with(rate.invert(), audio_base, Rounding::Up);

        assert_eq!(padding_to_sync(frame, audio, rate, 48_000).unwrap(), (0, 0));
        assert_eq!(
            padding_to_sync(frame, audio - 1, rate, 48_000).unwrap(),
            (0, 1)
        );
        assert_eq!(
            padding_to_sync(frame, audio + 1, rate, 48_000).unwrap().0,
            1
        );
    }

    #[test]
    fn declared_audio_end_is_padded_while_video_continues() {
        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let mut timeline = Timeline {
            video_pts: 26,
            audio_pts: 48_000,
            ..Timeline::new()
        };
        let mut output = RecordingOutput::default();

        synchronize_declared_stream_ends(
            &cfg,
            &mut timeline,
            &mut output,
            Some(250),
            Some(48_000),
            None,
            &PlaybackControl::default(),
        )
        .unwrap();

        assert_eq!(timeline.video_pts, 26);
        assert_eq!(timeline.audio_pts, 49_920);
        assert_eq!(output.audio_samples, 1_920);
        assert_eq!(output.events, ["audio", "audio"]);
    }

    #[test]
    fn declared_video_end_is_padded_while_audio_continues() {
        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let mut timeline = Timeline {
            video_pts: 25,
            audio_pts: 49_920,
            ..Timeline::new()
        };
        let mut output = RecordingOutput::default();
        let last_frame = frame::Video::new(Pixel::YUV420P, 320, 240);

        synchronize_declared_stream_ends(
            &cfg,
            &mut timeline,
            &mut output,
            Some(25),
            Some(480_000),
            Some(&last_frame),
            &PlaybackControl::default(),
        )
        .unwrap();

        assert_eq!(timeline.video_pts, 26);
        assert_eq!(timeline.audio_pts, 49_920);
        assert_eq!(output.video_frames.len(), 1);
        assert_eq!(output.video_frames[0].2, 25);
        assert_eq!(output.events, ["video"]);
    }

    #[test]
    fn video_padding_shares_composited_pixel_buffer() {
        let cfg = OutputConfig::new(4, 4, 25, 48_000);
        let mut timeline = Timeline::new();
        let mut output = RecordingOutput::default();
        let frame = frame::Video::new(Pixel::YUV420P, 4, 4);
        let source_data = frame.data(0).as_ptr() as usize;

        write_padding_video_frames(&cfg, &mut timeline, &mut output, 3, Some(&frame)).unwrap();

        assert_eq!(output.video_data_ptrs, vec![source_data; 3]);
        assert_eq!(
            output
                .video_frames
                .iter()
                .map(|(_, _, pts)| *pts)
                .collect::<Vec<_>>(),
            [0, 1, 2]
        );
    }

    #[test]
    fn skipped_encoded_clip_pads_the_shorter_timeline() {
        let cfg = OutputConfig::new(1280, 720, 25, 48_000);
        let mut timeline = Timeline {
            video_pts: 50,
            audio_pts: 95_000,
            ..Timeline::new()
        };
        let mut output = RecordingOutput::default();

        synchronize_after_skip(&cfg, &mut timeline, &mut output, None).unwrap();

        assert_eq!(timeline.video_pts, 50);
        assert_eq!(timeline.audio_pts, 96_000);
        assert_eq!(output.audio_samples, 1_000);
        assert_eq!(output.skip_target, Some((50, 96_000)));
    }

    #[test]
    fn skipped_desktop_clip_resets_queued_output_without_padding() {
        let cfg = OutputConfig::new(1280, 720, 25, 48_000);
        let mut timeline = Timeline {
            video_pts: 49,
            audio_pts: 96_000,
            ..Timeline::new()
        };
        let mut output = RecordingOutput {
            reset_on_skip: true,
            ..RecordingOutput::default()
        };

        synchronize_after_skip(&cfg, &mut timeline, &mut output, None).unwrap();

        assert_eq!(timeline.video_pts, 50);
        assert_eq!(timeline.audio_pts, 96_000);
        assert!(output.video_frames.is_empty());
        assert_eq!(output.audio_samples, 0);
        assert_eq!(output.skip_target, Some((50, 96_000)));
    }

    #[test]
    fn repeats_single_decoded_video_frame_until_requested_duration() {
        assert_eq!(single_frame_repeat_frames(1, 1, 250), 249);
        assert_eq!(single_frame_repeat_frames(2, 2, 250), 0);
        assert_eq!(single_frame_repeat_frames(1, 250, 250), 0);
    }

    #[test]
    fn looped_clip_allows_small_remaining_duration() {
        assert!(should_play_loop_iteration(true, 0.5, 0.04));
        assert!(!should_play_loop_iteration(false, 2.999, 0.04));
        assert!(should_play_loop_iteration(false, 3.0, 0.04));
    }

    #[test]
    fn final_audio_frame_stops_at_the_sample_limit() {
        let mut frame = frame::Audio::new(
            ffmpeg_next::format::Sample::F32(ffmpeg_next::format::sample::Type::Planar),
            1024,
            ffmpeg_next::ChannelLayout::STEREO,
        );
        frame.plane_mut::<f32>(0).fill(0.25);
        assert_eq!(
            super::limit_audio_samples(&mut frame, 9216, Some(9600)),
            384
        );
        assert_eq!(frame.samples(), 384);
        assert!(frame.plane::<f32>(0).iter().all(|value| *value == 0.25));
        assert_eq!(super::limit_audio_samples(&mut frame, 9600, Some(9600)), 0);
    }

    #[test]
    fn rounds_both_streams_to_a_shared_boundary() {
        assert_eq!(
            padding_to_sync(30, 44_101, Rational(30, 1), 44_100).unwrap(),
            (1, 1_469)
        );
    }

    #[test]
    fn upsampling_does_not_accumulate_resampler_delay() {
        use ffmpeg_next::{
            format::sample::{Sample, Type},
            software::resampling,
            util::channel_layout::ChannelLayout,
        };

        const INPUT_RATE: u32 = 44_100;
        const OUTPUT_RATE: u32 = 48_000;
        const FRAME_SAMPLES: usize = 1_024;
        const FRAME_COUNT: usize = 100;

        let format = Sample::F32(Type::Planar);
        let mut resampler = resampling::Context::get(
            format,
            ChannelLayout::STEREO,
            INPUT_RATE,
            format,
            ChannelLayout::STEREO,
            OUTPUT_RATE,
        )
        .unwrap();
        let mut input = frame::Audio::new(format, FRAME_SAMPLES, ChannelLayout::STEREO);
        input.set_rate(INPUT_RATE);
        let mut output_samples = 0_usize;

        for _ in 0..FRAME_COUNT {
            let output = resample_audio_frame(&mut resampler, &input).unwrap();
            assert!(output.samples() > FRAME_SAMPLES);
            output_samples += output.samples();
        }

        let expected = FRAME_SAMPLES * FRAME_COUNT * OUTPUT_RATE as usize / INPUT_RATE as usize;
        assert!(output_samples.abs_diff(expected) < 64);
        assert!(
            resampler.delay().is_none_or(|delay| delay.output < 64),
            "resampler retained too many output samples: {:?}",
            resampler.delay()
        );
    }

    #[test]
    fn resamples_44_1_khz_media_during_decode() {
        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let mut timeline = Timeline::new();
        let mut output = RecordingOutput::default();

        play_clip(
            &media_mix_asset("av_sync.mp4"),
            &cfg,
            &mut timeline,
            &mut output,
            None,
            Some(1.0),
            None,
            LogoFade::default(),
            &PlaybackControl::default(),
        )
        .unwrap();

        assert!(
            output
                .audio_frame_samples
                .iter()
                .any(|samples| *samples > 1_024)
        );
        assert!(
            (48_000..=50_000).contains(&output.audio_samples),
            "unexpected one-second audio output: {} samples",
            output.audio_samples
        );
    }

    #[test]
    fn video_scaler_accepts_decoded_resolution_and_pixel_format_changes() {
        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let input = open_media_input(&media_mix_asset("av_sync.mp4")).unwrap();
        let stream = input.streams().best(media::Type::Video).unwrap();
        let mut video =
            VideoDecoder::new(&stream, &cfg, "format change", None, 0, 0, None).unwrap();
        for (format, width, height, scaled_height, y_offset) in [
            (Pixel::YUV420P, 640, 480, 240, 0),
            (Pixel::YUVJ420P, 1280, 720, 180, 30),
            (Pixel::YUV420P, 640, 480, 240, 0),
        ] {
            let mut raw = frame::Video::new(format, width, height);
            for plane in 0..raw.planes() {
                raw.data_mut(plane).fill(128);
            }
            let scaled = video.scale_frame(&raw, &cfg).unwrap();
            assert_eq!(
                (scaled.width(), scaled.height(), scaled.format()),
                (320, scaled_height, Pixel::YUV420P)
            );
            assert_eq!(
                (
                    video.scale.output_width,
                    video.scale.output_height,
                    video.scale.y_offset
                ),
                (320, 240, y_offset)
            );
            assert_eq!(video.scale.needs_padding(), y_offset != 0);
        }
    }

    #[test]
    fn video_decoder_accepts_missing_headers_until_a_valid_frame_arrives() {
        let path =
            std::env::temp_dir().join(format!("headerless-ingest-{}.flv", std::process::id()));
        let mut input = ffmpeg_next::format::output_as(&path, "flv").unwrap();
        let mut parameters = codec::Parameters::new();
        parameters.set_medium(media::Type::Video);
        parameters.set_id(codec::Id::H264);
        let mut stream = input
            .add_stream(ffmpeg_next::decoder::find(codec::Id::H264))
            .unwrap();
        stream.set_parameters(parameters);
        stream.set_time_base((1, 1000));
        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let mut video =
            VideoDecoder::new(&stream, &cfg, "headerless ingest", None, 0, 0, None).unwrap();
        assert_eq!((video.decoder.width(), video.decoder.height()), (0, 0));
        assert!(video.scaler.is_none());
        assert!(video.scale_frame(&frame::Video::empty(), &cfg).is_err());
        assert!(video.scaler.is_none());
        let raw = frame::Video::new(Pixel::YUV420P, 640, 360);
        let scaled = video.scale_frame(&raw, &cfg).unwrap();
        assert_eq!((scaled.width(), scaled.height()), (320, 180));
        assert_eq!(video.scale.y_offset, 30);
        assert!(video.scale_frame(&frame::Video::empty(), &cfg).is_err());
        assert!(video.scale_frame(&raw, &cfg).is_ok());
        drop(video);
        drop(input);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn video_geometry_rejects_missing_dimensions_without_panicking() {
        for (width, height) in [(0, 0), (0, 720), (1280, 0)] {
            assert!(fit_dimensions(1280, 720, width, height).is_err());
        }
    }

    #[test]
    fn live_video_outliers_are_repaired_before_frame_rate_conversion() {
        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let input = open_media_input(&media_mix_asset("av_sync.mp4")).unwrap();
        let stream = input.streams().best(media::Type::Video).unwrap();

        for jump_us in [5_377_000, -5_377_000] {
            let mut video =
                VideoDecoder::new(&stream, &cfg, "timestamp test", None, 0, 0, None).unwrap();
            let source_time_base = video.frame_rate_converter.input_time_base;
            let duration_us = video.source_frame_duration_us;
            let mut healthy_conversion =
                FrameRateConverter::new(source_time_base, cfg.frame_rate(), true);

            for index in 0..10 {
                let source_us = index * duration_us + if index == 1 { jump_us } else { 0 };
                let source_pts = source_us.rescale(Rational(1, 1_000_000), source_time_base);
                let healthy_pts =
                    (index * duration_us).rescale(Rational(1, 1_000_000), source_time_base);
                let corrected = video.normalize_live_timestamp(Some(source_pts), None, 0);
                assert_eq!(
                    video.frame_rate_converter.output_frames(corrected),
                    healthy_conversion.output_frames(Some(healthy_pts)),
                    "an isolated timestamp outlier must not duplicate or drop video frames"
                );
            }
        }
    }

    #[test]
    fn live_video_real_gap_supported_by_audio_still_produces_filler_frames() {
        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let input = open_media_input(&media_mix_asset("av_sync.mp4")).unwrap();
        let stream = input.streams().best(media::Type::Video).unwrap();
        let mut video =
            VideoDecoder::new(&stream, &cfg, "timestamp test", None, 0, 0, None).unwrap();
        let initial = video.normalize_live_timestamp(Some(0), None, 0);
        assert_eq!(video.frame_rate_converter.output_frames(initial), 1);
        let resumed_source =
            1_i64.rescale(Rational(1, 1), video.frame_rate_converter.input_time_base);
        let resumed = video.normalize_live_timestamp(Some(resumed_source), Some(1_000_000), 0);
        assert_eq!(resumed, Some(resumed_source));
        assert_eq!(video.frame_rate_converter.output_frames(resumed), 25);
    }

    #[test]
    fn live_video_gap_padding_has_distinct_source_timestamps() {
        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let mut input = open_media_input(&media_mix_asset("av_sync.mp4")).unwrap();
        let stream = input.streams().best(media::Type::Video).unwrap();
        let index = stream.index();
        let time_base = stream.time_base();
        let mut video = VideoDecoder::new(&stream, &cfg, "gap padding", None, 0, 0, None).unwrap();
        let mut timeline = Timeline::new();
        timeline.source_timestamp_mode = true;
        // Audio is already past the missing video interval, confirming a real gap.
        timeline.live_audio_source_us = Some(10_000_000);
        let mut output = RecordingOutput::default();
        let mut frames = 0;
        let control = PlaybackControl::default();
        let mut drain = |video: &mut VideoDecoder, timeline: &mut Timeline| {
            super::receive_video_frames(
                &cfg,
                None,
                video,
                timeline,
                &mut output,
                &mut frames,
                None,
                LogoFadePlan::none(0, &cfg),
                MediaFadePlan::default(),
                &control,
            )
            .unwrap();
        };
        for (stream, mut packet) in input.packets() {
            if stream.index() != index {
                continue;
            }
            if packet
                .pts()
                .is_some_and(|pts| pts.rescale(time_base, Rational(1, 1_000_000)) >= 400_000)
            {
                let gap = 1_i64.rescale(Rational(1, 1), time_base);
                packet.set_pts(packet.pts().map(|pts| pts + gap));
                packet.set_dts(packet.dts().map(|pts| pts + gap));
            }
            video.decoder.send_packet(&packet).unwrap();
            drain(&mut video, &mut timeline);
        }
        video.decoder.send_eof().unwrap();
        drain(&mut video, &mut timeline);
        drop(drain);
        assert_eq!(
            output.video_frames.len(),
            775,
            "the 30-second fixture plus a one-second gap must be padded at 25 fps"
        );
        assert!(
            output
                .video_frames
                .windows(2)
                .all(|pair| pair[1].2 == pair[0].2 + 1),
            "gap padding reused the resumed frame's PTS: {:?}",
            output.video_frames
        );
    }

    #[test]
    fn source_timestamp_mode_keeps_audio_and_video_on_the_input_timebase() {
        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let path = media_mix_asset("av_sync.mp4");
        let mut timeline = Timeline::new();
        let mut output = RecordingOutput::default();
        let control = PlaybackControl::default();
        let input = open_media_input(&path).unwrap();

        play_opened_input(
            &path,
            input,
            &cfg,
            &mut timeline,
            &mut output,
            InputPlaybackOptions {
                input_options: None,
                seek_seconds: Some(1.0),
                duration_seconds: Some(0.4),
                subtitles_media_path: None,
                logo_fade_plan: LogoFadePlan::none(0, &cfg),
                playback_control: &control,
                preserve_source_timestamps: true,
                audio_track: None,
            },
            None,
        )
        .unwrap();

        assert!(output.video_frames.first().unwrap().2 >= 25);
        assert!(output.audio_pts.first().copied().unwrap_or_default() >= 48_000);
        assert!(
            output
                .video_frames
                .windows(2)
                .all(|frames| frames[1].2 > frames[0].2),
            "video source PTS must advance: {:?}",
            output.video_frames
        );
        assert!(output.audio_pts.windows(2).all(|pts| pts[1] > pts[0]));
    }

    #[test]
    fn live_join_mid_gop_waits_for_a_clean_keyframe() {
        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let path = media_mix_asset("av_sync.mp4");
        let mut input = open_media_input(&path).unwrap();
        // The fixture has H.264 IDRs at 0, 8.33, 16.67 and 25 seconds.
        // Join at a non-key packet as a forwarding server can after reconnect.
        for (stream, packet) in input.packets() {
            if stream.parameters().medium() == media::Type::Video
                && !packet.is_key()
                && packet.pts().is_some_and(|pts| {
                    pts.rescale(stream.time_base(), Rational(1, 1_000_000)) >= 1_000_000
                })
            {
                break;
            }
        }
        let mut output = RecordingOutput::default();
        play_opened_input(
            "rtmp://localhost/live/mid-gop",
            input,
            &cfg,
            &mut Timeline::new(),
            &mut output,
            InputPlaybackOptions {
                input_options: None,
                seek_seconds: None,
                duration_seconds: None,
                subtitles_media_path: None,
                logo_fade_plan: LogoFadePlan::none(0, &cfg),
                playback_control: &PlaybackControl::default(),
                preserve_source_timestamps: true,
                audio_track: None,
            },
            None,
        )
        .unwrap();
        let first = output
            .video_frames
            .first()
            .expect("video must recover at the next IDR")
            .2;
        assert!(
            first >= 208,
            "live takeover admitted an incomplete GOP at {first} instead of waiting for the IDR"
        );
        assert!(
            output.video_frames.last().unwrap().2 >= 740,
            "the recovered source clock lost its original position"
        );
    }

    #[test]
    fn audio_decoder_uses_stream_time_base_for_aac_padding() {
        let input = open_media_input(&media_mix_asset("av_sync.mp4")).unwrap();
        let stream = input.streams().best(media::Type::Audio).unwrap();
        let stream_time_base = stream.time_base();

        assert_eq!(stream.parameters().id(), codec::Id::AAC);

        // This reproduces the old decoder setup. FFmpeg cannot adjust AAC
        // priming or end-padding timestamps when this remains unset.
        let context = codec::context::Context::from_parameters(stream.parameters()).unwrap();
        let unconfigured_decoder = context.decoder().audio().unwrap();
        assert_ne!(unconfigured_decoder.packet_time_base(), stream_time_base);

        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let decoder = AudioDecoder::new(&stream, &cfg, "AAC test input", None).unwrap();
        assert_eq!(decoder.decoder.packet_time_base(), stream_time_base);
    }

    #[test]
    fn regression_live_resampler_tail_keeps_source_timestamps() {
        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let path = media_mix_asset("av_sync.mp4");
        let input = open_media_input(&path).unwrap();
        let stream = input.streams().best(media::Type::Audio).unwrap();
        assert_eq!(
            codec::context::Context::from_parameters(stream.parameters())
                .unwrap()
                .decoder()
                .audio()
                .unwrap()
                .rate(),
            44_100
        );
        drop(input);
        let mut output = RecordingOutput::default();
        // Decode through EOF after seeking, leaving a real 44.1 -> 48 kHz
        // resampler tail. No synthetic frames or mock resampler are used.
        play_opened_input(
            &path,
            open_media_input(&path).unwrap(),
            &cfg,
            &mut Timeline::new(),
            &mut output,
            InputPlaybackOptions {
                input_options: None,
                seek_seconds: Some(1.0),
                duration_seconds: None,
                subtitles_media_path: None,
                logo_fade_plan: LogoFadePlan::none(0, &cfg),
                playback_control: &PlaybackControl::default(),
                preserve_source_timestamps: true,
                audio_track: None,
            },
            None,
        )
        .unwrap();
        assert!(output.audio_pts.len() > 2);
        let count = output.audio_pts.len();
        assert!(
            output.audio_frame_samples[count - 1] < 64,
            "expected a resampler tail"
        );
        assert!(
            output.audio_pts[count - 1] > output.audio_pts[count - 2],
            "resampler tail PTS jumped backwards: {:?}",
            &output.audio_pts[count - 2..]
        );
    }

    #[test]
    fn detects_invalid_time_bases() {
        assert!(!has_valid_time_base(Rational(0, 0)));
        assert!(!has_valid_time_base(Rational(0, 1)));
        assert!(!has_valid_time_base(Rational(1, 0)));
        assert!(has_valid_time_base(Rational(1, 90_000)));
    }

    #[test]
    fn decoder_thread_budget_uses_source_rate_before_output_rate() {
        assert_eq!(
            super::video_decoder_threads(Rational(1, 1), Rational(25, 1), Rational(25, 1)),
            1
        );
        assert_eq!(
            super::video_decoder_threads(Rational(25, 1), Rational(25, 1), Rational(25, 1)),
            4
        );
        assert_eq!(
            super::video_decoder_threads(Rational(60, 1), Rational(60, 1), Rational(60, 1)),
            4
        );
        assert_eq!(
            super::video_decoder_threads(Rational(0, 0), Rational(1, 1), Rational(25, 1)),
            1
        );
        assert_eq!(
            super::video_decoder_threads(Rational(0, 0), Rational(0, 0), Rational(25, 1)),
            4
        );
    }

    #[test]
    fn derives_video_time_base_from_source_frame_rate() {
        assert_eq!(
            fallback_video_time_base(Rational(30_000, 1_001), Rational(0, 0), Rational(25, 1))
                .unwrap(),
            Rational(1_001, 30_000)
        );
        assert_eq!(
            fallback_video_time_base(Rational(0, 0), Rational(24, 1), Rational(25, 1)).unwrap(),
            Rational(1, 24)
        );
        assert_eq!(
            fallback_video_time_base(Rational(0, 0), Rational(0, 0), Rational(25, 1)).unwrap(),
            Rational(1, 25)
        );
    }

    #[test]
    fn invalid_video_time_base_uses_synthetic_frame_timestamps() {
        let mut converter = FrameRateConverter::new(Rational(1, 30), Rational(25, 1), false);
        let output_frames: i64 = (0..30).map(|_| converter.output_frames(None)).sum();

        assert_eq!(output_frames, 25);
    }

    #[test]
    fn media_fade_only_applies_when_scheduled_out_differs_from_source_duration() {
        let cfg = OutputConfig::new(320, 240, 25, 1_000);
        let timeline = Timeline::new();

        let full_clip =
            MediaFadePlan::for_trimmed_clip(Some(10_000_000), 0, Some(10_000_000), &timeline, &cfg);
        assert_eq!(full_clip.video_opacity_at(9 * 25), 1.0);

        let trimmed_clip =
            MediaFadePlan::for_trimmed_clip(Some(8_000_000), 0, Some(10_000_000), &timeline, &cfg);
        assert_eq!(trimmed_clip.video_opacity_at(7 * 25), 1.0);
        assert!(trimmed_clip.video_opacity_at(7 * 25 + 13) < 0.5);
        assert_eq!(trimmed_clip.video_opacity_at(8 * 25), 0.0);
    }

    #[test]
    fn media_fade_respects_seek_when_comparing_out_to_source_duration() {
        let cfg = OutputConfig::new(320, 240, 25, 1_000);
        let timeline = Timeline::new();
        let fade = MediaFadePlan::for_trimmed_clip(
            Some(8_000_000),
            2_000_000,
            Some(10_000_000),
            &timeline,
            &cfg,
        );

        assert_eq!(fade.video_opacity_at(7 * 25), 1.0);
    }

    #[test]
    fn external_audio_fades_when_the_playlist_cuts_it_short() {
        let cfg = OutputConfig::new(320, 240, 25, 1_000);
        let timeline = Timeline::new();
        let fade = MediaFadePlan::for_external_audio_trim(
            Some(2_000_000),
            0,
            Some(3_000_000),
            &timeline,
            &cfg,
        );

        assert_eq!(fade.video_opacity_at(49), 1.0);
        assert!(fade.audio_gain_at(1_500) < 0.6);
        assert_eq!(fade.audio_gain_at(2_000), 0.0);
    }

    #[test]
    fn external_audio_does_not_inherit_the_video_fade() {
        let cfg = OutputConfig::new(320, 240, 25, 1_000);
        let timeline = Timeline::new();
        let video_fade =
            MediaFadePlan::for_trimmed_clip(Some(2_000_000), 0, Some(3_000_000), &timeline, &cfg);
        let external_audio_fade = MediaFadePlan::for_external_audio_trim(
            Some(2_000_000),
            0,
            Some(2_000_000),
            &timeline,
            &cfg,
        );

        assert!(video_fade.video_opacity_at(49) < 0.1);
        assert_eq!(external_audio_fade.audio_gain_at(1_999), 1.0);
    }

    #[test]
    fn media_fade_attenuates_audio_samples_at_clip_end() {
        use ffmpeg_next::{
            format::sample::{Sample, Type},
            util::channel_layout::ChannelLayout,
        };

        let cfg = OutputConfig::new(320, 240, 25, 1_000);
        let fade = MediaFadePlan::for_trimmed_clip(
            Some(2_000_000),
            0,
            Some(3_000_000),
            &Timeline::new(),
            &cfg,
        );
        let mut audio = frame::Audio::new(Sample::F32(Type::Planar), 4, ChannelLayout::STEREO);

        for plane in 0..audio.planes() {
            audio.plane_mut::<f32>(plane).fill(1.0);
        }

        apply_audio_fade(&mut audio, 1_998, fade);

        assert!(audio.plane::<f32>(0)[0] > 0.0);
        assert_eq!(audio.plane::<f32>(0)[2], 0.0);
        assert_eq!(audio.plane::<f32>(1)[3], 0.0);
    }

    #[test]
    fn finishes_video_only_after_padding_short_audio() {
        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let mut timeline = Timeline::new();
        let mut output = RecordingOutput::default();

        play_clip(
            &media_mix_asset("short_audio.mp4"),
            &cfg,
            &mut timeline,
            &mut output,
            None,
            None,
            None,
            LogoFade::default(),
            &PlaybackControl::default(),
        )
        .unwrap();

        assert_eq!(timeline.video_pts, 250);
        assert_eq!(timeline.audio_pts, 480_000);
        // Decoder delay can leave real audio ahead of video before its end.
        // Only the final second (after this fixture's nine-second audio track)
        // must receive silence interleaved with each remaining video frame.
        let mut video_frames = 0;
        let mut unaccompanied_frames = 0;
        let mut longest_video_run = 0;

        for event in &output.events {
            match *event {
                "video" => {
                    video_frames += 1;

                    if video_frames > 225 {
                        unaccompanied_frames += 1;
                        longest_video_run = longest_video_run.max(unaccompanied_frames);
                    }
                }
                "audio" => unaccompanied_frames = 0,
                _ => {}
            }
        }

        assert!(
            longest_video_run <= 1,
            "ended audio must be padded between video frames; longest video run was {longest_video_run}"
        );
        assert_eq!(output.events.last(), Some(&"video_finished"));
    }

    #[test]
    fn plays_video_without_audio_and_generates_silence() {
        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let mut timeline = Timeline::new();
        let mut output = RecordingOutput::default();

        play_clip(
            &media_mix_asset("no_audio.mp4"),
            &cfg,
            &mut timeline,
            &mut output,
            None,
            None,
            None,
            LogoFade::default(),
            &PlaybackControl::default(),
        )
        .unwrap();

        assert!(
            timeline.video_pts > 0,
            "video-only input must advance video"
        );
        assert!(
            output.audio_samples > 0,
            "video-only input must produce silent output audio"
        );
        let first_audio = output
            .events
            .iter()
            .position(|event| *event == "audio")
            .expect("video-only input must emit audio frames");
        let video_finished = output
            .events
            .iter()
            .position(|event| *event == "video_finished")
            .expect("video-only input must finish video");
        assert!(
            first_audio < video_finished,
            "silence must be interleaved before the video stream finishes"
        );
        assert_eq!(output.events.last(), Some(&"video_finished"));
    }

    #[test]
    fn plays_audio_without_video_and_generates_interleaved_black_frames() {
        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let mut timeline = Timeline::new();
        let mut output = RecordingOutput::default();

        play_clip(
            &media_mix_asset("audio.mp3"),
            &cfg,
            &mut timeline,
            &mut output,
            None,
            Some(1.0),
            None,
            LogoFade::default(),
            &PlaybackControl::default(),
        )
        .unwrap();

        assert!((25..=26).contains(&timeline.video_pts));
        assert!((48_000..=50_000).contains(&timeline.audio_pts));
        let longest_audio_run = output
            .events
            .split(|event| *event == "video")
            .map(|events| events.iter().filter(|event| **event == "audio").count())
            .max()
            .unwrap_or_default();
        assert!(
            longest_audio_run <= 4,
            "audio-only input must interleave generated video; longest audio run was {longest_audio_run}"
        );
    }

    #[test]
    fn plays_external_audio_with_video_only_source() {
        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let mut timeline = Timeline::new();
        let mut output = RecordingOutput::default();

        play_clip_with_external_audio(
            &media_mix_asset("no_audio.mp4"),
            Some(&media_mix_asset("audio.mp3")),
            &cfg,
            &mut timeline,
            &mut output,
            None,
            Some(1.0),
            None,
            LogoFade::default(),
            &PlaybackControl::default(),
        )
        .unwrap();

        assert!((25..=26).contains(&timeline.video_pts));
        assert!((48_000..=50_000).contains(&timeline.audio_pts));
        assert!(output.audio_samples > 0);
        assert_eq!(output.events.last(), Some(&"video_finished"));
    }

    #[test]
    fn holds_an_image_while_playing_external_audio() {
        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let mut timeline = Timeline::new();
        let mut output = RecordingOutput::default();

        play_clip_with_external_audio(
            &media_mix_asset("still.jpg"),
            Some(&media_mix_asset("audio.mp3")),
            &cfg,
            &mut timeline,
            &mut output,
            None,
            Some(1.0),
            None,
            LogoFade::default(),
            &PlaybackControl::default(),
        )
        .unwrap();

        assert!((25..=26).contains(&timeline.video_pts));
        assert!((48_000..=50_000).contains(&timeline.audio_pts));
        assert!((25..=26).contains(&output.video_frames.len()));
        assert!(output.audio_samples > 0);
        assert!(
            output.events.iter().position(|event| *event == "video")
                < output.events.iter().position(|event| *event == "audio"),
            "the image frame must reach the output before the external audio advances"
        );
        assert_eq!(output.events.last(), Some(&"video_finished"));
    }

    #[test]
    fn short_external_audio_is_followed_by_interleaved_silence() {
        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let mut timeline = Timeline::new();
        let mut output = RecordingOutput::default();

        play_clip_with_external_audio(
            &media_mix_asset("no_audio.mp4"),
            Some(&media_mix_asset("short_audio.mp4")),
            &cfg,
            &mut timeline,
            &mut output,
            None,
            Some(12.0),
            None,
            LogoFade::default(),
            &PlaybackControl::default(),
        )
        .unwrap();

        let longest_video_run = output
            .events
            .split(|event| *event == "audio")
            .map(|events| events.iter().filter(|event| **event == "video").count())
            .max()
            .unwrap_or_default();
        assert!(
            longest_video_run < 10,
            "audio EOF must not leave a long run of video without audio packets"
        );
    }

    #[test]
    fn long_external_audio_does_not_prevent_video_looping() {
        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let mut timeline = Timeline::new();
        let mut output = RecordingOutput::default();

        play_clip_with_external_audio(
            &media_mix_asset("short_video.mp4"),
            Some(&media_mix_asset("audio.mp3")),
            &cfg,
            &mut timeline,
            &mut output,
            None,
            Some(16.0),
            None,
            LogoFade::default(),
            &PlaybackControl::default(),
        )
        .unwrap();

        assert!(
            output
                .events
                .iter()
                .filter(|event| **event == "video_finished")
                .count()
                >= 2,
            "the video source must be reopened instead of holding its final frame"
        );
        assert!((400..=402).contains(&timeline.video_pts));
    }

    #[test]
    fn holds_an_image_with_interleaved_silence() {
        let cfg = OutputConfig::new(320, 240, 25, 48_000);
        let mut timeline = Timeline::new();
        let mut output = RecordingOutput::default();

        play_clip(
            &media_mix_asset("still.jpg"),
            &cfg,
            &mut timeline,
            &mut output,
            None,
            Some(1.0),
            None,
            LogoFade::default(),
            &PlaybackControl::default(),
        )
        .unwrap();

        assert_eq!(timeline.video_pts, 25);
        assert_eq!(timeline.audio_pts, 48_000);
        let first_audio = output
            .events
            .iter()
            .position(|event| *event == "audio")
            .expect("image input must emit silence");
        let video_finished = output
            .events
            .iter()
            .position(|event| *event == "video_finished")
            .expect("image input must finish video");
        assert!(first_audio < video_finished);
    }

    #[test]
    fn fits_four_by_three_into_sixteen_by_nine() {
        assert_eq!(fit_dimensions(1024, 576, 640, 480).unwrap(), (768, 576));
    }

    #[test]
    fn fits_vertical_video_into_sixteen_by_nine() {
        assert_eq!(fit_dimensions(1024, 576, 1080, 1920).unwrap(), (324, 576));
    }

    #[test]
    fn plays_two_different_video_sizes_with_stable_desktop_output_size() {
        let cfg = OutputConfig::new(1280, 720, 25, 48_000);
        let mut timeline = Timeline::new();
        let mut output = RecordingOutput::default();
        let playback_control = PlaybackControl::default();
        let first = media_mix_asset("aspect_4-3_30FPS.mp4");
        let second = media_mix_asset("aspect_9-16_50FPS.mp4");

        play_clip(
            &first,
            &cfg,
            &mut timeline,
            &mut output,
            None,
            Some(0.2),
            None,
            LogoFade::default(),
            &playback_control,
        )
        .unwrap();
        let first_frame_count = output.video_frames.len();
        assert!(first_frame_count > 0);

        play_clip(
            &second,
            &cfg,
            &mut timeline,
            &mut output,
            None,
            Some(0.2),
            None,
            LogoFade::default(),
            &playback_control,
        )
        .unwrap();
        assert!(output.video_frames.len() > first_frame_count);

        assert!(
            output
                .video_frames
                .iter()
                .all(|(width, height, _)| (*width, *height) == (1280, 720))
        );
        assert!(
            output
                .video_frames
                .windows(2)
                .all(|frames| frames[1].2 == frames[0].2 + 1)
        );
        assert_eq!(fit_dimensions(1280, 720, 768, 576).unwrap(), (960, 720));
        assert_eq!(fit_dimensions(1280, 720, 720, 1280).unwrap(), (404, 720));
    }

    #[test]
    fn rejects_invalid_output_rates() {
        assert!(padding_to_sync(1, 1, Rational(0, 1), 48_000).is_err());
        assert!(padding_to_sync(1, 1, Rational(25, 1), 0).is_err());
    }

    #[test]
    fn converts_24_fps_to_25_fps() {
        let mut converter = FrameRateConverter::new(Rational(1, 24), Rational(25, 1), true);
        let output_frames = (0..240)
            .map(|timestamp| converter.output_frames(Some(timestamp)))
            .sum::<i64>();

        assert_eq!(output_frames, 250);
    }

    #[test]
    fn converts_30_fps_to_25_fps() {
        let mut converter = FrameRateConverter::new(Rational(1, 30), Rational(25, 1), true);
        let output_counts = (0..300)
            .map(|timestamp| converter.output_frames(Some(timestamp)))
            .collect::<Vec<_>>();

        assert_eq!(output_counts.iter().sum::<i64>(), 250);
        assert_eq!(
            output_counts.iter().filter(|frames| **frames == 0).count(),
            50
        );
    }

    #[test]
    fn converts_48_and_47_952_fps_sources_to_the_matching_film_rate() {
        for (source, program) in [
            (Rational(1, 48), Rational(24, 1)),
            (Rational(1001, 48_000), Rational(24_000, 1001)),
        ] {
            let mut converter = FrameRateConverter::new(source, program, true);
            let frames = (0..=48_000)
                .map(|pts| converter.output_frames(Some(pts)))
                .sum::<i64>();

            assert_eq!(frames, 24_001);
        }
    }

    #[test]
    fn parses_stream_duration_metadata() {
        assert_eq!(parse_duration_us("00:00:12.000000000"), Some(12_000_000));
        assert_eq!(parse_duration_us("01:02:03.500"), Some(3_723_500_000));
        assert_eq!(parse_duration_us("invalid"), None);
    }
}
