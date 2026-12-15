use std::{
    ffi::{CStr, CString},
    fmt::Write as _,
    ops::Range,
    ptr,
};

use anyhow::{Context, Result};
use ffmpeg_next::{
    ChannelLayout, DictionaryRef, Packet,
    codec::packet::{Mut as PacketMut, Ref as PacketRef},
    ffi, format, frame,
};

pub(crate) use ff_graphics::ffmpeg::reference_video_frame;

const STEREO_SOURCE_KEY: &str = "ffplayout.stereo_source";

pub(crate) fn stereo_source_ranges<'a>(
    metadata: &'a DictionaryRef<'a>,
    samples: usize,
) -> impl Iterator<Item = Range<usize>> + Clone + 'a {
    let value = metadata.get(STEREO_SOURCE_KEY);
    let entire = (value == Some("all")).then_some(0..samples);
    let ranges = value
        .filter(|value| *value != "all")
        .into_iter()
        .flat_map(|value| value.split(','))
        .filter_map(move |pair| {
            let (start, end) = pair.split_once(':')?;
            let start: usize = start.parse().ok()?;
            let end: usize = end.parse().ok()?;

            (start < end && start < samples).then_some(start..end.min(samples))
        });

    entire.into_iter().chain(ranges)
}

pub(crate) fn for_stereo_source_range(audio: &frame::Audio, visit: impl FnMut(Range<usize>)) {
    stereo_source_ranges(&audio.metadata(), audio.samples()).for_each(visit);
}

pub(crate) fn is_entirely_stereo_source(audio: &frame::Audio) -> bool {
    let mut end = 0;
    for_stereo_source_range(audio, |range| {
        if range.start <= end {
            end = end.max(range.end);
        }
    });

    end == audio.samples()
}

/// Private metadata follows references and clones but is never muxed.
pub(crate) fn mark_stereo_source(audio: &mut frame::Audio) {
    set_stereo_source(audio, "all");
}

pub(crate) fn mark_stereo_source_ranges(
    audio: &mut frame::Audio,
    ranges: impl IntoIterator<Item = Range<usize>>,
) {
    let mut value = String::new();

    for range in ranges {
        if !value.is_empty() {
            value.push(',');
        }

        // Formatting to a String is infallible.
        let _ = write!(value, "{}:{}", range.start, range.end);
    }

    if !value.is_empty() {
        set_stereo_source(audio, &value);
    }
}

fn set_stereo_source(audio: &mut frame::Audio, value: &str) {
    let mut metadata = audio.metadata().to_owned();

    metadata.set(STEREO_SOURCE_KEY, value);

    // SAFETY: the exclusively borrowed frame owns the old dictionary.
    // ffmpeg-next's setter transfers ownership without releasing it.
    unsafe { ffi::av_dict_free(&mut (*audio.as_mut_ptr()).metadata) };
    audio.set_metadata(metadata);
}

pub(crate) fn silent_audio(
    sample_rate: u32,
    layout: ChannelLayout,
    samples: usize,
    pts: i64,
) -> frame::Audio {
    let mut audio = frame::Audio::new(super::config::engine_audio_sample_format(), samples, layout);

    audio.set_rate(sample_rate);
    audio.set_pts(Some(pts));

    for channel in 0..audio.planes() {
        audio.plane_mut::<f32>(channel).fill(0.0);
    }

    audio
}

pub(crate) fn reference_audio_frame(source: &frame::Audio) -> Result<frame::Audio> {
    let mut referenced = frame::Audio::empty();
    let result = unsafe { ffi::av_frame_ref(referenced.as_mut_ptr(), source.as_ptr()) };

    if result < 0 {
        return Err(ffmpeg_next::Error::from(result)).context("referencing FFmpeg audio frame");
    }

    Ok(referenced)
}

pub(crate) fn make_video_frame_writable(frame: &mut frame::Video) -> Result<()> {
    let result = unsafe { ffi::av_frame_make_writable(frame.as_mut_ptr()) };

    if result < 0 {
        return Err(ffmpeg_next::Error::from(result)).context("making FFmpeg video frame writable");
    }

    Ok(())
}

