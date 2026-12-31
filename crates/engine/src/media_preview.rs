use std::{
    io::Write,
    path::{Path, PathBuf},
    slice,
};

use anyhow::{Context, Result, bail, ensure};
use ffmpeg_next::{codec, format, frame, media, software::scaling, util::format::Pixel};

const WIDTH: usize = 160;
const HEIGHT: usize = 90;
const POSTER_WIDTH: usize = 512;
const POSTER_HEIGHT: usize = 288;
const COLUMNS: usize = 5;
const PER_SHEET: usize = 40;

pub struct PreviewPaths {
    pub thumbnail: PathBuf,
    pub vtt: Option<PathBuf>,
}

pub fn sprite_sheets(vtt: &Path, duration_ms: u64) -> impl Iterator<Item = PathBuf> + '_ {
    let count = duration_ms
        .div_ceil(sample_interval(duration_ms))
        .div_ceil(PER_SHEET as u64);

    (1..=count).map(|index| vtt.with_file_name(sheet_name(vtt, index)))
}

fn sample_interval(duration_ms: u64) -> u64 {
    10_000.max(duration_ms.div_ceil(200))
}

fn sheet_name(vtt: &Path, index: u64) -> String {
    let stem = vtt.file_stem().unwrap_or_default().to_string_lossy();

    format!("{stem}-{index:03}.webp")
}

struct VideoPreview {
    input: format::context::Input,
    decoder: codec::decoder::Video,
    stream_index: usize,
    origin: i64,
    time_base: f64,
    duration_ms: u64,
}

fn open_preview_input(
    source: &str,
    cancelled: impl Fn() -> bool + Send + 'static,
) -> Result<format::context::Input> {
    ensure!(!cancelled(), "Media preview cancelled");
    Ok(format::input_with_interrupt(source, cancelled)?)
}

impl VideoPreview {
    fn open(source: &str, cancelled: impl Fn() -> bool + Send + 'static) -> Result<Option<Self>> {
        let input = open_preview_input(source, cancelled)?;
        let Some(stream) = input.streams().best(media::Type::Video) else {
            return Ok(None);
        };
        let stream_index = stream.index();
        let time_base = f64::from(stream.time_base());
        let origin = match stream.start_time() {
            ffmpeg_next::ffi::AV_NOPTS_VALUE => 0,
            timestamp => timestamp,
        };
        let duration_ms = if stream.duration() > 0 {
            (stream.duration() as f64 * time_base * 1000.0).round() as u64
        } else {
            input.duration().max(0) as u64 / 1000
        };
        let decoder = codec::context::Context::from_parameters(stream.parameters())?
            .decoder()
            .video()?;

        Ok(Some(Self {
            input,
            decoder,
            stream_index,
            origin,
            time_base,
            duration_ms,
        }))
    }

    fn tile_at(&mut self, at: u64, size: (usize, usize)) -> Result<Vec<u8>> {
        if at > 0 {
            let timestamp = ((self.origin as f64 * self.time_base * 1_000_000.0) as i64)
                .saturating_add((at as i64).saturating_mul(1000));

            self.input
                .seek(timestamp, ..timestamp)
                .or_else(|_| self.input.seek(timestamp, ..))?;
            self.decoder.flush();
        }

        decode_tile(
            &mut self.input,
            &mut self.decoder,
            self.stream_index,
            self.origin,
            self.time_base,
            at,
            size,
        )
    }
}

/// Write one thumbnail at the given fraction of the video timeline.
pub fn generate_thumbnail(
    source: &str,
    position: f64,
    thumbnail: &Path,
    cancelled: impl Fn() -> bool + Send + 'static,
) -> Result<()> {
    let mut video = VideoPreview::open(source, cancelled)?.context("Media has no video stream")?;
    ensure!(
        video.duration_ms > 0,
        "Cannot choose a thumbnail position without a video duration"
    );

    let at = ((video.duration_ms - 1) as f64 * position.clamp(0.0, 1.0)) as u64;
    write_poster(&mut video, at, thumbnail)
}

