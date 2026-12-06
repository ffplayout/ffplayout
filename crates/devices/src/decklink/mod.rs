pub(crate) mod capture;

use std::{
    array,
    ffi::{CStr, CString, c_char, c_void},
    ops::Range,
    path::Path,
    ptr::{self, NonNull},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use ffmpeg_next::{
    ChannelLayout, Rational, ffi,
    format::{Pixel, Sample, sample::Type},
    frame,
    software::{resampling, scaling},
};

mod clock;

use crate::{
    DECKLINK_MODES, DeckLinkDevice, ProgramFormat, decklink_supports_rate, entirely_stereo,
};

use self::clock::{Clock, RATE, TICKS_PER_SAMPLE, TICKS_PER_SECOND};

const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;
const BUFFER_WAIT: Duration = Duration::from_millis(120);
const BUFFER_POLL: Duration = Duration::from_millis(1);

unsafe extern "C" {
    fn ff_decklink_devices(
        path: *const c_char,
        context: *mut c_void,
        modes: *const u32,
        count: u32,
        device: extern "C" fn(*mut c_void, *const c_char, *const c_char, u32),
    ) -> *const c_char;
    fn ff_decklink_open(
        path: *const c_char,
        identifier: *const c_char,
        mode: u32,
        frame_ticks: i64,
        time_scale: i64,
        handle: *mut *mut c_void,
    ) -> *const c_char;
    fn ff_decklink_close(handle: *mut c_void);
    fn ff_decklink_clock(handle: *mut c_void, time: *mut i64) -> i32;
    fn ff_decklink_buffer(
        handle: *mut c_void,
        index: *mut u32,
        bytes: *mut *mut c_void,
        running: *mut bool,
    ) -> *const c_char;
    fn ff_decklink_video(handle: *mut c_void, index: u32, pts: i64, count: u32) -> *const c_char;
    fn ff_decklink_audio(
        handle: *mut c_void,
        pcm: *mut i16,
        count: u32,
        pts: i64,
        written: *mut u32,
        running: *mut bool,
    ) -> *const c_char;
    #[cfg(test)]
    fn ff_decklink_completed(handle: *mut c_void) -> u64;
}

fn runtime_path() -> Result<Option<CString>> {
    let Some(value) = std::env::var_os("FFPLAYOUT_DECKLINK_LIBRARY").or_else(|| {
        crate::RUNTIME_PATHS
            .get()?
            .decklink_library
            .as_ref()
            .map(|path| path.as_os_str().to_owned())
    }) else {
        return Ok(None);
    };

    ensure!(
        !cfg!(windows),
        "DeckLink uses the registered Desktop Video driver on Windows"
    );
    ensure!(
        Path::new(&value).is_absolute(),
        "FFPLAYOUT_DECKLINK_LIBRARY must be absolute"
    );

    Ok(Some(CString::new(value.as_encoded_bytes())?))
}

fn check(error: *const c_char) -> Result<()> {
    if !error.is_null() {
        // SAFETY: the bridge returns a string literal or the thread-local dlerror text.
        let error = unsafe { CStr::from_ptr(error) };

        bail!("DeckLink: {}", error.to_string_lossy());
    }

    Ok(())
}

pub fn decklink_devices() -> Result<Vec<DeckLinkDevice>> {
    let path = runtime_path()?;

    discover_devices(path.as_deref())
}

fn discover_devices(path: Option<&CStr>) -> Result<Vec<DeckLinkDevice>> {
    extern "C" fn collect(
        context: *mut c_void,
        id: *const c_char,
        name: *const c_char,
        supported: u32,
    ) {
        // SAFETY: discovery calls this synchronously with a live vector and two C strings.
        unsafe {
            let devices = &mut *context.cast::<Vec<DeckLinkDevice>>();
            devices.push(DeckLinkDevice {
                id: CStr::from_ptr(id).to_string_lossy().into_owned(),
                name: CStr::from_ptr(name).to_string_lossy().into_owned(),
                frame_rates: DECKLINK_MODES
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| supported & (1 << index) != 0)
                    .map(|(_, (rate, _))| *rate)
                    .collect(),
            });
        }
    }

    let mut devices = Vec::new();
    let modes = DECKLINK_MODES.map(|(_, mode)| mode);

    // SAFETY: the optional C string and callback context live through the synchronous call.
    check(unsafe {
        ff_decklink_devices(
            path.map_or(ptr::null(), CStr::as_ptr),
            ptr::from_mut(&mut devices).cast(),
            modes.as_ptr(),
            modes.len() as u32,
            collect,
        )
    })?;

    Ok(devices)
}