pub(crate) fn make_audio_frame_writable(frame: &mut frame::Audio) -> Result<()> {
    let result = unsafe { ffi::av_frame_make_writable(frame.as_mut_ptr()) };

    if result < 0 {
        return Err(ffmpeg_next::Error::from(result)).context("making FFmpeg audio frame writable");
    }

    Ok(())
}

pub(crate) fn reference_packet(source: &Packet) -> Result<Packet> {
    let mut referenced = Packet::empty();
    let result = unsafe { ffi::av_packet_ref(referenced.as_mut_ptr(), source.as_ptr()) };

    if result < 0 {
        return Err(ffmpeg_next::Error::from(result)).context("referencing FFmpeg packet");
    }

    Ok(referenced)
}

pub(crate) fn trim_audio_start(input: &frame::Audio, skip: usize) -> Result<frame::Audio> {
    anyhow::ensure!(skip < input.samples(), "cannot trim an entire audio frame");
    let mut result = frame::Audio::new(
        input.format(),
        input.samples() - skip,
        input.channel_layout(),
    );
    result.set_rate(input.rate());
    result.set_pts(input.pts().map(|pts| pts + skip as i64));
    let mut stereo_ranges = Vec::new();

    for_stereo_source_range(input, |range| {
        if range.end > skip {
            stereo_ranges.push(range.start.saturating_sub(skip)..range.end - skip);
        }
    });
    mark_stereo_source_ranges(&mut result, stereo_ranges);

    for channel in 0..input.channels() as usize {
        result
            .plane_mut::<f32>(channel)
            .copy_from_slice(&input.plane::<f32>(channel)[skip..]);
    }

    Ok(result)
}

pub(crate) fn monotonic_mux_dts(dts: i64, last: Option<i64>) -> Result<i64> {
    match last {
        Some(last) => Ok(dts.max(last.checked_add(1).context("copy output DTS overflow")?)),
        None => Ok(dts),
    }
}

/// Allocate an output context without opening its I/O.
pub(crate) fn unopened_output(path: &str, format: &CStr) -> Result<format::context::Output> {
    let path = CString::new(path).context("output path contains a null byte")?;

    unsafe {
        let mut context = ptr::null_mut();
        let result = ffi::avformat_alloc_output_context2(
            &mut context,
            ptr::null_mut(),
            format.as_ptr(),
            path.as_ptr(),
        );

        if result < 0 {
            if !context.is_null() {
                ffi::avformat_free_context(context);
            }

            return Err(ffmpeg_next::Error::from(result).into());
        }

        if context.is_null() {
            return Err(ffmpeg_next::Error::Unknown.into());
        }

        Ok(format::context::Output::wrap(context))
    }
}

#[cfg(test)]
mod tests {
    use ffmpeg_next::format::Pixel;

    use super::*;

    #[test]
    fn referenced_packet_shares_payload_but_has_independent_metadata() {
        let mut source = Packet::copy(&[1, 2, 3, 4]);
        source.set_stream(1);

        let mut referenced = reference_packet(&source).expect("packet reference should succeed");
        assert_eq!(
            source.data().expect("source payload").as_ptr(),
            referenced.data().expect("referenced payload").as_ptr()
        );

        referenced.set_stream(2);
        assert_eq!(source.stream(), 1);
        assert_eq!(referenced.stream(), 2);
    }

    #[test]
    fn writable_referenced_frame_does_not_modify_source_pixels() {
        let mut source = frame::Video::new(Pixel::YUV420P, 4, 4);
        source.data_mut(0)[0] = 17;
        let source_data = source.data(0).as_ptr();

        let mut referenced =
            reference_video_frame(&source).expect("frame reference should succeed");
        assert_eq!(referenced.data(0).as_ptr(), source_data);

        make_video_frame_writable(&mut referenced).expect("frame should become writable");
        referenced.data_mut(0)[0] = 42;

        assert_ne!(referenced.data(0).as_ptr(), source_data);
        assert_eq!(source.data(0)[0], 17);
        assert_eq!(referenced.data(0)[0], 42);
    }
}
