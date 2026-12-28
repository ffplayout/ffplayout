use std::{
    io::Write,
    path::{Path, PathBuf},
    slice,
};

use anyhow::{Context, Result, bail, ensure};
use ffmpeg_next::{codec, format, frame, media, software::scaling, util::format::Pixel};

const WIDTH: usize = 160;
const HEIGHT: usize = 90;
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

impl VideoPreview {
    fn open(source: &str) -> Result<Option<Self>> {
        let input = format::input(&source)?;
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

    fn tile_at(&mut self, at: u64) -> Result<Vec<u8>> {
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
        )
    }
}

/// Write one thumbnail at the given fraction of the video timeline.
pub fn generate_thumbnail(source: &str, position: f64, thumbnail: &Path) -> Result<()> {
    let mut video = VideoPreview::open(source)?.context("Media has no video stream")?;
    ensure!(
        video.duration_ms > 0,
        "Cannot choose a thumbnail position without a video duration"
    );

    let at = ((video.duration_ms - 1) as f64 * position.clamp(0.0, 1.0)) as u64;
    let image = video.tile_at(at)?;

    write_atomic(thumbnail, &webp(&image, WIDTH, HEIGHT)?)
}

/// Generate still images from a video. Paths are caller-validated and versioned.
pub fn generate(
    source: &str,
    duration_ms: Option<u64>,
    thumbnail_position: Option<f64>,
    thumbnail: &Path,
    vtt: &Path,
) -> Result<Option<PreviewPaths>> {
    let Some(mut video) = VideoPreview::open(source)? else {
        return Ok(None);
    };

    let duration = duration_ms.unwrap_or(0);
    let interval = sample_interval(duration);
    let samples = duration.div_ceil(interval).max(1) as usize;
    let mut cues = String::from("WEBVTT\n\n");
    let mut poster = None;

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
            let from = (start + index) as u64 * interval;
            let to = (from + interval).min(duration);
            let at = from + to.saturating_sub(from) / 2;
            let image = video.tile_at(at)?;
            let x = index % COLUMNS * WIDTH;
            let y = index / COLUMNS * HEIGHT;
            for (row, pixels) in image.as_chunks::<{ WIDTH * 3 }>().0.iter().enumerate() {
                let offset = ((y + row) * sheet_width + x) * 3;
                sheet[offset..offset + pixels.len()].copy_from_slice(pixels);
            }
            if thumbnail_position.is_none() && start + index == samples / 2 {
                poster = Some(image);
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

    if let Some(position) = thumbnail_position {
        generate_thumbnail(source, position, thumbnail)?;
    } else {
        write_atomic(
            thumbnail,
            &webp(
                &poster.context("video has no preview frame")?,
                WIDTH,
                HEIGHT,
            )?,
        )?;
    }

    if duration > 0 {
        write_atomic(vtt, cues.as_bytes())?;
    }
    Ok(Some(PreviewPaths {
        thumbnail: thumbnail.to_owned(),
        vtt: (duration > 0).then(|| vtt.to_owned()),
    }))
}

fn decode_tile(
    input: &mut format::context::Input,
    decoder: &mut codec::decoder::Video,
    stream_index: usize,
    origin: i64,
    time_base: f64,
    target_ms: u64,
) -> Result<Vec<u8>> {
    let mut decoded = frame::Video::empty();
    let mut last = None;
    for (stream, packet) in input.packets() {
        if stream.index() != stream_index {
            continue;
        }
        decoder.send_packet(&packet)?;
        while decoder.receive_frame(&mut decoded).is_ok() {
            if reached(&decoded, origin, time_base, target_ms) {
                return tile(&decoded);
            }
            last = Some(std::mem::replace(&mut decoded, frame::Video::empty()));
        }
    }
    decoder.send_eof()?;
    while decoder.receive_frame(&mut decoded).is_ok() {
        if reached(&decoded, origin, time_base, target_ms) {
            return tile(&decoded);
        }
        last = Some(std::mem::replace(&mut decoded, frame::Video::empty()));
    }
    tile(&last.context("no decoded video frame")?)
}

fn reached(frame: &frame::Video, origin: i64, time_base: f64, target_ms: u64) -> bool {
    frame.timestamp().is_none_or(|pts| {
        pts.saturating_sub(origin) as f64 * time_base * 1000.0 >= target_ms as f64
    })
}

fn tile(input: &frame::Video) -> Result<Vec<u8>> {
    let aspect = input.width() as f64 / input.height() as f64;
    let width = WIDTH.min((HEIGHT as f64 * aspect).round().max(1.0) as usize);
    let height = HEIGHT.min((WIDTH as f64 / aspect).round().max(1.0) as usize);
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
    let mut tile = vec![0; WIDTH * HEIGHT * 3];
    for row in 0..height {
        let start = row * rgb.stride(0);
        let dest = ((row + (HEIGHT - height) / 2) * WIDTH + (WIDTH - width) / 2) * 3;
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