struct Playback(NonNull<c_void>);

impl Drop for Playback {
    fn drop(&mut self) {
        // SAFETY: this is the unique owner of the handle returned by ff_decklink_open.
        unsafe { ff_decklink_close(self.0.as_ptr()) };
    }
}

impl Playback {
    fn clock(&self) -> Result<Option<i64>> {
        let mut time = 0;

        // SAFETY: the playback handle and the clock out-parameter are live.
        match unsafe { ff_decklink_clock(self.0.as_ptr(), &mut time) } {
            0 => Ok(None),
            1 => Ok(Some(time)),
            _ => bail!("DeckLink: querying the hardware stream clock"),
        }
    }

    fn video_buffer(&self, running: impl Fn() -> Result<()>) -> Result<Option<(u32, NonNull<u8>)>> {
        let deadline = Instant::now() + BUFFER_WAIT;

        loop {
            let mut index = 0;
            let mut bytes = ptr::null_mut();
            let mut started = false;

            // SAFETY: the handle is live and an idle frame remains available
            // until the calling worker schedules it.
            check(unsafe {
                ff_decklink_buffer(self.0.as_ptr(), &mut index, &mut bytes, &mut started)
            })?;

            if let Some(bytes) = NonNull::new(bytes.cast()) {
                return Ok(Some((index, bytes)));
            }

            // Before playback there are no completion callbacks. Keep the
            // worker free to consume the audio needed to start the card.
            if !started {
                return Ok(None);
            }

            running()?;
            ensure!(Instant::now() < deadline, "DeckLink video queue stalled");
            thread::sleep(BUFFER_POLL);
        }
    }
}

pub(super) fn validate_format(size: (u32, u32), program: ProgramFormat) -> Result<()> {
    ensure!(
        size == (WIDTH, HEIGHT)
            && program.sample_rate == RATE
            && decklink_supports_rate(program.video_time_base.invert()),
        "DeckLink requires a supported progressive 1920x1080 frame rate and 48 kHz program audio"
    );

    Ok(())
}

pub(super) struct DeckLinkOutput {
    playback: Playback,
    identifier: String,
    video_base: Rational,
    audio_base: Rational,
    audio_layout: ChannelLayout,
    clock: Clock,
    scaler: Option<scaling::Context>,
    downmix: Option<resampling::Context>,
    pcm: Vec<i16>,
    adjusted_pcm: Vec<i16>,
}

impl DeckLinkOutput {
    pub(super) fn open(identifier: &str, size: (u32, u32), program: ProgramFormat) -> Result<Self> {
        validate_format(size, program)?;

        let rate = program.video_time_base.invert();
        let &(rate, mode) = DECKLINK_MODES
            .iter()
            .find(|(candidate, _)| *candidate == rate)
            .context("missing DeckLink display mode")?;
        let frame_ticks =
            TICKS_PER_SECOND * i64::from(rate.denominator()) / i64::from(rate.numerator());

        let identifier = identifier.trim();
        let c_identifier = CString::new(identifier)?;
        let path = runtime_path()?;
        let downmix = (program.audio_layout == ChannelLayout::_5POINT1_BACK)
            .then(|| {
                resampling::Context::get(
                    Sample::F32(Type::Planar),
                    ChannelLayout::_5POINT1_BACK,
                    RATE,
                    Sample::I16(Type::Packed),
                    ChannelLayout::STEREO,
                    RATE,
                )
            })
            .transpose()?;
        let mut handle = ptr::null_mut();

        // SAFETY: both input strings and the out-parameter live through the call.
        check(unsafe {
            ff_decklink_open(
                path.as_ref().map_or(ptr::null(), |path| path.as_ptr()),
                c_identifier.as_ptr(),
                mode,
                frame_ticks,
                TICKS_PER_SECOND,
                &mut handle,
            )
        })?;
        let playback = Playback(NonNull::new(handle).context("missing DeckLink playback handle")?);

        Ok(Self {
            playback,
            identifier: identifier.into(),
            video_base: program.video_time_base,
            audio_base: program.audio_time_base,
            audio_layout: program.audio_layout,
            clock: Clock::new(frame_ticks),
            scaler: None,
            downmix,
            pcm: Vec::new(),
            adjusted_pcm: Vec::new(),
        })
    }

