use std::{collections::BTreeMap, fs, path::Path};

use super::*;

fn fixture() -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_sorted/DarkGray_00-00-10.mp4")
        .to_string_lossy()
        .into_owned()
}

#[test]
fn folder_copy_rejects_bad_inputs_without_retiring_the_running_output() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("copy.mp4");
    let (target, config) = file_target(&path, "mp4");
    let mut copy = StreamCopy::new(vec![(1, target, config)], PlaybackControl::default())?;
    let options = SourceInputOptions::default();
    let (tx, rx) = std::sync::mpsc::channel();
    let incompatible = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/short_audio.mp4");

    assert!(matches!(
        copy.play_folder_clip(path.to_str().unwrap(), &options, 10.0)?,
        FolderClipResult::Skipped(_)
    ));
    assert!(matches!(
        copy.play_folder_clip_with_start(&fixture(), &options, 10.0, move || tx.send(()).unwrap())?,
        FolderClipResult::Played
    ));
    assert_eq!(rx.try_recv(), Ok(()));
    assert!(matches!(
        copy.play_folder_clip_with_start(
            incompatible.to_str().unwrap(),
            &options,
            10.0,
            || panic!("skipped clip reported as playing")
        )?,
        FolderClipResult::Skipped(_)
    ));
    assert_eq!(copy.timeline, 10_000_000);
    assert!(matches!(
        copy.play_folder_clip(&fixture(), &options, 10.0)?,
        FolderClipResult::Played
    ));
    assert_eq!(copy.timeline, 20_000_000);
    copy.finish()?;

    let (target, config) = file_target(&directory.path().join("missing/copy.mp4"), "mp4");
    let mut broken = StreamCopy::new(vec![(1, target, config)], PlaybackControl::default())?;

    // Opening the muxer runs on a worker. Playback may queue the entire clip
    // before the worker gets scheduled, but finishing always joins the worker.
    let playback = broken.play_folder_clip(&fixture(), &options, 10.0);
    let failure = broken.finish().unwrap_err();

    assert!(matches!(playback, Ok(FolderClipResult::Played) | Err(_)));
    assert!(
        matches!(
            failure.downcast_ref::<ffmpeg_next::Error>(),
            Some(ffmpeg_next::Error::Other { errno }) if *errno == ffmpeg_next::error::ENOENT
        ),
        "{failure:#}"
    );

    Ok(())
}

#[test]
fn folder_skips_unusable_fallback_profile_before_changing_output() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let target = CopyTarget::Hls {
        path: directory
            .path()
            .join("copy.m3u8")
            .to_string_lossy()
            .into_owned(),
        segment_seconds: 2,
        list_size: 6,
    };
    let config = OutputConfig::new(1280, 720, 25, 48_000);
    let mut copy = StreamCopy::new(vec![(1, target, config)], PlaybackControl::default())?;
    let options = SourceInputOptions::default();

    copy.paced = false;
    copy.enable_transcode_fallback()?;
    assert!(matches!(
        copy.play_folder_clip(&fixture(), &options, 2.0)?,
        FolderClipResult::Played
    ));

    // Missing frame-rate metadata prevents building the fallback profile.
    let baseline = copy.baseline.as_mut().unwrap();
    let rate = baseline[0].frame_rate;
    baseline[0].frame_rate = Rational(0, 1);

    assert!(matches!(
        copy.play_folder_clip(&fixture(), &options, 2.0)?,
        FolderClipResult::Skipped(_)
    ));
    assert_eq!(copy.timeline, 2_000_000);
    copy.baseline.as_mut().unwrap()[0].frame_rate = rate;
    assert!(matches!(
        copy.play_folder_clip(&fixture(), &options, 2.0)?,
        FolderClipResult::Played
    ));
    assert_eq!(copy.timeline, 4_000_000);
    copy.finish()?;

    Ok(())
}

#[test]
fn copies_two_clips_without_changing_mp4_packet_payloads() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory
        .path()
        .join("copy.mp4")
        .to_string_lossy()
        .into_owned();
    let input_path = fixture();
    let mut output = StreamCopy::new(
        vec![(
            1,
            CopyTarget::Stream {
                path: path.clone(),
                muxer: "mp4".into(),
            },
            OutputConfig::new(160, 90, 25, 48_000),
        )],
        PlaybackControl::default(),
    )
    .unwrap();

    for _ in 0..2 {
        assert!(
            output
                .play_clip(&input_path, &SourceInputOptions::default(), 0.0, 10.0)
                .unwrap()
        );
    }

    output.finish().unwrap();

    let mut input = format::input(&input_path).unwrap();
    let source: Vec<_> = input
        .packets()
        .filter(|(track, packet)| track.index() == 0 && packet.pts().is_some_and(|pts| pts >= 0))
        .map(|(_, packet)| packet.data().unwrap().to_vec())
        .collect();
    let mut input = format::input(&path).unwrap();
    let copied: Vec<_> = input
        .packets()
        .filter(|(track, _)| track.index() == 0)
        .map(|(_, packet)| packet.data().unwrap().to_vec())
        .collect();

    assert!(!source.is_empty());
    assert_eq!(copied.len(), source.len() * 2);
    assert!(copied.chunks(source.len()).all(|clip| clip == source));
}

#[test]
fn remuxes_native_hls_in_both_segment_containers() {
    for (segment_type, extension) in [("mpegts", ".ts"), ("fmp4", ".m4s")] {
        let directory = tempfile::tempdir().unwrap();
        let playlist = directory.path().join("copy.m3u8");
        let config = OutputConfig::new(160, 90, 25, 48_000)
            .with_muxer_options([("hls_segment_type".into(), segment_type.into())].into());
        let mut output = StreamCopy::new(
            vec![(
                1,
                CopyTarget::Hls {
                    path: playlist.to_string_lossy().into_owned(),
                    segment_seconds: 10,
                    list_size: 6,
                },
                config,
            )],
            PlaybackControl::default(),
        )
        .unwrap();

        output.paced = false;

        assert!(
            output
                .play_clip(&fixture(), &SourceInputOptions::default(), 0.0, 10.0)
                .unwrap()
        );
        output.finish().unwrap();

        let manifest = fs::read_to_string(playlist).unwrap();

        assert!(manifest.lines().any(|line| line.ends_with(extension)));
        assert_eq!(manifest.contains("#EXT-X-MAP:"), segment_type == "fmp4");
    }
}

#[test]
fn native_hls_keeps_old_segments_across_video_and_audio_configuration_changes() {
    let directory = tempfile::tempdir().unwrap();
    let playlist = directory.path().join("copy.m3u8");
    let audio_playlist = directory
        .path()
        .join(format!("{}.m3u8", ff_hls::SHARED_AUDIO_NAME));
    let next = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/with_audio.mp4");
    let config = OutputConfig::new(160, 90, 25, 48_000).with_muxer_options(
        [
            ("hls_segment_type".into(), "fmp4".into()),
            ("hls_shared_audio".into(), "1".into()),
        ]
        .into(),
    );
    let mut output = StreamCopy::new(
        vec![(
            1,
            CopyTarget::Hls {
                path: playlist.to_string_lossy().into_owned(),
                segment_seconds: 10,
                list_size: 6,
            },
            config,
        )],
        PlaybackControl::default(),
    )
    .unwrap();

    output.paced = false;

    assert!(
        output
            .play_clip(&fixture(), &SourceInputOptions::default(), 0.0, 10.0)
            .unwrap()
    );
    assert!(
        output
            .play_clip(
                next.to_str().unwrap(),
                &SourceInputOptions::default(),
                0.0,
                2.0
            )
            .unwrap()
    );
    output.finish().unwrap();

    let master = fs::read_to_string(directory.path().join("master.m3u8")).unwrap();

    assert!(master.contains("RESOLUTION=1280x720"));

    for path in [playlist, audio_playlist] {
        let manifest = fs::read_to_string(path).unwrap();

        assert_eq!(manifest.matches("#EXT-X-DISCONTINUITY\n").count(), 1);
        assert_eq!(manifest.matches("#EXT-X-MAP:").count(), 2);
        assert_eq!(
            manifest
                .lines()
                .filter(|line| line.ends_with(".m4s"))
                .count(),
            2
        );
    }
}

#[test]
fn pads_short_aac_with_silent_packets_on_the_program_clock() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory
        .path()
        .join("copy.mp4")
        .to_string_lossy()
        .into_owned();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/short_audio.mp4");
    let mut output = StreamCopy::new(
        vec![(
            1,
            CopyTarget::Stream {
                path: path.clone(),
                muxer: "mp4".into(),
            },
            OutputConfig::new(160, 90, 25, 48_000),
        )],
        PlaybackControl::default(),
    )
    .unwrap();

    assert!(
        output
            .play_clip(
                source.to_str().unwrap(),
                &SourceInputOptions::default(),
                0.0,
                10.0
            )
            .unwrap()
    );
    output.finish().unwrap();

    let mut read = format::input(&path).unwrap();
    let (track, time_base) = {
        let audio = read
            .streams()
            .find(|stream| stream.parameters().medium() == media::Type::Audio)
            .unwrap();

        (audio.index(), audio.time_base())
    };
    let mut ends = Vec::new();

    for (stream, mut packet) in read.packets().filter(|(stream, _)| stream.index() == track) {
        assert_eq!(stream.time_base(), time_base);
        packet.rescale_ts(time_base, rescale::TIME_BASE);

        if packet.pts().unwrap() >= 9_100_000 {
            assert_eq!(
                packet.data().unwrap(),
                &[0x21, 0x10, 0x00, 0x00, 0x00, 0x1c]
            );
            ends.push(packet.pts().unwrap() + packet.duration());
        }
    }

    assert!(ends.len() > 30);
    assert!(ends.last().unwrap().abs_diff(10_000_000) < 22_000);
}

#[test]
fn codec_switch_requires_opt_in_and_keeps_fmp4_initializations() {
    // The test uses an independent encoder to prepare a source. The program
    // under test only sees its compressed packets.
    let Ok(encoders) = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
    else {
        return;
    };

    if !String::from_utf8_lossy(&encoders.stdout).contains("libopus") {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let opus = directory.path().join("opus.mp4");
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-i",
            &fixture(),
            "-t",
            "2",
            "-c:v",
            "copy",
            "-c:a",
            "libopus",
            "-af",
            "atrim=duration=1",
        ])
        .arg(&opus)
        .status()
        .unwrap();

    assert!(status.success());

    check_codec_switch(directory.path(), &opus);
}

#[test]
fn hevc_codec_switch_publishes_independently_decodable_fragments() {
    let Ok(encoders) = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
    else {
        return;
    };

    if !String::from_utf8_lossy(&encoders.stdout).contains("libx265") {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let hevc = directory.path().join("hevc.mp4");
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-i",
            &fixture(),
            "-t",
            "2",
            "-c:v",
            "libx265",
            "-preset",
            "ultrafast",
            "-x265-params",
            "pools=1:frame-threads=1:log-level=error",
            "-c:a",
            "copy",
        ])
        .arg(&hevc)
        .status()
        .unwrap();

    assert!(status.success());
    check_codec_switch(directory.path(), &hevc);
}

fn check_codec_switch(directory: &Path, alternative: &Path) {
    let options = SourceInputOptions::default();

    for enabled in [false, true] {
        let path = directory.join(format!("switch-{enabled}.m3u8"));
        let mut config = OutputConfig::new(160, 90, 25, 48_000)
            .with_muxer_options([("hls_segment_type".into(), "fmp4".into())].into());

        if enabled {
            config
                .muxer_options
                .insert("hls_copy_codec_switch".into(), "1".into());
        }

        let mut output = StreamCopy::new(
            vec![(
                1,
                CopyTarget::Hls {
                    path: path.to_string_lossy().into_owned(),
                    segment_seconds: 10,
                    list_size: 6,
                },
                config,
            )],
            PlaybackControl::default(),
        )
        .unwrap();

        output.paced = false;

        assert!(output.play_clip(&fixture(), &options, 0.0, 10.0).unwrap());

        let result = output.play_clip(alternative.to_str().unwrap(), &options, 0.0, 2.0);

        if enabled {
            assert!(result.unwrap());
            assert!(output.play_clip(&fixture(), &options, 0.0, 10.0).unwrap());
            output.finish().unwrap();

            let manifest = fs::read_to_string(path).unwrap();

            assert_eq!(manifest.matches("#EXT-X-DISCONTINUITY\n").count(), 2);
            assert_eq!(manifest.matches("#EXT-X-MAP:").count(), 3);
            assert_copy_fragments_decode(directory, &manifest);
        } else {
            assert!(result.unwrap_err().to_string().contains("require opt-in"));
            output.finish().unwrap();
        }
    }
}

fn assert_copy_fragments_decode(directory: &Path, manifest: &str) {
    check_copy_fragments(directory, manifest, |_| {});
}

