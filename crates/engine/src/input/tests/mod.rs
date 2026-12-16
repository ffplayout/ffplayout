use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{
        Arc, LazyLock, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::Result;
use ffmpeg_next::{Rational, frame};
use log::{Level, LevelFilter, Log, Metadata, Record};

use super::diagnostics::LiveInputDiagnostics;
use super::live::{
    ListenerSlot, LiveEvent, LiveFrameSender, LiveOverrideOutput, LiveReceiver,
    live_channel_capacity, relay_live_listeners,
};
use super::playback::resume_pts;
use super::timestamps::{LateAudioRecovery, LiveTimestampTracker};
use crate::{
    LiveIngestControl, LiveInputBackend, LiveListenerConfig, LiveListenerPhase, OutputConfig,
    audio_mixer::{LiveLoudnessConfig, LiveLoudnessControl, LiveLoudnessProcessor},
    output::FrameOutput,
};

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod memory;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod rtmp_recovery;

#[derive(Default)]
struct CountingOutput {
    video_frames: usize,
    audio_frames: usize,
    audio_pts: Vec<i64>,
    last_audio: Option<(i64, usize, f32)>,
    reset_after_skip: bool,
    skip_target: Option<(i64, i64)>,
    virtual_audio_padding: bool,
    padded_audio_samples: i64,
    interrupt: Option<(crate::PlaybackControl, bool)>,
}

impl FrameOutput for CountingOutput {
    fn audio_frame_size(&self) -> usize {
        1024
    }

    fn encode_video(&mut self, _frame: &frame::Video) -> Result<()> {
        self.video_frames += 1;

        if let Some((control, restart)) = self.interrupt.take() {
            if restart {
                control.restart_playout();
            } else {
                control.skip_current();
            }
        }

        Ok(())
    }

    fn encode_audio(&mut self, frame: &frame::Audio) -> Result<()> {
        self.audio_frames += 1;
        self.audio_pts.push(frame.pts().unwrap_or(0));

        if frame.samples() > 0 {
            self.last_audio = Some((
                frame.pts().unwrap_or(0),
                frame.samples(),
                frame.plane::<f32>(0)[0],
            ));
        }

        Ok(())
    }

    fn reset_after_skip(&mut self, video_pts: i64, audio_pts: i64) -> Result<bool> {
        self.skip_target = Some((video_pts, audio_pts));

        Ok(self.reset_after_skip)
    }

    fn pad_audio(&mut self, samples: i64) -> Result<bool> {
        if self.virtual_audio_padding {
            self.padded_audio_samples += samples;

            Ok(true)
        } else {
            Ok(false)
        }
    }
}

fn test_live_receiver(rx: mpsc::Receiver<LiveEvent>) -> LiveReceiver {
    LiveReceiver {
        relay_worker: None,
        last_video_texts: Default::default(),
        texts: Default::default(),
        selection_control: None,
        selection_revision: None,
        rx,
        pending_event: None,
        delay: super::delay::LiveDelay::new(Duration::ZERO, 25, 48_000),
        live_session: None,
        abort: Arc::new(AtomicBool::new(false)),
        channel_id: 0,
        fps: Rational(25, 1),
        sample_rate: 48_000,
        audio_layout: Default::default(),
        loudness_control: LiveLoudnessControl::new(false, LiveLoudnessConfig::default()),
        active: false,
        connecting: false,
        session_id: 0,
        session_output_start_seconds: None,
        session_source_start_seconds: None,
        video_timestamps: LiveTimestampTracker::default(),
        audio_timestamps: LiveTimestampTracker::default(),
        audio_recovery: LateAudioRecovery::default(),
        audio_output_offset_pts: 0,
        pending_audio: VecDeque::new(),
        pending_audio_samples: 0,
        last_media_at: None,
        last_audio_at: None,
        last_video_frame: None,
        last_video_output_pts: None,
        last_audio_output_end_pts: None,
        file_resume_at_seconds: None,
        file_resume_shift_seconds: None,
        returned_to_file: false,
        video_pts: 0,
        audio_pts: 0,
        source_has_audio: false,
        listener_id: 0,
        idle_timeout: super::live::LiveIdleTimeout::default(),
        listener_idle_timeouts: HashMap::new(),
        loudness: LiveLoudnessProcessor::new(48_000, LiveLoudnessConfig::default()).ok(),
        benchmark: Arc::new(Mutex::new(None)),
    }
}

fn listener_config(id: i32, priority: i32) -> crate::LiveListenerConfig {
    crate::LiveListenerConfig {
        id,
        priority,
        idle_timeout: crate::LiveIdleTimeout::default(),
        backend: crate::LiveInputBackend::Rtmp,
        url: format!("rtmp://127.0.0.1:{}/live/test", 19000 + id),
        options: BTreeMap::new(),
        demuxer_options: BTreeMap::new(),
    }
}

#[test]
fn live_listener_updates_preserve_active_source_and_invalidate_only_when_removed() {
    let control = crate::LiveIngestControl::default();
    let mut slots = Vec::new();
    let mut senders = Vec::new();
    for id in [1, 2] {
        let (tx, rx) = mpsc::channel();
        senders.push(tx);
        let config = listener_config(id, 0);
        control.started(id, 10, Duration::from_secs(5), false);
        control.video(id, 10, Duration::from_secs(5));
        slots.push(ListenerSlot {
            config: Some(config),
            receiver: test_live_receiver(rx),
            session: Some((10, false, id)),
            closed: false,
            pending_audio: VecDeque::new(),
            pending_audio_samples: 0,
        });
    }
    control.forwarding(Some((1, 10)));
    let runtime = super::live::LiveRelayRuntime {
        config: crate::OutputConfig::new(64, 64, 25, 48_000),
        benchmark: Arc::new(Mutex::new(None)),
    };
    let mut selected = Some((0, 10, 99));
    let mut pending = VecDeque::from([LiveEvent::Video(
        99,
        frame::Video::empty(),
        Default::default(),
    )]);
    super::live::update_listener_slots(
        &mut slots,
        vec![listener_config(1, 0), listener_config(2, 100)],
        &runtime,
        &control,
        &mut selected,
        &mut pending,
    );
    assert_eq!(
        selected,
        Some((1, 10, 99)),
        "priority changes must retain the current source"
    );
    assert_eq!(control.revision(), 0);
    assert_eq!(pending.len(), 1);
    assert!(!slots[1].receiver.abort.load(Ordering::Relaxed));
    let standby_abort = slots[0].receiver.abort.clone();
    let active_abort = slots[1].receiver.abort.clone();
    super::live::update_listener_slots(
        &mut slots,
        vec![listener_config(1, 0)],
        &runtime,
        &control,
        &mut selected,
        &mut pending,
    );
    assert!(standby_abort.load(Ordering::Relaxed));
    assert!(!active_abort.load(Ordering::Relaxed));
    assert_eq!(selected, Some((0, 10, 99)));
    assert_eq!(control.revision(), 0);
    super::live::update_listener_slots(
        &mut slots,
        vec![],
        &runtime,
        &control,
        &mut selected,
        &mut pending,
    );
    assert!(active_abort.load(Ordering::Relaxed));
    assert!(selected.is_none());
    assert!(control.snapshot().is_empty());
    assert_eq!(control.revision(), 1);
    assert!(matches!(pending.pop_front(), Some(LiveEvent::Ended(99))));
    assert!(
        pending.is_empty(),
        "buffered frames from the removed source must be discarded"
    );
}

#[test]
fn live_listener_transport_comparison_includes_protocol_and_demuxer_options() {
    let original = listener_config(1, 0);
    let mut updated = original.clone();
    updated.priority = 100;
    assert!(super::live::same_listener_transport(&original, &updated));
    updated.options.insert("tcp_nodelay".into(), "1".into());
    assert!(!super::live::same_listener_transport(&original, &updated));
    updated = original.clone();
    updated
        .demuxer_options
        .insert("format".into(), "live_flv".into());
    assert!(!super::live::same_listener_transport(&original, &updated));
    updated = original.clone();
    updated.url.push_str("-new");
    assert!(!super::live::same_listener_transport(&original, &updated));
    updated = original.clone();
    updated.backend = crate::LiveInputBackend::Srt;
    assert!(!super::live::same_listener_transport(&original, &updated));
}

#[test]
fn live_listener_can_be_added_reconfigured_removed_and_readded_while_running() {
    use std::{
        net::TcpListener,
        process::{Child, Command, Stdio},
    };
    struct Publisher(Child);
    impl Drop for Publisher {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    drop(socket);
    let mut input = listener_config(71, 0);
    input.url = format!("rtmp://127.0.0.1:{port}/live/test");
    input.demuxer_options = BTreeMap::from([
        ("analyzeduration".into(), "100000".into()),
        ("probesize".into(), "32768".into()),
    ]);
    let control = crate::LiveIngestControl::default();
    control.set_automatic(input.id, false);
    let receiver = super::live::spawn_controlled_live_listeners(
        vec![],
        crate::OutputConfig::new(64, 64, 25, 48_000),
        control.clone(),
    );
    let mut old_token = None;
    for round in 0..3 {
        control.update_listeners(vec![input.clone()]);
        // The empty relay sleeps until its configuration is updated.
        thread::sleep(Duration::from_millis(if round == 1 { 1300 } else { 200 }));
        let publisher = Publisher(
            Command::new("ffmpeg")
                .args([
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-re",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=64x64:rate=25",
                    "-t",
                    "12",
                    "-c:v",
                    "flv1",
                    "-f",
                    "flv",
                    &input.url,
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(8);
        let token = loop {
            if let Some(status) = control.snapshot().into_iter().find(|status| status.ready) {
                break status.session;
            }
            assert!(
                Instant::now() < deadline,
                "dynamically added listener never became ready"
            );
            thread::sleep(Duration::from_millis(10));
        };
        assert_ne!(old_token.as_ref(), Some(&token));
        control.select(input.id, &token, true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if matches!(
                receiver.rx.recv_timeout(Duration::from_millis(100)),
                Ok(LiveEvent::Video(..))
            ) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "selected source produced no video"
            );
        }
        if round == 0 {
            input
                .demuxer_options
                .insert("format".into(), "live_flv".into());
            control.update_listeners(vec![input.clone()]);
        } else {
            control.update_listeners(vec![]);
        }
        let deadline = Instant::now() + Duration::from_secs(4);
        while !control.snapshot().is_empty() {
            assert!(
                Instant::now() < deadline,
                "removed publisher still appears ready"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !receiver.selection_current(),
            "removal must invalidate buffered frames"
        );
        drop(publisher);
        if round != 0 {
            loop {
                if let Ok(socket) = TcpListener::bind(("127.0.0.1", port)) {
                    drop(socket);
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "removed listener did not release its port"
                );
                thread::sleep(Duration::from_millis(10));
            }
        }
        old_token = Some(token);
        // Discard the removed session's output before the next attachment.
        while receiver.rx.try_recv().is_ok() {}
    }
    drop(receiver);
}

fn wait_for_ready(control: &crate::LiveIngestControl, id: i32, previous: Option<&str>) -> String {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(input) = control.snapshot().into_iter().find(|input| {
            input.id == id && input.ready && previous.is_none_or(|token| input.session != token)
        }) {
            return input.session;
        }
        assert!(
            Instant::now() < deadline,
            "listener {id} did not become ready"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn manual_relay_drains_standby_and_switches_sources_without_reconnecting() {
    let control = crate::LiveIngestControl::default();
    control.configure_automatic([(1, false), (2, false)]);
    let (first_tx, first_rx) = mpsc::channel();
    let (second_tx, second_rx) = mpsc::channel();
    let (output_tx, output_rx) = mpsc::sync_channel(8);
    let abort = Arc::new(AtomicBool::new(false));
    let slots = [first_rx, second_rx]
        .into_iter()
        .map(|rx| ListenerSlot {
            config: None,
            receiver: test_live_receiver(rx),
            session: None,
            closed: false,
            pending_audio: VecDeque::new(),
            pending_audio_samples: 0,
        })
        .collect();
    let worker_control = control.clone();
    let worker_abort = abort.clone();
    let worker = thread::spawn(move || {
        relay_live_listeners(slots, output_tx, worker_abort, 1, worker_control, None);
    });
    for (id, tx) in [(1, &first_tx), (2, &second_tx)] {
        tx.send(LiveEvent::Started {
            session_id: 10,
            has_audio: false,
            listener_id: id,
        })
        .unwrap();
        tx.send(LiveEvent::Video(
            10,
            frame::Video::empty(),
            Default::default(),
        ))
        .unwrap();
    }
    let first = wait_for_ready(&control, 1, None);
    let second = wait_for_ready(&control, 2, None);
    assert!(
        output_rx.try_recv().is_err(),
        "ready inputs must not go on air automatically"
    );
    control.select(1, &first, true).unwrap();
    let mut fresh = frame::Video::empty();
    fresh.set_pts(Some(100));
    first_tx
        .send(LiveEvent::Video(10, fresh, Default::default()))
        .unwrap();
    assert!(matches!(
        output_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        LiveEvent::Selection(1)
    ));
    assert!(matches!(
        output_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        LiveEvent::Started { listener_id: 1, .. }
    ));
    assert!(
        matches!(output_rx.recv_timeout(Duration::from_secs(1)).unwrap(), LiveEvent::Video(_, frame, _) if frame.pts() == Some(100))
    );
    // Two quick clicks may return to the same source before the relay wakes.
    // Its old output generation must still be replaced, never left frozen.
    control.select(1, &first, false).unwrap();
    control.select(1, &first, true).unwrap();
    assert!(matches!(
        output_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        LiveEvent::Ended(_)
    ));
    first_tx
        .send(LiveEvent::Video(
            10,
            frame::Video::empty(),
            Default::default(),
        ))
        .unwrap();
    assert!(matches!(
        output_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        LiveEvent::Selection(3)
    ));
    assert!(matches!(
        output_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        LiveEvent::Started { listener_id: 1, .. }
    ));
    assert!(matches!(
        output_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        LiveEvent::Video(..)
    ));
    control.select(2, &second, true).unwrap();
    assert!(matches!(
        output_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        LiveEvent::Ended(_)
    ));
    second_tx
        .send(LiveEvent::Video(
            10,
            frame::Video::empty(),
            Default::default(),
        ))
        .unwrap();
    assert!(matches!(
        output_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        LiveEvent::Selection(4)
    ));
    assert!(matches!(
        output_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        LiveEvent::Started { listener_id: 2, .. }
    ));
    assert!(matches!(
        output_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        LiveEvent::Video(..)
    ));
    control.select(2, &second, false).unwrap();
    assert!(matches!(
        output_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        LiveEvent::Ended(_)
    ));
    second_tx
        .send(LiveEvent::Video(
            10,
            frame::Video::empty(),
            Default::default(),
        ))
        .unwrap();
    assert!(output_rx.recv_timeout(Duration::from_millis(30)).is_err());
    second_tx.send(LiveEvent::Ended(10)).unwrap();
    second_tx
        .send(LiveEvent::Started {
            session_id: 11,
            has_audio: false,
            listener_id: 2,
        })
        .unwrap();
    second_tx
        .send(LiveEvent::Video(
            11,
            frame::Video::empty(),
            Default::default(),
        ))
        .unwrap();
    let reconnected = wait_for_ready(&control, 2, Some(&second));
    assert_ne!(second, reconnected);
    assert!(control.select(2, &second, true).is_err());
    assert!(output_rx.try_recv().is_err());
    abort.store(true, Ordering::Relaxed);
    worker.join().unwrap();
}

#[test]
fn manual_stop_invalidates_buffered_live_frames_before_they_reach_output() {
    let (tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    let playback = crate::PlaybackControl::default();
    let control = playback.live_ingest();
    control.configure_automatic([(1, false), (2, false)]);
    control.started(1, 10, Duration::from_secs(2), false);
    control.video(1, 10, Duration::from_secs(2));
    let session = control.snapshot()[0].session.clone();
    control.select(1, &session, true).unwrap();
    live.selection_control = Some(control.clone());
    live.selection_revision = Some(control.revision());
    tx.send(LiveEvent::Started {
        session_id: 1,
        has_audio: false,
        listener_id: 1,
    })
    .unwrap();
    tx.send(LiveEvent::Video(
        1,
        frame::Video::empty(),
        Default::default(),
    ))
    .unwrap();
    let mut output = CountingOutput::default();
    LiveOverrideOutput::new(&mut output, &mut live, &playback)
        .pump_live()
        .unwrap();
    assert!(playback.live_active());
    let frames = output.video_frames;
    control.select(1, &session, false).unwrap();
    tx.send(LiveEvent::Video(
        1,
        frame::Video::empty(),
        Default::default(),
    ))
    .unwrap();
    LiveOverrideOutput::new(&mut output, &mut live, &playback)
        .pump_live()
        .unwrap();
    assert!(!playback.live_active());
    assert!(live.returned_to_file);
    LiveOverrideOutput::new(&mut output, &mut live, &playback)
        .pump_live()
        .unwrap();
    assert_eq!(
        output.video_frames, frames,
        "old buffered frames must not be encoded after manual stop"
    );
}

#[test]
fn multiple_listeners_select_priority_without_preempting_active_session() {
    let (high_tx, high_rx) = mpsc::channel();
    let (low_tx, low_rx) = mpsc::channel();
    let (out_tx, out_rx) = mpsc::sync_channel(8);
    let abort = Arc::new(AtomicBool::new(false));

    for (listener_id, tx) in [&high_tx, &low_tx].into_iter().enumerate() {
        tx.send(LiveEvent::Started {
            session_id: 1,
            has_audio: false,
            listener_id: listener_id as i32 + 1,
        })
        .unwrap();
    }
    high_tx
        .send(LiveEvent::Audio(1, frame::Audio::empty()))
        .unwrap();
    for tx in [&high_tx, &low_tx] {
        tx.send(LiveEvent::Video(
            1,
            frame::Video::empty(),
            Default::default(),
        ))
        .unwrap();
    }

    let slots = [high_rx, low_rx]
        .into_iter()
        .map(|rx| ListenerSlot {
            config: None,
            receiver: test_live_receiver(rx),
            session: None,
            closed: false,
            pending_audio: VecDeque::new(),
            pending_audio_samples: 0,
        })
        .collect();
    let relay_abort = Arc::clone(&abort);
    let relay = thread::spawn(move || {
        relay_live_listeners(
            slots,
            out_tx,
            relay_abort,
            1,
            crate::LiveIngestControl::default(),
            None,
        );
    });

    assert!(matches!(
        out_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        LiveEvent::Started {
            session_id: 1,
            listener_id: 1,
            ..
        }
    ));
    assert!(matches!(
        out_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        LiveEvent::Video(1, _, _)
    ));
    assert!(matches!(
        out_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        LiveEvent::Audio(1, _)
    ));

    high_tx.send(LiveEvent::Ended(1)).unwrap();
    assert!(matches!(
        out_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        LiveEvent::Ended(1)
    ));
    low_tx
        .send(LiveEvent::Video(
            1,
            frame::Video::empty(),
            Default::default(),
        ))
        .unwrap();
    assert!(matches!(
        out_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        LiveEvent::Started {
            session_id: 2,
            listener_id: 2,
            ..
        }
    ));
    assert!(matches!(
        out_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        LiveEvent::Video(2, _, _)
    ));

    abort.store(true, Ordering::Relaxed);
    relay.join().unwrap();
}

#[test]
fn blocked_on_air_output_does_not_block_standby_listener() {
    let (high_tx, high_rx) = mpsc::channel();
    let (low_tx, low_rx) = mpsc::sync_channel(1);
    let (out_tx, out_rx) = mpsc::sync_channel(1);
    let abort = Arc::new(AtomicBool::new(false));
    out_tx.send(LiveEvent::Ended(999)).unwrap();
    high_tx
        .send(LiveEvent::Started {
            session_id: 1,
            has_audio: false,
            listener_id: 1,
        })
        .unwrap();
    high_tx
        .send(LiveEvent::Video(
            1,
            frame::Video::empty(),
            Default::default(),
        ))
        .unwrap();

    let slots = [test_live_receiver(high_rx), test_live_receiver(low_rx)]
        .into_iter()
        .map(|receiver| ListenerSlot {
            config: None,
            receiver,
            session: None,
            closed: false,
            pending_audio: VecDeque::new(),
            pending_audio_samples: 0,
        })
        .collect();
    let relay_abort = Arc::clone(&abort);
    let relay = thread::spawn(move || {
        relay_live_listeners(
            slots,
            out_tx,
            relay_abort,
            1,
            crate::LiveIngestControl::default(),
            None,
        );
    });
    let (done_tx, done_rx) = mpsc::channel();
    let standby = thread::spawn(move || {
        if low_tx
            .send(LiveEvent::Started {
                session_id: 1,
                has_audio: false,
                listener_id: 2,
            })
            .is_err()
        {
            return;
        }

        for _ in 0..20 {
            if low_tx
                .send(LiveEvent::Video(
                    1,
                    frame::Video::empty(),
                    Default::default(),
                ))
                .is_err()
            {
                return;
            }
        }

        let _ = done_tx.send(());
    });

    let drained = done_rx.recv_timeout(Duration::from_secs(1)).is_ok();
    let placeholder_received = matches!(
        out_rx.recv_timeout(Duration::from_secs(1)),
        Ok(LiveEvent::Ended(999))
    );
    let high_started = matches!(
        out_rx.recv_timeout(Duration::from_secs(1)),
        Ok(LiveEvent::Started { listener_id: 1, .. })
    );
    let high_video = matches!(
        out_rx.recv_timeout(Duration::from_secs(1)),
        Ok(LiveEvent::Video(1, _, _))
    );
    abort.store(true, Ordering::Relaxed);
    drop(out_rx);
    relay.join().unwrap();
    standby.join().unwrap();
    assert!(drained, "standby listener stalled behind on-air output");
    assert!(placeholder_received && high_started && high_video);
}

#[test]
#[ignore = "requires an FFmpeg CLI with libsrt and a local UDP socket"]
fn encrypted_srt_listener_accepts_and_releases_an_mpegts_publisher() {
    use std::{net::UdpSocket, process::Command};

    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    drop(socket);
    let url = format!("srt://127.0.0.1:{port}");
    let listener_options = BTreeMap::from([
        ("passphrase".to_string(), "secret-passphrase".to_string()),
        ("pbkeylen".to_string(), "16".to_string()),
    ]);
    let demuxer_options = BTreeMap::from([
        ("format".to_string(), "mpegts".to_string()),
        ("scan_all_pmts".to_string(), "1".to_string()),
        ("probesize".to_string(), "32768".to_string()),
    ]);
    let sender_url = format!("{url}?passphrase=secret-passphrase&pbkeylen=16");
    let control = LiveIngestControl::default();
    control.configure_automatic([(1, false)]);
    let listener = super::live::spawn_controlled_live_listeners(
        vec![LiveListenerConfig {
            id: 1,
            priority: 0,
            idle_timeout: Default::default(),
            backend: LiveInputBackend::Srt,
            url,
            options: listener_options,
            demuxer_options,
        }],
        OutputConfig::new(64, 64, 25, 48_000),
        control.clone(),
    );

    thread::sleep(Duration::from_millis(150));

    let mut sender = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-re",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=64x64:rate=25",
            "-t",
            "2",
            "-c:v",
            "mpeg2video",
            "-f",
            "mpegts",
            &sender_url,
        ])
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);

    while !control.snapshot().iter().any(|input| input.ready) {
        assert!(
            Instant::now() < deadline,
            "SRT publisher never became ready"
        );
        thread::sleep(Duration::from_millis(10));
    }

    let status = sender.wait().unwrap();
    assert!(status.success());

    let deadline = Instant::now() + Duration::from_secs(5);

    loop {
        let health = control.listener_health()[&1];

        if health.phase == LiveListenerPhase::Opening && control.snapshot().is_empty() {
            assert_eq!(health.last_error, None);
            break;
        }

        assert!(
            Instant::now() < deadline,
            "SRT listener did not reopen: {health:?}"
        );
        thread::sleep(Duration::from_millis(10));
    }

    drop(listener);
}

#[test]
#[ignore = "requires an FFmpeg CLI and a local TCP socket"]
fn rtmp_listener_can_force_live_flv_without_changing_the_default() {
    use std::{net::TcpListener, process::Command};

    for forced in [false, true] {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = socket.local_addr().unwrap().port();
        drop(socket);
        let url = format!("rtmp://127.0.0.1:{port}/live/test");
        let demuxer_options = if forced {
            BTreeMap::from([("format".to_string(), "live_flv".to_string())])
        } else {
            BTreeMap::new()
        };
        let abort = Arc::new(AtomicBool::new(false));
        let listener_abort = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let listener = thread::spawn({
            let url = url.clone();
            let abort = Arc::clone(&abort);
            let listener_abort = Arc::clone(&listener_abort);
            move || {
                let result = super::live::open_live_listener(
                    super::live::LiveInputBackend::Rtmp,
                    &url,
                    &BTreeMap::new(),
                    &demuxer_options,
                    abort,
                    listener_abort,
                );

                match result {
                    Ok(mut input) => {
                        tx.send(Ok(input.format().name().to_string())).unwrap();

                        for _ in input.packets() {}
                    }
                    Err(error) => tx.send(Err(error.to_string())).unwrap(),
                }
            }
        });
        thread::sleep(Duration::from_millis(150));

        let mut sender = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-re",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x64:rate=25",
                "-t",
                "2",
                "-c:v",
                "flv1",
                "-f",
                "flv",
                &url,
            ])
            .spawn()
            .unwrap();
        let actual_format = rx.recv_timeout(Duration::from_secs(3)).unwrap().unwrap();
        let status = sender.wait().unwrap();
        abort.store(true, Ordering::Relaxed);
        listener_abort.store(true, Ordering::Relaxed);
        assert!(status.success());
        assert_eq!(actual_format, if forced { "live_flv" } else { "flv" });
        listener.join().unwrap();
    }
}

#[test]
fn startup_ring_buffer_accepts_late_video_without_reconnect() {
    let (tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    live.session_id = 1;
    live.connecting = true;

    for n in 0..600 {
        let mut audio = frame::Audio::new(
            ffmpeg_next::format::Sample::F32(ffmpeg_next::format::sample::Type::Planar),
            1024,
            ffmpeg_next::ChannelLayout::STEREO,
        );
        audio.set_pts(Some(n * 1024));
        tx.send(LiveEvent::Audio(1, audio)).unwrap();
    }

    let mut output = CountingOutput::default();
    let control = crate::PlaybackControl::default();
    LiveOverrideOutput::new(&mut output, &mut live, &control)
        .pump_live()
        .unwrap();
    assert!(live.pending_audio_samples <= 480_000);
    assert!(live.pending_audio.len() <= super::live::MAX_PENDING_AUDIO_FRAMES);
    assert!(live.pending_audio.front().unwrap().pts().unwrap() > 0);
    assert!(!control.live_active());
    let mut video = frame::Video::empty();
    video.set_pts(Some(320));
    tx.send(LiveEvent::Video(1, video, Default::default()))
        .unwrap();
    LiveOverrideOutput::new(&mut output, &mut live, &control)
        .pump_live()
        .unwrap();
    assert!(control.live_active());
    assert!(live.pending_audio.is_empty());
}

#[test]
fn reader_limit_survives_listener_restarts_and_releases_slots() {
    let key = (Some(-101), "reader-limit-test".to_string());
    let first = super::live::LiveReaderPermit::try_acquire(&key).unwrap();
    let second = super::live::LiveReaderPermit::try_acquire(&key).unwrap();
    assert!(super::live::LiveReaderPermit::try_acquire(&key).is_none());
    assert!(super::live::LiveReaderPermit::try_acquire(&(Some(-102), key.1.clone())).is_some());
    let abort = Arc::new(AtomicBool::new(false));
    let worker_abort = abort.clone();
    let worker_key = key.clone();
    let worker =
        thread::spawn(move || super::live::LiveReaderPermit::acquire(worker_key, &worker_abort));
    abort.store(true, Ordering::Relaxed);
    assert!(worker.join().unwrap().is_none());
    drop(first);
    assert!(super::live::LiveReaderPermit::try_acquire(&key).is_some());
    drop(second);
    assert!(!super::live::LIVE_READERS.lock().unwrap().contains_key(&key));
}

#[test]
fn waiting_reader_recovers_when_a_slot_is_released() {
    let key = (Some(-103), "reader-recovery-test".to_string());
    let first = super::live::LiveReaderPermit::try_acquire(&key).unwrap();
    let second = super::live::LiveReaderPermit::try_acquire(&key).unwrap();
    let (tx, rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let permit = super::live::LiveReaderPermit::acquire(key, &AtomicBool::new(false));
        tx.send(permit).unwrap();
    });
    assert!(rx.recv_timeout(Duration::from_millis(30)).is_err());
    drop(first);
    let recovered = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(recovered.is_some());
    worker.join().unwrap();
    drop(recovered);
    drop(second);
}

fn audio_frame(pts: i64, samples: usize) -> frame::Audio {
    let mut frame = frame::Audio::new(
        ffmpeg_next::format::Sample::F32(ffmpeg_next::format::sample::Type::Planar),
        samples,
        ffmpeg_next::ChannelLayout::STEREO,
    );
    frame.set_rate(48_000);
    frame.set_pts(Some(pts));

    for channel in 0..2 {
        for (index, sample) in frame.plane_mut::<f32>(channel).iter_mut().enumerate() {
            *sample = index as f32;
        }
    }
    frame
}

#[test]
fn live_config_update_preserves_loudness_history_and_audio_timeline() {
    let (_tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    let config = LiveLoudnessConfig::default();
    live.loudness_control.update(true, config);
    let loudness_control = live.loudness_control.clone();
    let mut output = CountingOutput::default();
    let control = crate::PlaybackControl::default();
    let mut wrapper = LiveOverrideOutput::new(&mut output, &mut live, &control);
    wrapper.start_live_session(0.0);

    for (pts, samples) in [(0, 48_000 * 4), (48_000 * 4, 1_024)] {
        if pts > 0 {
            let before = loudness_control.metrics();
            assert!(before.short_term_lufs.is_some());
            assert!(before.rider_gain_db > 0.0);
            loudness_control.update(
                true,
                LiveLoudnessConfig {
                    target_lufs: -20.0,
                    ..config
                },
            );
            assert_eq!(loudness_control.metrics(), before);
        }

        let mut frame = audio_frame(pts, samples);

        for channel in 0..2 {
            for (index, sample) in frame.plane_mut::<f32>(channel).iter_mut().enumerate() {
                *sample = (std::f64::consts::TAU * 997.0 * (pts as usize + index) as f64 / 48_000.0)
                    .sin() as f32
                    * 0.01;
            }
        }

        wrapper.encode_live_audio_frame(frame).unwrap();
        assert_eq!(wrapper.live.audio_pts, pts + samples as i64);
        assert_eq!(wrapper.output.last_audio.unwrap().0, pts);
        assert!(loudness_control.metrics().short_term_lufs.is_some());
        assert!(loudness_control.metrics().rider_gain_db > 0.0);
    }

    assert_eq!(wrapper.output.audio_frames, 2);
    assert_eq!(wrapper.output.video_frames, 0);
}

#[test]
fn missing_audio_is_padded_and_late_audio_is_trimmed_without_shifting() {
    let (_tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    live.source_has_audio = true;
    let mut output = CountingOutput::default();
    let control = crate::PlaybackControl::default();
    let mut wrapper = LiveOverrideOutput::new(&mut output, &mut live, &control);
    wrapper.start_live_session(0.0);
    wrapper.live.active = true;
    wrapper.live.last_audio_at = Some(Instant::now());

    for pts in 0..25 {
        let mut frame = frame::Video::new(ffmpeg_next::format::Pixel::YUV420P, 16, 16);
        frame.set_pts(Some(pts));
        wrapper.encode_live_video_frame(frame).unwrap();
    }
    assert_eq!(
        wrapper.live.audio_pts, 0,
        "valid audio is not pre-emptively replaced"
    );
    wrapper.live.last_audio_at = Some(Instant::now() - Duration::from_secs(3));
    wrapper.pad_missing_live_audio().unwrap();
    assert_eq!(wrapper.live.audio_pts, 48_000);
    wrapper
        .encode_live_audio_frame(audio_frame(0, 1024))
        .unwrap();
    assert_eq!(wrapper.live.audio_pts, 48_000); // stale audio is discarded
    wrapper
        .encode_live_audio_frame(audio_frame(47_500, 1024))
        .unwrap();
    assert_eq!(wrapper.live.audio_pts, 48_524);
    assert_eq!(wrapper.output.last_audio, Some((48_000, 524, 500.0)));
    // A subsequent audio dropout is padded too, not just startup.
    for pts in 25..50 {
        let mut frame = frame::Video::new(ffmpeg_next::format::Pixel::YUV420P, 16, 16);
        frame.set_pts(Some(pts));
        wrapper.encode_live_video_frame(frame).unwrap();
    }
    assert_eq!(wrapper.live.audio_pts, 48_524);
    wrapper.live.last_audio_at = Some(Instant::now() - Duration::from_secs(3));
    wrapper.pad_missing_live_audio().unwrap();
    assert_eq!(wrapper.live.audio_pts, 96_000);
    wrapper
        .encode_live_audio_frame(audio_frame(96_000, 1024))
        .unwrap();
    assert_eq!(wrapper.output.last_audio, Some((96_000, 1024, 0.0)));
}

#[test]
fn live_audio_recovers_after_a_transient_forward_timestamp_jump() {
    assert_live_audio_recovers_after_timestamp_jump(258_096, 0);
}

#[test]
fn live_audio_recovers_after_a_transient_video_timestamp_jump() {
    assert_live_audio_recovers_after_timestamp_jump(0, 135);
}

#[test]
fn live_audio_continues_without_a_timestamp_jump() {
    assert_live_audio_recovers_after_timestamp_jump(0, 0);
}

#[test]
fn live_gap_padding_keeps_previous_text_until_the_new_frame_arrives() {
    use crate::graphics::text_adapter::TextOverlays;
    use ff_graphics::{animation::TextPreparation, ffmpeg::text::TextOverlay, style::TextStyle};
    #[derive(Default)]
    struct TextCapture {
        current: bool,
        visible: Vec<bool>,
    }
    impl FrameOutput for TextCapture {
        fn audio_frame_size(&self) -> usize {
            1024
        }
        fn encode_audio(&mut self, _: &frame::Audio) -> Result<()> {
            Ok(())
        }
        fn retains_text_overlays(&self) -> bool {
            true
        }
        fn apply_text_overlays(&mut self, _: &mut frame::Video, texts: TextOverlays) {
            self.current = texts.iter().any(Option::is_some);
        }
        fn encode_video(&mut self, _: &frame::Video) -> Result<()> {
            self.visible.push(self.current);
            Ok(())
        }
    }
    let (_tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    live.active = true;
    let overlay = TextOverlay::prepare(
        &TextStyle::default(),
        "M",
        TextPreparation {
            canvas_width: 64,
            canvas_height: 64,
            frames_per_second: 25.0,
            timing: Default::default(),
        },
    )
    .unwrap()
    .unwrap();
    live.texts = [overlay.snapshot(0, 0), None];
    let mut output = TextCapture::default();
    let control = crate::PlaybackControl::default();
    let mut wrapper = LiveOverrideOutput::new(&mut output, &mut live, &control);
    wrapper.start_live_session(0.0);
    let mut first = frame::Video::new(ffmpeg_next::format::Pixel::YUV420P, 64, 64);
    first.set_pts(Some(0));
    wrapper.encode_live_video_frame(first).unwrap();
    wrapper.live.texts = Default::default();
    let mut next = frame::Video::new(ffmpeg_next::format::Pixel::YUV420P, 64, 64);
    next.set_pts(Some(3));
    wrapper.encode_live_video_frame(next).unwrap();
    assert_eq!(wrapper.output.visible, [true, true, true, false]);
}

#[test]
fn startup_audio_before_the_first_video_is_discarded_without_retiming() {
    let (_tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    live.active = true;
    live.source_has_audio = true;
    let mut output = CountingOutput::default();
    let control = crate::PlaybackControl::default();
    let mut wrapper = LiveOverrideOutput::new(&mut output, &mut live, &control);
    wrapper.start_live_session(10.0);
    let mut video = frame::Video::new(ffmpeg_next::format::Pixel::YUV420P, 16, 16);
    video.set_pts(Some(250));
    wrapper.encode_live_video_frame(video).unwrap();

    for index in 0..250 {
        wrapper
            .encode_live_audio_frame(audio_frame(index * 1920, 1920))
            .unwrap();
    }

    assert_eq!(wrapper.output.audio_frames, 0);
    wrapper
        .encode_live_audio_frame(audio_frame(48_000 * 10, 1920))
        .unwrap();
    assert_eq!(wrapper.output.audio_frames, 1);
    assert_eq!(wrapper.output.last_audio.unwrap().0, 0);
}

#[test]
fn startup_audio_after_the_first_video_preserves_its_source_offset() {
    let (_tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    live.active = true;
    live.source_has_audio = true;
    let mut output = CountingOutput {
        virtual_audio_padding: true,
        ..CountingOutput::default()
    };
    let control = crate::PlaybackControl::default();
    let mut wrapper = LiveOverrideOutput::new(&mut output, &mut live, &control);
    wrapper.start_live_session(0.0);
    let mut video = frame::Video::new(ffmpeg_next::format::Pixel::YUV420P, 16, 16);
    video.set_pts(Some(0));
    wrapper.encode_live_video_frame(video).unwrap();

    // These frames may already be buffered when the first video is decoded.
    // The initial gap must not become a persistent clock correction.
    for index in 0..10 {
        let source_pts = 48_000 + index * 1024;
        wrapper
            .encode_live_audio_frame(audio_frame(source_pts, 1024))
            .unwrap();
        assert_eq!(wrapper.output.last_audio.unwrap().0, source_pts);
    }

    assert_eq!(wrapper.output.audio_frames, 10);
    assert_eq!(wrapper.output.padded_audio_samples, 48_000);
    assert_eq!(wrapper.live.session_source_start_seconds, Some(0.0));
}

#[test]
fn live_reception_pauses_resume_through_three_real_hls_encoders() {
    check_live_reception_hls(false);
}

#[test]
fn live_reception_keeps_native_six_second_segments_across_takeover_and_return() {
    check_live_reception_hls(true);
}

fn check_live_reception_hls(native: bool) {
    use crate::{
        HlsVariant, OutputConfig,
        output::{
            Output,
            parallel::{OutputDestination, OutputTarget},
        },
    };

    // This test covers recovery and complete HLS delivery, rather than overload.
    // Pace the encoder input, including frames generated to fill reception gaps:
    // otherwise a synthetic multi-second burst can overflow the bounded mux
    // queue when other CI tests compete for CPU or filesystem access.
    struct RealtimeOutput(Output);

    impl FrameOutput for RealtimeOutput {
        fn audio_frame_size(&self) -> usize {
            self.0.audio_frame_size()
        }

        fn encode_video(&mut self, frame: &frame::Video) -> Result<()> {
            self.0.encode_video(frame)?;
            thread::sleep(Duration::from_millis(40));

            Ok(())
        }

        fn try_encode_video(&mut self, frame: &frame::Video) -> Result<bool> {
            let accepted = self.0.try_encode_video(frame)?;

            if accepted {
                thread::sleep(Duration::from_millis(40));
            }

            Ok(accepted)
        }

        fn encode_audio(&mut self, frame: &frame::Audio) -> Result<()> {
            self.0.encode_audio(frame)
        }
    }

    ffmpeg_next::init().unwrap();
    let directory = std::env::temp_dir().join(format!(
        "live-hls-recovery-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    // Exercise three real encoders without requiring three broadcast-sized
    // renditions to keep up while the rest of the test suite shares the CPU.
    // Resolution and compression efficiency are not part of this regression.
    let mut config = OutputConfig::new(320, 180, 25, 48_000);
    config
        .video_options
        .insert("preset".into(), "ultrafast".into());
    config.video_options.insert("quality".into(), "23".into());
    if native {
        config
            .muxer_options
            .insert("ffplayout_packager".into(), "native".into());
    }

    config.destinations.push(OutputDestination {
        id: 5,
        config: config.clone(),
        target: OutputTarget::Hls {
            playlist: directory.join("master.m3u8").to_string_lossy().into_owned(),
            variants: [(320, 180), (256, 144), (160, 90)]
                .into_iter()
                .enumerate()
                .map(|(i, (width, height))| HlsVariant {
                    name: format!("v{i}"),
                    width,
                    height,
                    video_bitrate: 2_000_000,
                    audio_bitrate: 128_000,
                    format: Default::default(),
                })
                .collect(),
            subtitle: None,
            segment_seconds: if native { 6 } else { 1 },
            list_size: 30,
        },
    });
    let status = config.output_status.clone();
    let mut output = RealtimeOutput(Output::open_parallel(&config).unwrap());
    let (tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    live.active = !native;
    live.source_has_audio = true;
    let control = crate::PlaybackControl::default();
    let mut wrapper = LiveOverrideOutput::new(&mut output, &mut live, &control);
    let mut video = frame::Video::new(ffmpeg_next::format::Pixel::YUV420P, 320, 180);
    for plane in 0..video.planes() {
        video.data_mut(plane).fill(128);
    }
    let mut pts = 0;

    // Enter live between segment/keyframe boundaries on the existing encoder.
    if native {
        for _ in 0..37 {
            video.set_pts(Some(pts));
            wrapper.encode_video(&video).unwrap();
            wrapper
                .encode_audio(&audio_frame(pts * 1920, 1920))
                .unwrap();
            pts += 1;
        }
    }

    wrapper.live.active = true;
    wrapper.start_live_session(pts as f64 / 25.0);

    for (cycle, (pause_ms, gap)) in [(2200, true), (2200, false), (4000, true)]
        .into_iter()
        .enumerate()
    {
        for _ in 0..25 {
            let mut frame = crate::utils::ffmpeg::reference_video_frame(&video).unwrap();
            frame.set_pts(Some(pts));
            wrapper.encode_live_video_frame(frame).unwrap();
            wrapper
                .encode_live_audio_frame(audio_frame(pts * 1920, 1920))
                .unwrap();
            pts += 1;
        }
        // The same session resumes either with a real PTS gap or a burst of
        // buffered frames with continuous timestamps (as after SIGSTOP/CONT).
        thread::sleep(Duration::from_millis(pause_ms));
        let paused_frames = pause_ms as i64 * 25 / 1000;
        if gap {
            pts += paused_frames;
        }
        for _ in 0..if gap { 1 } else { paused_frames } {
            let mut frame = crate::utils::ffmpeg::reference_video_frame(&video).unwrap();
            frame.set_pts(Some(pts));
            wrapper.encode_live_video_frame(frame).unwrap();
            wrapper
                .encode_live_audio_frame(audio_frame(pts * 1920, 1920))
                .unwrap();
            pts += 1;
        }
        assert_ne!(
            status.snapshot()[&5].phase,
            "failed",
            "cycle {cycle}: {:?}",
            status.snapshot()
        );
    }
    // Resume file playback on the existing output, without reopening encoders.
    wrapper.live.last_media_at = None;
    tx.send(LiveEvent::Ended(0)).unwrap();
    wrapper.pump_live().unwrap();
    assert!(!wrapper.live.active);
    assert!(
        wrapper
            .wait_for_file_playback()
            .unwrap_err()
            .is::<super::live::LiveEnded>()
    );
    for _ in 0..25 {
        let mut frame = crate::utils::ffmpeg::reference_video_frame(&video).unwrap();
        frame.set_pts(Some(pts));
        wrapper.encode_video(&frame).unwrap();
        wrapper
            .encode_audio(&audio_frame(pts * 1920, 1920))
            .unwrap();
        pts += 1;
    }
    drop(wrapper);
    output.0.finish().unwrap();
    let finished = status.snapshot();
    assert_eq!(finished[&5].phase, "stopped", "{finished:?}");
    for index in 0..3 {
        let path = directory.join(format!("v{index}.m3u8"));
        let playlist = std::fs::read_to_string(&path).unwrap();
        assert!(playlist.contains("#EXTINF"));

        if native {
            assert!(playlist.contains("#EXT-X-TARGETDURATION:6\n"));

            let durations: Vec<f64> = playlist
                .lines()
                .filter_map(|line| line.strip_prefix("#EXTINF:"))
                .map(|value| value.trim_end_matches(',').parse().unwrap())
                .collect();

            assert!(durations.len() >= 2);
            assert!(durations.iter().all(|duration| duration.round() <= 6.0));
            assert!(
                durations[..durations.len() - 1]
                    .iter()
                    .all(|duration| (*duration - 6.0).abs() < 0.000001)
            );
        }

        // Production leaves a live playlist resumable. Mark this completed
        // snapshot finite so the verification reader reaches EOF.
        std::fs::write(&path, format!("{playlist}\n#EXT-X-ENDLIST\n")).unwrap();
        let mut input = ffmpeg_next::format::input(&path).unwrap();
        let video_stream = input
            .streams()
            .best(ffmpeg_next::media::Type::Video)
            .unwrap();
        let video_index = video_stream.index();
        let mut decoder =
            ffmpeg_next::codec::context::Context::from_parameters(video_stream.parameters())
                .unwrap()
                .decoder()
                .video()
                .unwrap();
        let mut previous_dts = HashMap::new();
        let mut video_frames = 0;
        let mut audio_packets = 0;
        for (stream, packet) in input.packets() {
            if let Some(dts) = packet.dts()
                && let Some(previous) = previous_dts.insert(stream.index(), dts)
            {
                assert!(dts > previous, "non-monotonic HLS DTS in variant {index}");
            }
            if stream.index() == video_index {
                decoder.send_packet(&packet).unwrap();
                let mut frame = frame::Video::empty();
                while decoder.receive_frame(&mut frame).is_ok() {
                    video_frames += 1;
                }
            } else if stream.parameters().medium() == ffmpeg_next::media::Type::Audio {
                audio_packets += 1;
            }
        }
        decoder.send_eof().unwrap();
        let mut frame = frame::Video::empty();
        while decoder.receive_frame(&mut frame).is_ok() {
            video_frames += 1;
        }
        assert_eq!(video_frames, pts, "missing video frames in variant {index}");
        assert!(
            audio_packets >= pts * 1920 / 1024,
            "missing HLS audio in variant {index}"
        );
    }
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn live_disconnect_gap_keeps_audio_and_video_interleaved() {
    #[derive(Default)]
    struct GapOutput {
        timestamps: Vec<i64>,
    }

    impl FrameOutput for GapOutput {
        fn audio_frame_size(&self) -> usize {
            1024
        }

        fn encode_video(&mut self, frame: &frame::Video) -> Result<()> {
            self.timestamps.push(frame.pts().unwrap() * 48_000 / 25);
            Ok(())
        }

        fn encode_audio(&mut self, frame: &frame::Audio) -> Result<()> {
            self.timestamps.push(frame.pts().unwrap());
            Ok(())
        }
    }

    let (tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    live.active = true;
    live.last_video_frame = Some(frame::Video::new(
        ffmpeg_next::format::Pixel::YUV420P,
        16,
        16,
    ));
    live.last_video_output_pts = Some(0);
    live.last_audio_output_end_pts = Some(1920);
    live.video_pts = 1;
    live.audio_pts = 1920;
    live.last_media_at = Some(Instant::now() - Duration::from_secs(2));
    let mut output = GapOutput::default();
    let control = crate::PlaybackControl::default();
    tx.send(LiveEvent::Ended(0)).unwrap();
    LiveOverrideOutput::new(&mut output, &mut live, &control)
        .pump_live()
        .unwrap();

    assert!(output.timestamps.len() > 100);
    assert!(
        output.timestamps.windows(2).all(|pair| pair[1] >= pair[0]),
        "gap padding submitted a whole track before the other: {:?}",
        output.timestamps
    );
    assert!(!live.active);
}

#[test]
fn live_audio_survives_backward_timestamp_outliers_in_either_track() {
    assert_live_audio_recovers_after_timestamp_jump(-258_096, 0);
    assert_live_audio_recovers_after_timestamp_jump(0, -135);
}

#[test]
fn live_tracks_stay_synchronized_through_joint_clock_resets() {
    let (_tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    live.active = true;
    live.source_has_audio = true;
    let mut output = CountingOutput::default();
    let control = crate::PlaybackControl::default();
    let mut wrapper = LiveOverrideOutput::new(&mut output, &mut live, &control);
    wrapper.start_live_session(0.0);

    for index in 0..100 {
        let offset = match index / 25 {
            1 => 750,
            2 => -750,
            _ => 0,
        };
        let mut video = frame::Video::new(ffmpeg_next::format::Pixel::YUV420P, 16, 16);
        video.set_pts(Some(index + offset));
        wrapper.encode_live_video_frame(video).unwrap();
        wrapper
            .encode_live_audio_frame(audio_frame((index + offset) * 1920, 1920))
            .unwrap();
        assert_eq!(wrapper.live.video_pts, index + 1);
        assert_eq!(wrapper.live.audio_pts, (index + 1) * 1920);
        assert_eq!(wrapper.output.last_audio.unwrap().0, index * 1920);
    }

    assert_eq!(wrapper.live.session_source_start_seconds, Some(0.0));
    assert_eq!(wrapper.output.video_frames, 100);
    assert_eq!(wrapper.output.audio_frames, 100);
}

#[test]
fn fractional_program_clock_keeps_audio_and_video_aligned_across_live_takeover() {
    use ffmpeg_next::{Rescale, Rounding, format::Pixel};

    for nominal in [24_i64, 30, 60] {
        let rate = Rational((nominal * 1000) as i32, 1001);
        let sample_pts = |video_pts: i64| {
            video_pts.rescale_with(rate.invert(), Rational(1, 48_000), Rounding::Up)
        };
        let start = nominal * 3600 * 12 + 1;
        let source = nominal * 40 + 1;
        let frames = 1000;
        let (tx, rx) = mpsc::channel();
        let mut live = test_live_receiver(rx);
        let mut output = CountingOutput::default();
        let control = crate::PlaybackControl::default();
        let mut video = frame::Video::new(Pixel::YUV420P, 16, 16);
        live.fps = rate;
        live.source_has_audio = true;
        let mut wrapper = LiveOverrideOutput::new(&mut output, &mut live, &control);

        video.set_pts(Some(start - 1));
        wrapper.encode_video(&video).unwrap();
        let audio_start = sample_pts(start - 1);
        wrapper
            .encode_audio(&audio_frame(
                audio_start,
                (sample_pts(start) - audio_start) as usize,
            ))
            .unwrap();

        wrapper.live.active = true;
        wrapper.start_live_session(source as f64 / f64::from(rate));

        for index in 0..frames {
            let frame_pts = source + index;
            let source_audio = sample_pts(frame_pts);
            let samples = (sample_pts(frame_pts + 1) - source_audio) as usize;
            let mut input = crate::utils::ffmpeg::reference_video_frame(&video).unwrap();
            input.set_pts(Some(frame_pts));

            wrapper.encode_live_video_frame(input).unwrap();
            wrapper
                .encode_live_audio_frame(audio_frame(source_audio, samples))
                .unwrap();

            assert_eq!(wrapper.live.video_pts, start + index + 1, "{rate}");
            assert_eq!(
                wrapper.live.audio_pts,
                sample_pts(start + index + 1),
                "{rate}"
            );
        }

        tx.send(LiveEvent::Ended(0)).unwrap();
        wrapper.pump_live().unwrap();
        assert!(!wrapper.live.active);

        // A new clip starts at the old file position immediately after live.
        let mut input = crate::utils::ffmpeg::reference_video_frame(&video).unwrap();
        input.set_pts(Some(start));
        let next_samples = (sample_pts(start + 1) - sample_pts(start)) as usize;
        assert!(
            wrapper
                .wait_for_file_playback()
                .unwrap_err()
                .is::<super::live::LiveEnded>()
        );
        wrapper.encode_video(&input).unwrap();
        wrapper
            .encode_audio(&audio_frame(sample_pts(start), next_samples))
            .unwrap();

        assert_eq!(wrapper.live.video_pts, start + frames + 1, "{rate}");
        assert_eq!(
            wrapper.live.audio_pts,
            sample_pts(start + frames + 1),
            "{rate}"
        );
        assert_eq!(wrapper.output.video_frames, frames as usize + 2, "{rate}");
    }
}

#[test]
fn live_tracks_rejoin_after_video_gap_precedes_buffered_audio() {
    let (_tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    live.active = true;
    live.source_has_audio = true;
    let mut output = CountingOutput::default();
    let control = crate::PlaybackControl::default();
    let mut wrapper = LiveOverrideOutput::new(&mut output, &mut live, &control);
    wrapper.start_live_session(0.0);
    let video = |pts| {
        let mut frame = frame::Video::new(ffmpeg_next::format::Pixel::YUV420P, 16, 16);
        frame.set_pts(Some(pts));
        frame
    };

    for index in 0..25 {
        wrapper.encode_live_video_frame(video(index)).unwrap();
        wrapper
            .encode_live_audio_frame(audio_frame(index * 1920, 1920))
            .unwrap();
    }
    // Receive two video frames after a two-second hole before the buffered
    // continuous audio. This initially looks like a confirmed video clock reset.
    for index in [75, 76] {
        wrapper.encode_live_video_frame(video(index)).unwrap();
    }
    for index in 25..78 {
        wrapper
            .encode_live_audio_frame(audio_frame(index * 1920, 1920))
            .unwrap();
    }
    wrapper.encode_live_video_frame(video(77)).unwrap();
    assert_eq!(wrapper.live.video_pts, 78);
    assert_eq!(wrapper.live.audio_pts, 78 * 1920);

    for index in 78..100 {
        wrapper.encode_live_video_frame(video(index)).unwrap();
        wrapper
            .encode_live_audio_frame(audio_frame(index * 1920, 1920))
            .unwrap();
        assert_eq!(wrapper.live.video_pts, index + 1);
        assert_eq!(wrapper.live.audio_pts, (index + 1) * 1920);
    }
}

#[test]
fn live_content_markers_rejoin_the_source_clock_after_confirmed_video_drops() {
    #[derive(Default)]
    struct Markers {
        video: Vec<(i64, u8)>,
        audio: Vec<(i64, f32)>,
    }
    impl FrameOutput for Markers {
        fn audio_frame_size(&self) -> usize {
            1920
        }
        fn encode_video(&mut self, frame: &frame::Video) -> Result<()> {
            self.video.push((frame.pts().unwrap(), frame.data(0)[0]));
            Ok(())
        }
        fn encode_audio(&mut self, frame: &frame::Audio) -> Result<()> {
            self.audio
                .push((frame.pts().unwrap(), frame.plane::<f32>(0)[0]));
            Ok(())
        }
    }
    let (_tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    live.active = true;
    live.source_has_audio = true;
    let mut output = Markers::default();
    let control = crate::PlaybackControl::default();
    let mut wrapper = LiveOverrideOutput::new(&mut output, &mut live, &control);
    wrapper.start_live_session(0.0);
    let send_audio = |wrapper: &mut LiveOverrideOutput<'_, Markers>, pts: i64| {
        let mut audio = audio_frame(pts * 1920, 1920);
        for channel in 0..2 {
            audio.plane_mut::<f32>(channel).fill(pts as f32 + 1.0);
        }
        wrapper.encode_live_audio_frame(audio).unwrap();
        assert_eq!(
            wrapper.output.audio.last().copied(),
            Some((pts * 1920, pts as f32 + 1.0))
        );
    };
    let send_video = |wrapper: &mut LiveOverrideOutput<'_, Markers>, pts: i64, expected: i64| {
        let mut video = frame::Video::new(ffmpeg_next::format::Pixel::YUV420P, 16, 16);
        let marker = (pts % 200 + 20) as u8;
        video.data_mut(0).fill(marker);
        video.set_pts(Some(pts));
        wrapper.encode_live_video_frame(video).unwrap();
        assert_eq!(
            wrapper.output.video.last().copied(),
            Some((expected, marker)),
            "received image content was shifted relative to its source audio"
        );
    };
    let mut next_audio = 0;
    for cycle in 0..3 {
        let start = cycle * 100;
        for pts in start..start + 25 {
            send_video(&mut wrapper, pts, pts);
            send_audio(&mut wrapper, pts);
        }
        // Audio has advanced by 360 ms; the next received video skips a GOP.
        for pts in start + 25..start + 34 {
            send_audio(&mut wrapper, pts);
        }
        // Until a second frame confirms the gap, the first candidate is
        // treated as an isolated outlier. It must not shift subsequent content.
        send_video(&mut wrapper, start + 75, start + 25);
        send_video(&mut wrapper, start + 76, start + 76);
        for pts in start + 34..start + 77 {
            send_audio(&mut wrapper, pts);
        }
        for pts in start + 77..start + 100 {
            send_video(&mut wrapper, pts, pts);
            send_audio(&mut wrapper, pts);
        }
        next_audio = (start + 100) * 1920;
    }
    assert_eq!(wrapper.live.video_pts, 300);
    assert_eq!(wrapper.live.audio_pts, next_audio);
}

#[test]
fn persistent_audio_lag_recovers_without_changing_the_video_anchor() {
    let (_tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    live.active = true;
    live.source_has_audio = true;
    let mut output = CountingOutput {
        virtual_audio_padding: true,
        ..CountingOutput::default()
    };
    let control = crate::PlaybackControl::default();
    let mut wrapper = LiveOverrideOutput::new(&mut output, &mut live, &control);
    wrapper.start_live_session(0.0);
    wrapper
        .encode_live_audio_frame(audio_frame(0, 1024))
        .unwrap();
    wrapper.live.last_audio_at = Some(Instant::now() - Duration::from_secs(4));
    let source_anchor = wrapper.live.session_source_start_seconds;
    let mut recovered_pts = None;

    for index in 1..100 {
        let source_pts = index * 1024;
        // Previously emitted silence keeps pace with video while valid source
        // audio stays four seconds behind. The lag cannot heal by catching up.
        wrapper.live.audio_pts = 48_000 * 4 + source_pts;
        wrapper.live.last_audio_output_end_pts = Some(wrapper.live.audio_pts);
        wrapper.live.video_pts = wrapper.live.audio_pts * 25 / 48_000;
        // Audio and video source PTS still agree; only their output mapping
        // is broken, as after the old shared-session re-anchor.
        wrapper.live.video_timestamps.seed(source_pts * 25 / 48_000);
        wrapper
            .encode_live_audio_frame(audio_frame(source_pts, 1024))
            .unwrap();

        if wrapper.output.audio_frames > 1 {
            recovered_pts = Some(source_pts);
            break;
        }
    }

    let recovered_pts = recovered_pts.expect("source audio must recover from persistent lag");
    assert_eq!(wrapper.live.session_source_start_seconds, source_anchor);
    assert!(wrapper.output.last_audio.unwrap().0 >= 48_000 * 5);
    let expected_next = wrapper.live.audio_pts;
    wrapper
        .encode_live_audio_frame(audio_frame(recovered_pts + 1024, 1024))
        .unwrap();
    assert_eq!(wrapper.output.last_audio.unwrap().0, expected_next);
    assert_eq!(wrapper.output.audio_frames, 3);
}

#[test]
fn late_audio_catching_up_is_not_shifted_into_the_future() {
    let (_tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    live.active = true;
    live.source_has_audio = true;
    let mut output = CountingOutput::default();
    let control = crate::PlaybackControl::default();
    let mut wrapper = LiveOverrideOutput::new(&mut output, &mut live, &control);
    wrapper.start_live_session(0.0);
    wrapper
        .encode_live_audio_frame(audio_frame(0, 1024))
        .unwrap();
    wrapper.live.last_audio_at = Some(Instant::now() - Duration::from_secs(4));
    wrapper.live.audio_pts = 48_000 * 4;
    wrapper.live.last_audio_output_end_pts = Some(wrapper.live.audio_pts);
    wrapper.live.video_pts = 100;

    for index in 1..187 {
        wrapper
            .encode_live_audio_frame(audio_frame(index * 1024, 1024))
            .unwrap();
    }

    assert_eq!(
        wrapper.output.audio_frames, 1,
        "genuinely late audio must be discarded"
    );
    wrapper
        .encode_live_audio_frame(audio_frame(48_000 * 4, 1024))
        .unwrap();
    assert_eq!(wrapper.output.last_audio.unwrap().0, 48_000 * 4);
    assert_eq!(wrapper.output.audio_frames, 2);
}

#[test]
fn constant_delivery_lag_in_source_audio_is_not_mistaken_for_a_broken_mapping() {
    let (_tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    live.active = true;
    live.source_has_audio = true;
    let mut output = CountingOutput::default();
    let control = crate::PlaybackControl::default();
    let mut wrapper = LiveOverrideOutput::new(&mut output, &mut live, &control);
    wrapper.start_live_session(0.0);
    wrapper
        .encode_live_audio_frame(audio_frame(0, 1024))
        .unwrap();
    wrapper.live.last_audio_at = Some(Instant::now() - Duration::from_secs(4));

    for index in 1..100 {
        let source_pts = index * 1024;
        // Actual audio content is consistently four seconds behind video.
        // Shifting its timestamps would conceal a real A/V delivery problem.
        wrapper.live.audio_pts = source_pts + 48_000 * 4;
        wrapper.live.last_audio_output_end_pts = Some(wrapper.live.audio_pts);
        wrapper.live.video_pts = wrapper.live.audio_pts * 25 / 48_000;
        wrapper.live.video_timestamps.seed(wrapper.live.video_pts);
        wrapper
            .encode_live_audio_frame(audio_frame(source_pts, 1024))
            .unwrap();
    }

    assert_eq!(wrapper.output.audio_frames, 1);
    assert_eq!(wrapper.live.audio_output_offset_pts, 0);
}

fn assert_live_audio_recovers_after_timestamp_jump(
    audio_jump_samples: i64,
    video_jump_frames: i64,
) {
    let (_tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    live.source_has_audio = true;
    live.active = true;
    let mut output = CountingOutput {
        virtual_audio_padding: true,
        ..CountingOutput::default()
    };
    let control = crate::PlaybackControl::default();
    let mut wrapper = LiveOverrideOutput::new(&mut output, &mut live, &control);
    wrapper.start_live_session(0.0);

    // Establish normal audio, then inject one timestamp outlier. All following
    // audio and video timestamps return to the original, continuous timeline.
    let mut video = frame::Video::new(ffmpeg_next::format::Pixel::YUV420P, 16, 16);
    video.set_pts(Some(0));
    wrapper.encode_live_video_frame(video).unwrap();
    wrapper
        .encode_live_audio_frame(audio_frame(0, 1920))
        .unwrap();
    assert_eq!(wrapper.output.audio_frames, 1);
    let mut video = frame::Video::new(ffmpeg_next::format::Pixel::YUV420P, 16, 16);
    video.set_pts(Some(1 + video_jump_frames));
    wrapper.encode_live_video_frame(video).unwrap();
    wrapper
        .encode_live_audio_frame(audio_frame(1920 + audio_jump_samples, 1920))
        .unwrap();

    let mut resumed_audio_frames = 0;

    // Simulate one minute at 25 fps without sleeping or running a publisher.
    // Audio blocks contain 40 ms of non-silent samples, matching each video tick.
    for video_pts in 2..1502 {
        // Advance the dropout clock explicitly so the silence-padding path is
        // exercised independently of how fast the test machine executes.
        if video_pts >= 65 && resumed_audio_frames == 0 {
            wrapper.live.last_audio_at = Some(Instant::now() - Duration::from_secs(3));
        }

        let mut video = frame::Video::new(ffmpeg_next::format::Pixel::YUV420P, 16, 16);
        video.set_pts(Some(video_pts));
        wrapper.encode_live_video_frame(video).unwrap();
        wrapper.pad_missing_live_audio().unwrap();
        let before = wrapper.output.audio_frames;
        wrapper
            .encode_live_audio_frame(audio_frame(video_pts * 1920, 1920))
            .unwrap();
        resumed_audio_frames += wrapper.output.audio_frames - before;
    }

    assert!(wrapper.output.video_frames >= 1500, "video must continue");
    assert_eq!(
        resumed_audio_frames, 1500,
        "source audio was lost during 60 seconds after a timestamp outlier \
         (audio: {audio_jump_samples} samples, video: {video_jump_frames} frames); \
         video frames: {}, silence samples: {}",
        wrapper.output.video_frames, wrapper.output.padded_audio_samples
    );
    assert_eq!(wrapper.output.padded_audio_samples, 0);
}

#[test]
fn timely_audio_is_not_replaced_by_silence() {
    let (_tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    live.source_has_audio = true;
    let mut output = CountingOutput::default();
    let control = crate::PlaybackControl::default();
    let mut wrapper = LiveOverrideOutput::new(&mut output, &mut live, &control);
    wrapper.start_live_session(0.0);

    for pts in 0..5 {
        let mut frame = frame::Video::new(ffmpeg_next::format::Pixel::YUV420P, 16, 16);
        frame.set_pts(Some(pts));
        wrapper.encode_live_video_frame(frame).unwrap();
    }
    assert_eq!(wrapper.output.audio_frames, 0);
    wrapper
        .encode_live_audio_frame(audio_frame(0, 9600))
        .unwrap();
    assert_eq!(wrapper.output.last_audio, Some((0, 9600, 0.0)));
}

#[test]
fn millisecond_audio_timestamp_jitter_keeps_frames_contiguous() {
    let (_tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    live.source_has_audio = true;
    let mut output = CountingOutput::default();
    let control = crate::PlaybackControl::default();
    let mut wrapper = LiveOverrideOutput::new(&mut output, &mut live, &control);
    wrapper.start_live_session(0.0);

    // A 1024-sample AAC cadence cannot be represented exactly by FLV's
    // millisecond time base. These are typical rescaled PTS values.
    for pts in [0, 1008, 2064] {
        wrapper
            .encode_live_audio_frame(audio_frame(pts, 1024))
            .unwrap();
    }

    assert_eq!(wrapper.output.audio_frames, 3);
    assert_eq!(wrapper.output.last_audio, Some((2048, 1024, 0.0)));
    assert_eq!(wrapper.live.audio_pts, 3072);
}

#[test]
fn delayed_audio_uses_output_padding_without_a_silence_burst() {
    let (_tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    live.active = true;
    live.source_has_audio = true;
    live.last_audio_at = Some(Instant::now() - Duration::from_secs(3));
    let mut output = CountingOutput {
        virtual_audio_padding: true,
        ..CountingOutput::default()
    };
    let control = crate::PlaybackControl::default();
    let mut wrapper = LiveOverrideOutput::new(&mut output, &mut live, &control);
    wrapper.start_live_session(0.0);
    wrapper.live.video_pts = 75;

    wrapper.pad_missing_live_audio().unwrap();

    assert_eq!(wrapper.output.padded_audio_samples, 144_000);
    assert_eq!(wrapper.output.audio_frames, 0);
    assert_eq!(wrapper.live.audio_pts, 144_000);
}

#[test]
fn regression_live_padding_progresses_before_audio_start() {
    struct WaitingForAudio {
        video: mpsc::SyncSender<()>,
        audio: mpsc::Sender<()>,
    }
    impl FrameOutput for WaitingForAudio {
        fn audio_frame_size(&self) -> usize {
            1024
        }
        fn encode_video(&mut self, _: &frame::Video) -> Result<()> {
            self.video
                .send(())
                .map_err(|_| anyhow::anyhow!("test output closed"))
        }
        fn try_encode_video(&mut self, _: &frame::Video) -> Result<bool> {
            match self.video.try_send(()) {
                Ok(()) => Ok(true),
                Err(mpsc::TrySendError::Full(())) => Ok(false),
                Err(mpsc::TrySendError::Disconnected(())) => {
                    anyhow::bail!("test output closed")
                }
            }
        }
        fn encode_audio(&mut self, _: &frame::Audio) -> Result<()> {
            self.audio.send(())?;

            Ok(())
        }
        fn pad_audio(&mut self, _: i64) -> Result<bool> {
            self.audio.send(())?;

            Ok(true)
        }
    }

    let (tx, rx) = mpsc::channel();

    for pts in 0..32 {
        let mut video = frame::Video::new(ffmpeg_next::format::Pixel::YUV420P, 4, 4);
        video.set_pts(Some(pts));
        tx.send(LiveEvent::Video(1, video, Default::default()))
            .unwrap();
    }

    let (video_tx, video_rx) = mpsc::sync_channel(8);
    let (audio_tx, audio_rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut live = test_live_receiver(rx);
        live.active = true;
        live.session_id = 1;
        live.source_has_audio = true;
        live.last_audio_at = Some(Instant::now());
        let mut output = WaitingForAudio {
            video: video_tx,
            audio: audio_tx,
        };
        let control = crate::PlaybackControl::default();
        let mut wrapper = LiveOverrideOutput::new(&mut output, &mut live, &control);
        wrapper.start_live_session(0.0);
        wrapper.wait_for_file_playback()
    });
    // Model a desktop renderer whose audio prebuffer has not started:
    // it cannot consume video until some audio or silence is supplied.
    let received_audio = audio_rx.recv_timeout(Duration::from_secs(4)).is_ok();
    // Always unblock and join the worker before asserting, including on failure.
    drop(video_rx);
    drop(tx);
    let _ = worker.join().expect("live test worker panicked");
    assert!(
        received_audio,
        "overdue silence was never supplied while video was backpressured"
    );
}

#[test]
fn timestamp_roundtrips_do_not_add_frames_or_samples() {
    for rate in [25, 30, 44_100, 48_000] {
        for pts in [7, 29, 103, 9999, 3_456_789_123] {
            assert_eq!(
                super::playback::seconds_to_pts(f64::from(rate), pts as f64 / f64::from(rate)),
                pts
            );
        }
        assert_eq!(
            super::playback::seconds_to_pts(f64::from(rate), 7.25 / f64::from(rate)),
            8
        );
    }
}

#[test]
fn startup_buffer_bounds_tiny_and_oversized_audio_frames() {
    for large in [false, true] {
        let (tx, rx) = mpsc::channel();
        let mut live = test_live_receiver(rx);
        live.session_id = 1;
        live.connecting = true;

        if large {
            tx.send(LiveEvent::Audio(1, audio_frame(0, 528_000)))
                .unwrap();
        } else {
            for pts in 0..600 {
                tx.send(LiveEvent::Audio(1, audio_frame(pts, 1))).unwrap();
            }
        }

        let mut output = CountingOutput::default();
        LiveOverrideOutput::new(&mut output, &mut live, &crate::PlaybackControl::default())
            .pump_live()
            .unwrap();
        assert!(live.pending_audio.len() <= super::live::MAX_PENDING_AUDIO_FRAMES);
        assert!(live.pending_audio_samples <= 480_000);
        assert!(live.pending_audio.front().unwrap().pts().unwrap() > 0);
        assert!(live.connecting);
    }
}

#[test]
fn live_limiter_reads_the_next_buffered_packet_and_keeps_audio_pts() {
    #[derive(Default)]
    struct CaptureOutput {
        audio: Vec<(i64, Vec<f32>)>,
    }

    impl FrameOutput for CaptureOutput {
        fn audio_frame_size(&self) -> usize {
            1_024
        }

        fn encode_video(&mut self, _: &frame::Video) -> Result<()> {
            Ok(())
        }

        fn encode_audio(&mut self, frame: &frame::Audio) -> Result<()> {
            self.audio
                .push((frame.pts().unwrap_or(0), frame.plane::<f32>(0).to_vec()));

            Ok(())
        }
    }

    let (tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    live.delay =
        super::delay::LiveDelay::new(Duration::from_millis(10), live.fps, live.sample_rate);
    live.loudness_control
        .update(true, LiveLoudnessConfig::default());
    let mut output = CaptureOutput::default();
    let control = crate::PlaybackControl::default();
    tx.send(LiveEvent::Started {
        session_id: 1,
        has_audio: true,
        listener_id: 1,
    })
    .unwrap();
    tx.send(LiveEvent::Video(
        1,
        frame::Video::new(ffmpeg_next::format::Pixel::YUV420P, 4, 4),
        Default::default(),
    ))
    .unwrap();
    let mut before = audio_frame(0, 1_024);
    let mut peak = audio_frame(1_024, 1_024);

    for channel in 0..2 {
        before.plane_mut::<f32>(channel).fill(0.1);
        peak.plane_mut::<f32>(channel).fill(0.1);
        peak.plane_mut::<f32>(channel)[0] = 2.0;
    }

    tx.send(LiveEvent::Audio(1, before)).unwrap();
    tx.send(LiveEvent::Audio(1, peak)).unwrap();
    tx.send(LiveEvent::Ended(1)).unwrap();
    LiveOverrideOutput::new(&mut output, &mut live, &control)
        .pump_live()
        .unwrap();
    assert!(output.audio.is_empty());
    thread::sleep(Duration::from_millis(10));
    LiveOverrideOutput::new(&mut output, &mut live, &control)
        .pump_live()
        .unwrap();

    assert_eq!(output.audio[0].0, 0);
    assert_eq!(output.audio[1].0, 1_024);
    assert_eq!(output.audio[0].1.len(), 1_024);
    assert_eq!(output.audio[1].1.len(), 1_024);
    assert_eq!(output.audio[0].1[0], 0.1);
    assert!(
        output.audio[0].1[1_000] < 0.06,
        "attenuation must precede the peak in the next packet"
    );
    assert!(output.audio[1].1[0] <= 10.0_f32.powf(-1.0 / 20.0));
    assert!(!control.live_active());
}

#[test]
fn delayed_live_takeover_keeps_audio_video_timing_and_drains_disconnected_tail() {
    let (tx, rx) = mpsc::channel();
    let mut live = test_live_receiver(rx);
    let latency = Duration::from_millis(10);
    live.delay = super::delay::LiveDelay::new(latency, live.fps, live.sample_rate);
    let control = crate::PlaybackControl::default();
    let mut output = CountingOutput::default();
    tx.send(LiveEvent::Started {
        session_id: 1,
        has_audio: true,
        listener_id: 1,
    })
    .unwrap();
    let mut video = frame::Video::new(ffmpeg_next::format::Pixel::YUV420P, 4, 4);
    video.set_pts(Some(25));
    tx.send(LiveEvent::Video(1, video, Default::default()))
        .unwrap();
    tx.send(LiveEvent::Audio(1, audio_frame(48_000, 1024)))
        .unwrap();

    assert!(
        !LiveOverrideOutput::new(&mut output, &mut live, &control)
            .pump_live()
            .unwrap()
    );
    assert!(!control.live_active());
    assert_eq!(output.video_frames, 0);
    assert_eq!(output.audio_frames, 0);
    thread::sleep(latency);
    LiveOverrideOutput::new(&mut output, &mut live, &control)
        .pump_live()
        .unwrap();
    assert!(control.live_active());
    assert_eq!(live.last_video_output_pts, Some(0));
    assert_eq!(output.last_audio.unwrap().0, 0);
    assert_eq!(output.video_frames, 1);
    assert_eq!(output.audio_frames, 1);

    tx.send(LiveEvent::Audio(1, audio_frame(49_024, 1024)))
        .unwrap();
    tx.send(LiveEvent::Ended(1)).unwrap();
    drop(tx);
    LiveOverrideOutput::new(&mut output, &mut live, &control)
        .pump_live()
        .unwrap();
    assert!(control.live_active());
    assert_eq!(output.audio_frames, 1);
    thread::sleep(latency);
    LiveOverrideOutput::new(&mut output, &mut live, &control)
        .pump_live()
        .unwrap();
    assert!(!control.live_active());
    assert_eq!(&output.audio_pts[..2], &[0, 1024]);
    assert!(live.delay.is_empty());
}

#[test]
fn live_status_tracks_takeover_end_and_receiver_drop() {
    let (tx, rx) = mpsc::sync_channel(3);
    let mut live = test_live_receiver(rx);
    let control = crate::PlaybackControl::default();
    let mut output = CountingOutput::default();
    tx.send(LiveEvent::Started {
        session_id: 1,
        has_audio: true,
        listener_id: 1,
    })
    .unwrap();
    LiveOverrideOutput::new(&mut output, &mut live, &control)
        .pump_live()
        .unwrap();
    assert!(
        !control.live_active(),
        "connecting alone must not block navigation"
    );
    tx.send(LiveEvent::Video(
        1,
        frame::Video::new(ffmpeg_next::format::Pixel::YUV420P, 4, 4),
        Default::default(),
    ))
    .unwrap();
    LiveOverrideOutput::new(&mut output, &mut live, &control)
        .pump_live()
        .unwrap();
    assert!(control.live_active());
    assert_eq!(control.live_status(), (true, Some(1)));
    live.last_media_at = None;
    tx.send(LiveEvent::Ended(1)).unwrap();
    LiveOverrideOutput::new(&mut output, &mut live, &control)
        .pump_live()
        .unwrap();
    assert!(!control.live_active());
    assert_eq!(control.live_status(), (false, None));
    tx.send(LiveEvent::Started {
        session_id: 2,
        has_audio: true,
        listener_id: 2,
    })
    .unwrap();
    tx.send(LiveEvent::Video(
        2,
        frame::Video::new(ffmpeg_next::format::Pixel::YUV420P, 4, 4),
        Default::default(),
    ))
    .unwrap();
    LiveOverrideOutput::new(&mut output, &mut live, &control)
        .pump_live()
        .unwrap();
    assert!(control.live_active());
    assert_eq!(control.live_status(), (true, Some(2)));
    drop(live);
    assert_eq!(control.live_status(), (false, None));
    assert!(!control.live_active());
}

#[test]
fn navigation_reservation_preserves_first_live_frame_until_next_clip() {
    let (tx, rx) = mpsc::sync_channel(1);
    let mut live = test_live_receiver(rx);
    live.session_id = 1;
    live.source_has_audio = true;
    let control = crate::PlaybackControl::default();
    let navigation = control.begin_navigation().unwrap();
    let mut output = CountingOutput::default();
    tx.send(LiveEvent::Video(
        1,
        frame::Video::empty(),
        Default::default(),
    ))
    .unwrap();
    let mut wrapper = LiveOverrideOutput::new(&mut output, &mut live, &control);
    wrapper.pump_live().unwrap();
    assert!(!control.live_active());
    navigation.commit();
    assert!(
        wrapper
            .pump_live()
            .unwrap_err()
            .is::<crate::playout::PlaybackSkipped>()
    );
    wrapper.reset_after_skip(0, 0).unwrap();
    wrapper.pump_live().unwrap();
    assert!(
        !control.live_active(),
        "skip cleanup must not activate live"
    );
    drop(wrapper);
    assert_eq!(output.video_frames, 0);
    LiveOverrideOutput::new(&mut output, &mut live, &control)
        .pump_live()
        .unwrap();
    assert!(control.live_active());
    assert_eq!(output.video_frames, 1);
}

#[test]
fn skip_cleanup_does_not_reenter_active_live_playback() {
    let (_tx, rx) = mpsc::sync_channel(1);
    let mut live = test_live_receiver(rx);
    live.active = true;
    live.video_pts = 250;
    live.audio_pts = 480_000;
    let mut output = CountingOutput::default();
    let control = crate::PlaybackControl::default();
    assert!(
        LiveOverrideOutput::new(&mut output, &mut live, &control)
            .reset_after_skip(25, 48_000)
            .unwrap()
    );
    assert_eq!(output.skip_target, None);
    assert_eq!(output.video_frames, 0);
    assert_eq!(output.audio_frames, 0);
    assert_eq!(live.video_pts, 250);
    assert_eq!(live.audio_pts, 480_000);
}

#[test]
fn active_live_wait_observes_skip_and_restart() {
    for restart in [false, true] {
        let (_tx, rx) = mpsc::sync_channel(1);
        let mut live = test_live_receiver(rx);
        live.active = true;
        live.last_media_at = Some(Instant::now());
        let control = crate::PlaybackControl::default();
        let worker_control = control.clone();
        let worker = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));

            if restart {
                worker_control.restart_playout();
            } else {
                worker_control.skip_current();
            }
        });
        let mut output = CountingOutput::default();
        let result =
            LiveOverrideOutput::new(&mut output, &mut live, &control).wait_for_file_playback();
        worker.join().unwrap();
        let error = result.expect_err("active live playback must be interrupted");

        if restart {
            assert!(error.is::<crate::playout::PlaybackRestart>());
        } else {
            assert!(error.is::<crate::playout::PlaybackSkipped>());
        }
        assert!(live.active, "must interrupt before the live idle timeout");
    }
}

#[test]
fn busy_live_queue_observes_skip_and_restart_between_frames() {
    for restart in [false, true] {
        let (tx, rx) = mpsc::sync_channel(2);
        tx.send(LiveEvent::Video(
            1,
            frame::Video::empty(),
            Default::default(),
        ))
        .unwrap();
        tx.send(LiveEvent::Video(
            1,
            frame::Video::empty(),
            Default::default(),
        ))
        .unwrap();
        let mut live = test_live_receiver(rx);
        live.session_id = 1;
        live.active = true;
        live.source_has_audio = true;
        let control = crate::PlaybackControl::default();
        let mut output = CountingOutput {
            interrupt: Some((control.clone(), restart)),
            ..CountingOutput::default()
        };
        let error = LiveOverrideOutput::new(&mut output, &mut live, &control)
            .pump_live()
            .expect_err("must stop draining live frames on interruption");
        if restart {
            assert!(error.is::<crate::playout::PlaybackRestart>());
        } else {
            assert!(error.is::<crate::playout::PlaybackSkipped>());
        }
        assert_eq!(output.video_frames, 1);
    }
}

#[test]
fn passes_through_source_pts_before_resume_is_prepared() {
    assert_eq!(resume_pts(25.0, None, &mut None, 100, 40), 100);
}

#[test]
fn floors_source_pts_at_the_current_timeline_position() {
    assert_eq!(resume_pts(25.0, None, &mut None, 10, 40), 40);
}

#[test]
fn shifts_source_pts_to_the_resume_point_on_first_call() {
    let mut shift = None;
    // Resume at 10s into the file; the live source reports pts 0 (2s @ 25fps).
    let pts = resume_pts(25.0, Some(10.0), &mut shift, 0, 0);
    assert_eq!(pts, 250);
    assert_eq!(shift, Some(10.0));
}

#[test]
fn reuses_an_already_established_shift_for_subsequent_calls() {
    let mut shift = Some(5.0);
    // Even though resume_at_seconds now differs, an existing shift wins.
    let pts = resume_pts(48_000.0, Some(999.0), &mut shift, 48_000, 0);
    assert_eq!(pts, 48_000 * 6);
    assert_eq!(shift, Some(5.0));
}

#[test]
fn never_returns_pts_below_the_current_timeline_floor() {
    let mut shift = Some(-5.0);
    let pts = resume_pts(25.0, Some(1.0), &mut shift, 0, 1_000);
    assert_eq!(pts, 1_000);
}

#[test]
fn video_only_live_input_generates_silence() {
    let (_tx, rx) = mpsc::sync_channel(1);
    let mut live = test_live_receiver(rx);
    live.source_has_audio = false;
    let mut output = CountingOutput::default();
    let mut frame = frame::Video::empty();
    frame.set_pts(Some(0));

    LiveOverrideOutput::new(&mut output, &mut live, &crate::PlaybackControl::default())
        .encode_live_video_frame(frame)
        .unwrap();

    assert_eq!(output.video_frames, 1);
    assert!(output.audio_frames > 0);
}

#[test]
fn live_frame_sender_waits_until_full_channel_has_capacity() {
    let (tx, rx) = mpsc::sync_channel(1);
    tx.try_send(LiveEvent::Started {
        session_id: 1,
        has_audio: true,
        listener_id: 1,
    })
    .unwrap();
    let diagnostics = Arc::new(LiveInputDiagnostics::new(1, 1));
    diagnostics
        .last_activity_ms
        .store(u64::MAX, Ordering::Relaxed);
    let abort = Arc::new(AtomicBool::new(false));
    let listener_abort = Arc::new(AtomicBool::new(false));
    let send_finished = Arc::new(AtomicBool::new(false));
    let worker_finished = Arc::clone(&send_finished);
    let worker = thread::spawn({
        let diagnostics = Arc::clone(&diagnostics);
        let abort = Arc::clone(&abort);
        let listener_abort = Arc::clone(&listener_abort);
        move || {
            let mut sender = LiveFrameSender {
                texts: Default::default(),
                tx,
                session_id: 1,
                diagnostics,
                abort,
                listener_abort,
                channel_id: 0,
            };
            sender
                .send_frame(LiveEvent::Video(
                    1,
                    frame::Video::empty(),
                    Default::default(),
                ))
                .unwrap();
            worker_finished.store(true, Ordering::Relaxed);
        }
    });

    thread::sleep(Duration::from_millis(30));
    assert!(!send_finished.load(Ordering::Relaxed));

    assert!(diagnostics.frame_seen.load(Ordering::Relaxed));
    assert_ne!(
        diagnostics.last_activity_ms.load(Ordering::Relaxed),
        u64::MAX
    );
    assert!(matches!(
        rx.try_recv(),
        Ok(LiveEvent::Started { session_id: 1, .. })
    ));
    worker.join().unwrap();
    assert!(send_finished.load(Ordering::Relaxed));
    assert!(matches!(rx.try_recv(), Ok(LiveEvent::Video(1, _, _))));
    assert!(matches!(
        rx.try_recv(),
        Err(TryRecvError::Empty | TryRecvError::Disconnected)
    ));
}

#[test]
fn live_watchdog_tolerates_a_pause_shorter_than_the_configured_timeout() {
    let diagnostics = Arc::new(LiveInputDiagnostics::new(1, 1));
    diagnostics.frame_ready();
    let abort = Arc::new(AtomicBool::new(false));
    let watchdog = super::live::spawn_live_watchdog(
        Arc::clone(&diagnostics),
        Arc::clone(&abort),
        super::live::LiveIdleTimeout::default(),
        0,
    );

    thread::sleep(
        super::live::LiveIdleTimeout::default()
            .duration()
            .mul_f64(0.8),
    );
    let aborted_during_pause = abort.load(Ordering::Relaxed);
    abort.store(true, Ordering::Relaxed);
    watchdog.join().unwrap();

    assert!(
        !aborted_during_pause,
        "a short packet gap must preserve the reader"
    );
}

#[test]
fn live_watchdog_observes_a_timeout_change_while_running() {
    let diagnostics = Arc::new(LiveInputDiagnostics::new(1, 1));
    diagnostics.frame_ready();
    let abort = Arc::new(AtomicBool::new(false));
    let timeout = super::live::LiveIdleTimeout::new(5000).unwrap();
    let watchdog =
        super::live::spawn_live_watchdog(diagnostics, Arc::clone(&abort), timeout.clone(), 0);
    thread::sleep(Duration::from_millis(150));
    assert!(!abort.load(Ordering::Relaxed));
    timeout.set_millis(1).unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);

    while !abort.load(Ordering::Relaxed) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }

    let expired = abort.swap(true, Ordering::Relaxed);
    watchdog.join().unwrap();
    assert!(
        expired,
        "the watchdog must observe an updated timeout without restarting"
    );
}

#[test]
fn live_watchdog_observes_an_extended_timeout() {
    let diagnostics = Arc::new(LiveInputDiagnostics::new(1, 1));
    diagnostics.frame_ready();
    let abort = Arc::new(AtomicBool::new(false));
    let timeout = super::live::LiveIdleTimeout::new(400).unwrap();
    let watchdog =
        super::live::spawn_live_watchdog(diagnostics, Arc::clone(&abort), timeout.clone(), 0);
    thread::sleep(Duration::from_millis(150));
    timeout.set_millis(2000).unwrap();
    thread::sleep(Duration::from_millis(400));
    let expired = abort.swap(true, Ordering::Relaxed);
    watchdog.join().unwrap();

    assert!(
        !expired,
        "extending a running watchdog must preserve the connection"
    );
}

#[test]
fn live_playback_observes_a_timeout_change_while_waiting() {
    let (_tx, rx) = mpsc::sync_channel(1);
    let mut live = test_live_receiver(rx);
    live.active = true;
    live.last_media_at = Some(Instant::now());
    live.idle_timeout = super::live::LiveIdleTimeout::new(5000).unwrap();
    let timeout = live.idle_timeout.clone();
    let control = crate::PlaybackControl::default();
    let cancel = control.clone();
    let updater = thread::spawn(move || {
        thread::sleep(Duration::from_millis(30));
        timeout.set_millis(1).unwrap();
        thread::sleep(Duration::from_millis(200));
        cancel.skip_current();
    });
    let mut output = CountingOutput::default();
    let error = LiveOverrideOutput::new(&mut output, &mut live, &control)
        .wait_for_file_playback()
        .unwrap_err();
    updater.join().unwrap();

    assert!(error.is::<super::live::LiveEnded>());
    assert!(!live.active);
}

#[test]
fn selected_listener_uses_its_own_shared_timeout() {
    let (tx, rx) = mpsc::sync_channel(1);
    let mut live = test_live_receiver(rx);
    let first = super::live::LiveIdleTimeout::new(1000).unwrap();
    let second = super::live::LiveIdleTimeout::new(5000).unwrap();
    live.listener_idle_timeouts = HashMap::from([(1, first.clone()), (2, second.clone())]);
    tx.send(LiveEvent::Started {
        session_id: 1,
        has_audio: true,
        listener_id: 2,
    })
    .unwrap();
    let mut output = CountingOutput::default();
    let control = crate::PlaybackControl::default();
    LiveOverrideOutput::new(&mut output, &mut live, &control)
        .pump_live()
        .unwrap();
    first.set_millis(100).unwrap();
    second.set_millis(4000).unwrap();

    assert_eq!(live.idle_timeout.duration(), Duration::from_secs(4));
    assert_eq!(first.duration(), Duration::from_millis(100));
}

#[test]
fn live_playback_keeps_a_session_during_a_short_idle_pause() {
    let (_tx, rx) = mpsc::sync_channel(1);
    let mut live = test_live_receiver(rx);
    live.active = true;
    live.last_media_at = Some(
        Instant::now()
            - super::live::LiveIdleTimeout::default()
                .duration()
                .mul_f64(0.8),
    );
    let control = crate::PlaybackControl::default();
    let worker_control = control.clone();
    let worker = thread::spawn(move || {
        thread::sleep(Duration::from_millis(30));
        worker_control.skip_current();
    });
    let mut output = CountingOutput::default();
    let result = LiveOverrideOutput::new(&mut output, &mut live, &control).wait_for_file_playback();
    worker.join().unwrap();

    assert!(result.unwrap_err().is::<crate::playout::PlaybackSkipped>());
    assert!(
        live.active,
        "a short idle gap must not switch to file playback"
    );
}

#[test]
fn live_playback_returns_to_file_after_the_configured_idle_timeout() {
    let (_tx, rx) = mpsc::sync_channel(1);
    let mut live = test_live_receiver(rx);
    live.active = true;
    live.last_media_at = Some(
        Instant::now()
            - super::live::LiveIdleTimeout::default().duration()
            - Duration::from_millis(100),
    );
    let mut output = CountingOutput::default();
    let control = crate::PlaybackControl::default();
    let error = LiveOverrideOutput::new(&mut output, &mut live, &control)
        .wait_for_file_playback()
        .expect_err("expired live input must return to file playback");

    assert!(error.is::<super::live::LiveEnded>());
    assert!(!live.active);
}

#[test]
fn backpressure_does_not_make_the_live_watchdog_abort_the_reader() {
    let (tx, _rx) = mpsc::sync_channel(1);
    tx.try_send(LiveEvent::Started {
        session_id: 1,
        has_audio: true,
        listener_id: 1,
    })
    .unwrap();
    let abort = Arc::new(AtomicBool::new(false));
    let diagnostics = Arc::new(LiveInputDiagnostics::new(1, 1));
    diagnostics.frame_ready();
    let watchdog = super::live::spawn_live_watchdog(
        Arc::clone(&diagnostics),
        Arc::clone(&abort),
        super::live::LiveIdleTimeout::default(),
        0,
    );
    let worker_abort = Arc::clone(&abort);
    let worker_diagnostics = Arc::clone(&diagnostics);
    let worker = thread::spawn(move || {
        super::live::send_live_event(
            &tx,
            LiveEvent::Ended(1),
            Some(&worker_abort),
            &AtomicBool::new(false),
            Some(&worker_diagnostics),
            "test",
            0,
        )
    });

    thread::sleep(super::live::LiveIdleTimeout::default().duration() + Duration::from_millis(300));
    assert!(
        !abort.load(Ordering::Relaxed),
        "queue backpressure must not look like an idle publisher"
    );
    abort.store(true, Ordering::Relaxed);
    assert!(worker.join().unwrap().is_err());
    watchdog.join().unwrap();
}

#[test]
fn queue_backpressure_logs_once_and_recovers_without_logging_short_waits() {
    struct ThreadLogs(Mutex<HashMap<thread::ThreadId, Vec<(Level, String)>>>);

    impl Log for ThreadLogs {
        fn enabled(&self, _: &Metadata<'_>) -> bool {
            true
        }

        fn log(&self, record: &Record<'_>) {
            if let Some(entries) = self.0.lock().unwrap().get_mut(&thread::current().id()) {
                entries.push((record.level(), record.args().to_string()));
            }
        }

        fn flush(&self) {}
    }

    static LOGS: LazyLock<ThreadLogs> = LazyLock::new(|| ThreadLogs(Mutex::new(HashMap::new())));
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        log::set_logger(&*LOGS).unwrap();
        log::set_max_level(LevelFilter::Debug);
    });
    let thread_id = thread::current().id();
    LOGS.0.lock().unwrap().insert(thread_id, Vec::new());

    for wait in [Duration::from_millis(30), Duration::from_millis(2250)] {
        let (tx, rx) = mpsc::sync_channel(1);
        tx.send(LiveEvent::Ended(1)).unwrap();
        let reader = thread::spawn(move || {
            thread::sleep(wait);
            rx.recv().unwrap();
            rx.recv().unwrap();
        });
        let diagnostics = LiveInputDiagnostics::new(7, 19);
        super::live::send_live_event(
            &tx,
            LiveEvent::Ended(1),
            None,
            &AtomicBool::new(false),
            Some(&diagnostics),
            "test frame",
            0,
        )
        .unwrap();
        reader.join().unwrap();
        let entries = LOGS.0.lock().unwrap().get(&thread_id).unwrap().clone();

        if wait < Duration::from_secs(1) {
            assert!(entries.is_empty(), "brief queue waits must stay silent");
        } else {
            assert_eq!(entries.len(), 2, "one warning and one recovery message");
            assert_eq!(entries[0].0, Level::Warn);
            assert!(entries[0].1.contains("listener #7, session 19"));
            assert_eq!(entries[1].0, Level::Debug);
            assert!(entries[1].1.contains("backpressure cleared"));
            assert!(entries[1].1.contains("listener #7, session 19"));
        }
    }

    LOGS.0.lock().unwrap().remove(&thread_id);
}

#[test]
fn reader_shutdown_grace_accepts_a_delayed_exit() {
    let (done_tx, done_rx) = mpsc::sync_channel(1);
    let worker = thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        done_tx.send(Ok(())).unwrap();
    });

    assert!(super::live::wait_for_live_reader_exit(
        &done_rx,
        Duration::from_secs(1)
    ));
    worker.join().unwrap();
}

#[test]
fn reader_shutdown_grace_remains_bounded() {
    let (_done_tx, done_rx) = mpsc::sync_channel(1);
    let start = Instant::now();

    assert!(!super::live::wait_for_live_reader_exit(
        &done_rx,
        Duration::from_millis(20)
    ));
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn skip_reset_uses_the_actual_output_timeline() {
    let (_tx, rx) = mpsc::sync_channel(1);
    let mut live = test_live_receiver(rx);
    live.video_pts = 50;
    live.audio_pts = 95_000;
    live.last_video_output_pts = Some(49);
    live.last_audio_output_end_pts = Some(95_000);
    let mut output = CountingOutput {
        reset_after_skip: true,
        ..CountingOutput::default()
    };

    let reset = LiveOverrideOutput::new(&mut output, &mut live, &crate::PlaybackControl::default())
        .reset_after_skip(1_000, 2_000)
        .unwrap();

    assert!(reset);
    assert_eq!(output.skip_target, Some((50, 96_000)));
    assert_eq!(live.video_pts, 50);
    assert_eq!(live.audio_pts, 96_000);
    assert_eq!(live.last_video_output_pts, None);
    assert_eq!(live.last_audio_output_end_pts, Some(96_000));
}

#[test]
fn live_frame_sender_stops_waiting_when_aborted() {
    let (tx, _rx) = mpsc::sync_channel(1);
    tx.try_send(LiveEvent::Started {
        session_id: 1,
        has_audio: true,
        listener_id: 1,
    })
    .unwrap();
    let abort = Arc::new(AtomicBool::new(true));
    let mut sender = LiveFrameSender {
        texts: Default::default(),
        tx,
        session_id: 1,
        diagnostics: Arc::new(LiveInputDiagnostics::new(1, 1)),
        abort,
        listener_abort: Arc::new(AtomicBool::new(false)),
        channel_id: 0,
    };

    assert!(
        sender
            .send_frame(LiveEvent::Video(
                1,
                frame::Video::empty(),
                Default::default()
            ))
            .is_err()
    );
}

#[test]
fn live_frame_sender_reports_disconnected_channel() {
    let (tx, rx) = mpsc::sync_channel(1);
    drop(rx);
    let mut sender = LiveFrameSender {
        texts: Default::default(),
        tx,
        session_id: 1,
        diagnostics: Arc::new(LiveInputDiagnostics::new(1, 1)),
        abort: Arc::new(AtomicBool::new(false)),
        listener_abort: Arc::new(AtomicBool::new(false)),
        channel_id: 0,
    };

    assert!(
        sender
            .send_frame(LiveEvent::Video(
                1,
                frame::Video::empty(),
                Default::default()
            ))
            .is_err()
    );
}

#[test]
fn pump_live_ignores_frames_from_stale_sessions() {
    let (tx, rx) = mpsc::sync_channel(live_channel_capacity(Rational(25, 1)));
    tx.send(LiveEvent::Video(
        2,
        frame::Video::empty(),
        Default::default(),
    ))
    .unwrap();
    tx.send(LiveEvent::Audio(2, frame::Audio::empty())).unwrap();
    tx.send(LiveEvent::Ended(2)).unwrap();
    let mut live = test_live_receiver(rx);
    live.session_id = 1;
    live.active = true;
    live.last_media_at = Some(Instant::now());
    let mut output = CountingOutput::default();

    let received_event = super::live::LiveOverrideOutput::new(
        &mut output,
        &mut live,
        &crate::PlaybackControl::default(),
    )
    .pump_live()
    .unwrap();

    assert!(!received_event);
    assert!(live.active);
    assert_eq!(output.video_frames, 0);
    assert_eq!(output.audio_frames, 0);
}

#[cfg(feature = "ndi-output")]
#[test]
#[ignore = "requires the NDI 6 runtime and local NDI networking"]
fn ndi_manual_takeover_returns_to_standby_after_signal_loss() {
    use ff_devices::{Device, DeviceBackend, ProgramFormat};
    use ffmpeg_next::{
        ChannelLayout,
        format::{Pixel, Sample, sample::Type},
    };

    ffmpeg_next::init().unwrap();
    let name = format!("ffplayout-ingest-test-{}", std::process::id());
    let cfg = OutputConfig::new(64, 64, 25, 48_000);
    let mut sender = Some(
        Device::open(
            DeviceBackend::Ndi,
            &name,
            (64, 64),
            ProgramFormat {
                sample_rate: 48_000,
                video_time_base: Rational(1, 25),
                audio_time_base: Rational(1, 48_000),
                audio_layout: ChannelLayout::STEREO,
            },
            || Ok(()),
        )
        .unwrap(),
    );
    let mut video = frame::Video::new(Pixel::YUV420P, 64, 64);
    for plane in 0..video.planes() {
        video
            .data_mut(plane)
            .fill(if plane == 0 { 48 } else { 128 });
    }
    let mut audio = frame::Audio::new(Sample::F32(Type::Planar), 1920, ChannelLayout::STEREO);
    audio.set_rate(48_000);
    audio.plane_mut::<f32>(0).fill(0.1);
    audio.plane_mut::<f32>(1).fill(-0.1);
    let mut pts = 0;
    let mut publish = |sender: &mut Device| {
        video.set_pts(Some(pts));
        audio.set_pts(Some(pts * 1920));
        sender.video(&video, || Ok(())).unwrap();
        sender
            .audio(&audio, std::iter::once(0..1920), || Ok(()))
            .unwrap();
        pts += 1;
        thread::sleep(Duration::from_millis(40));
    };
    // The runtime advertises the fully qualified name after the sender starts.
    let deadline = Instant::now() + Duration::from_secs(8);
    let full_name = loop {
        publish(sender.as_mut().unwrap());
        let sources = ff_devices::capture::discover(DeviceBackend::Ndi).unwrap();
        if let Some((id, _)) = sources
            .iter()
            .find(|(id, _)| id == &name || id.ends_with(&format!("({name})")))
        {
            break id.clone();
        }
        assert!(
            Instant::now() < deadline,
            "NDI test sender was not discovered: {sources:?}"
        );
    };
    let control = LiveIngestControl::default();
    let mut input = listener_config(1, 0);
    input.backend = LiveInputBackend::Ndi;
    input.url = full_name;
    let receiver = super::live::spawn_controlled_live_listeners(vec![input], cfg, control.clone());
    let ready = |publish: &mut dyn FnMut(&mut Device), sender: &mut Device| {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            publish(sender);
            if let Some(input) = control.snapshot().into_iter().find(|input| input.ready) {
                break input;
            }
            assert!(Instant::now() < deadline, "NDI input did not become ready");
        }
    };
    let standby = ready(&mut publish, sender.as_mut().unwrap());
    assert!(!standby.auto_takeover && !standby.selected);
    assert!(matches!(receiver.rx.try_recv(), Err(TryRecvError::Empty)));
    control.select(1, &standby.session, true).unwrap();

    let mut media = [false; 2];
    let deadline = Instant::now() + Duration::from_secs(4);
    while !media.iter().all(|seen| *seen) {
        publish(sender.as_mut().unwrap());
        for event in receiver.rx.try_iter() {
            match event {
                LiveEvent::Video(_, frame, _) => {
                    assert_eq!((frame.width(), frame.height()), (64, 64));
                    media[0] = true;
                }
                LiveEvent::Audio(_, frame) => {
                    assert_eq!(frame.rate(), 48_000);
                    media[1] = true;
                }
                _ => {}
            }
        }
        assert!(
            Instant::now() < deadline,
            "NDI takeover did not forward both tracks"
        );
    }

    drop(sender.take());
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        if matches!(
            receiver.rx.recv_timeout(Duration::from_millis(50)),
            Ok(LiveEvent::Ended(_))
        ) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "NDI signal loss did not end takeover"
        );
    }
    let mut sender = Device::open(
        DeviceBackend::Ndi,
        &name,
        (64, 64),
        ProgramFormat {
            sample_rate: 48_000,
            video_time_base: Rational(1, 25),
            audio_time_base: Rational(1, 48_000),
            audio_layout: ChannelLayout::STEREO,
        },
        || Ok(()),
    )
    .unwrap();
    let recovered = ready(&mut publish, &mut sender);
    assert_ne!(standby.session, recovered.session);
    assert!(!recovered.selected);
    assert!(matches!(receiver.rx.try_recv(), Err(TryRecvError::Empty)));
}