fn write_poster(video: &mut VideoPreview, at: u64, thumbnail: &Path) -> Result<()> {
    let image = video.tile_at(at, (POSTER_WIDTH, POSTER_HEIGHT))?;

    write_atomic(thumbnail, &webp(&image, POSTER_WIDTH, POSTER_HEIGHT)?)
}

/// Generate still images from a video at caller-validated paths.
pub fn generate(
    source: &str,
    duration_ms: Option<u64>,
    thumbnail_position: Option<f64>,
    thumbnail: &Path,
    vtt: &Path,
    cancelled: impl Fn() -> bool + Clone + Send + 'static,
) -> Result<Option<PreviewPaths>> {
    let Some(mut video) = VideoPreview::open(source, cancelled.clone())? else {
        return Ok(None);
    };

    let duration = duration_ms.unwrap_or(0);
    let interval = sample_interval(duration);
    let samples = duration.div_ceil(interval) as usize;
    let mut cues = String::from("WEBVTT\n\n");

    for start in (0..samples).step_by(PER_SHEET) {
        let count = PER_SHEET.min(samples - start);
        let sheet_width = WIDTH * count.min(COLUMNS);
        let sheet_height = HEIGHT * count.div_ceil(COLUMNS);
        let mut sheet = vec![0; sheet_width * sheet_height * 3];
        let sheet_name = sheet_name(vtt, (start / PER_SHEET + 1) as u64);
        let mut url = url::Url::parse("https://localhost/")?;
        url.path_segments_mut()
            .map_err(|()| anyhow::anyhow!("could not encode preview filename"))?
            .push(&sheet_name);
        let sheet_uri = url.path().trim_start_matches('/');

        for index in 0..count {
            ensure!(!cancelled(), "Video preview cancelled");
            let from = (start + index) as u64 * interval;
            let to = (from + interval).min(duration);
            let at = from + to.saturating_sub(from) / 2;
            let image = video.tile_at(at, (WIDTH, HEIGHT))?;
            let x = index % COLUMNS * WIDTH;
            let y = index / COLUMNS * HEIGHT;
            for (row, pixels) in image.as_chunks::<{ WIDTH * 3 }>().0.iter().enumerate() {
                let offset = ((y + row) * sheet_width + x) * 3;
                sheet[offset..offset + pixels.len()].copy_from_slice(pixels);
            }
            if to > from {
                use std::fmt::Write as _;
                writeln!(
                    cues,
                    "{} --> {}\n{sheet_uri}#xywh={x},{y},{WIDTH},{HEIGHT}\n",
                    timestamp(from),
                    timestamp(to)
                )?;
            }
        }

        if duration > 0 {
            write_atomic(
                &vtt.with_file_name(sheet_name),
                &webp(&sheet, sheet_width, sheet_height)?,
            )?;
        }
    }

    ensure!(!cancelled(), "Video preview cancelled");
    if let Some(position) = thumbnail_position.filter(|_| video.duration_ms > 0) {
        generate_thumbnail(source, position, thumbnail, cancelled)?;
    } else {
        let at = if video.duration_ms > 0 {
            video.duration_ms / 2
        } else {
            duration / 2
        };
        write_poster(&mut video, at, thumbnail)?;
    }

    if duration > 0 {
        write_atomic(vtt, cues.as_bytes())?;
    }
    Ok(Some(PreviewPaths {
        thumbnail: thumbnail.to_owned(),
        vtt: (duration > 0).then(|| vtt.to_owned()),
    }))
}

/// Probe in the default playout stream order and check that its tracks can decode.
pub fn inspect(
    source: &str,
    cancelled: impl Fn() -> bool + Clone + Send + 'static,
) -> Result<(crate::EngineMediaProbe, Result<Vec<String>>)> {
    let mut input = open_preview_input(source, cancelled.clone())?;
    let probe = crate::utils::media_info::probe_open_media(&input, true);

    Ok((probe, check_playback(&mut input, cancelled)))
}