fn check_copy_fragments(directory: &Path, manifest: &str, mut inspect: impl FnMut(&Path)) {
    let mut init = None;
    let sample = directory.join("isolated-fragment.mp4");

    for line in manifest.lines() {
        if let Some(uri) = line
            .strip_prefix("#EXT-X-MAP:URI=\"")
            .and_then(|line| line.strip_suffix('"'))
        {
            init = Some(uri);
        } else if line.ends_with(".m4s") {
            let mut media = fs::read(directory.join(init.unwrap())).unwrap();

            media.extend(fs::read(directory.join(line)).unwrap());
            fs::write(&sample, media).unwrap();
            inspect(&sample);

            let result = std::process::Command::new("ffmpeg")
                .args(["-v", "error", "-xerror", "-i"])
                .arg(&sample)
                .args(["-f", "null", "-"])
                .output()
                .unwrap();

            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
    }
}

#[test]
fn fills_a_short_video_tail_from_a_compatible_keyframe() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory
        .path()
        .join("filler.mp4")
        .to_string_lossy()
        .into_owned();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/short_audio.mp4")
        .to_string_lossy()
        .into_owned();
    let mut output = StreamCopy::new(
        vec![(
            1,
            CopyTarget::Stream {
                path: path.clone(),
                muxer: "mp4".into(),
            },
            OutputConfig::new(160, 90, 25, 48_000),
        )],
        PlaybackControl::default(),
    )
    .unwrap();

    output.set_filler(Some(source.clone()));
    assert!(
        output
            .play_clip(&source, &SourceInputOptions::default(), 0.0, 11.0)
            .unwrap()
    );
    output.finish().unwrap();

    let mut output = format::input(&path).unwrap();

    assert!(output.packets().any(|(stream, packet)| {
        stream.parameters().medium() == media::Type::Video
            && packet.is_key()
            && packet.pts().is_some_and(|pts| {
                pts.rescale(stream.time_base(), rescale::TIME_BASE) == 10_000_000
            })
    }));
}

#[test]
fn copies_the_selected_audio_track() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory
        .path()
        .join("audio-selection.mp4")
        .to_string_lossy()
        .into_owned();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/dual_audio.mp4");
    let mut input = format::input(&source).unwrap();
    let expected = input
        .packets()
        .find(|(stream, packet)| stream.index() == 2 && packet.pts().is_some_and(|pts| pts >= 0))
        .unwrap()
        .1
        .data()
        .unwrap()
        .to_vec();
    let config = OutputConfig::new(160, 90, 25, 48_000);
    let status = config.output_status.clone();
    let mut output = StreamCopy::new(
        vec![(
            1,
            CopyTarget::Stream {
                path: path.clone(),
                muxer: "mp4".into(),
            },
            config,
        )],
        PlaybackControl::default(),
    )
    .unwrap();

    output.select_audio_track(2).unwrap();
    assert!(
        output
            .play_clip(
                source.to_str().unwrap(),
                &SourceInputOptions::default(),
                0.0,
                2.0
            )
            .unwrap()
    );
    output.finish().unwrap();

    let mut read = format::input(&path).unwrap();
    let streams = read.streams().count();
    let (_, audio) = read
        .packets()
        .find(|(stream, _)| stream.parameters().medium() == media::Type::Audio)
        .unwrap();

    let copied = status.copy_tracks();

    assert_eq!(copied[&1].audio_track, 2);
    assert_eq!(copied[&1].audio_stream_index, Some(2));
    assert_eq!(streams, 2);
    assert_eq!(audio.data().unwrap(), expected);
}

fn file_target(path: &Path, muxer: &str) -> (CopyTarget, OutputConfig) {
    (
        CopyTarget::Stream {
            path: path.to_string_lossy().into_owned(),
            muxer: muxer.into(),
        },
        OutputConfig::new(160, 90, 25, 48_000),
    )
}

#[test]
fn copies_mpegts_input_to_mp4_without_decoder_discovery() {
    remux_transport(&fixture(), 10.0);
}

#[test]
fn probes_transport_video_filler_before_matching_tracks() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/short_audio.mp4");

    remux_transport(source.to_str().unwrap(), 11.0);
}

fn remux_transport(source: &str, duration: f64) {
    let directory = tempfile::tempdir().unwrap();
    let transport = directory.path().join("input.ts");
    let mp4 = directory.path().join("copy.mp4");
    let options = SourceInputOptions::default();
    let (target, config) = file_target(&transport, "mpegts");
    let mut transport_copy =
        StreamCopy::new(vec![(1, target, config)], PlaybackControl::default()).unwrap();

    assert!(
        transport_copy
            .play_clip(source, &options, 0.0, 10.0)
            .unwrap()
    );
    transport_copy.finish().unwrap();

    let (target, config) = file_target(&mp4, "mp4");
    let mut mp4_copy =
        StreamCopy::new(vec![(1, target, config)], PlaybackControl::default()).unwrap();

    mp4_copy.set_filler(Some(transport.to_string_lossy().into_owned()));
    assert!(
        mp4_copy
            .play_clip(transport.to_str().unwrap(), &options, 0.0, duration)
            .unwrap()
    );
    mp4_copy.finish().unwrap();

    let mut copied = format::input(&mp4).unwrap();
    assert!(copied.duration().abs_diff((duration * 1_000_000.0) as i64) < 100_000);
    let mut seen = [false; 2];

    for (stream, packet) in copied.packets() {
        assert!(packet.dts().is_some());
        assert!(packet.duration() > 0);
        seen[stream.index()] = true;
    }

    assert_eq!(seen, [true; 2]);
}

#[test]
fn a_failed_copy_destination_does_not_stop_a_healthy_destination() {
    let directory = tempfile::tempdir().unwrap();
    let invalid = directory.path().join("missing").join("copy.mp4");
    let healthy = directory.path().join("copy.mp4");
    let (broken_target, broken_config) = file_target(&invalid, "mp4");
    let (healthy_target, healthy_config) = file_target(&healthy, "mp4");
    let mut output = StreamCopy::new(
        vec![
            (1, broken_target, broken_config),
            (2, healthy_target, healthy_config),
        ],
        PlaybackControl::default(),
    )
    .unwrap();

    assert!(
        output
            .play_clip(&fixture(), &SourceInputOptions::default(), 0.0, 2.0)
            .unwrap()
    );
    output.finish().unwrap();

    let mut input = format::input(&healthy).unwrap();

    assert!(
        input
            .packets()
            .any(|(stream, _)| stream.parameters().medium() == media::Type::Video)
    );
}

#[test]
fn native_hls_copy_reports_stalled_publication_and_recovers() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let source = directory.path().join("gaps.mp4");
    let playlist = directory.path().join("copy.m3u8");
    let prepared = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=size=160x96:rate=25:duration=14",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=48000:cl=stereo:d=14",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "200",
            "-force_key_frames",
            "0,2,6,10,12",
            "-bf",
            "0",
            "-c:a",
            "aac",
        ])
        .arg(&source)
        .output()?;

    ensure!(
        prepared.status.success(),
        "{}",
        String::from_utf8_lossy(&prepared.stderr)
    );

    let target = CopyTarget::Hls {
        path: playlist.to_string_lossy().into_owned(),
        segment_seconds: 2,
        list_size: 6,
    };
    let config = OutputConfig::new(160, 96, 25, 48_000);
    let status = config.output_status.clone();
    let mut copy = StreamCopy::new(vec![(1, target, config)], PlaybackControl::default())?;
    let options = SourceInputOptions::default();
    let source = source.to_str().unwrap();
    let wait_for = |phase: &str| {
        let deadline = Instant::now() + Duration::from_secs(3);

        while status.snapshot()[&1].phase != phase {
            assert!(
                Instant::now() < deadline,
                "expected {phase}, got {:?}",
                status.snapshot()
            );
            thread::sleep(Duration::from_millis(5));
        }
    };

    copy.paced = false;
    assert!(copy.play_clip(source, &options, 0.0, 10.0)?);
    wait_for("failed");
    assert!(status.snapshot()[&1].error.is_some());
    assert_eq!(
        fs::read_to_string(&playlist)?.matches("#EXTINF:").count(),
        1
    );

    assert!(copy.play_clip(source, &options, 10.0, 4.0)?);
    wait_for("running");
    assert!(status.snapshot()[&1].error.is_none());
    assert_eq!(
        fs::read_to_string(&playlist)?.matches("#EXTINF:").count(),
        2
    );
    copy.finish()?;

    Ok(())
}

#[test]
fn native_hls_copy_continues_after_joining_a_clip_between_keyframes() -> Result<()> {
    check_native_hls_copy_after_off_grid_cut(&[(2.7, 5.3), (0.0, 12.0)], &[5.3, 6.0, 6.0])
}

#[test]
fn native_hls_copy_continues_after_shortening_the_startup_filler() -> Result<()> {
    check_native_hls_copy_after_off_grid_cut(&[(0.0, 5.64), (0.0, 12.0)], &[5.64, 6.0, 6.0])
}

#[test]
fn native_hls_copy_continues_across_a_broadcast_day_cut_between_keyframes() -> Result<()> {
    check_native_hls_copy_after_off_grid_cut(
        &[(0.0, 8.0), (0.0, 3.32), (0.0, 12.0)],
        &[6.0, 5.32, 6.0, 6.0],
    )
}

fn check_native_hls_copy_after_off_grid_cut(clips: &[(f64, f64)], expected: &[f64]) -> Result<()> {
    const AAC_FRAME_US: i64 = 1_024_000_000_u64.div_ceil(44_100) as i64;

    let directory = tempfile::tempdir()?;
    let source = directory.path().join("closed-gop.mp4");
    let playlist = directory.path().join("copy.m3u8");
    let prepared = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x96:rate=25:duration=12",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=44100:cl=stereo:d=12",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "50",
            "-sc_threshold",
            "0",
            "-bf",
            "0",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ])
        .arg(&source)
        .output()
        .context("generating the closed-GOP copy fixture")?;

    assert!(
        prepared.status.success(),
        "{}",
        String::from_utf8_lossy(&prepared.stderr)
    );

    let fragmented = directory.path().join("fmp4");

    fs::create_dir(&fragmented)?;

    let target = |playlist: &Path| CopyTarget::Hls {
        path: playlist.to_string_lossy().into_owned(),
        segment_seconds: 6,
        list_size: 10,
    };
    let config = OutputConfig::new(160, 96, 25, 44_100);
    let shared = config.clone().with_muxer_options(
        [
            ("hls_segment_type".into(), "fmp4".into()),
            ("hls_shared_audio".into(), "1".into()),
        ]
        .into(),
    );
    let mut copy = StreamCopy::new(
        vec![
            (1, target(&playlist), config),
            (2, target(&fragmented.join("video.m3u8")), shared),
        ],
        PlaybackControl::default(),
    )?;
    let options = SourceInputOptions::default();
    let mut scheduled_end = 0;
    let mut clip_ends = Vec::new();

    // Supply the seek and remaining slot durations the playlist hands to
    // StreamCopy, with pacing disabled so scheduler jitter cannot alter the cuts.
    copy.paced = false;

    let playback = clips
        .iter()
        .try_for_each(|&(seek, duration)| -> Result<()> {
            assert!(copy.play_clip(source.to_str().unwrap(), &options, seek, duration)?);
            scheduled_end += (duration * 1_000_000.0).round() as i64;
            clip_ends.push((copy.timeline, scheduled_end));

            Ok(())
        });

    // Prefer the worker's segmenter error over the producer's disconnect error.
    copy.finish().context("finishing native HLS copy")?;
    playback?;

    for (actual, scheduled) in clip_ends {
        assert!(
            (actual - scheduled).abs() <= 40_000,
            "{actual} vs {scheduled}"
        );
    }

    let manifest = fs::read_to_string(&playlist)?;
    let mut durations = Vec::new();
    let mut segments = 0;

    assert!(
        manifest
            .lines()
            .any(|line| line == "#EXT-X-TARGETDURATION:6"),
        "{manifest}"
    );

    for line in manifest.lines() {
        if let Some(duration) = line.strip_prefix("#EXTINF:") {
            let duration = duration.trim_end_matches(',').parse::<f64>()?;

            durations.push(duration);
        } else if line.ends_with(".ts") {
            let path = directory.path().join(line);
            let mut input = format::input(&path)?;
            let mut video = None;
            let mut audio = None;

            for (track, packet) in input.packets() {
                let pts = packet
                    .pts()
                    .map(|pts| pts.rescale(track.time_base(), rescale::TIME_BASE));

                match track.parameters().medium() {
                    media::Type::Video if video.is_none() => {
                        assert!(packet.is_key(), "segment {line} starts between keyframes");
                        video = pts;
                    }
                    media::Type::Audio if audio.is_none() => audio = pts,
                    _ => {}
                }

                if video.is_some() && audio.is_some() {
                    break;
                }
            }

            let skew = video.context("segment has no video PTS")?
                - audio.context("segment has no audio PTS")?;

            // MPEG-TS timestamps are quantized to 90 kHz (one tick is 11.1 µs).
            assert!(
                skew.abs() <= AAC_FRAME_US + 12,
                "segment {line} starts with {skew} µs A/V skew"
            );

            let decoded = std::process::Command::new("ffmpeg")
                .args(["-v", "error", "-xerror", "-i"])
                .arg(&path)
                .args(["-f", "null", "-"])
                .output()?;

            assert!(
                decoded.status.success(),
                "{line}: {}",
                String::from_utf8_lossy(&decoded.stderr)
            );
            segments += 1;
        }
    }

    assert_eq!(segments, expected.len(), "{manifest}");
    assert_eq!(durations, expected, "{manifest}");
    assert!(!manifest.contains("#EXT-X-DISCONTINUITY\n"), "{manifest}");

    let mut video_starts = Vec::new();

    for name in ["video", "audio"] {
        let manifest = fs::read_to_string(fragmented.join(format!("{name}.m3u8")))?;
        let durations = manifest
            .lines()
            .filter_map(|line| line.strip_prefix("#EXTINF:"))
            .map(|value| value.trim_end_matches(',').parse::<f64>())
            .collect::<Result<Vec<_>, _>>()?;

        assert_eq!(durations.len(), expected.len(), "{manifest}");
        assert!(!manifest.contains("#EXT-X-DISCONTINUITY\n"), "{manifest}");
        assert!(manifest.contains("#EXT-X-TARGETDURATION:6\n"), "{manifest}");
        assert_eq!(
            manifest.matches(".m4s\n").count(),
            expected.len(),
            "{manifest}"
        );

        for (&actual, &expected) in durations.iter().zip(expected) {
            // Both edges can fall between complete AAC frames at a clip cut.
            let tolerance = if name == "audio" {
                2.0 * 1024.0 / 44_100.0
            } else {
                0.0
            };

            assert!((actual - expected).abs() <= tolerance, "{manifest}");
        }

        let mut index = 0;

        check_copy_fragments(&fragmented, &manifest, |path| {
            let mut input = format::input(path).unwrap();
            let (stream, packet) = input.packets().next().unwrap();
            let pts = packet
                .pts()
                .unwrap()
                .rescale(stream.time_base(), rescale::TIME_BASE);

            if name == "video" {
                assert_eq!(stream.parameters().medium(), media::Type::Video);
                assert!(packet.is_key());
                video_starts.push(pts);
            } else {
                assert_eq!(stream.parameters().medium(), media::Type::Audio);

                let skew = video_starts[index] - pts;

                assert!(
                    skew.abs() <= AAC_FRAME_US + 1,
                    "fMP4 segment {index} starts with {skew} µs A/V skew"
                );
            }

            index += 1;
        });
        assert_eq!(index, expected.len());
    }

    Ok(())
}

