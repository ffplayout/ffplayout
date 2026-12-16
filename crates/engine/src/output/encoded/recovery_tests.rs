use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use ffmpeg_next::{
    ChannelLayout, Rescale,
    format::{Sample, pixel::Pixel, sample::Type},
};
use jiff::{SignedDuration, Timestamp};

use super::*;

struct Fixture(PathBuf, bool, bool);

impl Fixture {
    fn new() -> Self {
        ffmpeg::init().unwrap();
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);
        let sequence = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!(
            "ffplayout-hls-recovery-{}-{unique}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&directory).unwrap();
        let mut captions = String::from("WEBVTT\n\n");
        for second in 0..30 {
            captions.push_str(&format!(
                "00:00:{second:02}.000 --> 00:00:{second:02}.800\nCaption {second}\n\n"
            ));
        }
        fs::write(directory.join("source.vtt"), captions).unwrap();

        Self(directory, false, false)
    }

    fn open(&self) -> EncodedOutput {
        self.try_open("master.m3u8").unwrap()
    }

    fn try_open(&self, name: &str) -> Result<EncodedOutput> {
        self.try_open_packager(name, false)
    }

    fn try_open_packager(&self, name: &str, native: bool) -> Result<EncodedOutput> {
        self.try_open_bitrates(name, native, [96_000; 3])
    }

    fn try_open_bitrates(
        &self,
        name: &str,
        native: bool,
        bitrates: [u64; 3],
    ) -> Result<EncodedOutput> {
        self.try_open_container(name, native, bitrates, None, false)
    }

    fn try_open_container(
        &self,
        name: &str,
        native: bool,
        bitrates: [u64; 3],
        container: Option<&str>,
        program_date_time: bool,
    ) -> Result<EncodedOutput> {
        let mut config = OutputConfig::new(320, 180, 25, 48_000);
        config
            .video_options
            .insert("preset".into(), "ultrafast".into());
        if native {
            config
                .video_options
                .insert("preset".into(), "medium".into());
            config.video_options.insert("tune".into(), "film".into());
            config
                .muxer_options
                .insert("ffplayout_packager".into(), "native".into());
        }

        if let Some(container) = container {
            config
                .muxer_options
                .insert("hls_segment_type".into(), container.into());
        }

        if program_date_time {
            config
                .muxer_options
                .insert("hls_flags".into(), "program_date_time".into());
        }

        if self.1 {
            config
                .muxer_options
                .insert("hls_shared_audio".into(), "1".into());
        }

        if self.2 {
            config = config
                .with_program_audio_layout(ProgramAudioLayout::Surround51)
                .with_audio_output_mode(AudioOutputMode::StereoAndSurround51)
                .with_audio_track_settings(
                    Default::default(),
                    crate::AudioTrackSettings {
                        title: "Stereo".into(),
                        language: "de-DE".into(),
                        bitrate: Some(256_000),
                        ..Default::default()
                    },
                );
        }

        let mut output = EncodedOutput::open(
            self.0.join(name).to_str().unwrap(),
            &config,
            EncodedFormat::Hls {
                variants: [("high", 320, 180), ("mid", 240, 136), ("low", 160, 90)]
                    .into_iter()
                    .zip(bitrates)
                    .map(|((name, width, height), audio_bitrate)| HlsVariant {
                        name: name.into(),
                        width,
                        height,
                        video_bitrate: 400_000,
                        audio_bitrate,
                        format: Default::default(),
                    })
                    .collect(),
                subtitle: Some(HlsSubtitle {
                    name: "Captions".into(),
                    language: "en".into(),
                    default: true,
                }),
                segment_seconds: 1,
                list_size: 3,
            },
        )?;
        output.write_vtt_subtitles(
            self.0.join("source.mp4").to_str().unwrap(),
            0,
            0,
            Some(30_000),
        )?;

        Ok(output)
    }

    fn check_references(&self) -> usize {
        let mut count = 0;
        for entry in fs::read_dir(&self.0).unwrap().flatten() {
            if entry
                .path()
                .extension()
                .is_none_or(|extension| extension != "m3u8")
            {
                continue;
            }
            let playlist = fs::read_to_string(entry.path()).unwrap();
            for name in playlist
                .lines()
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
            {
                assert!(
                    self.0.join(name).is_file(),
                    "missing playlist reference: {name}"
                );
                count += 1;
            }
        }

        count
    }

    fn segments(&self) -> Vec<PathBuf> {
        fs::read_dir(&self.0)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|ext| ext == "ts" || ext == "vtt")
            })
            .filter(|path| path.file_name().unwrap() != "source.vtt")
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_frames(output: &mut EncodedOutput, frames: std::ops::Range<i64>, audio_pts: &mut i64) {
    write_frames_with_layout(
        output,
        frames,
        audio_pts,
        ChannelLayout::STEREO,
        Rational(1, 25),
    );
}

fn write_frames_with_layout(
    output: &mut EncodedOutput,
    frames: std::ops::Range<i64>,
    audio_pts: &mut i64,
    layout: ChannelLayout,
    video_base: Rational,
) {
    for index in frames {
        let mut video = frame::Video::new(Pixel::YUV420P, 320, 180);
        video.set_pts(Some(index));
        video.data_mut(0).fill(64 + (index % 128) as u8);
        video.data_mut(1).fill(128);
        video.data_mut(2).fill(128);
        output.encode_video(&video).unwrap();
        while *audio_pts < (index + 1).rescale(video_base, Rational(1, 48_000)) {
            let size = output.audio_frame_size();
            let mut audio = frame::Audio::new(Sample::F32(Type::Planar), size, layout);
            audio.set_rate(48_000);
            audio.set_pts(Some(*audio_pts));
            for channel in 0..audio.planes() {
                for (sample, value) in audio.plane_mut::<f32>(channel).iter_mut().enumerate() {
                    let frequency = if channel == 0 { 440.0 } else { 880.0 };
                    let phase =
                        (*audio_pts + sample as i64) as f32 * frequency * std::f32::consts::TAU
                            / 48_000.0;
                    *value = 0.25 * phase.sin();
                }
            }
            output.encode_audio(&audio).unwrap();
            *audio_pts += size as i64;
        }
        output
            .advance_vtt_subtitles(index.rescale(video_base, Rational(1, 1000)))
            .unwrap();
    }
}