fn check_playback(
    input: &mut format::context::Input,
    cancelled: impl Fn() -> bool,
) -> Result<Vec<String>> {
    use ffmpeg_next::{Error, Packet, util::error::EAGAIN};

    let mut tracks = Vec::new();
    let mut issues = Vec::new();

    for (kind, label) in [(media::Type::Video, "Video"), (media::Type::Audio, "Audio")] {
        let Some(stream) = input.streams().best(kind) else {
            continue;
        };
        let open = || -> Result<_> {
            let parameters = stream.parameters();
            let codec = codec::decoder::find(parameters.id()).context("decoder unavailable")?;

            Ok(codec::context::Context::from_parameters(parameters)?
                .decoder()
                .open_as(codec)?)
        };

        match open() {
            Ok(decoder) => tracks.push((stream.index(), label, decoder)),
            Err(error) => issues.push(format!("{label} cannot be decoded: {error:#}")),
        }
    }

    let mut packet = Packet::empty();
    // The underlying AVFrame can receive either video or audio.
    let mut frame = frame::Video::empty();

    for _ in 0..4096 {
        ensure!(!cancelled(), "Playback check cancelled");
        if tracks.is_empty() {
            break;
        }

        match packet.read(input) {
            Ok(()) => {}
            Err(Error::Eof) => break,
            Err(error) => return Err(error.into()),
        }

        if let Some(position) = tracks
            .iter()
            .position(|(index, _, _)| *index == packet.stream())
        {
            let (_, label, decoder) = &mut tracks[position];
            match decoder
                .send_packet(&packet)
                .and_then(|()| decoder.receive_frame(&mut frame))
            {
                Ok(()) => {
                    if frame.is_corrupt() {
                        issues.push(format!("{label} produced a corrupt frame"));
                    }
                    tracks.swap_remove(position);
                }
                Err(Error::Other { errno }) if errno == EAGAIN => {}
                Err(error) => {
                    issues.push(format!("{label} cannot be decoded: {error}"));
                    tracks.swap_remove(position);
                }
            }
        }
    }

    for (_, label, mut decoder) in tracks {
        if decoder
            .send_eof()
            .and_then(|()| decoder.receive_frame(&mut frame))
            .is_err()
        {
            issues.push(format!(
                "{label} did not produce a decodable frame during the playback check"
            ));
        } else if frame.is_corrupt() {
            issues.push(format!("{label} produced a corrupt frame"));
        }
    }

    Ok(issues)
}

fn decode_tile(
    input: &mut format::context::Input,
    decoder: &mut codec::decoder::Video,
    stream_index: usize,
    origin: i64,
    time_base: f64,
    target_ms: u64,
    size: (usize, usize),
) -> Result<Vec<u8>> {
    let mut decoded = frame::Video::empty();
    let mut last = None;
    let mut packet = ffmpeg_next::Packet::empty();
    loop {
        match packet.read(input) {
            Ok(()) => {}
            Err(ffmpeg_next::Error::Eof) => break,
            Err(error) => return Err(error.into()),
        }

        if packet.stream() != stream_index {
            continue;
        }
        decoder.send_packet(&packet)?;
        while receive_preview_frame(decoder, &mut decoded)? {
            if reached(&decoded, origin, time_base, target_ms) {
                return tile(&decoded, size);
            }
            last = Some(std::mem::replace(&mut decoded, frame::Video::empty()));
        }
    }
    decoder.send_eof()?;
    while receive_preview_frame(decoder, &mut decoded)? {
        if reached(&decoded, origin, time_base, target_ms) {
            return tile(&decoded, size);
        }
        last = Some(std::mem::replace(&mut decoded, frame::Video::empty()));
    }
    tile(&last.context("no decoded video frame")?, size)
}