#[test]
fn rollover_without_filler_respects_the_deadline_and_keeps_copy_running() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("copy.mp4");
    let (target, config) = file_target(&path, "mp4");
    let mut output =
        StreamCopy::new(vec![(1, target, config)], PlaybackControl::default()).unwrap();
    let deadline = Instant::now() + Duration::from_millis(20);

    output.pad_until(deadline).unwrap();

    assert!(Instant::now() >= deadline);
    assert_eq!(output.timeline, 0);
    assert!(
        output
            .play_clip(&fixture(), &SourceInputOptions::default(), 0.0, 2.0)
            .unwrap()
    );
    output.finish().unwrap();
}

#[test]
fn navigation_interrupts_video_filler_without_a_media_error() {
    let directory = tempfile::tempdir().unwrap();
    let (target, config) = file_target(&directory.path().join("navigation.mp4"), "mp4");
    let control = PlaybackControl::default();
    let mut copy = StreamCopy::new(vec![(1, target, config)], control.clone()).unwrap();
    let options = SourceInputOptions::default();

    copy.set_filler(Some(fixture()));
    copy.play_clip(&fixture(), &options, 0.0, 10.0).unwrap();

    let tracks = copy.tracks.clone().unwrap();
    let mut ends = [copy.timeline; 2];

    control.begin_navigation().unwrap().commit();
    assert!(
        !copy
            .fill_video_until(
                &tracks[0],
                &mut None,
                None,
                copy.timeline + 1_000_000,
                copy.timeline + 1_000_000,
                &mut ends
            )
            .unwrap()
    );
    assert!(copy.play_clip(&fixture(), &options, 0.0, 2.0).unwrap());
    copy.finish().unwrap();
}

#[test]
fn local_file_outputs_drain_across_many_clips() {
    let directory = tempfile::tempdir().unwrap();
    let paths = ["first.mp4", "second.mp4"].map(|name| directory.path().join(name));
    let targets = paths
        .iter()
        .enumerate()
        .map(|(index, path)| {
            let (target, config) = file_target(path, "mp4");
            (index as i32 + 1, target, config)
        })
        .collect();
    let mut copy = StreamCopy::new(targets, PlaybackControl::default()).unwrap();

    for _ in 0..8 {
        assert!(
            copy.play_clip(&fixture(), &SourceInputOptions::default(), 0.0, 10.0)
                .unwrap()
        );
    }
    copy.finish().unwrap();

    for path in paths {
        let input = format::input(&path).unwrap();

        assert!(input.duration().abs_diff(80_000_000) < 50_000);
    }
}

#[test]
fn shared_audio_master_follows_copy_channel_count() {
    let directory = tempfile::tempdir().unwrap();
    let mono = directory.path().join("mono.mp4");
    let Ok(result) = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-i",
            &fixture(),
            "-t",
            "2",
            "-c:v",
            "copy",
            "-c:a",
            "aac",
            "-ac",
            "1",
        ])
        .arg(&mono)
        .status()
    else {
        return;
    };

    assert!(result.success());

    let config = OutputConfig::new(160, 90, 25, 48_000).with_muxer_options(
        [
            ("hls_segment_type".into(), "fmp4".into()),
            ("hls_shared_audio".into(), "1".into()),
        ]
        .into(),
    );
    let target = CopyTarget::Hls {
        path: directory
            .path()
            .join("copy.m3u8")
            .to_string_lossy()
            .into_owned(),
        segment_seconds: 10,
        list_size: 6,
    };
    let mut copy = StreamCopy::new(vec![(1, target, config)], PlaybackControl::default()).unwrap();
    let options = SourceInputOptions::default();

    copy.paced = false;
    copy.play_clip(&fixture(), &options, 0.0, 10.0).unwrap();
    copy.play_clip(mono.to_str().unwrap(), &options, 0.0, 2.0)
        .unwrap();
    copy.finish().unwrap();

    let master = fs::read_to_string(directory.path().join("master.m3u8")).unwrap();

    assert!(master.contains("CHANNELS=\"1\""), "{master}");
}

#[test]
fn transport_audio_without_duration_is_filled_during_video_playout() {
    check_transport_tail(false);
}

#[test]
fn video_filler_keeps_hls_segments_advancing_during_a_long_audio_tail() {
    check_transport_tail(true);
}

fn check_transport_tail(short_video: bool) {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/short_audio.mp4");
    let directory = tempfile::tempdir().unwrap();
    let prepared = directory.path().join("keyframes.mp4");
    let Ok(result) = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
    else {
        return;
    };
    if !String::from_utf8_lossy(&result.stdout).contains("libx264") {
        return;
    }

    let duration = if short_video { 15.0 } else { 9.0 };
    let mut prepare = std::process::Command::new("ffmpeg");
    prepare.args(["-v", "error"]);
    if short_video {
        // Exceed the 512-packet interleave budget before the audio reaches EOF.
        prepare.args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x96:rate=25:duration=16",
            "-f",
            "lavfi",
            "-i",
            "sine=sample_rate=48000:duration=16",
            "-c:a",
            "aac",
        ]);
    } else {
        prepare.arg("-i").arg(&source).args(["-c:a", "copy"]);
    }

    let result = prepare
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "5",
            "-bf",
            "0",
        ])
        .arg(&prepared)
        .status()
        .unwrap();

    assert!(result.success());

    let transport = directory.path().join("uneven.ts");
    let filler = directory.path().join("filler.ts");
    let playlist = directory.path().join("copy.m3u8");

    // Prepare a transport stream with an early EOF on one track and a
    // matching video filler using the same compressed source packets.
    for (path, truncate) in [(&transport, true), (&filler, false)] {
        let mut command = std::process::Command::new("ffmpeg");
        command.args(["-v", "error", "-i"]).arg(&prepared);
        if truncate {
            command.args(["-t", "1", "-i"]).arg(&prepared);
        }

        let video = if truncate && short_video {
            "1:v"
        } else {
            "0:v"
        };
        let audio = if truncate && !short_video {
            "1:a"
        } else {
            "0:a"
        };
        let Ok(status) = command
            .args(["-map", video, "-map", audio, "-c", "copy", "-muxdelay", "0"])
            .arg(path)
            .status()
        else {
            return;
        };

        assert!(status.success());
    }

    let target = CopyTarget::Hls {
        path: playlist.to_string_lossy().into_owned(),
        segment_seconds: 1,
        list_size: 20,
    };
    let config = OutputConfig::new(160, 90, 25, 48_000);
    let mut copy = StreamCopy::new(vec![(1, target, config)], PlaybackControl::default()).unwrap();

    copy.paced = false;
    copy.set_filler(Some(filler.to_string_lossy().into_owned()));
    let played = copy.play_clip(
        transport.to_str().unwrap(),
        &SourceInputOptions::default(),
        0.0,
        duration,
    );
    let last_end = copy.last_end;
    copy.finish().unwrap();
    assert!(played.unwrap());
    assert!(last_end >= (duration * 1_000_000.0) as i64 - 100_000);

    let manifest = fs::read_to_string(&playlist).unwrap();
    assert!(manifest.matches("#EXTINF:").count() > 1, "{manifest}");
}

#[test]
fn unsupported_copy_codec_does_not_truncate_the_destination() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("existing.webm");
    let (target, config) = file_target(&path, "webm");
    let output_status = config.output_status.clone();
    let mut copy = StreamCopy::new(vec![(1, target, config)], PlaybackControl::default()).unwrap();

    fs::write(&path, b"existing output").unwrap();

    let result = copy.play_clip(&fixture(), &SourceInputOptions::default(), 0.0, 2.0);
    let status = copy.finish();

    assert!(result.is_err() || status.is_err());
    assert!(output_status.copy_tracks().is_empty());
    assert_eq!(fs::read(path).unwrap(), b"existing output");
}

#[test]
fn repeated_cuts_trim_overlong_audio_and_fill_a_missing_track() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/short_audio.mp4");
    let directory = tempfile::tempdir().unwrap();
    let silent = directory.path().join("no-audio.mp4");
    let path = directory.path().join("copy.mp4");
    let Ok(result) = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&source)
        .args(["-map", "0:v", "-c", "copy"])
        .arg(&silent)
        .status()
    else {
        return;
    };

    assert!(result.success());

    let options = SourceInputOptions::default();
    let (target, config) = file_target(&path, "mp4");
    let mut copy = StreamCopy::new(vec![(1, target, config)], PlaybackControl::default()).unwrap();

    for path in [&source, &silent, &source, &silent] {
        assert!(
            copy.play_clip(path.to_str().unwrap(), &options, 0.0, 2.0)
                .unwrap()
        );
    }

    assert_eq!(copy.timeline, 8_000_000);
    copy.finish().unwrap();

    let mut output = format::input(&path).unwrap();
    let mut ends = [0; 2];

    for (stream, packet) in output.packets() {
        let start = packet
            .pts()
            .unwrap()
            .rescale(stream.time_base(), rescale::TIME_BASE);
        let end = (packet.pts().unwrap() + packet.duration())
            .rescale(stream.time_base(), rescale::TIME_BASE);

        if stream.index() == 1 {
            assert!(start - ends[1] < 45_000);
        }
        ends[stream.index()] = ends[stream.index()].max(end);
    }

    assert!(
        ends.iter().all(|end| end.abs_diff(8_000_000) <= 100_000),
        "{ends:?}"
    );
}

#[test]
fn rejects_a_video_filler_with_incompatible_parameters() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("copy.mp4");
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/short_audio.mp4");
    let (target, config) = file_target(&path, "mp4");
    let mut copy = StreamCopy::new(vec![(1, target, config)], PlaybackControl::default()).unwrap();

    copy.set_filler(Some(fixture()));

    let error = copy
        .play_clip(
            source.to_str().unwrap(),
            &SourceInputOptions::default(),
            0.0,
            11.0,
        )
        .unwrap_err();

    assert!(error.to_string().contains("does not match"), "{error:#}");
    copy.finish().unwrap();
}

