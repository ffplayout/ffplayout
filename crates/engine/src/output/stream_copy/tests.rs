use std::{fs, path::Path};

use super::*;

fn fixture() -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_sorted/DarkGray_00-00-10.mp4")
        .to_string_lossy()
        .into_owned()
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

    let result = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&source)
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "5",
            "-bf",
            "0",
            "-c:a",
            "copy",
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
        9.0,
    );
    let last_end = copy.last_end;
    copy.finish().unwrap();
    assert!(played.unwrap());
    assert!(last_end >= 8_900_000);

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
