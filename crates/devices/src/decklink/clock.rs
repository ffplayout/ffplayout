use anyhow::{Result, ensure};
use ffmpeg_next::{Rational, Rescale};

pub(super) const FPS: u32 = 25;
pub(super) const RATE: u32 = 48_000;
pub(super) const TIME_BASE: Rational = Rational(1, RATE as i32);
pub(super) const FRAME_SAMPLES: i64 = (RATE / FPS) as i64;

const START_HEADROOM: i64 = 8 * FRAME_SAMPLES;
const TARGET_LEAD: i64 = 3 * FRAME_SAMPLES;
const LEAD_TOLERANCE: i64 = FRAME_SAMPLES / 4;
const CORRECTION_INTERVAL: i64 = RATE as i64;
const MAX_CORRECTION: i64 = RATE as i64 / 200;
const SUBMISSION_LEAD: i64 = RATE as i64 / 1000;

#[derive(Default)]
pub(super) struct Clock {
    origin: Option<i64>,
    video_grid: Option<i64>,
    last_video_input: Option<i64>,
    last_video_output: Option<i64>,
    audio_input_end: i64,
    audio_output_end: i64,
    filtered_lead: Option<i64>,
    next_correction: Option<i64>,
    correction: Correction,
}

#[derive(Default)]
struct Correction {
    start: i64,
    offset: i64,
    change: i64,
}

impl Correction {
    fn offset_at(&self, input: i64) -> i64 {
        let elapsed = (input - self.start).clamp(0, CORRECTION_INTERVAL);

        self.offset + self.change * elapsed / CORRECTION_INTERVAL
    }
}

pub(super) struct VideoSchedule {
    pub pts: i64,
    pub frames: u32,
}

pub(super) struct AudioSchedule {
    pub pts: i64,
    pub samples: usize,
    pub skip: usize,
}

impl Clock {
    pub(super) fn program_time(&mut self, pts: i64, base: Rational) -> i64 {
        let pts = pts.rescale(base, TIME_BASE);
        // Audio and video can arrive in either order. The card starts at the
        // earlier scheduled timestamp, so this headroom adds no latency.
        let origin = self.origin.get_or_insert(pts - START_HEADROOM);

        pts - *origin
    }

    fn mapped(&self, input: i64) -> i64 {
        input + self.correction.offset_at(input)
    }

    fn observe_lead(&mut self, input: i64, now: i64) {
        let lead = self.mapped(input) - now;
        let filtered = self.filtered_lead.get_or_insert(lead);

        *filtered += (lead - *filtered) / 16;
        let next = self
            .next_correction
            .get_or_insert(input + CORRECTION_INTERVAL);

        if input < *next
            || input.min(self.audio_input_end) < self.correction.start + CORRECTION_INTERVAL
        {
            return;
        }

        *next = input + CORRECTION_INTERVAL;

        let error = TARGET_LEAD - *filtered;

        if error.abs() <= LEAD_TOLERANCE {
            return;
        }

        // Start after every sample already handed to the driver. Audio uses
        // the same ramp as video, so rate correction cannot accumulate A/V skew.
        let start = input.max(self.audio_input_end);

        self.correction = Correction {
            start,
            offset: self.correction.offset_at(start),
            change: (error / 8).clamp(-MAX_CORRECTION, MAX_CORRECTION),
        };
    }

    pub(super) fn video(&mut self, input: i64, now: Option<i64>) -> Result<Option<VideoSchedule>> {
        ensure!(
            self.last_video_input
                .is_none_or(|last| input >= last + FRAME_SAMPLES),
            "DeckLink video PTS went backwards or overlapped"
        );
        let consecutive = self
            .last_video_input
            .is_some_and(|last| input == last + FRAME_SAMPLES);
        self.last_video_input = Some(input);

        if input < 0 {
            return Ok(None);
        }

        if let Some(now) = now {
            self.observe_lead(input, now);
        }

        let grid = *self.video_grid.get_or_insert(input);
        let mapped = self.mapped(input);
        let pts =
            grid + (mapped - grid + FRAME_SAMPLES / 2).div_euclid(FRAME_SAMPLES) * FRAME_SAMPLES;
        let earliest = now.map_or(0, |time| time + SUBMISSION_LEAD);

        if pts < earliest || self.last_video_output.is_some_and(|last| pts <= last) {
            return Ok(None);
        }

        // Rate correction may introduce one extra slot. Reuse this image for
        // both slots without copying it. Leave genuine timestamp gaps alone.
        let repeat = consecutive
            && pts - FRAME_SAMPLES >= earliest
            && self.last_video_output == Some(pts - 2 * FRAME_SAMPLES);

        Ok(Some(VideoSchedule {
            pts: if repeat { pts - FRAME_SAMPLES } else { pts },
            frames: if repeat { 2 } else { 1 },
        }))
    }