#[test]
fn transport_hls_segments_decode_after_a_track_configuration_change() {
    let directory = tempfile::tempdir().unwrap();
    let playlist = directory.path().join("copy.m3u8");
    let next = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/short_audio.mp4");
    let target = CopyTarget::Hls {
        path: playlist.to_string_lossy().into_owned(),
        segment_seconds: 10,
        list_size: 6,
    };
    let config = OutputConfig::new(160, 90, 25, 48_000);
    let mut copy = StreamCopy::new(vec![(1, target, config)], PlaybackControl::default()).unwrap();
    let options = SourceInputOptions::default();

    copy.paced = false;
    assert!(copy.play_clip(&fixture(), &options, 0.0, 10.0).unwrap());
    assert!(
        copy.play_clip(next.to_str().unwrap(), &options, 0.0, 2.0)
            .unwrap()
    );
    copy.finish().unwrap();

    let manifest = fs::read_to_string(&playlist).unwrap();
    let segments: Vec<_> = manifest
        .lines()
        .filter(|line| line.ends_with(".ts"))
        .collect();

    assert_eq!(manifest.matches("#EXT-X-DISCONTINUITY\n").count(), 1);
    assert_eq!(segments.len(), 2);

    for segment in segments {
        let path = directory.path().join(segment);
        let mut input = format::input(&path).unwrap();

        assert_eq!(input.nb_streams(), 2);
        assert!(input.packets().any(|(stream, packet)| {
            stream.parameters().medium() == media::Type::Video && packet.is_key()
        }));

        if let Ok(result) = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-xerror", "-i"])
            .arg(path)
            .args(["-f", "null", "-"])
            .output()
        {
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
    }
}

#[test]
fn hls_transcodes_only_the_incompatible_clip() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/short_audio.mp4");
    check_copy_transcode_fallback(&source);
}

#[test]
fn udp_copy_fallback_reopens_the_muxer_without_resetting_the_program_clock() -> Result<()> {
    use std::{
        net::UdpSocket,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };

    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/short_audio.mp4");
    let alternative = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/with_audio.mp4");
    let socket = UdpSocket::bind("127.0.0.1:0")?;
    let address = socket.local_addr()?;
    socket.set_read_timeout(Some(Duration::from_millis(100)))?;
    let stopped = Arc::new(AtomicBool::new(false));
    let stop_receiver = Arc::clone(&stopped);
    let receiver = thread::spawn(move || {
        let mut transport = Vec::new();
        let mut buffer = [0; 2048];

        loop {
            match socket.recv(&mut buffer) {
                Ok(size) => transport.extend_from_slice(&buffer[..size]),
                Err(_) if stop_receiver.load(Ordering::Acquire) => break transport,
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(error) => panic!("receiving UDP output: {error}"),
            }
        }
    });

    let result = (|| -> Result<()> {
        let target = CopyTarget::Stream {
            path: format!("udp://{address}"),
            muxer: "mpegts".into(),
        };
        let config = OutputConfig::new(1280, 720, 25, 48_000);
        let mut copy = StreamCopy::new(vec![(1, target, config)], PlaybackControl::default())?;
        copy.paced = false;
        copy.enable_transcode_fallback()?;
        let options = SourceInputOptions::default();

        assert!(copy.play_clip(source.to_str().unwrap(), &options, 0.0, 2.0)?);
        let original = copy.tracks.as_ref().unwrap()[0].clone();
        assert!(copy.play_clip(alternative.to_str().unwrap(), &options, 0.0, 2.0)?);
        let encoded = &copy.tracks.as_ref().unwrap()[0];
        assert_eq!(encoded.parameters.id(), original.parameters.id());
        assert!(!encoded.matches(&original));
        assert!(copy.play_clip(source.to_str().unwrap(), &options, 0.0, 2.0)?);
        assert!(copy.tracks.as_ref().unwrap()[0].matches(&original));
        assert!(copy.timeline.abs_diff(6_000_000) <= 10);
        copy.finish()
    })();

    stopped.store(true, Ordering::Release);
    let transport = receiver.join().unwrap();
    result?;

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("received.ts");
    fs::write(&path, transport)?;
    let mut input = format::input(&path)?;
    let mut video_pts = input
        .packets()
        .filter_map(|(stream, packet)| {
            if stream.parameters().medium() == media::Type::Video {
                packet
                    .pts()
                    .map(|pts| pts.rescale(stream.time_base(), rescale::TIME_BASE))
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    video_pts.sort_unstable();
    assert!(video_pts.len() >= 145);
    assert!(video_pts[0].abs_diff(1_000_000) <= 80_000);
    assert!(
        video_pts
            .windows(2)
            .all(|pair| (1..=160_000).contains(&(pair[1] - pair[0]))),
        "video PTS must cover every reconnect without overlaps or gaps wider than four frames"
    );
    assert!(
        video_pts.last().unwrap() - video_pts[0] >= 5_800_000,
        "received timestamps from {} to {} across {} packets",
        video_pts[0],
        video_pts.last().unwrap(),
        video_pts.len()
    );

    Ok(())
}

#[test]
fn rtmp_copy_fallback_keeps_timestamps_across_connections() -> Result<()> {
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    check_connected_copy_fallback(&format!("rtmp://127.0.0.1:{port}/live/copy"), "flv")
}

#[test]
fn srt_copy_fallback_keeps_timestamps_across_connections() -> Result<()> {
    let port = std::net::UdpSocket::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    check_connected_copy_fallback(&format!("srt://127.0.0.1:{port}"), "mpegts")
}

fn check_connected_copy_fallback(url: &str, muxer: &'static str) -> Result<()> {
    use ffmpeg_next::{Error, error::EADDRINUSE};

    use crate::utils::helper::{network_input_options, open_configured_input};

    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/short_audio.mp4");
    let alternative = source.with_file_name("with_audio.mp4");
    let srt = muxer == "mpegts";
    let receive_url = if srt {
        format!("{url}?mode=listener&timeout=3000000")
    } else {
        url.to_owned()
    };
    let (ready, listening) = std::sync::mpsc::channel();
    let receiver = thread::spawn(move || -> Result<Vec<(i64, i64, usize)>> {
        let mut spans = Vec::new();
        for connection in 0..3 {
            let mut options = network_input_options(&receive_url);
            if muxer == "flv" {
                options.set("listen", "1");
                options.set("timeout", "2");
            }

            if connection == 0 {
                ready.send(())?;
            }
            let deadline = Instant::now() + Duration::from_secs(if srt { 15 } else { 8 });
            let mut input = loop {
                match open_configured_input(
                    &receive_url,
                    move || Instant::now() >= deadline,
                    options.clone(),
                    Some(muxer),
                    std::iter::empty::<&str>(),
                    false,
                ) {
                    Ok(input) => break input,
                    Err(error)
                        if srt
                            && connection > 0
                            && Instant::now() < deadline
                            && matches!(
                                error.downcast_ref::<Error>(),
                                Some(Error::Unknown | Error::Other { errno: EADDRINUSE })
                            ) =>
                    {
                        // SRT can still be releasing the port from the previous connection.
                        thread::sleep(Duration::from_millis(100));
                    }
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("opening receiver connection {connection}"));
                    }
                }
            };
            let mut pts = Vec::new();
            let mut packet = Packet::empty();
            while packet.read(&mut input).is_ok() {
                if let Some(stream) = input.stream(packet.stream())
                    && stream.parameters().medium() == media::Type::Video
                    && let Some(timestamp) = packet.pts()
                {
                    pts.push(timestamp.rescale(stream.time_base(), rescale::TIME_BASE));
                }
                packet = Packet::empty();
            }
            spans.push((
                *pts.iter().min().context("missing received video")?,
                *pts.iter().max().context("missing received video")?,
                pts.len(),
            ));
        }

        Ok(spans)
    });

    listening.recv_timeout(Duration::from_secs(2))?;
    // The demuxer enters its blocking accept immediately after signalling.
    thread::sleep(Duration::from_millis(150));
    let send = (|| -> Result<()> {
        let target = CopyTarget::Stream {
            path: url.into(),
            muxer: muxer.into(),
        };
        let config = OutputConfig::new(1280, 720, 25, 48_000);
        let mut copy = StreamCopy::new(vec![(1, target, config)], PlaybackControl::default())?;
        copy.enable_transcode_fallback()?;
        for path in [&source, &alternative, &source] {
            ensure!(
                copy.play_clip(
                    path.to_str().unwrap(),
                    &SourceInputOptions::default(),
                    0.0,
                    2.0
                )?,
                "copy fallback interrupted"
            );
        }

        assert_eq!(copy.timeline, 6_000_000);
        copy.finish()
    })();

    let receive = receiver.join().expect("copy receiver thread panicked");
    let spans = receive.with_context(|| format!("sender result: {send:?}"))?;
    send?;

    for (index, (first, last, packets)) in spans.into_iter().enumerate() {
        let expected = 1_000_000 + index as i64 * 2_000_000;

        ensure!(
            first.abs_diff(expected) <= 120_000 && last >= expected + 1_680_000 && packets >= 40,
            "unexpected {muxer} timestamps for connection {index}: {first} to {last} ({packets} packets)"
        );
    }

    Ok(())
}

#[test]
fn hls_transcode_fallback_encodes_the_selected_nondefault_audio_track() {
    let directory = tempfile::tempdir().unwrap();
    let baseline = directory.path().join("baseline.mp4");
    let alternative = directory.path().join("alternative.mp4");

    for (path, size, second_audio) in [
        (
            &baseline,
            "color=size=1280x720:rate=25",
            "anullsrc=r=48000:cl=stereo",
        ),
        (
            &alternative,
            "color=size=320x180:rate=25",
            "sine=frequency=1000:sample_rate=48000",
        ),
    ] {
        let Ok(result) = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                size,
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000:cl=stereo",
                "-f",
                "lavfi",
                "-i",
                second_audio,
                "-t",
                "3",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-map",
                "2:a",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-c:a",
                "aac",
                "-ac",
                "2",
                "-disposition:a:0",
                "default",
                "-disposition:a:1",
                "0",
            ])
            .arg(path)
            .output()
        else {
            return;
        };
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    for fixed in [false, true] {
        let output = directory
            .path()
            .join(if fixed { "fixed" } else { "derived" });
        fs::create_dir(&output).unwrap();
        let playlist = output.join("primary.m3u8");
        let target = CopyTarget::Hls {
            path: playlist.to_string_lossy().into_owned(),
            segment_seconds: 2,
            list_size: 6,
        };
        let config = OutputConfig::new(1280, 720, 25, 48_000)
            .with_muxer_options([("hls_segment_type".into(), "fmp4".into())].into());
        let mut copy =
            StreamCopy::new(vec![(1, target, config)], PlaybackControl::default()).unwrap();

        copy.paced = false;
        copy.select_audio_track(2).unwrap();
        copy.enable_transcode_fallback().unwrap();
        if fixed {
            copy.enable_hls_source_variants().unwrap();
            copy.configure_hls_copy_ladder(vec![crate::HlsVariant {
                name: "primary".into(),
                width: 1280,
                height: 720,
                video_bitrate: 800_000,
                audio_bitrate: 128_000,
                format: Default::default(),
            }])
            .unwrap();
        } else {
            assert!(
                copy.play_clip(
                    baseline.to_str().unwrap(),
                    &SourceInputOptions::default(),
                    0.0,
                    2.0
                )
                .unwrap()
            );
        }

        assert!(
            copy.play_clip(
                alternative.to_str().unwrap(),
                &SourceInputOptions::default(),
                0.0,
                2.0
            )
            .unwrap()
        );
        copy.finish().unwrap();

        let manifest = fs::read_to_string(&playlist).unwrap();
        if !manifest.contains("#EXT-X-ENDLIST") {
            fs::write(&playlist, format!("{manifest}\n#EXT-X-ENDLIST\n")).unwrap();
        }

        let pcm = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&playlist)
            .args(["-map", "0:a", "-f", "s16le", "-"])
            .output()
            .unwrap();
        assert!(
            pcm.status.success(),
            "{}",
            String::from_utf8_lossy(&pcm.stderr)
        );
        assert!(
            pcm.stdout
                .as_chunks::<2>()
                .0
                .iter()
                .any(|&sample| { i16::from_le_bytes(sample).unsigned_abs() > 500 }),
            "expected the tone from the selected second track"
        );
    }
}

#[test]
fn hls_transcode_fallback_preserves_hevc_and_opus() {
    check_non_avc_fallback(
        "libx265",
        &[
            "-preset",
            "ultrafast",
            "-x265-params",
            "pools=1:frame-threads=1:log-level=error",
        ],
    );
}

#[test]
fn hls_transcode_fallback_preserves_av1_and_opus() {
    check_non_avc_fallback("libsvtav1", &["-preset", "10"]);
    check_non_avc_fallback("libaom-av1", &["-cpu-used", "8", "-lag-in-frames", "0"]);
}