    pub(super) fn matches_program(&self, program: ProgramFormat) -> bool {
        self.video_base == program.video_time_base
            && self.audio_base == program.audio_time_base
            && self.audio_layout == program.audio_layout
    }

    pub(super) fn identifier(&self) -> &str {
        &self.identifier
    }

    pub(super) fn video(
        &mut self,
        input: &frame::Video,
        running: impl Fn() -> Result<()>,
    ) -> Result<()> {
        let input_pts = self.clock.program_time(
            input.pts().context("missing DeckLink video PTS")?,
            self.video_base,
        );
        let Some(mut schedule) = self.clock.video(input_pts, self.playback.clock()?)? else {
            return Ok(());
        };
        let Some((index, bytes)) = self.playback.video_buffer(running)? else {
            return Ok(());
        };
        let handle = self.playback.0.as_ptr();
        let stride = WIDTH as usize * 2;

        let same_format =
            (input.format(), input.width(), input.height()) == (Pixel::UYVY422, WIDTH, HEIGHT);
        if !same_format
            && self.scaler.as_ref().is_none_or(|scaler| {
                let definition = scaler.input();

                (definition.format, definition.width, definition.height)
                    != (input.format(), input.width(), input.height())
            })
        {
            self.scaler = Some(scaling::Context::get(
                input.format(),
                input.width(),
                input.height(),
                Pixel::UYVY422,
                WIDTH,
                HEIGHT,
                scaling::Flags::BILINEAR,
            )?);
        }

        if same_format {
            let source_stride = input.stride(0);
            let source = input.data(0);
            let rows = HEIGHT as usize;

            ensure!(
                source_stride >= stride && source.len() / rows >= source_stride,
                "invalid DeckLink source stride or buffer length"
            );

            // SAFETY: the source frame and the exclusive SDK buffer are disjoint.
            // Use raw writes because the SDK may hand out uninitialized memory.
            unsafe {
                if source_stride == stride {
                    ptr::copy_nonoverlapping(source.as_ptr(), bytes.as_ptr(), stride * rows);
                } else {
                    for row in 0..rows {
                        ptr::copy_nonoverlapping(
                            source.as_ptr().add(row * source_stride),
                            bytes.as_ptr().add(row * stride),
                            stride,
                        );
                    }
                }
            }
        } else {
            let scaler = self.scaler.as_mut().context("missing DeckLink scaler")?;
            let destination = [
                bytes.as_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            ];
            let strides = [stride as i32, 0, 0, 0];
            let input_height = i32::try_from(input.height())?;

            // SAFETY: the scaler matches the source and writes to the acquired UYVY plane.
            let rows = unsafe {
                let frame = &*input.as_ptr();

                ffi::sws_scale(
                    scaler.as_mut_ptr(),
                    frame.data.as_ptr().cast(),
                    frame.linesize.as_ptr(),
                    0,
                    input_height,
                    destination.as_ptr(),
                    strides.as_ptr(),
                )
            };

            ensure!(
                rows == HEIGHT as i32,
                "DeckLink conversion returned {rows} rows"
            );
        }

        // Waiting for the pool or converting pixels can consume the remaining
        // lead. A repeated frame may still have a second, future slot.
        if let Some(now) = self.playback.clock()? {
            while schedule.frames > 0 && schedule.pts <= now {
                schedule.pts += self.clock.frame_ticks;
                schedule.frames -= 1;
            }

            if schedule.frames == 0 {
                return Ok(());
            }
        }

        // SAFETY: index identifies the idle frame acquired above. The callback retires it.
        check(unsafe { ff_decklink_video(handle, index, schedule.pts, schedule.frames) })?;
        self.clock.video_submitted(schedule);

        Ok(())
    }