#[test]
fn native_hls_replaces_only_overlapping_program_dates_on_restart() {
    const DATE_TAG: &str = "#EXT-X-PROGRAM-DATE-TIME:";
    const SEQUENCE_TAG: &str = "#EXT-X-MEDIA-SEQUENCE:";
    let manifests = ["high.m3u8", "mid.m3u8", "low.m3u8", "high_vtt.m3u8"];
    let suffixes = [Some("mpegts"), Some("fmp4")];

    for (container, overlaps) in suffixes
        .into_iter()
        .flat_map(|container| [false, true].map(|overlaps| (container, overlaps)))
    {
        let fixture = Fixture::new();
        let open = || {
            fixture
                .try_open_container("master.m3u8", true, [96_000; 3], container, true)
                .unwrap()
        };
        let mut output = open();
        write_frames(&mut output, 0..50, &mut 0);
        output.finish().unwrap();

        let retained_start = Timestamp::now()
            .checked_add(SignedDuration::from_secs(if overlaps { 30 } else { -30 }))
            .unwrap();
        let previous = manifests.map(|name| {
            let path = fixture.0.join(name);
            let text = fs::read_to_string(&path).unwrap();
            let mut retained_date = retained_start;
            let previous = text
                .lines()
                .map(|line| {
                    if line.starts_with(DATE_TAG) {
                        let date = retained_date.strftime("%FT%T%.3fZ");
                        let line = format!("{DATE_TAG}{date}");
                        retained_date = retained_date
                            .checked_add(SignedDuration::from_secs(1))
                            .unwrap();
                        line
                    } else {
                        line.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
            fs::write(path, &previous).unwrap();
            previous
        });
        let last_old_segment = previous[0].lines().last().unwrap();
        let old_bytes = fs::read(fixture.0.join(last_old_segment)).unwrap();
        let mut output = open();

        for (name, old) in manifests.iter().zip(&previous) {
            assert_eq!(&fs::read_to_string(fixture.0.join(name)).unwrap(), old);
        }

        write_frames(&mut output, 0..25, &mut 0);
        output.finish().unwrap();
        fixture.check_references();
        assert_eq!(
            fs::read(fixture.0.join(last_old_segment)).unwrap(),
            old_bytes
        );

        let dates = manifests.map(|name| {
            let text = fs::read_to_string(fixture.0.join(name)).unwrap();
            let dates: Vec<Timestamp> = text
                .lines()
                .filter_map(|line| line.strip_prefix(DATE_TAG))
                .map(|date| date.parse().unwrap())
                .collect();

            assert!(text.lines().any(|line| line == "#EXT-X-DISCONTINUITY"));
            if overlaps {
                assert!(text.contains(&format!("{SEQUENCE_TAG}2\n")));
                assert_eq!(dates.len(), 1);
                assert!(dates[0] < retained_start);
            } else {
                assert!(text.contains(&format!("{SEQUENCE_TAG}0\n")));
                assert_eq!(dates.len(), 3);
                assert_eq!(dates[0].as_millisecond(), retained_start.as_millisecond());
                assert!(dates[2] > dates[1]);
            }

            dates
        });

        assert!(dates.windows(2).all(|pair| pair[0] == pair[1]));
    }
}

#[test]
fn three_hls_variants_with_vtt_resume_cleanly_through_repeated_restarts() {
    let fixture = Fixture::new();
    let mut previous_sequence = None;
    for restart in 0..4 {
        let mut output = fixture.open();
        write_frames(&mut output, 0..200, &mut 0);
        output.finish().unwrap();
        let references = fixture.check_references();
        assert!(references >= 9);
        let playlist = fs::read_to_string(fixture.0.join("high.m3u8")).unwrap();
        let sequence: u64 = playlist
            .lines()
            .find_map(|line| line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:"))
            .unwrap()
            .parse()
            .unwrap();
        if let Some(previous) = previous_sequence {
            assert!(
                sequence > previous,
                "restart must not reuse segment numbers"
            );
        }
        previous_sequence = Some(sequence);
        eprintln!(
            "clean HLS restart {restart}: sequence={sequence}, existing references={references}"
        );
    }
}

#[test]
fn concurrent_resume_cleanup_is_rejected_without_removing_live_segments() {
    let fixture = Fixture::new();
    let mut output = fixture.open();
    let mut audio_pts = 0;
    write_frames(&mut output, 0..200, &mut audio_pts);
    for iteration in 0..3 {
        let before = fixture.segments();
        // Both an identical output and another master sharing the variants must fail
        // before the existing playlists or retained segments can be modified.
        for name in ["master.m3u8", "alternate.m3u8"] {
            let error = fixture
                .try_open(name)
                .err()
                .expect("overlapping HLS output accepted");

            assert!(error.to_string().contains("already in use"));
        }

        assert!(before.iter().all(|path| path.exists()));
        fixture.check_references();
        let start = 200 + iteration * 100;
        write_frames(&mut output, start..start + 100, &mut audio_pts);
    }
    output.finish().unwrap();
    fixture.check_references();
}

/// Another test may fork a child process while this one holds a lock. The
/// child keeps the inherited descriptor, and thus the lock, until it execs.
fn acquire_after_release(paths: &[String]) -> hls::HlsSession {
    let deadline = Instant::now() + Duration::from_secs(5);

    loop {
        match hls::HlsSession::acquire(paths, None, false) {
            Ok(session) => return session,
            Err(error) if Instant::now() >= deadline => panic!("lock was not released: {error:#}"),
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

#[test]
fn hls_session_locks_are_released_on_drop_and_failed_acquisition() {
    let fixture = Fixture::new();
    let path = |name: &str| fixture.0.join(name).to_string_lossy().into_owned();
    let second = hls::HlsSession::acquire(&[path("b.m3u8")], None, false).unwrap();

    assert!(hls::HlsSession::acquire(&[path("a.m3u8"), path("b.m3u8")], None, false).is_err());

    let first = acquire_after_release(&[path("a.m3u8"), path("./a.m3u8")]);

    assert!(hls::HlsSession::acquire(&[path("a.m3u8")], None, false).is_err());
    drop(first);
    drop(second);
    acquire_after_release(&[path("a.m3u8"), path("b.m3u8")]);
}

#[test]
fn paced_hls_rollover_keeps_continuous_packets_after_a_delay_or_padding() {
    use std::{path::Path, thread, time::Instant};

    use crate::{ClipPlaybackOptions, ClipResult, Playout, output::FrameOutput};

    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_sorted/DarkGray_00-00-10.mp4");
    let source = source.to_str().unwrap();

    // A delayed source followed by an old separator, or a trimmed separator
    // followed by a short dummy. Keep both runs short enough for routine CI.
    for (separator, padding, stall) in [(0.36, 0.0, 0.30), (0.24, 0.12, 0.10)] {
        let directory = tempfile::tempdir().unwrap();
        let playlist = directory.path().join("stream.m3u8");
        let mut config = OutputConfig::new(160, 90, 25, 48_000);

        config
            .video_options
            .insert("preset".into(), "ultrafast".into());
        config
            .video_options
            .insert("tune".into(), "zerolatency".into());

        let mut playout =
            Playout::open_hls(playlist.to_str().unwrap(), config, 1.0, &[], None, 1, 8).unwrap();
        let clock = playout.output.playout_clock().expect("HLS must be paced");
        let wall_start = Instant::now();

        for (path, duration) in [
            (source, 0.4),
            (source, separator),
            ("", padding),
            (source, 1.2),
        ] {
            if duration == 0.0 {
                continue;
            }

            let result = playout
                .play_clip(
                    path,
                    ClipPlaybackOptions {
                        duration_seconds: Some(duration),
                        ..Default::default()
                    },
                    &mut None,
                )
                .unwrap();

            if path.is_empty() {
                assert!(matches!(result, ClipResult::Fallback { .. }));
            } else {
                assert!(matches!(result, ClipResult::Played), "{result:?}");
            }

            if duration == 0.4 {
                thread::sleep(Duration::from_secs_f64(stall));
            }
        }

        // Packet PTS for the second new clip must follow the actual program
        // duration. Producer read-ahead may submit it before its mux deadline.
        let second_clip_pts = (playout.timeline.video_pts() as f64) / 25.0;
        let expected = 0.4 + separator + padding + 1.2;

        assert!(
            (second_clip_pts - expected).abs() <= 0.041,
            "{second_clip_pts}"
        );
        let wall_at_second_clip = clock.lock().unwrap().media_time_us().unwrap() as f64 / 1e6;

        // The HLS reader is allowed a 500 ms lead over the output clock.
        assert!(
            wall_at_second_clip >= expected - 0.65,
            "{wall_at_second_clip}"
        );
        assert!(matches!(
            playout
                .play_clip(
                    source,
                    ClipPlaybackOptions {
                        duration_seconds: Some(0.4),
                        ..Default::default()
                    },
                    &mut None,
                )
                .unwrap(),
            ClipResult::Played
        ));

        playout.finish().unwrap();

        assert!(wall_start.elapsed().as_secs_f64() >= expected - 0.65);

        let mut first = [None; 2];
        let mut previous = [None; 2];
        let mut packets_past_boundary = [false; 2];

        for segment in fs::read_to_string(&playlist)
            .unwrap()
            .lines()
            .filter(|line| line.ends_with(".ts"))
        {
            let mut input = format::input(&directory.path().join(segment)).unwrap();

            for (stream, packet) in input.packets() {
                let track = match stream.parameters().medium() {
                    ffmpeg::media::Type::Video => 0,
                    ffmpeg::media::Type::Audio => 1,
                    _ => continue,
                };
                let pts = packet
                    .pts()
                    .unwrap()
                    .rescale(stream.time_base(), ffmpeg::rescale::TIME_BASE);
                let start = *first[track].get_or_insert(pts);

                if let Some(last) = previous[track].replace(pts) {
                    let step = pts - last;
                    let nominal: i64 = if track == 0 { 40_000 } else { 21_333 };

                    assert!((step - nominal).abs() <= 2, "track {track}: {step} µs");
                }

                packets_past_boundary[track] |= (pts - start) as f64 / 1e6 > second_clip_pts;
            }
        }

        assert_eq!(packets_past_boundary, [true; 2]);
        assert!((first[0].unwrap() - first[1].unwrap()).abs() < 45_000);
    }
}

#[test]
fn paced_hls_rollover_places_the_first_clip_at_the_program_deadline() {
    assert_hls_rollover_deadline(false);
}

#[test]
fn parallel_native_hls_rollover_places_the_first_clip_at_the_program_deadline() {
    assert_hls_rollover_deadline(true);
}

fn assert_hls_rollover_deadline(parallel: bool) {
    use std::{path::Path, time::Instant};

    use crate::{
        ClipPlaybackOptions, ClipResult, OutputDestination, OutputTarget, Playout,
        output::FrameOutput,
    };

    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_sorted/DarkGray_00-00-10.mp4");
    let source = source.to_str().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let playlist = directory.path().join("stream.m3u8");
    let mut config = OutputConfig::new(160, 90, 25, 48_000);

    config
        .video_options
        .insert("preset".into(), "ultrafast".into());
    config
        .video_options
        .insert("tune".into(), "zerolatency".into());

    let mut playout = if parallel {
        let mut destination = config.clone();

        destination
            .muxer_options
            .insert("ffplayout_packager".into(), "native".into());
        config.destinations.push(OutputDestination {
            id: 1,
            config: destination,
            target: OutputTarget::Hls {
                playlist: playlist.to_str().unwrap().into(),
                variants: Vec::new(),
                subtitle: None,
                segment_seconds: 1,
                list_size: 8,
            },
        });
        Playout::open_parallel(config, 1.0).unwrap()
    } else {
        Playout::open_hls(playlist.to_str().unwrap(), config, 1.0, &[], None, 1, 8).unwrap()
    };
    let clock = playout.output.playout_clock().expect("HLS must be paced");
    let play = |playout: &mut Playout, path: &str, duration| {
        playout
            .play_clip(
                path,
                ClipPlaybackOptions {
                    duration_seconds: Some(duration),
                    ..Default::default()
                },
                &mut None,
            )
            .unwrap()
    };

    assert!(matches!(
        play(&mut playout, source, 0.32),
        ClipResult::Played
    ));

    let now = Instant::now();
    let media_now = clock.lock().unwrap().media_time_at(now).unwrap();
    let gap = Duration::from_micros(media_now.abs_diff(1_250_000));
    let boundary = if media_now < 1_250_000 {
        now + gap
    } else {
        now - gap
    };

    // The old fixed duration would have ended at 1.12 s. Submitting the same
    // deadline again must leave the already queued black and silence intact.
    for _ in 0..2 {
        let result = playout
            .play_clip(
                "",
                ClipPlaybackOptions {
                    duration_seconds: Some(0.785),
                    fallback_deadline: Some(boundary),
                    ..Default::default()
                },
                &mut None,
            )
            .unwrap();

        assert!(matches!(result, ClipResult::Fallback { .. }));
    }

    assert!(matches!(
        play(&mut playout, source, 1.2),
        ClipResult::Played
    ));
    playout.finish().unwrap();

    assert!(Instant::now() >= boundary);

    // Close the captured live window so the demuxer can read it to EOF.
    let manifest = fs::read_to_string(&playlist).unwrap();
    fs::write(&playlist, format!("{manifest}#EXT-X-ENDLIST\n")).unwrap();

    let mut input = format::input(&playlist).unwrap();
    let stream = input.streams().best(ffmpeg::media::Type::Video).unwrap();
    let video_index = stream.index();
    let video_time_base = stream.time_base();
    let mut decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
        .unwrap()
        .decoder()
        .video()
        .unwrap();
    let mut video = ffmpeg::frame::Video::empty();
    let mut video_frames = Vec::new();
    let mut audio_packets = Vec::new();
    let mut collect_video = |decoder: &mut ffmpeg::decoder::Video| {
        while decoder.receive_frame(&mut video).is_ok() {
            let pts = video
                .pts()
                .unwrap()
                .rescale(video_time_base, (1, 1_000_000));
            let row = video.stride(0) * (video.height() as usize / 2);
            let black = video.data(0)[row..row + video.width() as usize]
                .iter()
                .all(|luma| *luma < 32);

            video_frames.push((pts, black));
        }
    };

    for (stream, packet) in input.packets() {
        if stream.index() == video_index {
            decoder.send_packet(&packet).unwrap();
            collect_video(&mut decoder);
        } else if stream.parameters().medium() == ffmpeg::media::Type::Audio {
            audio_packets.push(
                packet
                    .pts()
                    .unwrap()
                    .rescale(stream.time_base(), (1, 1_000_000)),
            );
        }
    }

    decoder.send_eof().unwrap();
    collect_video(&mut decoder);

    let start = video_frames[0].0;

    assert_eq!(
        video_frames.len(),
        62,
        "expected 1.28 s to the boundary and the full 1.2 s clip"
    );
    assert!(!video_frames[0].1);
    assert!(video_frames[8..32].iter().all(|(_, black)| *black));
    assert!(!video_frames[32].1, "the first new frame is due at 1.28 s");

    for (index, (pts, _)) in video_frames.into_iter().enumerate() {
        assert_eq!(pts - start, index as i64 * 40_000);
    }

    assert!((audio_packets[0] - start).abs() <= 22_000);
    assert!(
        audio_packets
            .windows(2)
            .all(|pair| (pair[1] - pair[0] - 21_333).abs() <= 2)
    );
    assert!((audio_packets.last().unwrap() - start - 2_480_000).abs() < 45_000);
}

#[test]
fn dropping_a_live_hls_muxer_releases_its_paths_for_resume() {
    let fixture = Fixture::new();
    let mut output = fixture.open();

    write_frames(&mut output, 0..200, &mut 0);
    drop(output);

    let mut resumed = fixture.open();

    fixture.check_references();
    write_frames(&mut resumed, 0..100, &mut 0);
    resumed.finish().unwrap();
    fixture.check_references();
}

#[test]
fn fresh_hls_resume_preserves_published_segments_and_unrelated_files() {
    let fixture = Fixture::new();
    let playlist = fixture.0.join("stream.m3u8");
    let contents = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:7\n#EXTINF:1.0,\nstream_7.ts\n";

    fs::write(&playlist, contents).unwrap();
    fs::write(fixture.0.join("stream_7.ts"), b"published").unwrap();
    fs::write(fixture.0.join("stream_6.ts"), b"orphan").unwrap();
    fs::write(fixture.0.join("other_6.ts"), b"unrelated").unwrap();

    let session =
        hls::HlsSession::acquire(&[playlist.to_string_lossy().into_owned()], None, false).unwrap();

    // FFmpeg append_list derives the next segment from this existing sequence.
    assert!(!session.requires_replacement(None, false).unwrap());
    assert_eq!(session.resume_start_number().unwrap(), Some(7));
    assert_eq!(fs::read_to_string(playlist).unwrap(), contents);
    assert_eq!(
        fs::read(fixture.0.join("stream_7.ts")).unwrap(),
        b"published"
    );
    assert!(fixture.0.join("other_6.ts").exists());
    assert!(!fixture.0.join("stream_6.ts").exists());
}

#[test]
fn hls_session_excludes_another_process() {
    const CHILD_PATH: &str = "FFPLAYOUT_TEST_HLS_LOCK_PATH";

    if let Some(path) = std::env::var_os(CHILD_PATH) {
        assert!(
            hls::HlsSession::acquire(&[path.to_string_lossy().into_owned()], None, false).is_err()
        );

        return;
    }

    let fixture = Fixture::new();
    let playlist = fixture.0.join("stream.m3u8");
    let _session =
        hls::HlsSession::acquire(&[playlist.to_string_lossy().into_owned()], None, false).unwrap();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "output::encoded::recovery_tests::hls_session_excludes_another_process",
        ])
        .env(CHILD_PATH, &playlist)
        .output()
        .unwrap();

    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
}

#[test]
fn standalone_master_named_playlist_resumes_without_deleting_itself() {
    let fixture = Fixture::new();
    let path = fixture.0.join("master.m3u8");
    let config = OutputConfig::new(320, 180, 25, 48_000);

    for _ in 0..2 {
        let mut output = EncodedOutput::open(
            path.to_str().unwrap(),
            &config,
            EncodedFormat::Hls {
                variants: Vec::new(),
                subtitle: None,
                segment_seconds: 1,
                list_size: 3,
            },
        )
        .unwrap();

        write_frames(&mut output, 0..200, &mut 0);
        output.finish().unwrap();
        fixture.check_references();
    }

    let playlist = fs::read_to_string(path).unwrap();
    let sequence: u64 = playlist
        .lines()
        .find_map(|line| line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:"))
        .unwrap()
        .parse()
        .unwrap();

    assert!(sequence > 5, "standalone playlist restarted its numbering");
}

#[test]
fn subtitle_locks_only_reserve_the_configured_first_rendition() {
    let fixture = Fixture::new();
    let path = |name: &str| fixture.0.join(name).to_string_lossy().into_owned();
    let media = [path("stream.m3u8"), path("low.m3u8")];
    let without_subtitles = hls::HlsSession::acquire(&media, None, false).unwrap();
    let independent = hls::HlsSession::acquire(&[path("stream_vtt.m3u8")], None, false).unwrap();

    drop(independent);
    drop(without_subtitles);

    let _with_subtitles = hls::HlsSession::acquire(&media, None, true).unwrap();

    assert!(hls::HlsSession::acquire(&[path("stream_vtt.m3u8")], None, false).is_err());
    hls::HlsSession::acquire(&[path("low_vtt.m3u8")], None, false).unwrap();
}

fn open_ts(path: &std::path::Path) -> format::context::Input {
    // A one-frame tail is valid TS but too small for reliable format probing.
    // HLS clients already know the segment format from the surrounding stream.
    // SAFETY: av_find_input_format returns FFmpeg's static registered descriptor.
    let input_format = unsafe {
        let pointer = ffmpeg::ffi::av_find_input_format(c"mpegts".as_ptr());

        assert!(!pointer.is_null());
        format::format::Input::wrap(pointer.cast_mut())
    };

    format::open(path, &ffmpeg::Format::Input(input_format))
        .unwrap()
        .input()
}

#[test]
fn native_fmp4_keeps_video_audio_and_webvtt_on_the_program_clock() {
    ffmpeg::init().unwrap();

    for (encoder, declaration, preset) in [
        ("libx264", "avc1.", "medium"),
        ("libx265", "hvc1.", "ultrafast"),
        ("libsvtav1", "av01.", "10"),
    ] {
        if codec::encoder::find_by_name(encoder).is_some() {
            check_native_fmp4_program_clock(encoder, declaration, preset, false, Rational(25, 1));
        }
    }
}

#[test]
#[ignore = "requires FFmpeg linked against SVT-AV1 with RTC preset 12 support"]
fn native_fmp4_svt_av1_realtime_keeps_the_program_clock() {
    check_native_fmp4_program_clock("libsvtav1", "av01.", "12", true, Rational(25, 1));
}

#[test]
fn native_fmp4_keeps_fractional_video_rates_on_the_program_clock() {
    ffmpeg::init().unwrap();

    for numerator in [24_000, 30_000, 60_000] {
        check_native_fmp4_program_clock(
            "libx264",
            "avc1.",
            "ultrafast",
            false,
            Rational(numerator, 1001),
        );
    }
}

#[test]
fn native_hls_cuts_six_second_segments_at_24_1_fps() {
    let fixture = Fixture::new();
    let path = fixture.0.join("program.m3u8");
    let mut config = OutputConfig::with_frame_rate(320, 180, Rational(241, 10), 48_000);
    config.video_codec = "libx264".into();
    config
        .video_options
        .insert("preset".into(), "ultrafast".into());
    config
        .muxer_options
        .insert("ffplayout_packager".into(), "native".into());
    let mut output = EncodedOutput::open(
        path.to_str().unwrap(),
        &config,
        EncodedFormat::Hls {
            variants: Vec::new(),
            subtitle: None,
            segment_seconds: 6,
            list_size: 6,
        },
    )
    .unwrap();

    write_frames_with_layout(
        &mut output,
        0..320,
        &mut 0,
        ChannelLayout::STEREO,
        config.video_time_base,
    );
    output.finish().unwrap();

    let playlist = fs::read_to_string(path).unwrap();
    let durations: Vec<f64> = playlist
        .lines()
        .filter_map(|line| line.strip_prefix("#EXTINF:"))
        .map(|value| value.trim_end_matches(',').parse().unwrap())
        .collect();

    assert!(playlist.contains("#EXT-X-TARGETDURATION:6"));
    assert_eq!(durations.len(), 3, "{playlist}");
    assert!(
        durations[..2]
            .iter()
            .all(|duration| (duration - 6.0).abs() <= 0.042),
        "{playlist}"
    );
}

fn check_native_fmp4_program_clock(
    encoder: &str,
    declaration: &str,
    preset: &str,
    rtc: bool,
    rate: Rational,
) {
    let fixture = Fixture::new();
    let mut config = OutputConfig::with_frame_rate(320, 180, rate, 48_000);
    config.video_codec = encoder.into();
    config.video_options.insert("preset".into(), preset.into());
    if rtc {
        config.video_options.insert("rtc".into(), "1".into());
    }
    config
        .muxer_options
        .insert("ffplayout_packager".into(), "native".into());
    if encoder == "libx264" {
        config
            .muxer_options
            .insert("hls_segment_type".into(), "fmp4".into());
    }

    let first = if encoder == "libx264" { 0 } else { 53 };
    for start in [first, 125] {
        let mut output = EncodedOutput::open(
            fixture.0.join("high.m3u8").to_str().unwrap(),
            &config,
            EncodedFormat::Hls {
                variants: [("high", 320, 180), ("low", 160, 96)]
                    .into_iter()
                    .map(|(name, width, height)| HlsVariant {
                        name: name.into(),
                        width,
                        height,
                        video_bitrate: 400_000,
                        audio_bitrate: 96_000,
                        format: Default::default(),
                    })
                    .collect(),
                subtitle: Some(HlsSubtitle {
                    name: "Captions".into(),
                    language: "en".into(),
                    default: true,
                }),
                segment_seconds: 1,
                list_size: 9,
            },
        )
        .unwrap();
        output
            .write_vtt_subtitles(
                fixture.0.join("source.mp4").to_str().unwrap(),
                0,
                0,
                Some(30_000),
            )
            .unwrap();
        let mut audio_pts = start.rescale(config.video_time_base, config.audio_time_base);

        write_frames_with_layout(
            &mut output,
            start..start + 68,
            &mut audio_pts,
            ChannelLayout::STEREO,
            config.video_time_base,
        );
        output.finish().unwrap();
    }

    let media = fs::read_to_string(fixture.0.join("high.m3u8")).unwrap();
    let low = fs::read_to_string(fixture.0.join("low.m3u8")).unwrap();
    let subtitle = fs::read_to_string(fixture.0.join("high_vtt.m3u8")).unwrap();
    let master = fs::read_to_string(fixture.0.join("master.m3u8")).unwrap();
    assert!(
        master.contains(&format!("CODECS=\"{declaration}")),
        "{encoder}: {master}"
    );
    assert!(media.contains("#EXT-X-VERSION:7"));
    assert_eq!(
        media.matches("#EXT-X-MAP:").count(),
        2,
        "{encoder}: {media}"
    );
    assert!(media.contains("\n#EXT-X-DISCONTINUITY\n"));
    assert_eq!(
        media.matches("#EXTINF:").count(),
        subtitle.matches("#EXTINF:").count()
    );
    assert_eq!(
        media
            .lines()
            .filter(|line| line.starts_with("#EXTINF:"))
            .collect::<Vec<_>>(),
        low.lines()
            .filter(|line| line.starts_with("#EXTINF:"))
            .collect::<Vec<_>>()
    );
    assert!(low.contains("#EXT-X-MAP:URI=\"low_"));

    let mut init = "";
    let mut starts_us = Vec::new();
    let mut total_video = 0;
    for line in media.lines() {
        if let Some(uri) = line
            .strip_prefix("#EXT-X-MAP:URI=\"")
            .and_then(|uri| uri.strip_suffix('"'))
        {
            init = uri;
        } else if line.ends_with(".m4s") {
            let mut bytes = fs::read(fixture.0.join(init)).unwrap();
            bytes.extend(fs::read(fixture.0.join(line)).unwrap());
            let input_file = fixture.0.join("probe.mp4");
            fs::write(&input_file, bytes).unwrap();
            let mut input = format::input(&input_file).unwrap();
            let stream = input.streams().best(ffmpeg::media::Type::Video).unwrap();
            let video = stream.index();
            let video_base = stream.time_base();
            let audio = input
                .streams()
                .best(ffmpeg::media::Type::Audio)
                .unwrap()
                .index();
            let mut decoder = codec::context::Context::from_parameters(stream.parameters())
                .unwrap()
                .decoder()
                .video()
                .unwrap();
            let mut first_audio = None;
            let mut first_video = None;
            let mut decoded = 0;
            let mut raw = frame::Video::empty();

            let mut min_pts = i64::MAX;
            let mut max_pts = i64::MIN;
            let mut packets = 0_i64;

            for (stream, packet) in input.packets() {
                let pts = packet
                    .pts()
                    .unwrap()
                    .rescale(stream.time_base(), ffmpeg::rescale::TIME_BASE);
                if stream.index() == video {
                    let native_pts = packet.pts().unwrap();
                    min_pts = min_pts.min(native_pts);
                    max_pts = max_pts.max(native_pts);
                    packets += 1;

                    if first_video.is_none() {
                        assert!(packet.is_key(), "{encoder}: {line}");
                        first_video = Some(pts);
                    }
                    decoder.send_packet(&packet).unwrap();
                    while decoder.receive_frame(&mut raw).is_ok() {
                        decoded += 1;
                    }
                } else if stream.index() == audio {
                    first_audio.get_or_insert(pts);
                }
            }
            decoder.send_eof().unwrap();
            while decoder.receive_frame(&mut raw).is_ok() {
                decoded += 1;
            }
            assert!(decoded > 0, "{encoder}: {line}");
            assert!(
                (max_pts - min_pts)
                    .abs_diff((packets - 1).rescale(config.video_time_base, video_base))
                    <= 1,
                "{encoder} {rate}: video rate was changed in {line}"
            );
            total_video += decoded;
            let first_video = first_video.unwrap();
            assert!(
                first_video.abs_diff(first_audio.unwrap()) <= 22_000,
                "{encoder}: {line} audio={first_audio:?} video={first_video}"
            );
            starts_us.push(first_video);
        }
    }

    assert!(
        starts_us.windows(2).all(|pair| pair[0] < pair[1]),
        "{encoder}: {starts_us:?}"
    );
    assert_eq!(total_video, 136, "{encoder}");
    // Exercise the actual HLS demuxer as well as isolated fragments.
    let playlist = fixture.0.join("low.m3u8");
    fs::write(&playlist, format!("{low}#EXT-X-ENDLIST\n")).unwrap();
    let mut input = format::input(&playlist).unwrap();
    assert_eq!(
        input
            .packets()
            .filter(|(stream, _)| stream.parameters().medium() == ffmpeg::media::Type::Video)
            .count(),
        136,
        "{encoder}: media playlist lost video packets"
    );
    if first == 0 {
        assert!(
            (0..=120_000).contains(&starts_us[0]),
            "{encoder}: {starts_us:?}"
        );
    } else {
        assert!(
            (2_120_000..=2_122_000).contains(&starts_us[0]),
            "{encoder}: {starts_us:?}"
        );
    }
    for (line, pts) in subtitle
        .lines()
        .filter(|uri| uri.ends_with(".vtt"))
        .zip(starts_us)
    {
        let vtt = fs::read_to_string(fixture.0.join(line)).unwrap();
        let map: i64 = vtt
            .lines()
            .find_map(|line| line.split_once("MPEGTS:"))
            .unwrap()
            .1
            .parse()
            .unwrap();
        assert!(
            map.abs_diff(pts * 90 / 1000) <= 90,
            "{encoder}: {line} map={map} pts={pts}"
        );
    }
}

#[test]
fn native_fmp4_replaces_incompatible_initialization_after_the_first_segment() {
    let fixture = Fixture::new();
    let path = fixture.0.join("high.m3u8");
    let mut config = OutputConfig::new(320, 180, 25, 48_000);
    config
        .video_options
        .insert("preset".into(), "ultrafast".into());
    config
        .muxer_options
        .insert("ffplayout_packager".into(), "native".into());
    config
        .muxer_options
        .insert("hls_segment_type".into(), "fmp4".into());
    let open = |width, height| {
        EncodedOutput::open(
            path.to_str().unwrap(),
            &config,
            EncodedFormat::Hls {
                variants: vec![HlsVariant {
                    name: "high".into(),
                    width,
                    height,
                    video_bitrate: 400_000,
                    audio_bitrate: 96_000,
                    format: Default::default(),
                }],
                subtitle: None,
                segment_seconds: 1,
                list_size: 9,
            },
        )
        .unwrap()
    };

    let mut output = open(320, 180);
    write_frames(&mut output, 0..50, &mut 0);
    output.finish().unwrap();
    let previous = fs::read_to_string(&path).unwrap();
    assert_eq!(previous.matches("#EXTINF:").count(), 2);
    assert_eq!(previous.matches("#EXT-X-MAP:").count(), 1);

    drop(open(160, 96));
    assert_eq!(fs::read_to_string(&path).unwrap(), previous);
    let mut output = open(160, 96);
    assert_eq!(fs::read_to_string(&path).unwrap(), previous);
    write_frames(&mut output, 50..100, &mut (50 * 1920));
    output.finish().unwrap();

    let current = fs::read_to_string(&path).unwrap();
    assert_eq!(current.matches("#EXTINF:").count(), 2);
    assert_eq!(current.matches("#EXT-X-MAP:").count(), 1);
    assert!(current.contains("#EXT-X-MEDIA-SEQUENCE:2"));
    for line in previous.lines().filter(|line| line.ends_with(".m4s")) {
        assert!(!current.contains(line));
        assert!(fixture.0.join(line).is_file());
    }
    let old_init = previous
        .lines()
        .find_map(|line| line.strip_prefix("#EXT-X-MAP:URI=\"")?.strip_suffix('"'))
        .unwrap();
    assert!(fixture.0.join(old_init).is_file());

    fs::write(&path, format!("{current}#EXT-X-ENDLIST\n")).unwrap();
    let mut input = format::input(&path).unwrap();
    let stream = input.streams().best(ffmpeg::media::Type::Video).unwrap();
    let video = stream.index();
    let mut decoder = codec::context::Context::from_parameters(stream.parameters())
        .unwrap()
        .decoder()
        .video()
        .unwrap();
    let mut decoded = Vec::new();
    let mut raw = frame::Video::empty();
    for (_, packet) in input
        .packets()
        .filter(|(stream, _)| stream.index() == video)
    {
        decoder.send_packet(&packet).unwrap();
        while decoder.receive_frame(&mut raw).is_ok() {
            decoded.push((raw.width(), raw.height()));
        }
    }
    decoder.send_eof().unwrap();
    while decoder.receive_frame(&mut raw).is_ok() {
        decoded.push((raw.width(), raw.height()));
    }
    assert_eq!(decoded, vec![(160, 96); 50]);
}

#[test]
fn native_hls_writes_three_real_variants_with_vtt_and_resumes() {
    let fixture = Fixture::new();
    let mut last_number = 0;

    for restart in 0..3 {
        let mut output = fixture.try_open_packager("master.m3u8", true).unwrap();

        write_frames(&mut output, 0..100, &mut 0);
        output.finish().unwrap();
        assert!(fixture.check_references() >= 9);

        let playlist = fs::read_to_string(fixture.0.join("high.m3u8")).unwrap();
        let names: Vec<_> = playlist
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .collect();
        let last = names.last().unwrap();
        let number = last
            .strip_prefix("high_")
            .unwrap()
            .strip_suffix(".ts")
            .unwrap()
            .parse::<u64>()
            .unwrap();

        assert!(number > last_number);
        last_number = number;

        if restart > 0 {
            assert!(playlist.contains("#EXT-X-DISCONTINUITY"));
        }

        let subtitle = fs::read_to_string(fixture.0.join(format!("high{number}.vtt"))).unwrap();

        assert!(subtitle.contains("X-TIMESTAMP-MAP=LOCAL:"));
        let has_captions = names.iter().any(|name| {
            let number = name
                .strip_prefix("high_")
                .unwrap()
                .strip_suffix(".ts")
                .unwrap();

            fs::read_to_string(fixture.0.join(format!("high{number}.vtt")))
                .unwrap()
                .contains("Caption")
        });

        assert!(has_captions);

        let master = fs::read_to_string(fixture.0.join("master.m3u8")).unwrap();
        let declarations: Vec<_> = master
            .lines()
            .filter(|line| line.starts_with("#EXT-X-STREAM-INF:"))
            .collect();

        assert_eq!(declarations.len(), 3);

        for (index, variant) in ["high", "mid", "low"].into_iter().enumerate() {
            let playlist = fs::read_to_string(fixture.0.join(format!("{variant}.m3u8"))).unwrap();
            let name = playlist
                .lines()
                .find(|line| !line.is_empty() && !line.starts_with('#'))
                .unwrap();
            let mut input = open_ts(&fixture.0.join(name));
            let audio_parameters = input
                .streams()
                .best(ffmpeg::media::Type::Audio)
                .unwrap()
                .parameters();
            let audio_decoder = codec::context::Context::from_parameters(audio_parameters)
                .unwrap()
                .decoder()
                .audio()
                .unwrap();

            assert_eq!(
                audio_decoder.profile(),
                codec::Profile::AAC(codec::profile::AAC::Low)
            );

            let video = input
                .streams()
                .best(ffmpeg::media::Type::Video)
                .unwrap()
                .index();
            let first = input
                .packets()
                .find(|(stream, _)| stream.index() == video)
                .unwrap()
                .1;

            assert!(
                first.is_key(),
                "{variant}: segment must begin with a keyframe"
            );

            // Independently read the RFC 6381 bytes from the emitted TS packet,
            // rather than using the declaration parser to verify its own result.
            let sps = first
                .data()
                .unwrap()
                .windows(7)
                .find(|bytes| bytes[..3] == [0, 0, 1] && bytes[3] & 0x1f == 7)
                .unwrap();
            let expected = format!(
                "CODECS=\"avc1.{:02x}{:02x}{:02x},mp4a.40.2\"",
                sps[4], sps[5], sps[6]
            );

            assert!(declarations[index].contains(&expected), "{master}");
        }
    }
}

#[test]
fn native_hls_vtt_mapping_matches_actual_pes_presentation_time() {
    let fixture = Fixture::new();
    let mut output = fixture.try_open_packager("master.m3u8", true).unwrap();

    write_frames(&mut output, 0..100, &mut 0);
    output.finish().unwrap();

    let playlist = fs::read_to_string(fixture.0.join("high.m3u8")).unwrap();

    for name in playlist
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let number = name
            .strip_prefix("high_")
            .unwrap()
            .strip_suffix(".ts")
            .unwrap();
        let vtt = fs::read_to_string(fixture.0.join(format!("high{number}.vtt"))).unwrap();
        let mapping = vtt
            .lines()
            .find(|line| line.starts_with("X-TIMESTAMP-MAP="))
            .unwrap();
        let mpegts = mapping
            .split("MPEGTS:")
            .nth(1)
            .unwrap()
            .parse::<i64>()
            .unwrap();
        let mut input = open_ts(&fixture.0.join(name));
        let video = input
            .streams()
            .best(ffmpeg::media::Type::Video)
            .unwrap()
            .index();
        let (stream, first) = input
            .packets()
            .find(|(stream, _)| stream.index() == video)
            .unwrap();
        let pts = ffmpeg::Rescale::rescale(
            &first.pts().unwrap(),
            stream.time_base(),
            Rational(1, 90_000),
        );

        assert_eq!(pts.rem_euclid(1_i64 << 33), mpegts);
    }
}

fn media_range(playlist: &[u8]) -> std::ops::Range<u64> {
    let playlist = std::str::from_utf8(playlist).unwrap();
    let sequence: u64 = playlist
        .lines()
        .find_map(|line| line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:"))
        .unwrap()
        .parse()
        .unwrap();
    let count = playlist.matches("#EXTINF:").count() as u64;

    sequence..sequence + count
}

#[test]
fn native_and_ffmpeg_switches_keep_published_media_until_replacement_is_ready() {
    let fixture = Fixture::new();
    let playlists = [
        "master.m3u8",
        "high.m3u8",
        "mid.m3u8",
        "low.m3u8",
        "high_vtt.m3u8",
    ];
    let read = || playlists.map(|name| fs::read(fixture.0.join(name)).unwrap());
    let mut output = fixture.try_open_packager("master.m3u8", false).unwrap();
    write_frames(&mut output, 0..100, &mut 0);
    output.finish().unwrap();

    // The old generation has already crossed several timestamp resets.
    for name in &playlists[1..] {
        let path = fixture.0.join(name);
        let text = fs::read_to_string(&path).unwrap();
        fs::write(
            path,
            text.replacen("#EXTM3U\n", "#EXTM3U\n#EXT-X-DISCONTINUITY-SEQUENCE:7\n", 1),
        )
        .unwrap();
    }
    let generation = |playlist: &[u8]| {
        let text = std::str::from_utf8(playlist).unwrap();
        let base: u64 = text
            .lines()
            .find_map(|line| line.strip_prefix("#EXT-X-DISCONTINUITY-SEQUENCE:"))
            .unwrap()
            .parse()
            .unwrap();
        base + text
            .lines()
            .filter(|line| *line == "#EXT-X-DISCONTINUITY")
            .count() as u64
    };
    for (native, container) in [(true, Some("mpegts")), (true, Some("fmp4")), (false, None)] {
        let open = || {
            fixture
                .try_open_container("master.m3u8", native, [96_000; 3], container, false)
                .unwrap()
        };
        let previous = read();
        let old_high = std::str::from_utf8(&previous[1]).unwrap();
        let old_segment = fixture.0.join(
            old_high
                .lines()
                .find(|line| !line.is_empty() && !line.starts_with('#'))
                .unwrap(),
        );
        let old_init = old_high
            .lines()
            .find_map(|line| line.strip_prefix("#EXT-X-MAP:URI=\"")?.strip_suffix('"'))
            .map(|uri| (fixture.0.join(uri), fs::read(fixture.0.join(uri)).unwrap()));
        let old_media = fs::read(&old_segment).unwrap();
        fs::write(fixture.0.join("high_999.ts"), "old orphan").unwrap();
        fs::write(fixture.0.join("high999.vtt"), "old orphan").unwrap();
        fs::write(fixture.0.join("unrelated_999.ts"), "other output").unwrap();

        drop(open());
        assert_eq!(read(), previous);
        assert_eq!(fs::read(&old_segment).unwrap(), old_media);
        let mut output = open();
        assert_eq!(read(), previous);
        write_frames(&mut output, 0..100, &mut 0);
        output.finish().unwrap();
        assert!(fixture.check_references() >= 9);
        let current = read();
        assert_ne!(current, previous);
        let expected = generation(&previous[1]) + 1;
        assert!(
            current[1..]
                .iter()
                .all(|playlist| generation(playlist) == expected)
        );
        assert!(media_range(&current[1]).start >= media_range(&previous[1]).end);
        assert_eq!(fs::read(old_segment).unwrap(), old_media);
        if let Some((path, bytes)) = old_init {
            assert_eq!(fs::read(path).unwrap(), bytes);
        }
        assert!(!fixture.0.join("high_999.ts").exists());
        assert!(!fixture.0.join("high999.vtt").exists());
    }

    assert!(fixture.0.join("unrelated_999.ts").exists());
}

#[test]
fn ffmpeg_restart_after_native_switch_preserves_segment_generations() {
    let fixture = Fixture::new();
    let read = || {
        ["high", "mid", "low", "high_vtt"].map(|name| {
            let text = fs::read_to_string(fixture.0.join(format!("{name}.m3u8"))).unwrap();
            let mut generation = 0_u64;
            let mut sequence = 0_u64;
            let mut segments = Vec::new();
            for line in text.lines() {
                if let Some(base) = line.strip_prefix("#EXT-X-DISCONTINUITY-SEQUENCE:") {
                    generation = base.parse().unwrap();
                } else if let Some(first) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
                    sequence = first.parse().unwrap();
                } else if line == "#EXT-X-DISCONTINUITY" {
                    generation += 1;
                } else if !line.is_empty() && !line.starts_with('#') {
                    segments.push((sequence, line.to_owned(), generation));
                    sequence += 1;
                }
            }
            segments
        })
    };
    let run = |native, frames| {
        let mut output = fixture.try_open_packager("master.m3u8", native).unwrap();
        write_frames(&mut output, 0..frames, &mut 0);
        output.finish().unwrap();
    };
    run(true, 75);
    for name in ["high", "mid", "low", "high_vtt"] {
        let path = fixture.0.join(format!("{name}.m3u8"));
        let text = fs::read_to_string(&path).unwrap();
        fs::write(
            path,
            text.replace("DISCONTINUITY-SEQUENCE:0", "DISCONTINUITY-SEQUENCE:7"),
        )
        .unwrap();
    }
    run(false, 100);
    let mut previous = read();
    for _ in 0..3 {
        run(false, 25);
        let current = read();
        for (old, new) in previous.iter().zip(&current) {
            let last = old.last().unwrap();
            assert!(last.2 >= 8);
            assert_eq!(
                &new[..new.len() - 1],
                &old[1..],
                "retained segment identities"
            );
            assert_eq!(new.last().unwrap().0, last.0 + 1);
            assert_eq!(new.last().unwrap().2, last.2 + 1);
            for (_, uri, _) in new {
                assert!(fixture.0.join(uri).is_file(), "{uri}");
            }
        }
        previous = current;
    }
    run(false, 150);
    for (old, new) in previous.iter().zip(read()) {
        let last = old.last().unwrap();
        assert!(new.first().unwrap().0 > last.0 + 1);
        assert!(
            new.iter()
                .all(|(_, uri, generation)| *generation == last.2 + 1
                    && fixture.0.join(uri).is_file())
        );
    }
}

#[test]
fn native_hls_restart_preserves_existing_playlists_and_segments() {
    let fixture = Fixture::new();
    let mut output = fixture.try_open_packager("master.m3u8", true).unwrap();

    write_frames(&mut output, 0..100, &mut 0);
    output.finish().unwrap();

    let playlist = fs::read(fixture.0.join("high.m3u8")).unwrap();
    let segment = fixture
        .segments()
        .into_iter()
        .find(|path| path.extension().is_some_and(|extension| extension == "ts"))
        .unwrap();
    let contents = fs::read(&segment).unwrap();
    let _output = fixture.try_open_packager("master.m3u8", true).unwrap();

    assert_eq!(fs::read(fixture.0.join("high.m3u8")).unwrap(), playlist);
    assert_eq!(fs::read(segment).unwrap(), contents);
}

#[test]
fn native_hls_preserves_all_b_frames_including_the_short_final_segment() {
    let fixture = Fixture::new();
    let mut output = fixture.try_open_packager("master.m3u8", true).unwrap();

    write_frames(&mut output, 0..100, &mut 0);
    output.finish().unwrap();

    let mut timestamps = std::collections::BTreeSet::new();

    for path in fixture.segments().into_iter().filter(|path| {
        path.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("high_")
    }) {
        let mut input = open_ts(&path);
        let video = input
            .streams()
            .best(ffmpeg::media::Type::Video)
            .unwrap()
            .index();

        for (stream, packet) in input
            .packets()
            .filter(|(stream, _)| stream.index() == video)
        {
            let pts = ffmpeg::Rescale::rescale(
                &packet.pts().unwrap(),
                stream.time_base(),
                Rational(1, 25),
            );

            assert!(timestamps.insert(pts), "duplicate video frame {pts}");
        }
    }

    assert_eq!(
        timestamps.into_iter().collect::<Vec<_>>(),
        (0..100).collect::<Vec<_>>()
    );
}

#[test]
fn native_fmp4_shared_audio_has_one_playlist_on_the_video_clock() {
    check_native_shared_audio("fmp4", false);
}

#[test]
fn native_mpegts_shared_audio_has_one_playlist_on_the_video_clock() {
    check_native_shared_audio("mpegts", false);
}

#[test]
fn native_mpegts_replaces_the_previous_shared_audio_file_names() {
    let mut fixture = Fixture::new();
    fixture.1 = true;
    let open = || {
        fixture
            .try_open_container("master.m3u8", true, [96_000; 3], Some("mpegts"), false)
            .unwrap()
    };
    let mut output = open();

    write_frames(&mut output, 0..75, &mut 0);
    output.finish().unwrap();

    let master_path = fixture.0.join("master.m3u8");
    let audio_path = fixture.0.join("audio.m3u8");
    let previous_path = fixture.0.join("_ffplayout_audio.m3u8");
    let previous = fs::read_to_string(&audio_path).unwrap();
    let legacy = previous.replace("audio_", "_ffplayout_audio_");
    let legacy_last_segment = fixture.0.join(legacy.lines().last().unwrap());

    for (current, old) in previous.lines().zip(legacy.lines()) {
        if current.starts_with("audio_") {
            fs::rename(fixture.0.join(current), fixture.0.join(old)).unwrap();
        }
    }
    fs::remove_file(&audio_path).unwrap();
    fs::write(&previous_path, &legacy).unwrap();
    let master = fs::read_to_string(&master_path).unwrap();
    fs::write(
        &master_path,
        master.replace("audio.m3u8", "_ffplayout_audio.m3u8"),
    )
    .unwrap();

    let mut output = open();

    assert!(previous_path.is_file());
    assert!(!audio_path.exists());

    write_frames(&mut output, 0..25, &mut 0);
    output.finish().unwrap();

    let current = fs::read_to_string(audio_path).unwrap();

    assert!(media_range(current.as_bytes()).start >= media_range(previous.as_bytes()).end);
    assert!(current.lines().last().unwrap().starts_with("audio_"));
    assert_eq!(fs::read_to_string(master_path).unwrap(), master);
    assert!(!previous_path.exists());
    assert!(legacy_last_segment.is_file());
}

#[test]
fn native_mpegts_switches_from_shared_audio_after_losing_the_master_playlist() {
    let mut fixture = Fixture::new();
    fixture.1 = true;
    let open = |fixture: &Fixture| {
        fixture
            .try_open_container("master.m3u8", true, [96_000; 3], Some("mpegts"), false)
            .unwrap()
    };
    let mut output = open(&fixture);
    let master_path = fixture.0.join("master.m3u8");
    let video_path = fixture.0.join("high.m3u8");
    let audio_path = fixture
        .0
        .join(format!("{}.m3u8", ff_hls::SHARED_AUDIO_NAME));

    write_frames(&mut output, 0..100, &mut 0);
    output.finish().unwrap();

    let previous = fs::read_to_string(&video_path).unwrap();
    let video_segment = previous.lines().last().unwrap();
    let audio = fs::read_to_string(&audio_path).unwrap();
    let audio_segment = audio.lines().last().unwrap();

    assert_eq!(open_ts(&fixture.0.join(video_segment)).nb_streams(), 1);
    fs::remove_file(&master_path).unwrap();

    fixture.1 = false;
    let mut output = open(&fixture);

    assert!(audio_path.is_file());
    write_frames(&mut output, 0..25, &mut 0);
    output.finish().unwrap();

    let current = fs::read_to_string(video_path).unwrap();
    let master = fs::read_to_string(master_path).unwrap();

    assert!(media_range(current.as_bytes()).start >= media_range(previous.as_bytes()).end);
    assert!(!current.lines().any(|line| line == video_segment));
    assert!(!master.contains("TYPE=AUDIO"));
    assert!(!audio_path.exists());
    assert!(fixture.0.join(video_segment).is_file());
    assert!(fixture.0.join(audio_segment).is_file());
    assert_eq!(
        open_ts(&fixture.0.join(current.lines().last().unwrap())).nb_streams(),
        2
    );
}

#[test]
fn native_hls_stereo_and_surround_share_the_video_clock() {
    for container in ["mpegts", "fmp4"] {
        check_native_shared_audio(container, true);
    }
}

fn check_native_shared_audio(container: &str, surround: bool) {
    let mut fixture = Fixture::new();
    fixture.1 = true;
    fixture.2 = surround;
    let layout = if surround {
        ChannelLayout::_5POINT1_BACK
    } else {
        ChannelLayout::STEREO
    };
    let fragmented = container == "fmp4";
    let open = |fixture: &Fixture| {
        fixture
            .try_open_container("master.m3u8", true, [96_000; 3], Some(container), false)
            .unwrap()
    };
    let mut output = open(&fixture);

    assert_eq!(output.audio_streams.len(), 1 + usize::from(surround));
    write_frames_with_layout(&mut output, 0..100, &mut 0, layout, Rational(1, 25));
    output.finish().unwrap();

    let master_path = fixture.0.join("master.m3u8");
    let audio_name = "audio.m3u8";
    let master = fs::read_to_string(&master_path).unwrap();

    assert_eq!(
        master.matches("#EXT-X-MEDIA:TYPE=AUDIO,").count(),
        1 + usize::from(surround)
    );
    assert_eq!(master.matches("AUDIO=\"program-audio\"").count(), 3);
    assert_eq!(master.matches(",mp4a.40.2\"").count(), 3);
    assert!(master.contains(&format!("URI=\"{audio_name}\"")));
    fixture.check_references();

    let inspect = |playlist: &str, medium| {
        let manifest = fs::read_to_string(fixture.0.join(playlist)).unwrap();
        let mut init = None;
        let mut timestamps = Vec::new();
        let mut audio_packets = Vec::new();

        for line in manifest.lines() {
            if let Some(uri) = line
                .strip_prefix("#EXT-X-MAP:URI=\"")
                .and_then(|uri| uri.strip_suffix('"'))
            {
                init = Some(fs::read(fixture.0.join(uri)).unwrap());
            } else if !line.is_empty() && !line.starts_with('#') {
                let path = fixture.0.join(line);
                let probe = if fragmented {
                    let mut bytes = init.clone().unwrap();
                    bytes.extend(fs::read(path).unwrap());
                    let probe = fixture.0.join("probe.mp4");
                    fs::write(&probe, bytes).unwrap();
                    probe
                } else {
                    assert!(init.is_none());
                    path
                };
                let mut input = format::input(&probe).unwrap();
                assert_eq!(input.nb_streams(), 1);
                let stream = input.stream(0).unwrap();
                assert_eq!(stream.parameters().medium(), medium);
                if !fragmented {
                    let pid = u16::try_from(stream.id()).unwrap();
                    let bytes = fs::read(probe).unwrap();
                    assert!(
                        bytes.as_chunks::<188>().0.iter().any(|packet| {
                            let packet_pid = u16::from_be_bytes([packet[1] & 0x1f, packet[2]]);
                            packet[0] == 0x47
                                && packet_pid == pid
                                && packet[3] & 0x20 != 0
                                && packet[4] >= 7
                                && packet[5] & 0x10 != 0
                        }),
                        "missing PCR on the only media PID in {line}"
                    );
                }
                let mut packets = input.packets().map(|(stream, packet)| {
                    packet
                        .pts()
                        .unwrap()
                        .rescale(stream.time_base(), ffmpeg::rescale::TIME_BASE)
                });
                let first = packets.next().unwrap();
                timestamps.push(first);
                if medium == ffmpeg::media::Type::Audio {
                    audio_packets.push(first);
                    audio_packets.extend(packets);
                }
            }
        }
        assert!(
            audio_packets
                .windows(2)
                .all(|pair| (21_333..=21_334).contains(&(pair[1] - pair[0])))
        );
        timestamps
    };
    let audio = inspect(audio_name, ffmpeg::media::Type::Audio);

    if surround {
        assert!(master.contains("CHANNELS=\"6\",LANGUAGE=\"de-DE\",URI=\"audio_51.m3u8\""));
        assert!(master.contains("NAME=\"Stereo\",DEFAULT=YES,AUTOSELECT=YES"));
        assert!(master.contains("NAME=\"Stereo (5.1)\",DEFAULT=NO,AUTOSELECT=NO"));
        assert_eq!(inspect("audio_51.m3u8", ffmpeg::media::Type::Audio), audio);
    }

    assert!(audio.len() >= 3);
    for name in ["high.m3u8", "mid.m3u8", "low.m3u8"] {
        let video = inspect(name, ffmpeg::media::Type::Video);
        assert_eq!(video.len(), audio.len());
        assert!(
            audio
                .iter()
                .zip(video)
                .all(|(&a, v)| (a - v).abs() <= 21_334)
        );
    }

    // Open a finite copy so probing the master never waits for a live reload.
    let mut finite_master = master;
    for name in [
        audio_name,
        "high.m3u8",
        "mid.m3u8",
        "low.m3u8",
        "high_vtt.m3u8",
    ]
    .into_iter()
    .chain(surround.then_some("audio_51.m3u8"))
    {
        let finite_name = format!("finite-{name}");
        let manifest = fs::read_to_string(fixture.0.join(name)).unwrap();
        fs::write(
            fixture.0.join(&finite_name),
            format!("{manifest}#EXT-X-ENDLIST\n"),
        )
        .unwrap();
        finite_master = finite_master.replace(name, &finite_name);
    }
    let finite_path = fixture.0.join("finite-master.m3u8");
    fs::write(&finite_path, finite_master).unwrap();
    let mut input = format::input(&finite_path).unwrap();
    assert_eq!(
        input
            .streams()
            .filter(|stream| stream.parameters().medium() == ffmpeg::media::Type::Audio)
            .count(),
        1 + usize::from(surround)
    );
    assert_eq!(
        input
            .streams()
            .filter(|stream| stream.parameters().medium() == ffmpeg::media::Type::Video)
            .count(),
        3
    );
    let mut received_audio = false;
    let mut received_video = false;
    for (stream, _) in input.packets() {
        match stream.parameters().medium() {
            ffmpeg::media::Type::Audio => received_audio = true,
            ffmpeg::media::Type::Video => received_video = true,
            _ => {}
        }
        if received_audio && received_video {
            break;
        }
    }
    assert!(received_audio && received_video);

    let before = fs::read_to_string(fixture.0.join(audio_name)).unwrap();
    let last = before.lines().last().unwrap();
    let mut output = open(&fixture);
    write_frames_with_layout(&mut output, 0..25, &mut 0, layout, Rational(1, 25));
    output.finish().unwrap();
    let resumed = fs::read_to_string(fixture.0.join(audio_name)).unwrap();
    assert!(resumed.lines().any(|line| line == last));
    assert!(resumed.contains("#EXT-X-DISCONTINUITY\n"));
    assert_eq!(
        fs::read_to_string(&master_path)
            .unwrap()
            .matches(",mp4a.40.2\"")
            .count(),
        3
    );

    fixture.1 = false;
    fixture.2 = false;
    if surround {
        fs::remove_file(&master_path).unwrap();
    }
    let mut output = open(&fixture);
    write_frames(&mut output, 0..25, &mut 0);
    output.finish().unwrap();
    assert!(
        !fs::read_to_string(&master_path)
            .unwrap()
            .contains("TYPE=AUDIO")
    );
    assert!(!fixture.0.join(audio_name).exists());
    assert!(!fixture.0.join("audio_51.m3u8").exists());
    assert!(fixture.0.join(last).is_file());
}

#[test]
fn hls_audio_encoders_are_shared_by_bitrate_in_direct_and_threaded_outputs() {
    for native in [false, true] {
        for threaded in [false, true] {
            for bitrates in [[96_000; 3], [96_000, 64_000, 96_000]] {
                let fixture = Fixture::new();
                let mut output = fixture
                    .try_open_bitrates("master.m3u8", native, bitrates)
                    .unwrap();

                assert_eq!(
                    output.audio_streams.len(),
                    if bitrates[0] == bitrates[1] { 1 } else { 2 }
                );
                assert_eq!(
                    output.audio_streams[0].stream_indices,
                    if bitrates[0] == bitrates[1] {
                        vec![1, 3, 5]
                    } else {
                        vec![1, 5]
                    }
                );

                if threaded {
                    output = output.threaded().unwrap();
                }

                let mut samples = 0;
                let frame_size = output.audio_frame_size() as i64;

                write_frames(&mut output, 0..50, &mut samples);
                output.finish().unwrap();

                let audio = |variant: &str| {
                    let playlist =
                        fs::read_to_string(fixture.0.join(format!("{variant}.m3u8"))).unwrap();

                    playlist
                        .lines()
                        .filter(|line| !line.is_empty() && !line.starts_with('#'))
                        .flat_map(|name| {
                            let mut input = open_ts(&fixture.0.join(name));

                            input
                                .packets()
                                .filter(|(stream, _)| {
                                    stream.parameters().medium() == ffmpeg::media::Type::Audio
                                })
                                .map(|(_, packet)| {
                                    (packet.pts(), packet.dts(), packet.data().unwrap().to_vec())
                                })
                                .collect::<Vec<_>>()
                        })
                        .collect::<Vec<_>>()
                };
                let high = audio("high");

                // AAC emits a priming packet before time zero. Native HLS drops
                // it at the first video boundary; FFmpeg HLS retains it.
                // Count all remaining packets to detect a missing drain tail.
                assert_eq!(high.len() as i64, samples / frame_size + i64::from(!native));
                assert!(
                    high.windows(2)
                        .all(|pair| pair[1].0.unwrap() > pair[0].0.unwrap())
                );
                assert_eq!(high, audio("low"));

                if bitrates[0] == bitrates[1] {
                    assert_eq!(high, audio("mid"));
                } else {
                    assert!(!audio("mid").is_empty());
                }
            }
        }
    }
}

#[test]
fn native_hls_real_encoders_join_six_second_grid_at_arbitrary_pts_and_frame_rates() {
    for fps in [25, 30, 50] {
        for start in [1, i64::from(fps) * 2 - 1, i64::from(fps) * 6 - 1] {
            let fixture = Fixture::new();
            let mut config = OutputConfig::new(64, 48, fps, 48_000);
            config
                .video_options
                .insert("preset".into(), "medium".into());
            config.video_options.insert("tune".into(), "film".into());
            config
                .muxer_options
                .insert("ffplayout_packager".into(), "native".into());
            let variants = [("high", 64, 48), ("low", 32, 24)]
                .into_iter()
                .map(|(name, width, height)| HlsVariant {
                    name: name.into(),
                    width,
                    height,
                    video_bitrate: 200_000,
                    audio_bitrate: 96_000,
                    format: Default::default(),
                })
                .collect();
            let mut output = EncodedOutput::open(
                fixture.0.join("master.m3u8").to_str().unwrap(),
                &config,
                EncodedFormat::Hls {
                    variants,
                    subtitle: Some(HlsSubtitle {
                        name: "Captions".into(),
                        language: "en".into(),
                        default: false,
                    }),
                    segment_seconds: 6,
                    list_size: 10,
                },
            )
            .unwrap();
            let mut audio_pts = start * 48_000 / i64::from(fps);
            let frame_count = i64::from(fps) * 13;

            output
                .write_vtt_subtitles(
                    fixture.0.join("source.mp4").to_str().unwrap(),
                    0,
                    0,
                    Some(30_000),
                )
                .unwrap();

            for pts in start..start + frame_count {
                let mut video = frame::Video::new(Pixel::YUV420P, 64, 48);
                video.set_pts(Some(pts));
                video.data_mut(0).fill(if pts % 37 < 10 { 16 } else { 235 });
                video.data_mut(1).fill(128);
                video.data_mut(2).fill(128);
                output.encode_video(&video).unwrap();

                while audio_pts < (pts + 1) * 48_000 / i64::from(fps) {
                    let size = output.audio_frame_size();
                    let mut audio =
                        frame::Audio::new(Sample::F32(Type::Planar), size, ChannelLayout::STEREO);
                    audio.set_rate(48_000);
                    audio.set_pts(Some(audio_pts));
                    audio.plane_mut::<f32>(0).fill(0.1);
                    audio.plane_mut::<f32>(1).fill(-0.1);
                    output.encode_audio(&audio).unwrap();
                    audio_pts += size as i64;
                }
            }

            output.finish().unwrap();

            let mut reference = None;

            for name in ["high", "low", "high_vtt"] {
                let text = fs::read_to_string(fixture.0.join(format!("{name}.m3u8"))).unwrap();
                let durations: Vec<f64> = text
                    .lines()
                    .filter_map(|line| line.strip_prefix("#EXTINF:"))
                    .map(|value| value.trim_end_matches(',').parse().unwrap())
                    .collect();

                assert!(text.contains("#EXT-X-TARGETDURATION:6\n"));
                assert!(
                    (durations[0] - (6.0 - start as f64 / f64::from(fps))).abs() < 0.000002,
                    "fps={fps}, start={start}: {durations:?}"
                );
                assert!(
                    durations[1..durations.len() - 1]
                        .iter()
                        .all(|duration| (*duration - 6.0).abs() < 0.000002)
                );
                assert!(durations.iter().all(|duration| duration.round() <= 6.0));

                if let Some(reference) = &reference {
                    assert_eq!(&durations, reference);
                } else {
                    reference = Some(durations);
                }

                if name == "high_vtt" {
                    continue;
                }

                let mut decoded = 0;

                for uri in text
                    .lines()
                    .filter(|line| !line.is_empty() && !line.starts_with('#'))
                {
                    let mut input = open_ts(&fixture.0.join(uri));
                    let stream = input.streams().best(ffmpeg::media::Type::Video).unwrap();
                    let index = stream.index();
                    let mut decoder = codec::context::Context::from_parameters(stream.parameters())
                        .unwrap()
                        .decoder()
                        .video()
                        .unwrap();
                    let mut first = true;
                    let mut drain = |decoder: &mut ffmpeg::decoder::Video| {
                        let mut frame = frame::Video::empty();

                        while decoder.receive_frame(&mut frame).is_ok() {
                            decoded += 1;
                        }
                    };

                    for (stream, packet) in input.packets() {
                        if stream.index() != index {
                            continue;
                        }

                        if first {
                            assert!(packet.is_key(), "segment {uri} must decode independently");
                            first = false;
                        }

                        decoder.send_packet(&packet).unwrap();
                        drain(&mut decoder);
                    }

                    decoder.send_eof().unwrap();
                    drain(&mut decoder);
                    assert!(!first);
                }

                assert_eq!(
                    decoded, frame_count,
                    "lost frames: fps={fps}, start={start}, variant={name}"
                );
            }
        }
    }
}