fn check_non_avc_fallback(encoder: &str, video_options: &[&str]) {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/short_audio.mp4");
    let Ok(result) = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
    else {
        return;
    };
    let encoders = String::from_utf8_lossy(&result.stdout);
    if !encoders.contains(encoder) || !encoders.contains("libopus") {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let encoded = directory.path().join("baseline.mp4");
    let result = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(source)
        .args(["-t", "3", "-vf", "scale=160:90", "-c:v", encoder])
        .args(video_options)
        .args(["-c:a", "libopus", "-ac", "1"])
        .arg(&encoded)
        .output()
        .unwrap();

    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    check_copy_transcode_fallback(&encoded);
}

fn check_copy_transcode_fallback(source: &Path) {
    let alternative = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/with_audio.mp4");
    let directory = tempfile::tempdir().unwrap();
    let playlist = directory.path().join("copy.m3u8");
    let target = CopyTarget::Hls {
        path: playlist.to_string_lossy().into_owned(),
        segment_seconds: 2,
        list_size: 6,
    };
    let config = OutputConfig::new(160, 90, 25, 48_000)
        .with_muxer_options([("hls_segment_type".into(), "fmp4".into())].into());
    let control = PlaybackControl::default();
    let mut copy = StreamCopy::new(vec![(1, target, config)], control).unwrap();
    let options = SourceInputOptions::default();

    copy.paced = false;
    copy.enable_transcode_fallback().unwrap();

    for path in [source, &alternative, source] {
        assert!(
            copy.play_clip(path.to_str().unwrap(), &options, 0.0, 2.0)
                .unwrap()
        );
    }

    assert!(copy.timeline.abs_diff(6_000_000) <= 10);
    copy.finish().unwrap();

    let manifest = fs::read_to_string(&playlist).unwrap();

    assert_eq!(manifest.matches("#EXT-X-DISCONTINUITY\n").count(), 2);
    assert_eq!(manifest.matches("#EXT-X-MAP:").count(), 3);

    let input = format::input(&source).unwrap();
    let expected: Vec<_> = input
        .streams()
        .map(|stream| stream.parameters().id())
        .collect();
    for line in manifest.lines() {
        let Some(uri) = line
            .strip_prefix("#EXT-X-MAP:URI=\"")
            .and_then(|line| line.strip_suffix('"'))
        else {
            continue;
        };
        let init = format::input(&directory.path().join(uri)).unwrap();
        let actual: Vec<_> = init
            .streams()
            .map(|stream| stream.parameters().id())
            .collect();
        assert_eq!(actual, expected);
    }
}

#[test]
fn hls_source_ladder_is_copied_with_aligned_cuts() {
    check_hls_source_ladder(false, "fmp4", "fmp4", false);
}

#[test]
fn hls_source_ladder_keeps_one_shared_audio_rendition() {
    check_hls_source_ladder(true, "fmp4", "fmp4", false);
}

#[test]
fn transport_hls_source_ladder_is_copied_with_aligned_cuts() {
    check_hls_source_ladder(false, "mpegts", "mpegts", false);
}

#[test]
fn transport_hls_source_ladder_keeps_one_shared_audio_rendition() {
    check_hls_source_ladder(true, "mpegts", "mpegts", false);
}

#[test]
fn transport_hls_source_ladder_can_publish_fmp4() {
    check_hls_source_ladder(true, "mpegts", "fmp4", false);
}

#[test]
fn configured_fmp4_ladder_starts_with_a_regular_clip() {
    check_hls_source_ladder(false, "fmp4", "fmp4", true);
}

#[test]
fn configured_single_hls_profile_transcodes_without_source_variants() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/short_audio.mp4");
    let directory = tempfile::tempdir().unwrap();
    let playlist = directory.path().join("primary.m3u8");
    let target = CopyTarget::Hls {
        path: playlist.to_string_lossy().into_owned(),
        segment_seconds: 2,
        list_size: 6,
    };
    let config = OutputConfig::new(160, 96, 25, 48_000)
        .with_muxer_options([("hls_segment_type".into(), "fmp4".into())].into());
    let mut copy = StreamCopy::new(vec![(1, target, config)], PlaybackControl::default()).unwrap();
    let variant = "primary:160x96:400k:128k".parse().unwrap();

    copy.paced = false;
    copy.enable_transcode_fallback().unwrap();
    copy.configure_hls_copy_ladder(vec![variant]).unwrap();

    assert!(
        copy.play_clip(
            source.to_str().unwrap(),
            &SourceInputOptions::default(),
            0.0,
            4.0
        )
        .unwrap()
    );
    copy.finish().unwrap();

    let manifest = fs::read_to_string(playlist).unwrap();

    assert_eq!(manifest.matches("#EXTINF:").count(), 2);
}

#[test]
fn configured_single_hls_profile_copies_matching_mp4() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.mp4");
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x96:rate=25",
            "-f",
            "lavfi",
            "-i",
            "sine=sample_rate=48000",
            "-t",
            "5",
            "-c:v",
            "libx264",
            "-g",
            "50",
            "-bf",
            "0",
            "-c:a",
            "aac",
            "-ac",
            "2",
        ])
        .arg(&source)
        .status()
        .unwrap();

    assert!(status.success());

    let target = CopyTarget::Hls {
        path: directory
            .path()
            .join("primary.m3u8")
            .to_string_lossy()
            .into_owned(),
        segment_seconds: 2,
        list_size: 6,
    };
    let config = OutputConfig::new(160, 96, 25, 48_000)
        .with_muxer_options([("hls_segment_type".into(), "fmp4".into())].into());
    let mut copy = StreamCopy::new(vec![(1, target, config)], PlaybackControl::default()).unwrap();
    let variant = "primary:160x96:400k:128k".parse().unwrap();

    copy.paced = false;
    copy.enable_transcode_fallback().unwrap();
    copy.configure_hls_copy_ladder(vec![variant]).unwrap();

    assert!(
        copy.play_clip(
            source.to_str().unwrap(),
            &SourceInputOptions::default(),
            0.0,
            4.039
        )
        .unwrap()
    );
    assert!(!copy.ladder_transcoded);
    assert_eq!(copy.timeline, 4_000_000);

    // A shortened slot puts the next file's two-second GOPs off the
    // program grid. The next clip still fits without transcoding.
    for duration in [1.0, 4.0] {
        assert!(
            copy.play_clip(
                source.to_str().unwrap(),
                &SourceInputOptions::default(),
                0.0,
                duration,
            )
            .unwrap()
        );
        assert!(!copy.ladder_transcoded);
    }

    assert_eq!(copy.timeline, 9_000_000);
    copy.finish().unwrap();
}

#[test]
fn configured_ladder_converts_rendition_frame_rate_sample_rate_and_layout() {
    let input = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/short_audio.mp4");
    let options = SourceInputOptions::default();
    for container in ["fmp4", "mpegts"] {
        let directory = tempfile::tempdir().unwrap();
        let mut copy = fixed_test_output(directory.path());
        copy.paced = false;
        copy.destinations[0]
            .config
            .muxer_options
            .insert("hls_segment_type".into(), container.into());
        let variants = [
            "primary:160x96:400k:128k",
            "low:80x48:200k:64k:15:44100:mono",
            "surround:80x48:200k:256k:20:32000:5.1",
        ]
        .map(|spec| spec.parse::<crate::HlsVariant>().unwrap());

        copy.configure_hls_copy_ladder(variants.to_vec()).unwrap();
        assert!(
            copy.play_clip(input.to_str().unwrap(), &options, 0.0, 4.0)
                .unwrap()
        );
        assert_eq!(copy.timeline, 4_000_000);
        copy.finish().unwrap();

        for (name, fps, rate, channels) in [
            ("primary", 25, 48000, 2),
            ("low", 15, 44100, 1),
            ("surround", 20, 32000, 6),
        ] {
            let playlist = directory.path().join(format!("{name}.m3u8"));
            let manifest = fs::read_to_string(&playlist).unwrap();
            assert_eq!(manifest.matches("#EXTINF:").count(), 2);

            fs::write(&playlist, format!("{manifest}\n#EXT-X-ENDLIST\n")).unwrap();
            let mut input = format::input(&playlist).unwrap();
            let video = input.streams().best(media::Type::Video).unwrap();
            let audio = input.streams().best(media::Type::Audio).unwrap();
            let audio_index = audio.index();
            let audio = audio.parameters();
            // SAFETY: the live audio parameter wrapper owns the reference.
            let audio = unsafe { &*audio.as_ptr() };
            assert_eq!(
                (audio.sample_rate, audio.ch_layout.nb_channels),
                (rate, channels)
            );

            let video_index = video.index();
            let mut keyframes = Vec::new();
            let mut first_audio_pts = i64::MAX;
            let mut last_audio_end = i64::MIN;
            let mut count = 0;
            for (stream, packet) in input.packets() {
                let pts = packet
                    .pts()
                    .unwrap()
                    .rescale(stream.time_base(), rescale::TIME_BASE);
                if stream.index() == video_index {
                    count += 1;
                    if packet.is_key() {
                        keyframes.push(pts);
                    }
                } else if stream.index() == audio_index {
                    let duration = packet
                        .duration()
                        .rescale(stream.time_base(), rescale::TIME_BASE);
                    first_audio_pts = first_audio_pts.min(pts);
                    last_audio_end = last_audio_end.max(pts + duration);
                }
            }

            assert_eq!(count, fps * 4);
            assert_eq!(keyframes.len(), 2);
            assert_eq!(keyframes[1] - keyframes[0], 2_000_000);
            assert!(first_audio_pts.abs_diff(keyframes[0]) <= 80_000);
            assert!(last_audio_end.abs_diff(keyframes[0] + 4_000_000) <= 100_000);
        }
    }
}

#[test]
fn configured_transport_ladder_starts_with_a_regular_clip_and_shared_audio() {
    check_hls_source_ladder(true, "mpegts", "mpegts", true);
}

#[test]
fn configured_fmp4_ladder_uses_the_selected_video_and_opus_encoders() {
    ffmpeg_next::init().unwrap();

    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/short_audio.mp4");
    if codec::encoder::find_by_name("libopus").is_none() {
        return;
    }

    for (encoder, options) in [
        (
            "libx265",
            BTreeMap::from([
                ("preset".into(), "ultrafast".into()),
                (
                    "x265-params".into(),
                    "pools=1:frame-threads=1:log-level=error".into(),
                ),
            ]),
        ),
        (
            "libsvtav1",
            BTreeMap::from([("preset".into(), "10".into())]),
        ),
        (
            "libaom-av1",
            BTreeMap::from([
                ("cpu-used".into(), "8".into()),
                ("lag-in-frames".into(), "0".into()),
            ]),
        ),
    ] {
        let Some(video) = codec::encoder::find_by_name(encoder) else {
            continue;
        };
        let directory = tempfile::tempdir().unwrap();
        let target = CopyTarget::Hls {
            path: directory
                .path()
                .join("high.m3u8")
                .to_string_lossy()
                .into_owned(),
            segment_seconds: 1,
            list_size: 6,
        };
        let config = OutputConfig::new(320, 180, 25, 48_000)
            .with_encoding(
                encoder.into(),
                options,
                "libopus".into(),
                Default::default(),
                96_000,
            )
            .with_muxer_options([("hls_shared_audio".into(), "1".into())].into());
        let mut copy =
            StreamCopy::new(vec![(1, target, config)], PlaybackControl::default()).unwrap();
        copy.paced = false;
        copy.enable_hls_source_variants().unwrap();
        copy.enable_transcode_fallback().unwrap();
        copy.configure_hls_copy_ladder(
            [("high", 320, 180), ("low", 160, 96)]
                .into_iter()
                .map(|(name, width, height)| crate::HlsVariant {
                    name: name.into(),
                    width,
                    height,
                    video_bitrate: 400_000,
                    audio_bitrate: 96_000,
                    format: Default::default(),
                })
                .collect(),
        )
        .unwrap();

        assert!(
            copy.play_clip(
                source.to_str().unwrap(),
                &SourceInputOptions::default(),
                0.0,
                2.0
            )
            .unwrap()
        );
        assert_eq!(copy.timeline, 2_000_000);
        copy.finish().unwrap();

        for (name, expected) in [
            ("high", video.id()),
            ("low", video.id()),
            (ff_hls::SHARED_AUDIO_NAME, codec::Id::OPUS),
        ] {
            let playlist =
                fs::read_to_string(directory.path().join(format!("{name}.m3u8"))).unwrap();
            let initialization = playlist
                .lines()
                .find_map(|line| {
                    line.strip_prefix("#EXT-X-MAP:URI=\"")
                        .and_then(|line| line.strip_suffix('"'))
                })
                .unwrap();
            let init = format::input(&directory.path().join(initialization)).unwrap();
            assert_eq!(init.nb_streams(), 1);
            assert_eq!(init.stream(0).unwrap().parameters().id(), expected);
            assert_copy_fragments_decode(directory.path(), &playlist);
        }
    }
}