    pub(super) fn audio(
        &mut self,
        input: &frame::Audio,
        stereo_ranges: impl Iterator<Item = Range<usize>> + Clone,
        running: impl Fn() -> Result<()>,
    ) -> Result<()> {
        let samples = input.samples();

        if samples == 0 {
            return Ok(());
        }

        ensure!(
            input.format() == Sample::F32(Type::Planar) && input.rate() == RATE,
            "DeckLink requires 48 kHz planar f32 program audio"
        );
        let input_pts = self.clock.program_time(
            input.pts().context("missing DeckLink audio PTS")?,
            self.audio_base,
        );
        let schedule = self
            .clock
            .audio(input_pts, samples, self.playback.clock()?)?;

        if schedule.skip == schedule.samples {
            return Ok(());
        }

        self.pcm.resize(samples * 2, 0);
        match input.channel_layout() {
            layout if layout == ChannelLayout::MONO => {
                for (stereo, sample) in self
                    .pcm
                    .as_chunks_mut::<2>()
                    .0
                    .iter_mut()
                    .zip(input.plane::<f32>(0))
                {
                    stereo.fill(pcm_sample(*sample));
                }
            }
            layout
                if layout == ChannelLayout::STEREO
                    || (layout == ChannelLayout::_5POINT1_BACK
                        && entirely_stereo(samples, stereo_ranges.clone())) =>
            {
                pack_stereo(input, &mut self.pcm, 0..samples);
            }
            layout if layout == ChannelLayout::_5POINT1_BACK => {
                let mixer = self.downmix.as_mut().context("missing DeckLink downmix")?;
                let count = i32::try_from(samples)?;
                let source: [*const u8; 6] =
                    array::from_fn(|channel| input.plane::<f32>(channel).as_ptr().cast());
                let destination = [self.pcm.as_mut_ptr().cast()];

                // SAFETY: six initialized input planes and one packed stereo output for count samples.
                let converted = unsafe {
                    ffi::swr_convert(
                        mixer.as_mut_ptr(),
                        destination.as_ptr(),
                        count,
                        source.as_ptr(),
                        count,
                    )
                };

                ensure!(
                    converted == count,
                    "DeckLink audio conversion returned {converted} samples"
                );
                for range in stereo_ranges {
                    pack_stereo(input, &mut self.pcm, range);
                }
            }
            _ => bail!("unsupported DeckLink program audio layout"),
        }

        let buffer = if schedule.samples == samples {
            &mut self.pcm
        } else {
            compensate_pcm(&self.pcm, schedule.samples, &mut self.adjusted_pcm);

            &mut self.adjusted_pcm
        };
        let mut offset = schedule.skip;
        let timeout = Instant::now() + BUFFER_WAIT;

        while offset < schedule.samples {
            let count = u32::try_from(schedule.samples - offset)?;
            let mut written = 0;
            let mut started = false;

            // SAFETY: the handle is live and the SDK consumes at most count packed stereo samples.
            check(unsafe {
                ff_decklink_audio(
                    self.playback.0.as_ptr(),
                    buffer[offset * 2..].as_mut_ptr(),
                    count,
                    schedule.pts + offset as i64,
                    &mut written,
                    &mut started,
                )
            })?;
            ensure!(
                written <= count,
                "DeckLink returned an invalid audio sample count"
            );

            if written != 0 {
                offset += written as usize;
                self.clock.audio_submitted(schedule.pts + offset as i64);
                continue;
            }

            if !started {
                break;
            }

            running()?;
            if let Some(now) = self.playback.clock()? {
                let elapsed = (now.div_euclid(TICKS_PER_SAMPLE) + 1)
                    .saturating_sub(schedule.pts)
                    .clamp(0, schedule.samples as i64);
                offset = offset.max(elapsed as usize);
            }

            if offset < schedule.samples {
                ensure!(Instant::now() < timeout, "DeckLink audio queue stalled");
                thread::sleep(BUFFER_POLL);
            }
        }

        Ok(())
    }
}

/// The clock correction typically changes a block by one or two samples.
fn compensate_pcm(source: &[i16], samples: usize, output: &mut Vec<i16>) {
    let source = source.as_chunks::<2>().0;

    output.resize(samples * 2, 0);

    for (index, stereo) in output.as_chunks_mut::<2>().0.iter_mut().enumerate() {
        let position = index * source.len();
        let left = position / samples;
        let right = (left + 1).min(source.len() - 1);
        let fraction = (position % samples) as i64;
        let scale = samples as i64;

        for channel in 0..2 {
            let first = i64::from(source[left][channel]);
            let second = i64::from(source[right][channel]);

            stereo[channel] = (first + (second - first) * fraction / scale) as i16;
        }
    }
}

fn pack_stereo(input: &frame::Audio, pcm: &mut [i16], range: std::ops::Range<usize>) {
    let left = &input.plane::<f32>(0)[range.clone()];
    let right = &input.plane::<f32>(1)[range.clone()];

    for ((slot, left), right) in pcm[range.start * 2..range.end * 2]
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(left)
        .zip(right)
    {
        slot[0] = pcm_sample(*left);
        slot[1] = pcm_sample(*right);
    }
}