fn receive_preview_frame(
    decoder: &mut codec::decoder::Video,
    frame: &mut frame::Video,
) -> Result<bool> {
    use ffmpeg_next::{Error, util::error::EAGAIN};

    match decoder.receive_frame(frame) {
        Ok(()) if frame.is_corrupt() => bail!("Video decoder produced a corrupt frame"),
        Ok(()) => Ok(true),
        Err(Error::Eof) => Ok(false),
        Err(Error::Other { errno }) if errno == EAGAIN => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn reached(frame: &frame::Video, origin: i64, time_base: f64, target_ms: u64) -> bool {
    frame.timestamp().is_none_or(|pts| {
        pts.saturating_sub(origin) as f64 * time_base * 1000.0 >= target_ms as f64
    })
}

fn tile(input: &frame::Video, (canvas_width, canvas_height): (usize, usize)) -> Result<Vec<u8>> {
    let aspect = input.width() as f64 / input.height() as f64;
    let width = canvas_width.min((canvas_height as f64 * aspect).round().max(1.0) as usize);
    let height = canvas_height.min((canvas_width as f64 / aspect).round().max(1.0) as usize);
    let mut scaler = scaling::Context::get(
        input.format(),
        input.width(),
        input.height(),
        Pixel::RGB24,
        width as u32,
        height as u32,
        scaling::Flags::BILINEAR,
    )?;
    let mut rgb = frame::Video::empty();
    scaler.run(input, &mut rgb)?;
    let mut tile = vec![0; canvas_width * canvas_height * 3];
    for row in 0..height {
        let start = row * rgb.stride(0);
        let dest =
            ((row + (canvas_height - height) / 2) * canvas_width + (canvas_width - width) / 2) * 3;
        tile[dest..dest + width * 3].copy_from_slice(&rgb.data(0)[start..start + width * 3]);
    }
    Ok(tile)
}

fn webp(rgb: &[u8], width: usize, height: usize) -> Result<Vec<u8>> {
    let mut output = std::ptr::null_mut();
    // SAFETY: the RGB buffer contains exactly width * height packed pixels.
    let len = unsafe {
        libwebp_sys::WebPEncodeRGB(
            rgb.as_ptr(),
            width as i32,
            height as i32,
            (width * 3) as i32,
            75.0,
            &mut output,
        )
    };
    if len == 0 || output.is_null() {
        bail!("WebP encoding failed");
    }
    // SAFETY: libwebp returns len initialized bytes and owns the allocation until WebPFree.
    let result = unsafe { slice::from_raw_parts(output, len).to_vec() };
    unsafe { libwebp_sys::WebPFree(output.cast()) };
    Ok(result)
}

fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    let mut file =
        tempfile::NamedTempFile::new_in(path.parent().context("missing preview directory")?)?;
    file.write_all(data)?;
    file.persist(path)?;
    Ok(())
}

fn timestamp(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

#[cfg(test)]
mod tests {
    use std::{
        net::TcpListener,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        thread,
        time::Duration,
    };

    use super::*;

    #[test]
    fn preview_open_observes_cancellation_during_stream_discovery() {
        ffmpeg_next::init().unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let interrupt = cancelled.clone();
        let (connected_tx, connected_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let server = thread::spawn(move || {
            let (_stream, _) = listener.accept().unwrap();
            connected_tx.send(()).unwrap();
            let _ = release_rx.recv_timeout(Duration::from_secs(8));
        });
        let (done_tx, done_rx) = mpsc::channel();
        let reader = thread::spawn(move || {
            let result = inspect(&format!("tcp://{address}"), move || {
                interrupt.load(Ordering::Relaxed)
            });
            let _ = done_tx.send(
                result
                    .err()
                    .and_then(|error| error.downcast::<ffmpeg_next::Error>().ok()),
            );
        });

        connected_rx.recv_timeout(Duration::from_secs(4)).unwrap();
        cancelled.store(true, Ordering::Relaxed);
        let result = done_rx.recv_timeout(Duration::from_secs(4));
        drop(release_tx);
        reader.join().unwrap();
        server.join().unwrap();

        assert_eq!(result.unwrap(), Some(ffmpeg_next::Error::Exit));
    }
}