#[test]
fn configured_ladder_transcodes_a_reordered_out_point_before_publishing() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/short_audio.mp4");
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("input");
    let output = directory.path().join("output");

    fs::create_dir(&input).unwrap();
    fs::create_dir(&output).unwrap();
    let Ok(result) = std::process::Command::new("ffmpeg")
        .current_dir(&input)
        .args(["-v", "error", "-i"])
        .arg(&source)
        .args([
            "-t",
            "4",
            "-c",
            "copy",
            "-f",
            "hls",
            "-hls_segment_type",
            "fmp4",
            "-var_stream_map",
            "v:0,a:0",
            "-master_pl_name",
            "master.m3u8",
            "v%v.m3u8",
        ])
        .output()
    else {
        return;
    };
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    let master = input.join("master.m3u8");
    fs::write(
        &master,
        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=928000\nv0.m3u8\n",
    )
    .unwrap();

    let mut copy = fixed_test_output(&output);
    copy.paced = false;
    assert!(
        copy.play_clip(
            master.to_str().unwrap(),
            &SourceInputOptions::default(),
            0.0,
            1.08
        )
        .unwrap()
    );
    assert!(copy.ladder_transcoded);
    assert_eq!(copy.timeline, 1_080_000);
    copy.finish().unwrap();

    let media = fs::read_to_string(output.join("primary.m3u8")).unwrap();
    assert_copy_fragments_decode(&output, &media);
}

#[test]
fn long_fixed_ladder_copies_beyond_the_packet_probe_budget() -> Result<()> {
    check_long_fixed_ladder(false)
}

#[test]
fn long_fixed_ladder_transcodes_when_a_long_gop_straddles_the_middle() -> Result<()> {
    check_long_fixed_ladder(true)
}

fn check_long_fixed_ladder(missing_middle_key: bool) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let keyframes = (0..68)
        .step_by(2)
        .filter(|&second| !missing_middle_key || second != 32)
        .map(|second| second.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let input = directory.path().join("input");
    let output = directory.path().join("output");

    fs::create_dir(&input)?;
    fs::create_dir(&output)?;

    for container in ["fmp4", "mpegts"] {
        let Ok(result) = std::process::Command::new("ffmpeg")
            .current_dir(&input)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=size=160x96:rate=25",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000:cl=stereo",
                "-t",
                "68",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-g",
                "200",
                "-force_key_frames",
                &keyframes,
                "-bf",
                "0",
                "-c:a",
                "aac",
                "-f",
                "hls",
                "-hls_time",
                "2",
                "-hls_list_size",
                "0",
                "-hls_segment_type",
                container,
                "video.m3u8",
            ])
            .output()
        else {
            return Ok(());
        };

        ensure!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let master = input.join("master.m3u8");
        let target = output.join(container);

        fs::create_dir(&target)?;
        fs::write(
            &master,
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=400000\nvideo.m3u8\n",
        )?;

        let mut copy = fixed_test_output(&target);
        if let CopyTarget::Hls { list_size, .. } = &mut copy.destinations[0].target {
            *list_size = 40;
        }

        copy.paced = false;
        copy.fixed_variants[0].width = 160;
        copy.fixed_variants[0].height = 96;
        copy.destinations[0]
            .config
            .muxer_options
            .insert("hls_segment_type".into(), container.into());

        assert!(copy.play_clip(
            master.to_str().unwrap(),
            &SourceInputOptions::default(),
            0.0,
            66.0
        )?);
        assert_eq!(copy.ladder_transcoded, missing_middle_key, "{container}");
        assert_eq!(copy.timeline, 66_000_000);

        if missing_middle_key {
            copy.finish()?;

            // The interval from 30 to 34 seconds must survive the fallback.
            let manifest = fs::read_to_string(target.join("primary.m3u8"))?;
            let duration = manifest
                .lines()
                .filter_map(|line| line.strip_prefix("#EXTINF:"))
                .map(|value| value.trim_end_matches(',').parse::<f64>().unwrap())
                .sum::<f64>();

            assert!((duration - 66.0).abs() <= 0.04, "{container}: {manifest}");
            assert!(!manifest.contains("#EXT-X-DISCONTINUITY\n"), "{manifest}");
            continue;
        }

        // A short cut beyond the initial 4096 packets must stay in copy mode.
        assert!(copy.play_clip(
            master.to_str().unwrap(),
            &SourceInputOptions::default(),
            62.0,
            2.0
        )?);
        assert!(!copy.ladder_transcoded, "short cut in {container}");
        assert_eq!(copy.timeline, 68_000_000);
        copy.finish()?;
    }

    Ok(())
}

#[test]
fn configured_ladder_transcodes_long_gops_and_accepts_subtitles_in_the_master() {
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("input");
    let output = directory.path().join("output");

    fs::create_dir(&input).unwrap();
    fs::create_dir(&output).unwrap();
    let Ok(result) = std::process::Command::new("ffmpeg")
        .current_dir(&input)
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=size=160x96:rate=25",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=48000:cl=stereo",
            "-t",
            "14",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "300",
            "-c:a",
            "aac",
            "-f",
            "hls",
            "-hls_time",
            "12",
            "-hls_segment_type",
            "fmp4",
            "video.m3u8",
        ])
        .output()
    else {
        return;
    };
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    let master = input.join("master.m3u8");
    fs::write(&master, concat!(
        "#EXTM3U\n",
        "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"English\",URI=\"subtitles.m3u8\"\n",
        "#EXT-X-STREAM-INF:BANDWIDTH=400000,SUBTITLES=\"subs\"\nvideo.m3u8\n",
    )).unwrap();
    fs::write(
        input.join("subtitles.m3u8"),
        "#EXTM3U\n#EXT-X-TARGETDURATION:14\n#EXTINF:14,\nsubs.vtt\n#EXT-X-ENDLIST\n",
    )
    .unwrap();
    fs::write(
        input.join("subs.vtt"),
        "WEBVTT\n\n00:00:00.000 --> 00:00:02.000\nExample\n",
    )
    .unwrap();

    let mut copy = fixed_test_output(&output);
    copy.fixed_variants[0].width = 160;
    copy.fixed_variants[0].height = 96;
    copy.paced = false;

    assert!(
        copy.play_clip(
            master.to_str().unwrap(),
            &SourceInputOptions::default(),
            0.0,
            14.0
        )
        .unwrap()
    );
    assert!(copy.ladder_transcoded);
    assert_eq!(copy.timeline, 14_000_000);
    copy.finish().unwrap();

    let media = fs::read_to_string(output.join("primary.m3u8")).unwrap();
    assert!(media.matches("#EXTINF:").count() > 1);
    assert_copy_fragments_decode(&output, &media);
}

#[test]
fn configured_ladder_plays_rollover_filler() {
    let directory = tempfile::tempdir().unwrap();
    let mut copy = fixed_test_output(directory.path());
    let deadline = Instant::now() + Duration::from_secs(2);

    copy.set_filler(Some(fixture()));
    copy.pad_until(deadline).unwrap();

    assert!(Instant::now() >= deadline);
    assert!(copy.timeline >= 1_000_000);
    assert!(copy.ladder_transcoded);
    assert!(
        copy.play_clip(&fixture(), &SourceInputOptions::default(), 0.0, 0.4)
            .unwrap()
    );
    copy.finish().unwrap();

    let media = fs::read_to_string(directory.path().join("primary.m3u8")).unwrap();
    assert!(media.matches("#EXTINF:").count() >= 2);
}

#[test]
fn navigation_interrupts_a_stalled_http_master_without_stopping_the_ladder() -> Result<()> {
    use std::{io::Read, net::TcpListener, sync::mpsc};

    let directory = tempfile::tempdir()?;
    let mut copy = fixed_test_output(directory.path());
    let control = copy.control.clone();
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}/master.m3u8", listener.local_addr()?);
    let (release, wait) = mpsc::channel();

    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();

        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        socket.read_exact(&mut [0; 1]).unwrap();
        control.begin_navigation().unwrap().commit();
        wait.recv_timeout(Duration::from_secs(3)).unwrap();
    });
    let result = copy.play_clip(&url, &SourceInputOptions::default(), 0.0, 1.0);

    release.send(())?;
    server.join().unwrap();
    assert!(!result?);
    assert!(!copy.control.copy_io_interrupted());
    assert_eq!(copy.timeline, 0);
    assert!(!copy.opened);
    assert!(
        copy.play_clip("missing.m3u8", &SourceInputOptions::default(), 0.0, 1.0)
            .is_err()
    );

    Ok(())
}

#[test]
fn local_media_playlist_cannot_be_its_own_ladder_output() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let playlist = directory.path().join("primary.m3u8");
    let text = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\nclip.ts\n#EXT-X-ENDLIST\n";

    fs::write(&playlist, text)?;

    for fixed in [false, true] {
        let mut copy = fixed_test_output(directory.path());

        if !fixed {
            copy.fixed_variants.clear();
            copy.fallback_enabled = false;
        }

        let error = copy
            .play_clip(
                playlist.to_str().unwrap(),
                &SourceInputOptions::default(),
                0.0,
                2.0,
            )
            .unwrap_err();

        assert!(error.to_string().contains("separate directories"));
        assert!(!copy.opened);
        assert_eq!(fs::read_to_string(&playlist)?, text);
    }

    Ok(())
}

#[test]
fn fixed_ladder_rejects_ambiguous_embedded_audio_before_opening_the_video() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let output = directory.path().join("output");
    let playlist = directory.path().join("master.m3u8");
    let mut copy = fixed_test_output(&output);

    fs::create_dir(&output)?;
    fs::write(
        &playlist,
        concat!(
            "#EXTM3U\n",
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"main\",NAME=\"Deutsch\"\n",
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"main\",NAME=\"English\"\n",
            "#EXT-X-STREAM-INF:BANDWIDTH=400000,AUDIO=\"main\"\nvideo.m3u8\n"
        ),
    )?;
    copy.select_audio_track(2)?;

    let error = copy
        .play_clip(
            playlist.to_str().unwrap(),
            &SourceInputOptions::default(),
            0.0,
            2.0,
        )
        .unwrap_err();

    assert!(error.to_string().contains("ambiguous HLS audio group"));
    assert!(!copy.opened);

    Ok(())
}

