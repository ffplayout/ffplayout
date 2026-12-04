use std::time::{Duration, Instant};
#[cfg(feature = "ndi-output")]
use std::{env, process::Command};

#[cfg(feature = "ndi-output")]
use ffmpeg_next::Rational;
use ffmpeg_next::{
    ChannelLayout,
    format::{Pixel, Sample, sample::Type},
    frame,
};

#[cfg(feature = "ndi-output")]
use crate::ProgramAudioLayout;
use crate::{
    DeviceBackend, OutputConfig, OutputDestination, OutputTarget, output::parallel::ParallelOutput,
};

#[cfg(feature = "ndi-output")]
#[test]
#[ignore = "requires NDI 6 and VIRTUAL_NDI pointing to the virtual-ndi binary"]
fn virtual_ndi_receives_program_audio_and_video() {
    check_virtual_ndi(Rational(25, 1), 1920, true);
}

#[cfg(feature = "ndi-output")]
#[test]
#[ignore = "requires NDI 6 and VIRTUAL_NDI pointing to the virtual-ndi binary"]
fn virtual_ndi_advertises_the_exact_fractional_rate() {
    check_virtual_ndi(Rational(24_000, 1001), 2002, false);
}

#[cfg(feature = "ndi-output")]
fn check_virtual_ndi(rate: Rational, samples_per_frame: i64, expect_test_signal: bool) {
    ffmpeg_next::init().unwrap();

    let probe = env::var_os("VIRTUAL_NDI").expect("set VIRTUAL_NDI to the virtual-ndi executable");
    let name = format!("ffplayout test {} {}", std::process::id(), rate.numerator());
    let mut program = OutputConfig::with_frame_rate(320, 180, rate, 48_000)
        .with_program_audio_layout(ProgramAudioLayout::Surround51);
    let mut output = program.clone();
    output.width = 1920;
    output.height = 1080;
    program.destinations.push(OutputDestination {
        id: 1,
        config: output,
        target: OutputTarget::Device {
            backend: DeviceBackend::Ndi,
            identifier: name.clone(),
        },
    });
    let directory = tempfile::tempdir().unwrap();
    let playlist = directory.path().join("stream.m3u8");

    program.destinations.push(OutputDestination {
        id: 2,
        config: program.clone(),
        target: OutputTarget::Hls {
            playlist: playlist.to_string_lossy().into_owned(),
            variants: Vec::new(),
            subtitle: None,
            segment_seconds: 1,
            list_size: 6,
        },
    });

    let playout = ParallelOutput::start(&program, true).unwrap();
    let receiver = std::thread::spawn(move || {
        let mut command = Command::new(probe);
        command.args([
            "probe",
            "--source",
            &name,
            "--timeout",
            "4",
            "--duration",
            "3",
        ]);

        if expect_test_signal {
            command.arg("--expect-test-signal");
        }

        command.output().unwrap()
    });
    let mut video = frame::Video::new(Pixel::YUV420P, 320, 180);
    let mut audio = frame::Audio::new(
        Sample::F32(Type::Planar),
        samples_per_frame as usize,
        ChannelLayout::_5POINT1_BACK,
    );
    audio.set_rate(48_000);
    for plane in 0..video.planes() {
        video
            .data_mut(plane)
            .fill(if plane == 0 { 96 } else { 128 });
    }
    for plane in 0..audio.planes() {
        audio.plane_mut::<f32>(plane).fill(0.1);
    }

    let deadline = Instant::now() + Duration::from_secs(12);
    let mut index = 0;
    while !receiver.is_finished() && Instant::now() < deadline {
        video.set_pts(Some(index));
        audio.set_pts(Some(index * samples_per_frame));

        playout
            .encode_video(&video)
            .unwrap_or_else(|error| panic!("{error:#}: {:?}", program.output_status.snapshot()));
        playout.encode_audio(&audio).unwrap();
        index += 1;
    }

    let result = receiver.join().unwrap();
    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);

    assert!(result.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains(&format!("{}/{} fps", rate.numerator(), rate.denominator())),
        "{stdout}"
    );
    assert!(
        std::fs::read_to_string(playlist)
            .unwrap()
            .contains("#EXTINF:")
    );
    println!("{stdout}");
}

#[cfg(feature = "decklink-output")]
#[test]
#[ignore = "requires FFPLAYOUT_DECKLINK_TEST_DEVICE and a DeckLink runtime"]
fn decklink_worker_runs_with_program_clock() {
    ffmpeg_next::init().unwrap();

    let id = std::env::var("FFPLAYOUT_DECKLINK_TEST_DEVICE").unwrap();

    let mut program = OutputConfig::new(1920, 1080, 25, 48_000);
    program.destinations.push(OutputDestination {
        id: 1,
        config: program.clone(),
        target: OutputTarget::Device {
            backend: DeviceBackend::DeckLink,
            identifier: id,
        },
    });
    let output = ParallelOutput::start(&program, false).unwrap();
    let mut video = frame::Video::new(Pixel::YUV420P, 1920, 1080);
    let mut audio = frame::Audio::new(Sample::F32(Type::Planar), 1920, ChannelLayout::STEREO);

    audio.set_rate(48_000);
    for plane in 0..video.planes() {
        video
            .data_mut(plane)
            .fill(if plane == 0 { 180 } else { 128 });
    }

    for channel in 0..audio.planes() {
        audio.plane_mut::<f32>(channel).fill(0.25);
    }

    let start = Instant::now();

    for index in 0..25 {
        video.set_pts(Some(400 + index));
        audio.set_pts(Some((400 + index) * 1920));

        output.encode_video(&video).unwrap();
        output.encode_audio(&audio).unwrap();
        std::thread::sleep(
            (start + Duration::from_millis((index as u64 + 1) * 40))
                .saturating_duration_since(Instant::now()),
        );
    }

    assert_eq!(program.output_status.snapshot()[&1].phase, "running");
    output.finish().unwrap();
}
