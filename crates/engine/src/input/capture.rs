use std::{
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::SyncSender,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::Result;
use ff_devices::{
    DeviceBackend,
    capture::{Capture, CapturedFrame},
};
use ffmpeg_next::{
    Rational, Rescale,
    format::{Pixel, Sample, sample::Type},
    frame,
    software::{resampling, scaling},
};
use log::{info, warn};

use crate::{
    LiveListenerFailure, LiveListenerHealth, LiveListenerPhase,
    playout::{VideoScale, program_audio_resampler, resample_audio_frame},
    utils::config::OutputConfig,
};

use super::live::{LiveEvent, LiveListenerConfig, send_live_event};

const SOURCE_CLOCK: Rational = Rational(1, 1_000_000);
const POLL: Duration = Duration::from_millis(50);
const DECKLINK_REOPEN_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Conversion {
    video: Option<(scaling::Context, VideoScale)>,
    audio: Option<resampling::Context>,
}

impl Conversion {
    fn video(&mut self, input: frame::Video, cfg: &OutputConfig) -> Result<frame::Video> {
        if input.format() == Pixel::YUV420P
            && (input.width(), input.height()) == (cfg.width, cfg.height)
        {
            return Ok(input);
        }
        let (scaler, geometry) = match &mut self.video {
            Some((scaler, geometry))
                if scaler.input().format == input.format()
                    && scaler.input().width == input.width()
                    && scaler.input().height == input.height() =>
            {
                (scaler, geometry)
            }
            slot => {
                let geometry = VideoScale::new(input.width(), input.height(), cfg)?;
                let scaler = scaling::Context::get(
                    input.format(),
                    input.width(),
                    input.height(),
                    Pixel::YUV420P,
                    geometry.scaled_width,
                    geometry.scaled_height,
                    scaling::Flags::BILINEAR,
                )?;

                let (scaler, geometry) = slot.insert((scaler, geometry));

                (scaler, geometry)
            }
        };
        let mut scaled = frame::Video::empty();

        scaler.run(&input, &mut scaled)?;

        Ok(geometry.letterbox(scaled))
    }

    fn audio(&mut self, input: frame::Audio, pts: i64, cfg: &OutputConfig) -> Result<frame::Audio> {
        let format = Sample::F32(Type::Planar);
        let layout = cfg.program_audio_layout.ffmpeg();
        if input.format() == format
            && input.channel_layout() == layout
            && input.rate() == cfg.sample_rate
        {
            self.audio = None;
            let mut input = input;
            input.set_pts(Some(pts));
            return Ok(input);
        }
        let resampler = match &mut self.audio {
            Some(resampler)
                if resampler.input().format == input.format()
                    && resampler.input().channel_layout == input.channel_layout()
                    && resampler.input().rate == input.rate() =>
            {
                resampler
            }
            slot => slot.insert(program_audio_resampler(
                input.format(),
                input.channel_layout(),
                input.rate(),
                cfg,
            )?),
        };
        let delay = resampler.delay().map_or(0, |delay| delay.output);
        let mut output = resample_audio_frame(resampler, &input)?;
        output.set_pts(Some(pts.saturating_sub(delay)));
        Ok(output)
    }
}

struct CaptureClock {
    origin: i64,
    video_pts: i64,
    pending_jump: Option<i64>,
}

#[derive(Debug, PartialEq, Eq)]
enum VideoTime {
    Current(i64),
    Ignore,
    NewSession,
}

impl CaptureClock {
    fn new(origin: i64) -> Self {
        Self {
            origin,
            video_pts: 0,
            pending_jump: None,
        }
    }

    fn observe_video(&mut self, timestamp: i64, time_base: Rational, max_gap: i64) -> VideoTime {
        let pts = timestamp
            .saturating_sub(self.origin)
            .rescale(SOURCE_CLOCK, time_base);
        let advance = pts.saturating_sub(self.video_pts);

        if !(-2..=max_gap).contains(&advance) {
            // Confirm a new clock only when the next picture advances from
            // the candidate at a plausible cadence in the same direction.
            let confirmed = self.pending_jump.is_some_and(|candidate| {
                let candidate_advance = pts.saturating_sub(candidate);

                (1..=max_gap).contains(&candidate_advance)
                    && (candidate < self.video_pts) == (pts < self.video_pts)
            });

            self.pending_jump = Some(pts);

            return if confirmed {
                VideoTime::NewSession
            } else {
                VideoTime::Ignore
            };
        }

        self.pending_jump = None;

        if advance <= 0 {
            return VideoTime::Ignore;
        }

        self.video_pts = pts;

        VideoTime::Current(pts)
    }
}

pub(super) fn run(
    device: DeviceBackend,
    input: LiveListenerConfig,
    cfg: &OutputConfig,
    tx: &SyncSender<LiveEvent>,
    abort: &AtomicBool,
    health: &Mutex<LiveListenerHealth>,
) {
    let id = input.id;
    let channel = cfg.channel_id.unwrap_or_default();

    if !device.is_available() {
        *health.lock().unwrap_or_else(PoisonError::into_inner) = LiveListenerHealth {
            phase: LiveListenerPhase::Stopped,
            last_error: Some(LiveListenerFailure::Unavailable),
        };
        warn!(channel = channel; "Live listener #{id} ({}) is unavailable in this build", input.backend);

        return;
    }

    let mut session = 0u64;
    let mut last_error = None;
    let send = |event| send_live_event(tx, event, None, abort, None, "device capture", channel);

    while !abort.load(Ordering::Relaxed) {
        health.lock().unwrap_or_else(PoisonError::into_inner).phase = LiveListenerPhase::Opening;
        let mut capture = match Capture::open(device, &input.url, cfg.frame_rate()) {
            Ok(capture) => capture,
            Err(error) => {
                let message = error.to_string();
                if last_error.as_ref() != Some(&message) {
                    warn!(channel = channel; "Live listener #{id} ({}) could not open: {error:#}", input.backend);
                    last_error = Some(message);
                }
                *health.lock().unwrap_or_else(PoisonError::into_inner) = LiveListenerHealth {
                    phase: LiveListenerPhase::Retrying,
                    last_error: Some(LiveListenerFailure::OpenFailed),
                };
                for _ in 0..20 {
                    if abort.load(Ordering::Relaxed) {
                        return;
                    }
                    thread::sleep(POLL);
                }
                continue;
            }
        };
        last_error = None;
        *health.lock().unwrap_or_else(PoisonError::into_inner) = LiveListenerHealth {
            phase: LiveListenerPhase::Connecting,
            last_error: None,
        };
        let mut conversion = Conversion::default();
        let mut clock: Option<CaptureClock> = None;
        let mut last_video = Instant::now();

        while !abort.load(Ordering::Relaxed) {
            let idle_timeout = input.idle_timeout.duration();
            let video_idle = last_video.elapsed();

            if clock.is_some() && video_idle >= idle_timeout {
                if send(LiveEvent::Ended(session)).is_err() {
                    return;
                }

                clock = None;
                conversion.audio = None;
                info!(channel = channel; "Live listener #{id} ({}) lost its video signal", input.backend);
            }

            // After a driver/device interruption an old DeckLink handle can
            // stay silent. Re-enumerate even if this handle never sent video.
            if device == DeviceBackend::DeckLink
                && video_idle >= idle_timeout.max(DECKLINK_REOPEN_INTERVAL)
            {
                break;
            }

            let result = (|| -> Result<()> {
                match capture.receive(POLL)? {
                    Some(CapturedFrame::Video(timestamp, frame)) => {
                        let grace = idle_timeout.as_secs_f64().max(0.5);
                        let max_gap = (grace * f64::from(cfg.frame_rate())).ceil() as i64;
                        let pts = match clock.as_mut().map(|clock| {
                            clock.observe_video(timestamp, cfg.video_time_base, max_gap.max(2))
                        }) {
                            Some(VideoTime::Current(pts)) => pts,
                            Some(VideoTime::Ignore) => return Ok(()),
                            Some(VideoTime::NewSession) => {
                                send(LiveEvent::Ended(session))?;
                                clock = None;
                                conversion.audio = None;
                                0
                            }
                            None => 0,
                        };

                        let mut frame = conversion.video(frame, cfg)?;
                        frame.set_pts(Some(pts));
                        if clock.is_none() {
                            session = session.wrapping_add(1);
                            send(LiveEvent::Started {
                                session_id: session,
                                listener_id: id,
                                has_audio: true,
                            })?;
                            clock = Some(CaptureClock::new(timestamp));
                        }

                        last_video = Instant::now();
                        send(LiveEvent::Video(session, frame, Default::default()))?;
                    }
                    Some(CapturedFrame::Audio(timestamp, frame)) => {
                        if let Some(clock) = &clock {
                            let pts = timestamp
                                .saturating_sub(clock.origin)
                                .rescale(SOURCE_CLOCK, cfg.audio_time_base);
                            let frame = conversion.audio(frame, pts, cfg)?;
                            if frame.samples() != 0 {
                                send(LiveEvent::Audio(session, frame))?;
                            }
                        }
                    }
                    None => {}
                }
                Ok(())
            })();
            if let Err(error) = result {
                if abort.load(Ordering::Relaxed) {
                    return;
                }
                if clock.is_some() && send(LiveEvent::Ended(session)).is_err() {
                    return;
                }
                *health.lock().unwrap_or_else(PoisonError::into_inner) = LiveListenerHealth {
                    phase: LiveListenerPhase::Retrying,
                    last_error: Some(LiveListenerFailure::ReadFailed),
                };
                warn!(channel = channel; "Live listener #{id} ({}) capture failed: {error:#}", input.backend);
                thread::sleep(Duration::from_millis(250));
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_clock_ignores_single_jumps_and_confirms_a_new_timeline() {
        let mut clock = CaptureClock::new(1_000_000);
        let time_base = Rational(1, 25);
        let max_gap = 50;

        assert_eq!(
            clock.observe_video(1_400_000, time_base, max_gap),
            VideoTime::Current(10)
        );
        assert_eq!(
            clock.observe_video(5_000_000, time_base, max_gap),
            VideoTime::Ignore
        );
        assert_eq!(
            clock.observe_video(1_440_000, time_base, max_gap),
            VideoTime::Current(11)
        );
        assert_eq!(
            clock.observe_video(1_000_000, time_base, max_gap),
            VideoTime::Ignore
        );
        assert_eq!(
            clock.observe_video(1_480_000, time_base, max_gap),
            VideoTime::Current(12)
        );
        assert_eq!(
            clock.observe_video(1_000_000, time_base, max_gap),
            VideoTime::Ignore
        );
        assert_eq!(
            clock.observe_video(1_040_000, time_base, max_gap),
            VideoTime::NewSession
        );
    }

    #[test]
    fn device_video_keeps_the_source_aspect_ratio() {
        let cfg = OutputConfig::new(320, 180, 25, 48_000);
        let mut input = frame::Video::new(Pixel::YUV420P, 160, 120);
        let mut conversion = Conversion::default();

        input.data_mut(0).fill(100);
        input.data_mut(1).fill(128);
        input.data_mut(2).fill(128);

        let frame = conversion.video(input, &cfg).unwrap();
        let row = &frame.data(0)[frame.stride(0)..][..320];

        assert_eq!((frame.width(), frame.height()), (320, 180));
        assert_eq!(row[..40], [16; 40]);
        assert_eq!(row[40..280], [100; 240]);
        assert_eq!(row[280..], [16; 40]);
    }
}