#[test]
fn http_master_uses_redirected_base_and_selects_alternate_audio() -> Result<()> {
    use std::{
        io::{BufRead, BufReader, Write},
        net::{TcpListener, TcpStream},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };

    let directory = tempfile::tempdir()?;
    let media = directory.path().join("media");
    let output = directory.path().join("output");
    fs::create_dir(&media)?;
    fs::create_dir(&output)?;

    if !write_alternate_audio_master(&media, "fmp4")? {
        return Ok(());
    }

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let stopped = Arc::new(AtomicBool::new(false));
    let stop_server = Arc::clone(&stopped);
    let server = thread::spawn(move || -> std::io::Result<()> {
        for socket in listener.incoming() {
            if stop_server.load(Ordering::Acquire) {
                break;
            }

            let mut socket = BufReader::new(socket?);
            socket
                .get_mut()
                .set_read_timeout(Some(Duration::from_secs(2)))?;
            let mut line = String::new();
            socket.read_line(&mut line)?;
            let Some(path) = line.split_whitespace().nth(1).map(str::to_owned) else {
                continue;
            };

            loop {
                line.clear();
                if socket.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
            }

            let socket = socket.get_mut();
            if let Some(name) = path.strip_prefix("/media/") {
                if let Ok(data) = fs::read(media.join(name)) {
                    let _ = write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        data.len()
                    )
                    .and_then(|()| socket.write_all(&data));
                } else {
                    let _ = socket.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
            } else if path == "/archive/master.m3u8" {
                let manifest = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=400000\n../media/v2.m3u8\n";

                let _ = write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{manifest}",
                    manifest.len()
                );
            } else if matches!(path.as_str(), "/single.m3u8" | "/multiple.m3u8") {
                let _ = write!(
                    socket,
                    "HTTP/1.1 302 Found\r\nLocation: /media{path}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            } else {
                let _ = socket.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        }

        Ok(())
    });

    let played = (|| -> Result<()> {
        let mut overlapping = fixed_test_output(&output);
        overlapping.destinations[0].target = CopyTarget::Hls {
            path: format!("http://{address}/media/v2.m3u8"),
            segment_seconds: 2,
            list_size: 6,
        };
        let error = overlapping
            .play_clip(
                &format!("http://{address}/archive/master.m3u8"),
                &SourceInputOptions::default(),
                0.0,
                2.0,
            )
            .unwrap_err();

        assert!(error.to_string().contains("source master and renditions"));
        assert!(overlapping.destinations[0].worker.is_none());

        for (ordinal, name) in [(1, "single"), (2, "multiple")] {
            let path = output.join(name);
            fs::create_dir(&path)?;
            let mut copy = fixed_test_output(&path);
            copy.destinations[0]
                .config
                .muxer_options
                .insert("hls_shared_audio".into(), "1".into());
            copy.fixed_variants[0].width = 160;
            copy.fixed_variants[0].height = 96;
            copy.fixed_variants.push(crate::HlsVariant {
                name: "low".into(),
                width: 80,
                height: 48,
                video_bitrate: 300_000,
                audio_bitrate: 128_000,
                format: Default::default(),
            });
            copy.paced = false;
            copy.select_audio_track(ordinal)?;

            let master = format!("http://{address}/{name}.m3u8");
            ensure!(
                copy.play_clip(&master, &SourceInputOptions::default(), 0.0, 2.0)?,
                "remote clip interrupted"
            );
            ensure!(
                copy.ladder_transcoded == (ordinal == 2),
                "unexpected remote playback path for {name}"
            );
            copy.finish()?;

            for name in ["primary.m3u8", "low.m3u8"] {
                let manifest = fs::read_to_string(path.join(name))?;
                ensure!(
                    manifest.contains("#EXTINF:"),
                    "remote variant produced no media"
                );

                assert_copy_fragments_decode(&path, &manifest);
            }

            if ordinal == 2 {
                let audio = path.join(format!("{}.m3u8", ff_hls::SHARED_AUDIO_NAME));
                ensure!(
                    audio_playlist_has_tone(&audio)?,
                    "expected the selected alternate audio tone"
                );
            }
        }

        Ok(())
    })();

    stopped.store(true, Ordering::Release);
    let _ = TcpStream::connect(address);
    server.join().unwrap()?;
    played
}

fn write_alternate_audio_master(media: &Path, container: &str) -> Result<bool> {
    let Ok(result) = std::process::Command::new("ffmpeg")
        .current_dir(media)
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=size=160x96:rate=25",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=48000:cl=stereo",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=1000:sample_rate=48000",
            "-t",
            "4",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "2:a",
            "-map",
            "0:v",
            "-filter:v:1",
            "scale=80:48",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "50",
            "-c:a",
            "aac",
            "-ac",
            "2",
            "-f",
            "hls",
            "-hls_time",
            "2",
            "-hls_segment_type",
            container,
            "-var_stream_map",
            "a:0,agroup:main a:1,agroup:main v:0,agroup:main v:1,agroup:main",
            "v%v.m3u8",
        ])
        .output()
    else {
        return Ok(false);
    };
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    let audio =
        "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"main\",NAME=\"Silent\",URI=\"v0.m3u8\"\n";
    let variants = concat!(
        "#EXT-X-STREAM-INF:BANDWIDTH=400000,AUDIO=\"main\"\nv2.m3u8\n",
        "#EXT-X-STREAM-INF:BANDWIDTH=200000,AUDIO=\"main\"\nv3.m3u8\n",
    );
    fs::write(media.join("single.m3u8"), format!("{audio}{variants}"))?;
    let second_audio = "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"main\",NAME=\"Tone\",LANGUAGE=\"de\",DEFAULT=YES,AUTOSELECT=YES,URI=\"v1.m3u8\"\n";
    fs::write(
        media.join("audio-group.m3u8"),
        format!("{audio}{second_audio}{variants}"),
    )?;
    let captioned_variants =
        variants.replace("AUDIO=\"main\"", "AUDIO=\"main\",CLOSED-CAPTIONS=\"cc\"");

    fs::write(
        media.join("multiple.m3u8"),
        format!(
            "{audio}{second_audio}\
             #EXT-X-MEDIA:TYPE=CLOSED-CAPTIONS,GROUP-ID=\"cc\",NAME=\"English\",INSTREAM-ID=\"CC1\"\n{captioned_variants}"
        ),
    )?;

    Ok(true)
}

#[test]
fn copies_multiple_hls_audio_renditions_with_the_correct_program_and_labels() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let output = directory.path();
    for container in ["fmp4", "mpegts"] {
        let source = directory.path().join(format!("source-{container}"));
        fs::create_dir(&source)?;
        if !write_alternate_audio_master(&source, container)? {
            return Ok(());
        }
        let path = output.join(container);
        fs::create_dir(&path)?;
        let target = CopyTarget::Hls {
            path: path.join("copy.m3u8").to_string_lossy().into_owned(),
            segment_seconds: 2,
            list_size: 6,
        };
        let config = OutputConfig::new(160, 96, 25, 48000)
            .with_muxer_options([("hls_segment_type".into(), container.into())].into());
        let mut copy = StreamCopy::new(vec![(1, target, config)], PlaybackControl::default())?;
        copy.paced = false;
        copy.enable_hls_source_variants()?;
        let master = source.join("audio-group.m3u8");
        for _ in 0..2 {
            assert!(copy.play_clip(
                master.to_str().unwrap(),
                &SourceInputOptions::default(),
                0.0,
                2.0
            )?);
        }
        copy.finish()?;

        let master = fs::read_to_string(path.join("master.m3u8"))?;
        assert!(master.contains("NAME=\"Silent\",DEFAULT=NO"));
        assert!(master.contains("NAME=\"Tone\",DEFAULT=YES,AUTOSELECT=YES"));
        assert!(master.contains("LANGUAGE=\"de\""));
        assert_eq!(master.matches("#EXT-X-MEDIA:TYPE=AUDIO").count(), 2);

        for (file, has_tone) in [("audio.m3u8", false), ("audio_2.m3u8", true)] {
            let playlist = path.join(file);
            let manifest = fs::read_to_string(&playlist)?;
            assert_eq!(manifest.matches("#EXTINF:").count(), 2);
            assert_eq!(manifest.matches("#EXT-X-DISCONTINUITY\n").count(), 1);
            assert_eq!(audio_playlist_has_tone(&playlist)?, has_tone);
        }
    }

    Ok(())
}

#[test]
fn fixed_copy_ladder_keeps_additional_audio_through_fallback_and_a_missing_track() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let source = directory.path().join("source");
    fs::create_dir(&source)?;
    if !write_alternate_audio_master(&source, "fmp4")? {
        return Ok(());
    }

    let video_only = source.join("v2.m3u8");
    let master = source.join("audio-group.m3u8");
    let regular = source.join("embedded-audio.mp4");
    let muxed = std::process::Command::new("ffmpeg")
        .current_dir(&source)
        .args([
            "-v", "error", "-i", "v2.m3u8", "-i", "v0.m3u8", "-i", "v1.m3u8", "-map", "0:v",
            "-map", "1:a", "-map", "2:a", "-c", "copy",
        ])
        .arg(&regular)
        .status()?;
    assert!(muxed.success());

    for container in ["fmp4", "mpegts"] {
        let output = directory.path().join(container);
        fs::create_dir(&output)?;
        let mut copy = fixed_test_output(&output);
        copy.paced = false;
        copy.destinations[0]
            .config
            .muxer_options
            .insert("hls_segment_type".into(), container.into());
        copy.destinations[0]
            .config
            .muxer_options
            .insert("hls_shared_audio".into(), "1".into());
        copy.configure_hls_copy_audio(vec![crate::HlsCopyAudioTrack {
            source_track: 2,
            title: "Test tone".into(),
            language: "de".into(),
        }])?;
        for (path, seek) in [(&regular, 1.0), (&video_only, 0.0), (&master, 0.0)] {
            assert!(copy.play_clip(
                path.to_str().unwrap(),
                &SourceInputOptions::default(),
                seek,
                2.0
            )?);
            assert!(copy.ladder_transcoded);
        }
        assert_eq!(copy.timeline, 6_000_000);
        copy.finish()?;

        let manifest = fs::read_to_string(output.join("master.m3u8"))?;
        assert!(manifest.contains("NAME=\"Test tone\",DEFAULT=NO"));
        assert!(manifest.contains("LANGUAGE=\"de\",URI=\"audio_2.m3u8\""));
        assert!(!audio_playlist_has_tone(&output.join("audio.m3u8"))?);

        let alternate = output.join("audio_2.m3u8");
        let manifest = fs::read_to_string(&alternate)?;
        assert_eq!(manifest.matches("#EXTINF:").count(), 3);
        assert_eq!(manifest.matches("#EXT-X-DISCONTINUITY\n").count(), 2);
        let samples = decode_audio_playlist(&alternate)?;
        for (second, expected_tone) in [(0, true), (2, false), (4, true)] {
            let start = second * 48_000 + 12_000;
            let end = start + 48_000;
            let contains_tone = samples[start * 2..end * 2]
                .as_chunks::<2>()
                .0
                .iter()
                .any(|&sample| i16::from_le_bytes(sample).unsigned_abs() > 500);
            assert_eq!(contains_tone, expected_tone);
        }
    }

    Ok(())
}

#[test]
fn fixed_ladder_repeats_embedded_and_separate_audio_with_the_video() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let source = directory.path().join("source");

    fs::create_dir(&source)?;

    if !write_alternate_audio_master(&source, "fmp4")? {
        return Ok(());
    }

    let embedded = source.join("embedded.mp4");
    let muxed = std::process::Command::new("ffmpeg")
        .current_dir(&source)
        .args([
            "-v",
            "error",
            "-i",
            "v2.m3u8",
            "-i",
            "v0.m3u8",
            "-i",
            "v1.m3u8",
            "-f",
            "lavfi",
            "-i",
            "color=white:size=80x48:rate=25:duration=4",
            "-map",
            "0:v",
            "-map",
            "3:v",
            "-map",
            "1:a",
            "-map",
            "2:a",
            "-c",
            "copy",
            "-c:v:1",
            "libx264",
            "-disposition:v:0",
            "0",
            "-disposition:v:1",
            "default",
        ])
        .arg(&embedded)
        .status()?;

    assert!(muxed.success());

    // Give both separate renditions a tone so padding either with silence fails.
    fs::copy(source.join("v1.m3u8"), source.join("v0.m3u8"))?;

    for path in [embedded, source.join("audio-group.m3u8")] {
        let output = directory.path().join(path.file_stem().unwrap());

        fs::create_dir(&output)?;

        let mut copy = fixed_test_output(&output);
        copy.paced = false;
        copy.fixed_variants[0].width = 160;
        copy.fixed_variants[0].height = 96;

        copy.destinations[0]
            .config
            .muxer_options
            .insert("hls_shared_audio".into(), "1".into());
        copy.configure_hls_copy_audio(vec![crate::HlsCopyAudioTrack {
            source_track: 2,
            title: "Test tone".into(),
            language: "de".into(),
        }])?;

        assert!(copy.play_clip(
            path.to_str().unwrap(),
            &SourceInputOptions::default(),
            0.0,
            8.0
        )?);
        assert!(copy.ladder_transcoded);
        copy.finish()?;

        if path.extension().unwrap() == "mp4" {
            // The default video is white, but copy mode uses the first (black) track.
            let frame = std::process::Command::new("ffmpeg")
                .args(["-v", "error", "-i"])
                .arg(output.join("primary.m3u8"))
                .args([
                    "-frames:v",
                    "1",
                    "-vf",
                    "scale=1:1",
                    "-pix_fmt",
                    "gray",
                    "-f",
                    "rawvideo",
                    "-",
                ])
                .output()?;

            assert!(frame.status.success() && matches!(frame.stdout.as_slice(), [0..=32]));
        } else {
            assert_repeated_tone(&output.join("audio.m3u8"))?;
        }

        assert_repeated_tone(&output.join("audio_2.m3u8"))?;
    }

    Ok(())
}

fn assert_repeated_tone(path: &Path) -> Result<()> {
    let samples = decode_audio_playlist(path)?;

    for second in [1, 6] {
        let start = second * 48_000 * 2;

        assert!(
            samples[start..start + 96_000]
                .as_chunks::<2>()
                .0
                .iter()
                .any(|&sample| i16::from_le_bytes(sample).unsigned_abs() > 500),
            "{path:?} lost audio at {second}s"
        );
    }

    Ok(())
}

#[test]
fn fixed_copy_ladder_can_copy_a_matching_audio_group_after_transcoding() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let source = directory.path().join("source");
    let output = directory.path().join("output");
    fs::create_dir(&source)?;
    fs::create_dir(&output)?;
    if !write_alternate_audio_master(&source, "fmp4")? {
        return Ok(());
    }

    let mut copy = fixed_test_output(&output);
    copy.paced = false;
    copy.destinations[0]
        .config
        .muxer_options
        .insert("hls_shared_audio".into(), "1".into());
    copy.configure_hls_copy_ladder(
        ["primary:160x96:400k", "low:80x48:300k"]
            .map(|spec| spec.parse::<crate::HlsVariant>().unwrap())
            .to_vec(),
    )?;
    copy.configure_hls_copy_audio(vec![crate::HlsCopyAudioTrack {
        source_track: 2,
        title: "Test tone".into(),
        language: "de".into(),
    }])?;
    assert!(copy.play_clip(
        source.join("v2.m3u8").to_str().unwrap(),
        &SourceInputOptions::default(),
        0.0,
        2.0
    )?);
    assert!(copy.ladder_transcoded);
    assert!(copy.play_clip(
        source.join("audio-group.m3u8").to_str().unwrap(),
        &SourceInputOptions::default(),
        0.0,
        2.0
    )?);
    assert!(!copy.ladder_transcoded);
    assert_eq!(copy.timeline, 4_000_000);
    copy.finish()?;

    let manifest = fs::read_to_string(output.join("master.m3u8"))?;
    assert!(manifest.contains("NAME=\"Test tone\",DEFAULT=NO"));
    assert_eq!(manifest.matches("#EXT-X-STREAM-INF").count(), 2);
    assert!(audio_playlist_has_tone(&output.join("audio_2.m3u8"))?);

    Ok(())
}