fn pcm_sample(value: f32) -> i16 {
    (value * 32768.0).round() as i16
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    const FPS: i32 = 25;
    const FRAME_SAMPLES: i64 = RATE as i64 / FPS as i64;
    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn discovery_reports_a_missing_runtime() {
        assert!(discover_devices(Some(c"/dev/null/libDeckLinkAPI")).is_err());
    }

    #[test]
    #[ignore = "requires FFPLAYOUT_DECKLINK_TEST_DEVICE and a DeckLink runtime"]
    fn full_pool_accepts_audio_in_preroll_and_waits_during_playback() {
        let id = std::env::var("FFPLAYOUT_DECKLINK_TEST_DEVICE").unwrap();
        let program = ProgramFormat {
            sample_rate: RATE,
            video_time_base: Rational(1, FPS),
            audio_time_base: Rational(1, RATE as i32),
            audio_layout: ChannelLayout::STEREO,
        };
        let mut device = DeckLinkOutput::open(&id, (WIDTH, HEIGHT), program).unwrap();
        let mut video = frame::Video::new(Pixel::YUV420P, WIDTH, HEIGHT);
        let mut audio = frame::Audio::new(
            Sample::F32(Type::Planar),
            FRAME_SAMPLES as usize,
            ChannelLayout::STEREO,
        );
        let waits = Cell::new(0);
        let observe_wait = || {
            waits.set(waits.get() + 1);

            Ok(())
        };

        audio.set_rate(RATE);
        for plane in 0..video.planes() {
            video.data_mut(plane).fill(128);
        }

        for channel in 0..audio.planes() {
            audio.plane_mut::<f32>(channel).fill(0.0);
        }

        for index in 0..16 {
            video.set_pts(Some(index));

            device.video(&video, observe_wait).unwrap();
        }

        assert_eq!(waits.get(), 0);
        assert_eq!(device.playback.clock().unwrap(), None);

        for index in 0..3 {
            audio.set_pts(Some(index * FRAME_SAMPLES));

            device.audio(&audio, std::iter::empty(), || Ok(())).unwrap();
        }

        assert!(device.playback.clock().unwrap().is_some());
        for index in 16..21 {
            video.set_pts(Some(index));

            device.video(&video, observe_wait).unwrap();
        }

        assert!(waits.get() > 0);
    }

    #[test]
    #[ignore = "requires FFPLAYOUT_DECKLINK_TEST_DEVICE and a DeckLink runtime"]
    fn scheduled_playback_reuses_buffers_and_reopens_the_device() {
        let id = std::env::var("FFPLAYOUT_DECKLINK_TEST_DEVICE").unwrap();
        let program = ProgramFormat {
            sample_rate: RATE,
            video_time_base: Rational(1, FPS),
            audio_time_base: Rational(1, RATE as i32),
            audio_layout: ChannelLayout::STEREO,
        };
        let devices = decklink_devices().unwrap();

        assert!(
            devices
                .iter()
                .any(|device| device.id == id || device.name == id)
        );

        ffmpeg_next::init().unwrap();

        let mut video = frame::Video::new(Pixel::YUV420P, WIDTH, HEIGHT);
        let mut audio = frame::Audio::new(
            Sample::F32(Type::Planar),
            FRAME_SAMPLES as usize,
            ChannelLayout::STEREO,
        );

        audio.set_rate(RATE);
        for plane in 0..video.planes() {
            video
                .data_mut(plane)
                .fill(if plane == 0 { 180 } else { 128 });
        }

        for channel in 0..2 {
            audio.plane_mut::<f32>(channel).fill(0.25);
        }

        for _ in 0..2 {
            let mut device = DeckLinkOutput::open(&id, (WIDTH, HEIGHT), program).unwrap();
            let start = Instant::now();

            assert!(DeckLinkOutput::open(&id, (WIDTH, HEIGHT), program).is_err());

            for index in 0..25 {
                video.set_pts(Some(400 + index));
                audio.set_pts(Some((400 + index) * FRAME_SAMPLES + 480));

                device.audio(&audio, std::iter::empty(), || Ok(())).unwrap();
                device.video(&video, || Ok(())).unwrap();
                thread::sleep(
                    (start + Duration::from_millis((index as u64 + 1) * 40))
                        .saturating_duration_since(Instant::now()),
                );
            }

            // SAFETY: the test holds the live playback handle.
            let completed = unsafe { ff_decklink_completed(device.playback.0.as_ptr()) };

            assert!(completed >= 16, "only {completed} completed frames");
        }
    }
}