    pub(super) fn video_submitted(&mut self, schedule: VideoSchedule) {
        self.last_video_output =
            Some(schedule.pts + i64::from(schedule.frames - 1) * FRAME_SAMPLES);
    }

    pub(super) fn audio(
        &mut self,
        input: i64,
        samples: usize,
        now: Option<i64>,
    ) -> Result<AudioSchedule> {
        let end = input + i64::try_from(samples)?;
        let pts = self.mapped(input);
        let samples = usize::try_from(self.mapped(end) - pts)?;
        let earliest = now.map_or(0, |time| time + SUBMISSION_LEAD);
        let start = pts.max(self.audio_output_end).max(earliest);
        let skip = usize::try_from(start - pts)?.min(samples);

        self.audio_input_end = self.audio_input_end.max(end);

        Ok(AudioSchedule { pts, samples, skip })
    }

    pub(super) fn audio_submitted(&mut self, end: i64) {
        self.audio_output_end = self.audio_output_end.max(end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_and_video_share_an_epoch_at_nonzero_pts() {
        let mut clock = Clock::default();

        assert_eq!(clock.program_time(97_000, TIME_BASE), START_HEADROOM);
        assert_eq!(
            clock.program_time(50, Rational(1, FPS as i32)),
            START_HEADROOM - 1_000
        );
        assert_eq!(
            clock.program_time(51, Rational(1, FPS as i32)),
            START_HEADROOM + 920
        );
    }

    #[test]
    fn a_slipping_hardware_clock_corrects_both_tracks() {
        for ppm in [-1000_i64, 1000] {
            let mut clock = Clock::default();
            let mut audio_correction = 0_i64;
            let mut video_correction = 0_i64;
            let mut end = None;
            let mut last_lead = 0;

            for frame in 0..FPS as i64 * 120 {
                let input = START_HEADROOM + frame * FRAME_SAMPLES;
                let now = input - TARGET_LEAD + (input - START_HEADROOM) * ppm / 1_000_000;
                let video = clock.video(input, Some(now)).unwrap();
                let audio = clock
                    .audio(input, FRAME_SAMPLES as usize, Some(now))
                    .unwrap();

                if let Some(video) = video {
                    video_correction += i64::from(video.frames) - 1;
                    last_lead = video.pts - now;
                    clock.video_submitted(video);
                } else {
                    video_correction -= 1;
                }

                assert_eq!(audio.skip, 0);
                if let Some(end) = end {
                    assert_eq!(audio.pts, end);
                }

                end = Some(audio.pts + audio.samples as i64);
                clock.audio_submitted(end.unwrap());
                audio_correction += audio.samples as i64 - FRAME_SAMPLES;
            }

            assert_eq!(audio_correction.signum(), ppm.signum());
            assert_eq!(video_correction.signum(), ppm.signum());
            assert!((audio_correction - video_correction * FRAME_SAMPLES).abs() <= FRAME_SAMPLES);
            assert!((last_lead - TARGET_LEAD).abs() < FRAME_SAMPLES);
        }
    }

    #[test]
    fn stale_media_recovers_at_the_next_output_slot() {
        let mut clock = Clock::default();
        let start = START_HEADROOM;
        let first = clock.video(start, None).unwrap().unwrap();

        clock.video_submitted(first);

        let now = start + 3 * FRAME_SAMPLES;
        assert!(
            clock
                .video(start + FRAME_SAMPLES, Some(now))
                .unwrap()
                .is_none()
        );
        let stale_audio = clock
            .audio(start, FRAME_SAMPLES as usize, Some(now))
            .unwrap();

        assert_eq!(stale_audio.skip, stale_audio.samples);
        let current = clock
            .video(start + 4 * FRAME_SAMPLES, Some(now))
            .unwrap()
            .unwrap();

        assert_eq!(current.pts, start + 4 * FRAME_SAMPLES);
        assert_eq!(current.frames, 1);
    }
}