fn decode_audio_playlist(playlist: &Path) -> Result<Vec<u8>> {
    let manifest = fs::read_to_string(playlist)?;
    if !manifest.contains("#EXT-X-ENDLIST") {
        fs::write(playlist, format!("{manifest}\n#EXT-X-ENDLIST\n"))?;
    }

    let pcm = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-xerror", "-i"])
        .arg(playlist)
        .args(["-ac", "1", "-ar", "48000", "-f", "s16le", "-"])
        .output()?;
    ensure!(
        pcm.status.success(),
        "{}",
        String::from_utf8_lossy(&pcm.stderr)
    );
    ensure!(!pcm.stdout.is_empty(), "audio playlist decoded no samples");

    Ok(pcm.stdout)
}

fn audio_playlist_has_tone(playlist: &Path) -> Result<bool> {
    Ok(decode_audio_playlist(playlist)?
        .as_chunks::<2>()
        .0
        .iter()
        .any(|&sample| i16::from_le_bytes(sample).unsigned_abs() > 500))
}

fn fixed_test_output(directory: &Path) -> StreamCopy {
    let target = CopyTarget::Hls {
        path: directory
            .join("primary.m3u8")
            .to_string_lossy()
            .into_owned(),
        segment_seconds: 2,
        list_size: 6,
    };
    let config = OutputConfig::new(1280, 720, 25, 48_000)
        .with_encoding(
            "libx264".into(),
            [("preset".into(), "ultrafast".into())].into(),
            "aac".into(),
            Default::default(),
            128_000,
        )
        .with_muxer_options([("hls_segment_type".into(), "fmp4".into())].into());
    let mut copy = StreamCopy::new(vec![(1, target, config)], PlaybackControl::default()).unwrap();

    copy.enable_hls_source_variants().unwrap();
    copy.enable_transcode_fallback().unwrap();
    copy.configure_hls_copy_ladder(vec![crate::HlsVariant {
        name: "primary".into(),
        width: 1280,
        height: 720,
        video_bitrate: 800_000,
        audio_bitrate: 128_000,
        format: Default::default(),
    }])
    .unwrap();

    copy
}

fn check_hls_source_ladder(
    shared_audio: bool,
    container: &str,
    output_container: &str,
    fixed: bool,
) {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/short_audio.mp4");
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("input");
    let output = directory.path().join("output");

    fs::create_dir(&input).unwrap();
    fs::create_dir(&output).unwrap();

    let mut ffmpeg = std::process::Command::new("ffmpeg");
    ffmpeg
        .current_dir(&input)
        .args(["-v", "error", "-i"])
        .arg(&source);
    ffmpeg.args(["-t", "6", "-map", "0:v", "-map", "0:a", "-map", "0:v"]);
    if !shared_audio {
        ffmpeg.args(["-map", "0:a"]);
    }
    ffmpeg.args([
        "-c:a",
        "aac",
        "-c:v",
        "libx264",
        "-threads:v",
        "1",
        "-preset",
        "ultrafast",
        "-g",
        "50",
        "-sc_threshold",
        "0",
    ]);
    if fixed {
        ffmpeg.args(["-filter:v:1", "scale=160:90"]);
    }
    let stream_map = if shared_audio {
        "a:0,agroup:main v:0,agroup:main v:1,agroup:main"
    } else {
        "v:0,a:0 v:1,a:1"
    };

    let Ok(result) = ffmpeg
        .args([
            "-f",
            "hls",
            "-hls_segment_type",
            container,
            "-hls_time",
            "2",
            "-var_stream_map",
            stream_map,
            "-master_pl_name",
            "master.m3u8",
            "v%v.m3u8",
        ])
        .output()
    else {
        return;
    };

    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    let master = input.join("master.m3u8");
    // Use fixed bitrate declarations rather than FFmpeg's derived values.
    let text = if shared_audio {
        concat!(
            "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"main\",NAME=\"Main, original\",LANGUAGE=\"en\",URI=\"v0.m3u8\"\n",
            "#EXT-X-STREAM-INF:BANDWIDTH=928000,AUDIO=\"main\"\nv1.m3u8\n",
            "#EXT-X-STREAM-INF:BANDWIDTH=528000,AUDIO=\"main\"\nv2.m3u8\n",
        )
    } else {
        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=928000\nv0.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=528000\nv1.m3u8\n"
    };

    fs::write(&master, text).unwrap();

    let target = CopyTarget::Hls {
        path: output.join("copy.m3u8").to_string_lossy().into_owned(),
        segment_seconds: 2,
        list_size: 6,
    };
    let mut config = OutputConfig::new(160, 90, 25, 48_000)
        .with_muxer_options([("hls_segment_type".into(), output_container.into())].into());
    if fixed {
        config.video_codec = "libx264".into();
        config.video_options = [("preset".into(), "ultrafast".into())].into();
        config.audio_codec = "aac".into();
        if shared_audio {
            config
                .muxer_options
                .insert("hls_shared_audio".into(), "1".into());
        }
    }
    let mut copy = StreamCopy::new(vec![(1, target, config)], PlaybackControl::default()).unwrap();

    copy.paced = false;
    copy.enable_hls_source_variants().unwrap();

    if fixed {
        copy.enable_transcode_fallback().unwrap();
        copy.configure_hls_copy_ladder(vec![
            crate::HlsVariant {
                name: "primary".into(),
                width: 1280,
                height: 720,
                video_bitrate: 800_000,
                audio_bitrate: 128_000,
                format: Default::default(),
            },
            crate::HlsVariant {
                name: "low".into(),
                width: 160,
                height: 90,
                video_bitrate: 400_000,
                audio_bitrate: 128_000,
                format: Default::default(),
            },
        ])
        .unwrap();
        assert!(
            copy.play_clip(
                source.to_str().unwrap(),
                &SourceInputOptions::default(),
                0.0,
                2.0
            )
            .unwrap()
        );
        assert!(copy.ladder_transcoded);
    }
    let other_master = input.join("other.m3u8");
    if fixed {
        // Source names are independent of the configured output ladder.
        let alternate = if shared_audio { "v2.m3u8" } else { "v1.m3u8" };
        fs::copy(input.join(alternate), input.join("low.v2.m3u8")).unwrap();
        let mut manifest = text
            .replace(alternate, "low.v2.m3u8")
            .replace("BANDWIDTH=528000", "BANDWIDTH=1500000");
        if !shared_audio {
            manifest = manifest
                .replacen(
                    "#EXTM3U\n",
                    "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"main\",NAME=\"Embedded\"\n",
                    1,
                )
                .replace("\nv0.m3u8", ",AUDIO=\"main\"\nv0.m3u8")
                .replace("\nlow.v2.m3u8", ",AUDIO=\"main\"\nlow.v2.m3u8");
        }

        fs::write(&other_master, manifest).unwrap();
    }

    assert!(
        copy.play_clip(
            master.to_str().unwrap(),
            &SourceInputOptions::default(),
            0.0,
            if fixed { 6.0 } else { 2.0 }
        )
        .unwrap()
    );
    assert!(!copy.ladder_transcoded, "matching master should be copied");

    if fixed {
        assert!(
            copy.play_clip(
                other_master.to_str().unwrap(),
                &SourceInputOptions::default(),
                0.0,
                2.0
            )
            .unwrap()
        );
        assert!(
            copy.ladder_transcoded,
            "a different source profile needs transcoding"
        );
        assert!(
            copy.play_clip(
                master.to_str().unwrap(),
                &SourceInputOptions::default(),
                0.2,
                2.0
            )
            .unwrap()
        );
        assert!(
            copy.ladder_transcoded,
            "an in-point between keyframes needs transcoding"
        );
    } else {
        let error = copy
            .play_clip(
                master.to_str().unwrap(),
                &SourceInputOptions::default(),
                0.2,
                2.0,
            )
            .unwrap_err();
        assert!(error.to_string().contains("in-point"));
        assert_eq!(copy.timeline, 2_000_000);
        assert!(
            copy.play_clip(
                master.to_str().unwrap(),
                &SourceInputOptions::default(),
                2.0,
                2.0
            )
            .unwrap()
        );
    }

    assert!(
        copy.timeline
            .abs_diff(if fixed { 12_000_000 } else { 4_000_000 })
            <= 10
    );
    copy.finish().unwrap();

    let manifest = fs::read_to_string(output.join("master.m3u8")).unwrap();

    let mut names = if fixed {
        assert!(manifest.contains("RESOLUTION=1280x720") && manifest.contains("RESOLUTION=160x90"));
        assert_eq!(manifest.matches("#EXT-X-STREAM-INF:").count(), 2);
        vec!["primary.m3u8".to_owned(), "low.m3u8".to_owned()]
    } else if shared_audio {
        assert!(manifest.contains("NAME=\"Main, original\""));
        assert!(manifest.contains("LANGUAGE=\"en\""));
        assert!(manifest.contains("AUDIO=\"program-audio\""));
        vec!["copy_v1.m3u8".to_owned(), "copy_v2.m3u8".to_owned()]
    } else {
        vec!["copy_v0.m3u8".to_owned(), "copy_v1.m3u8".to_owned()]
    };
    let minimum_bandwidths = if fixed {
        [1_113_600, 633_600]
    } else {
        [928_000, 528_000]
    };
    let variants: Vec<_> = manifest
        .lines()
        .collect::<Vec<_>>()
        .windows(2)
        .filter_map(|lines| {
            let attributes = lines[0].strip_prefix("#EXT-X-STREAM-INF:BANDWIDTH=")?;
            let bandwidth = attributes.split(',').next()?.parse::<u64>().unwrap();

            Some((lines[1], bandwidth))
        })
        .collect();

    assert_eq!(variants.len(), names.len(), "{manifest}");

    for (name, minimum) in names.iter().zip(minimum_bandwidths) {
        let (_, bandwidth) = variants.iter().find(|(uri, _)| *uri == name).unwrap();

        assert!(
            *bandwidth >= minimum,
            "{name}: {bandwidth} < {minimum}\n{manifest}"
        );
    }

    if shared_audio {
        names.push(format!("{}.m3u8", ff_hls::SHARED_AUDIO_NAME));
    }

    for (index, name) in names.into_iter().enumerate() {
        assert!(manifest.contains(&name));
        let media = fs::read_to_string(output.join(&name)).unwrap();
        assert_eq!(media.matches("#EXTINF:").count(), if fixed { 6 } else { 2 });
        assert_eq!(
            media.matches("#EXT-X-DISCONTINUITY\n").count(),
            if fixed { 3 } else { 1 }
        );
        if fixed && output_container == "fmp4" {
            assert_copy_fragments_decode(&output, &media);
        }
        if fixed {
            // Treat the finished live window as VOD so the HLS demuxer reads
            // every segment, including the first discontinuity.
            let playback = output.join(format!("playback-{name}"));
            let vod = if media.contains("#EXT-X-ENDLIST") {
                media.clone()
            } else {
                format!("{media}\n#EXT-X-ENDLIST\n")
            };
            fs::write(&playback, vod).unwrap();
            let decoded = std::process::Command::new("ffmpeg")
                .args(["-v", "error", "-xerror", "-i"])
                .arg(&playback)
                .args(["-f", "null", "-"])
                .output()
                .unwrap();
            assert!(
                decoded.status.success(),
                "{name}: {}",
                String::from_utf8_lossy(&decoded.stderr)
            );
        }
        if fixed && index == 1 {
            let resource = if output_container == "fmp4" {
                media
                    .lines()
                    .filter_map(|line| {
                        line.strip_prefix("#EXT-X-MAP:URI=\"")
                            .and_then(|line| line.strip_suffix('"'))
                    })
                    .nth(1)
            } else {
                media.lines().filter(|line| line.ends_with(".ts")).nth(1)
            }
            .expect("transcoded second variant resource");
            let input = format::input(&output.join(resource)).unwrap();
            let video = input.streams().best(media::Type::Video).unwrap();
            let parameters = video.parameters();

            // SAFETY: the initialized codec parameters are owned by the demuxer.
            let (width, height) = unsafe {
                let raw = &*parameters.as_ptr();
                (raw.width, raw.height)
            };

            assert_eq!((width, height), (160, 90));
        }
    }
}
