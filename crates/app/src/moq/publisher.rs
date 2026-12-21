use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, OnceLock, PoisonError},
    time::Duration,
};

use anyhow::{Context, Result};
use tokio::time::{MissedTickBehavior, interval};
use tokio_util::sync::CancellationToken;

use super::{packets::Publisher, relay::RUNTIME};

#[derive(Clone)]
pub struct PublicationStatus {
    pub phase: &'static str,
    pub error: Option<String>,
}

#[derive(Clone, Default)]
pub(crate) struct AudioMeterSource {
    level: Arc<Mutex<Option<ff_engine::AudioLevel>>>,
    loudness: ff_engine::LoudnessMeterControl,
}

impl AudioMeterSource {
    pub(crate) fn new(
        level: Arc<Mutex<Option<ff_engine::AudioLevel>>>,
        loudness: ff_engine::LoudnessMeterControl,
    ) -> Self {
        Self { level, loudness }
    }
}

// Loudness analysis runs only while its MoQ track has subscribers.
struct LoudnessSubscription {
    control: ff_engine::LoudnessMeterControl,
    active: bool,
}

impl LoudnessSubscription {
    fn update(&mut self, active: bool) {
        if active == self.active {
            return;
        }
        if active {
            self.control.subscribe();
        } else {
            self.control.unsubscribe();
        }
        self.active = active;
    }
}

impl Drop for LoudnessSubscription {
    fn drop(&mut self) {
        self.update(false);
    }
}

const AUDIO_LEVEL_INTERVAL: Duration = Duration::from_millis(250);
const AUDIO_LEVEL_TRACK: &str = "audio-level.json";
const LOUDNESS_TRACK: &str = "audio-loudness.json";
pub(super) type StatusSlot = Arc<Mutex<PublicationStatus>>;
static STATUSES: OnceLock<Mutex<BTreeMap<i32, StatusSlot>>> = OnceLock::new();

pub fn status(channel: i32) -> Option<PublicationStatus> {
    let statuses = STATUSES
        .get()?
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let state = statuses
        .get(&channel)?
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    Some(state)
}

/// The packet worker owns media; this handle owns only the auxiliary meter task.
pub struct Attachment {
    stopped: CancellationToken,
    task: Option<tokio::task::JoinHandle<()>>,
    status: StatusSlot,
}

impl Attachment {
    pub async fn finish(mut self) -> Result<()> {
        self.stopped.cancel();
        if let Some(task) = self.task.take() {
            task.await.context("joining MoQ meter publisher")?;
        }
        Ok(())
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        let mut status = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        if status.phase != "failed" {
            status.phase = "stopped";
        }
        self.stopped.cancel();
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

#[derive(Clone)]
pub struct OutputAttachment(Arc<Endpoint>);

struct Endpoint {
    channel: i32,
    audio_level: AudioMeterSource,
    runtime: tokio::runtime::Handle,
    attached: Mutex<Option<Attachment>>,
}

impl std::fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MoqEndpoint")
            .field("channel", &self.channel)
            .finish_non_exhaustive()
    }
}

impl ff_engine::OutputEndpoint for Endpoint {
    fn connect_packets(
        &self,
        streams: &[ff_engine::EncodedStream],
    ) -> Result<Box<dyn ff_engine::PacketSink>> {
        let runtime = RUNTIME
            .get()
            .context("MoQ output requires ffplayout --listen")?;
        self.connect_to_origin(runtime.origin.clone(), streams)
    }

    fn disconnect(&self) {
        // Media has already been drained/joined by the engine. Stop its meter task.
        let attachment = self
            .attached
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(attachment) = attachment
            && let Err(error) = self.runtime.block_on(attachment.finish())
        {
            log::warn!(channel = self.channel; "MoQ meter shutdown: {error:#}");
        }
    }
}

impl Endpoint {
    fn connect_to_origin(
        &self,
        origin: moq_net::origin::Producer,
        streams: &[ff_engine::EncodedStream],
    ) -> Result<Box<dyn ff_engine::PacketSink>> {
        let mut attached = self.attached.lock().unwrap_or_else(PoisonError::into_inner);
        attached.take();
        let route = origin
            .route(
                format!(
                    "{}/{}",
                    super::CHANNEL_NAMESPACE,
                    super::channel_broadcast(self.channel)
                ),
                moq_net::origin::RouteOptions::hidden(),
            )
            .context("creating MoQ broadcast")?;
        let broadcast = route.broadcast();
        let offset = Arc::new(Mutex::new(None));
        let status = Arc::new(Mutex::new(PublicationStatus {
            phase: "starting",
            error: None,
        }));
        // Construct/validate codecs before creating the auxiliary task. Failure
        // leaves no live publication or meter task and can be retried independently.
        let stopped = CancellationToken::new();
        let mut publisher = Publisher::new(
            broadcast.clone(),
            streams,
            offset.clone(),
            status.clone(),
            stopped.clone(),
        )
        .context("initializing MoQ packet publisher")?;
        let mut levels = broadcast
            .create_track(
                AUDIO_LEVEL_TRACK,
                moq_net::track::Info::default()
                    .with_timescale(moq_net::Timescale::MICRO)
                    .with_max_age(Duration::ZERO),
            )
            .context("creating MoQ audio meter track")?;
        let mut loudness = broadcast
            .create_track(
                LOUDNESS_TRACK,
                moq_net::track::Info::default()
                    .with_timescale(moq_net::Timescale::MICRO)
                    .with_max_age(Duration::ZERO),
            )
            .context("creating MoQ loudness track")?;
        publisher.announce(route)?;
        STATUSES
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(self.channel, status.clone());
        let token = stopped.clone();
        let source = self.audio_level.clone();
        let task_status = status.clone();
        let task = self.runtime.spawn(async move {
            let clock = moq_mux::Clock::new();
            let mut demand = LoudnessSubscription {
                control: source.loudness.clone(),
                active: false,
            };
            let mut tick = interval(AUDIO_LEVEL_INTERVAL);
            tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = token.cancelled() => break,
                    _ = tick.tick() => {
                        demand.update(loudness.demand().wanted());
                        let offset = *offset.lock().unwrap_or_else(PoisonError::into_inner);
                        // Meter errors must never interrupt media publication.
                        if let Err(error) = publish_audio_level(&mut levels, &source, offset, &clock) {
                            log::trace!("MoQ audio meter publication failed: {error:#}");
                        }
                        if let Err(error) = publish_loudness(&mut loudness, &source, &clock) {
                            log::trace!("MoQ loudness publication failed: {error:#}");
                        }
                    }
                }
            }
            let _ = levels.finish();
            let _ = loudness.finish();
            let mut state = task_status.lock().unwrap_or_else(PoisonError::into_inner);
            if state.phase != "failed" {
                state.phase = "stopped";
            }
        });
        *attached = Some(Attachment {
            stopped,
            task: Some(task),
            status,
        });
        Ok(Box::new(publisher))
    }
}

impl OutputAttachment {
    pub(crate) fn new(channel: i32, audio_level: AudioMeterSource) -> Self {
        Self(Arc::new(Endpoint {
            channel,
            audio_level,
            runtime: tokio::runtime::Handle::current(),
            attached: Mutex::new(None),
        }))
    }

    pub fn endpoint(&self) -> Arc<dyn ff_engine::OutputEndpoint> {
        self.0.clone()
    }

    pub async fn finish(self) -> Result<()> {
        let attachment = self
            .0
            .attached
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(attachment) = attachment {
            attachment.finish().await?;
        }
        Ok(())
    }
}

fn publish_audio_level(
    track: &mut moq_net::track::Producer,
    source: &AudioMeterSource,
    offset_us: Option<i64>,
    clock: &moq_mux::Clock,
) -> Result<()> {
    // A public player does not subscribe. Do not serialize or retain samples
    // unless a player-page meter is actually consuming this track.
    if !track.demand().wanted() {
        return Ok(());
    }
    let level = *source.level.lock().unwrap_or_else(PoisonError::into_inner);
    let payload = level.map(|level| {
        serde_json::json!({
            "rms_db": level.rms_db,
            "peak_db": level.peak_db,
            "timestamp_us": level.timestamp_us.zip(offset_us).and_then(|(pts, offset)| pts.checked_add(offset)),
        })
    });
    track.write_frame(moq_net::frame::Frame::new(
        clock.now(),
        serde_json::to_vec(&payload)?,
    ))?;

    Ok(())
}

fn publish_loudness(
    track: &mut moq_net::track::Producer,
    source: &AudioMeterSource,
    clock: &moq_mux::Clock,
) -> Result<()> {
    if !track.demand().wanted() {
        return Ok(());
    }
    let payload = source.loudness.metrics().map(|metrics| {
        serde_json::json!({
            "momentary_lufs": metrics.momentary_lufs,
            "short_term_lufs": metrics.short_term_lufs,
            "integrated_lufs": metrics.integrated_lufs,
            "true_peak_dbtp": metrics.true_peak_dbtp,
        })
    });
    track.write_frame(moq_net::frame::Frame::new(
        clock.now(),
        serde_json::to_vec(&payload)?,
    ))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn failed_native_initialization_leaves_no_task_and_can_reconnect() {
        let attachment = OutputAttachment::new(-98766, Default::default());
        let endpoint = attachment.0.clone();
        let (origin, _driver) = moq_net::origin::Producer::new(Default::default());
        let mut streams = vec![
            ff_engine::EncodedStream {
                codec: "h264".into(),
                initialization: vec![],
            },
            ff_engine::EncodedStream {
                codec: "aac".into(),
                initialization: vec![],
            },
        ];
        assert!(
            endpoint
                .connect_to_origin(origin.clone(), &streams)
                .is_err()
        );
        assert!(endpoint.attached.lock().unwrap().is_none());
        streams[1].initialization = vec![0x11, 0x90];
        for _ in 0..2 {
            let mut publisher = endpoint
                .connect_to_origin(origin.clone(), &streams)
                .unwrap();
            publisher
                .write(ff_engine::EncodedFrame {
                    stream: 1,
                    data: &[1, 2],
                    pts_us: -21_333,
                    dts_us: -21_333,
                    duration_us: 21_333,
                })
                .unwrap();
            assert_eq!(status(-98766).unwrap().phase, "running");
            publisher.finish().unwrap();
            drop(publisher);
            let meter = endpoint.attached.lock().unwrap().take().unwrap();
            meter.finish().await.unwrap();
            assert_eq!(status(-98766).unwrap().phase, "stopped");
            assert!(!endpoint.audio_level.loudness.active());
        }
        attachment.finish().await.unwrap();
    }
    struct LocalEndpoint {
        endpoint: Endpoint,
        origin: moq_net::origin::Producer,
        connections: AtomicUsize,
        disconnects: AtomicUsize,
    }
    impl std::fmt::Debug for LocalEndpoint {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("LocalEndpoint").finish_non_exhaustive()
        }
    }
    impl ff_engine::OutputEndpoint for LocalEndpoint {
        fn connect_packets(
            &self,
            streams: &[ff_engine::EncodedStream],
        ) -> Result<Box<dyn ff_engine::PacketSink>> {
            self.connections.fetch_add(1, Ordering::SeqCst);
            self.endpoint
                .connect_to_origin(self.origin.clone(), streams)
        }
        fn disconnect(&self) {
            self.disconnects.fetch_add(1, Ordering::SeqCst);
            ff_engine::OutputEndpoint::disconnect(&self.endpoint);
        }
    }

    #[test]
    fn loudness_demand_is_balanced_on_disconnect_and_publisher_drop() {
        let control = ff_engine::LoudnessMeterControl::default();
        {
            let mut demand = LoudnessSubscription {
                control: control.clone(),
                active: false,
            };
            assert!(!control.active());
            demand.update(true);
            demand.update(true);
            assert!(control.active());
            demand.update(false);
            assert!(!control.active());
            demand.update(true);
        }
        assert!(!control.active());
        // Ending a MoQ subscription must not remove a concurrent SSE subscriber.
        control.subscribe();
        {
            let mut demand = LoudnessSubscription {
                control: control.clone(),
                active: false,
            };
            demand.update(true);
        }
        assert!(control.active());
        control.unsubscribe();
        assert!(!control.active());
    }

    #[tokio::test]
    async fn audio_level_track_is_on_demand_and_carries_current_program_levels() {
        let broadcast = moq_net::broadcast::Producer::new(Default::default());
        let mut track = broadcast
            .create_track(
                AUDIO_LEVEL_TRACK,
                moq_net::track::Info::default()
                    .with_timescale(moq_net::Timescale::MICRO)
                    .with_max_age(Duration::ZERO),
            )
            .unwrap();
        let source = AudioMeterSource::new(
            Arc::new(Mutex::new(Some(ff_engine::AudioLevel {
                rms_db: -24.5,
                peak_db: -6.25,
                timestamp_us: Some(250_000),
            }))),
            Default::default(),
        );
        let clock = moq_mux::Clock::new();
        publish_audio_level(&mut track, &source, Some(10_000_000), &clock).unwrap();
        let mut subscriber = track.subscribe(None);
        assert_eq!(track.largest(), None);
        publish_audio_level(&mut track, &source, Some(10_000_000), &clock).unwrap();
        let mut group = subscriber.recv_group().await.unwrap().unwrap();
        let frame = group.read_frame().await.unwrap().unwrap();
        let value: serde_json::Value = serde_json::from_slice(&frame.payload).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"rms_db": -24.5, "peak_db": -6.25, "timestamp_us": 10_250_000})
        );
        assert!(group.read_frame().await.unwrap().is_none());
        *source.level.lock().unwrap() = None;
        publish_audio_level(&mut track, &source, Some(10_000_000), &clock).unwrap();
        let mut group = subscriber.recv_group().await.unwrap().unwrap();
        let frame = group.read_frame().await.unwrap().unwrap();
        assert_eq!(&frame.payload[..], b"null");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_hevc_publishes_decoder_configuration_and_video_frames() {
        if !ff_engine::ffmpeg_capabilities()
            .encoders
            .iter()
            .any(|codec| codec.name == "libx265")
        {
            eprintln!("libx265 unavailable in this FFmpeg build");
            return;
        }
        native_video("libx265", "hev1", -98771, false, None).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_av1_publishes_decoder_configuration_and_video_frames_with_aac() {
        if ff_engine::ffmpeg_capabilities()
            .encoders
            .iter()
            .any(|codec| codec.name == "libsvtav1")
        {
            native_video(
                "libsvtav1",
                "av01.",
                -98773,
                false,
                Some(HlsTestAudio::Inherited),
            )
            .await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires FFmpeg linked against SVT-AV1 with RTC preset 12 support"]
    async fn native_av1_realtime_publishes_video_frames_with_aac() {
        native_video("libsvtav1", "av01.", -98774, true, None).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_avc_b_frames_publish_reorder_hint_and_presentation_timestamps() {
        native_video("libx264", "avc3", -98772, false, None).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_moq_encodes_opus_while_sharing_hls_video() {
        if ff_engine::ffmpeg_capabilities()
            .encoders
            .iter()
            .any(|codec| codec.name == "libopus")
        {
            native_video(
                "libx264",
                "avc3",
                -98775,
                false,
                Some(HlsTestAudio::SeparateOpus),
            )
            .await;
        }
    }

    enum HlsTestAudio {
        Inherited,
        SeparateOpus,
    }

    async fn native_video(
        encoder: &str,
        codec: &str,
        channel: i32,
        rtc: bool,
        hls_audio: Option<HlsTestAudio>,
    ) {
        let (origin, driver) = moq_net::origin::Producer::new(Default::default());
        let observer = origin.consume();
        let driver = tokio::spawn(moq_net::clock::run(driver));
        let endpoint = Arc::new(LocalEndpoint {
            endpoint: Endpoint {
                channel,
                audio_level: Default::default(),
                runtime: tokio::runtime::Handle::current(),
                attached: Mutex::new(None),
            },
            origin,
            connections: AtomicUsize::new(0),
            disconnects: AtomicUsize::new(0),
        });
        let mut config = ff_engine::OutputConfig::new(160, 90, 25, 48_000);
        config.video_codec = encoder.into();
        config.video_options = ff_engine::video_option_defaults(encoder);
        if rtc {
            config.video_options.insert("rtc".into(), "1".into());
        }

        let preset = match encoder {
            "libx264" => "superfast",
            "libsvtav1" if rtc => "12",
            "libsvtav1" => "10",
            _ => "ultrafast",
        };
        config.video_options.insert("preset".into(), preset.into());
        if encoder == "libx264" {
            config.video_options.insert("tune".into(), "none".into());
        }
        let hls_directory =
            std::env::temp_dir().join(format!("moq-av1-hls-{}", uuid::Uuid::new_v4()));
        let hls_playlist = hls_directory.join("index.m3u8");
        let mut moq = config.clone();
        moq.stream_endpoint = Some(endpoint.clone());

        let encode_opus = matches!(hls_audio, Some(HlsTestAudio::SeparateOpus));

        if encode_opus {
            moq.encode_destination_audio = true;
            moq.audio_codec = "libopus".into();
        }

        if hls_audio.is_some() {
            config
                .muxer_options
                .insert("ffplayout_packager".into(), "native".into());
            config
                .muxer_options
                .insert("hls_segment_type".into(), "fmp4".into());
            moq.encoding_source = Some((1, 0));
            config.destinations.push(ff_engine::OutputDestination {
                id: 1,
                config: config.clone(),
                target: ff_engine::OutputTarget::Hls {
                    playlist: hls_playlist.to_string_lossy().into_owned(),
                    variants: vec![],
                    subtitle: None,
                    segment_seconds: 2,
                    list_size: 6,
                },
            });
        }

        config.destinations.push(ff_engine::OutputDestination {
            id: 5,
            config: moq,
            target: ff_engine::OutputTarget::Stream { url: String::new() },
        });
        let worker = tokio::task::spawn_blocking(move || {
            let status = config.output_status.clone();
            let mut playout = ff_engine::Playout::open_parallel(config, 1.0).unwrap();
            let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests_assets/storage/media_mix/with_audio.mp4");
            assert_eq!(
                playout
                    .play_timed_with_live(
                        media.to_str().unwrap(),
                        None,
                        Some(5.0),
                        None,
                        None,
                        Default::default(),
                        1.0,
                        &mut None
                    )
                    .unwrap(),
                ff_engine::ClipResult::Played
            );
            assert_eq!(
                status.snapshot()[&5].phase,
                "running",
                "{:?}",
                status.snapshot()[&5]
            );
            playout.finish().unwrap();
        });
        tokio::time::timeout(Duration::from_secs(12), async {
            let broadcast = loop {
                if let Ok(broadcast) = observer
                    .request(format!("channels/channel-{channel}.hang"), None)
                    .await
                {
                    break broadcast;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            let mut catalogs = broadcast
                .track("catalog.json")
                .unwrap()
                .subscribe(None)
                .await
                .unwrap();
            let (name, audio) = loop {
                let mut group = catalogs.recv_group().await.unwrap().unwrap();
                let frame = group.read_frame().await.unwrap().unwrap();
                let value: serde_json::Value = serde_json::from_slice(&frame.payload).unwrap();
                if let Some((name, video)) = value["video"]["renditions"]
                    .as_object()
                    .and_then(|renditions| renditions.iter().next())
                {
                    assert!(video["codec"].as_str().unwrap().starts_with(codec));
                    assert_eq!(video["codedWidth"], 160);
                    assert_eq!(video["codedHeight"], 90);
                    assert_eq!(video["optimizeForLatency"], true);
                    if encoder == "libx264"
                        && !video["jitter"].as_f64().is_some_and(|jitter| jitter > 0.0)
                    {
                        continue;
                    }
                    let audio = if encoder == "libsvtav1" || encode_opus {
                        let Some(audio) = value["audio"]["renditions"]["1.audio"].as_object()
                        else {
                            continue;
                        };
                        let expected = if encode_opus { "opus" } else { "mp4a.40.2" };

                        assert_eq!(audio["codec"], expected);
                        assert_eq!(audio["sampleRate"], 48_000);
                        Some(
                            broadcast
                                .track("1.audio")
                                .unwrap()
                                .subscribe(None)
                                .await
                                .unwrap(),
                        )
                    } else {
                        None
                    };
                    break (name.clone(), audio);
                }
            };
            let mut video = broadcast
                .track(&name)
                .unwrap()
                .subscribe(None)
                .await
                .unwrap();
            let mut group = video.recv_group().await.unwrap().unwrap();
            let frame = group.read_frame().await.unwrap().unwrap();
            let media = hang::container::Frame::decode(frame.payload).unwrap();
            assert!(media.payload.len() > 100);
            if let Some(mut audio) = audio {
                let mut later = video.recv_group().await.unwrap().unwrap();
                let frame = later.read_frame().await.unwrap().unwrap();
                let later = hang::container::Frame::decode(frame.payload).unwrap();
                let timestamp = later.timestamp.as_micros().unwrap();

                assert!(timestamp >= media.timestamp.as_micros().unwrap() + 1_900_000);
                assert!(!later.payload.is_empty());
                loop {
                    let mut group = audio.recv_group().await.unwrap().unwrap();
                    let frame = group.read_frame().await.unwrap().unwrap();
                    let audio = hang::container::Frame::decode(frame.payload).unwrap();
                    assert!(!audio.payload.is_empty());
                    if audio.timestamp.as_micros().unwrap() >= timestamp {
                        assert!(audio.timestamp.as_micros().unwrap() - timestamp <= 40_000);
                        break;
                    }
                }
            }
            if encoder == "libx264" {
                let mut times = vec![media.timestamp.as_micros().unwrap()];
                for _ in 0..4 {
                    let frame = group.read_frame().await.unwrap().unwrap();
                    times.push(
                        hang::container::Frame::decode(frame.payload)
                            .unwrap()
                            .timestamp
                            .as_micros()
                            .unwrap(),
                    );
                }
                assert!(
                    times.windows(2).any(|pair| pair[0] > pair[1]),
                    "B-frame PTS ordering was lost: {times:?}"
                );
            }
        })
        .await
        .expect("native video publication missing");
        worker.await.unwrap();
        if hls_audio.is_some() {
            let manifest = std::fs::read_to_string(hls_playlist).unwrap();
            let initialization = manifest
                .lines()
                .find_map(|line| line.strip_prefix("#EXT-X-MAP:URI=\""))
                .and_then(|uri| uri.split_once('"'))
                .map(|(uri, _)| uri)
                .unwrap();
            let initialization = std::fs::read(hls_directory.join(initialization)).unwrap();

            assert!(initialization.windows(4).any(|atom| atom == b"mp4a"));
            assert!(manifest.lines().any(|line| line.ends_with(".m4s")));

            std::fs::remove_dir_all(hls_directory).unwrap();
        }

        assert_eq!(endpoint.connections.load(Ordering::SeqCst), 1);
        assert_eq!(endpoint.disconnects.load(Ordering::SeqCst), 1);
        driver.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shared_hls_and_moq_accept_video_lookahead_across_clip_changes() {
        let directory =
            std::env::temp_dir().join(format!("moq-lookahead-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let (origin, driver) = moq_net::origin::Producer::new(Default::default());
        let observer = origin.consume();
        let driver = tokio::spawn(moq_net::clock::run(driver));
        let endpoint = Arc::new(LocalEndpoint {
            endpoint: Endpoint {
                channel: -98795,
                audio_level: Default::default(),
                runtime: tokio::runtime::Handle::current(),
                attached: Mutex::new(None),
            },
            origin,
            connections: AtomicUsize::new(0),
            disconnects: AtomicUsize::new(0),
        });
        let mut config = ff_engine::OutputConfig::new(1280, 720, 25, 48_000);
        config
            .video_options
            .insert("preset".into(), "faster".into());
        config.video_options.insert("tune".into(), "none".into());
        config.video_options.insert("crf".into(), "23".into());
        let hls = ff_engine::OutputDestination {
            id: 1,
            config: config.clone(),
            target: ff_engine::OutputTarget::Hls {
                playlist: directory.join("index.m3u8").to_string_lossy().into_owned(),
                variants: vec![],
                subtitle: None,
                segment_seconds: 2,
                list_size: 6,
            },
        };
        let mut moq = config.clone();
        moq.encoding_source = Some((1, 0));
        moq.stream_endpoint = Some(endpoint.clone());
        config.destinations = vec![
            hls,
            ff_engine::OutputDestination {
                id: 5,
                config: moq,
                target: ff_engine::OutputTarget::Stream { url: String::new() },
            },
        ];
        let mut worker = tokio::spawn(async move {
            let status = config.output_status.clone();
            let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests_assets/storage/media_mix/with_audio.mp4");
            let playout = ff_engine::AsyncPlayout::open_parallel(config, 1.0)
                .await
                .unwrap();
            for _ in 0..2 {
                playout
                    .play_with_timing_logo_fade_rate_and_audio(
                        media.to_str().unwrap(),
                        None,
                        Some(6.0),
                        None,
                        None,
                        Default::default(),
                        1.0,
                    )
                    .await
                    .unwrap();
                for id in [1, 5] {
                    assert_eq!(
                        status.snapshot()[&id].phase,
                        "running",
                        "{:?}",
                        status.snapshot()[&id]
                    );
                }
            }
            playout.finish().await.unwrap();
        });
        let consumer = tokio::spawn(async move {
            let broadcast = loop {
                if let Ok(broadcast) = observer.request("channels/channel--98795.hang", None).await
                {
                    break broadcast;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            let mut counts = tokio::task::JoinSet::new();
            for name in ["0.video", "1.audio"] {
                let mut track = broadcast
                    .track(name)
                    .unwrap()
                    .subscribe(None)
                    .await
                    .unwrap();
                counts.spawn(async move {
                    let mut count = 0;
                    while let Some(mut group) = track.recv_group().await.unwrap() {
                        while group.read_frame().await.unwrap().is_some() {
                            count += 1;
                        }
                    }
                    count
                });
            }
            let mut result = vec![];
            while let Some(count) = counts.join_next().await {
                result.push(count.unwrap());
            }
            result
        });
        if let Ok(result) = tokio::time::timeout(Duration::from_secs(25), &mut worker).await {
            result.unwrap();
        } else {
            // Aborting this async owner drops AsyncPlayout, which requests
            // engine shutdown. No non-cancellable Tokio blocking task remains.
            worker.abort();
            let _ = worker.await;
            consumer.abort();
            let _ = consumer.await;
            driver.abort();
            let _ = driver.await;
            panic!("lookahead playout did not finish within 25 seconds");
        }
        let counts = tokio::time::timeout(Duration::from_secs(3), consumer)
            .await
            .unwrap()
            .unwrap();
        assert!(
            counts.iter().all(|count| *count > 200),
            "received frame counts: {counts:?}"
        );
        assert_eq!(endpoint.connections.load(Ordering::SeqCst), 1);
        assert!(
            std::fs::read_to_string(directory.join("index.m3u8"))
                .unwrap()
                .contains(".ts")
        );
        driver.abort();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn hls_and_moq_can_toggle_independently_with_a_shared_encoder() {
        use ff_engine::{
            HlsSubtitle, LogoFade, OutputConfig, OutputDestination, OutputTarget, Playout,
            StreamType,
        };

        let directory =
            std::env::temp_dir().join(format!("moq-live-output-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let media = directory.join("clip.mp4");
        std::fs::copy(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests_assets/storage/media_mix/with_audio.mp4"),
            &media,
        )
        .unwrap();
        std::fs::write(
            media.with_extension("vtt"),
            "WEBVTT\n\n00:00:00.000 --> 00:00:20.000\nShared encoder remains active\n",
        )
        .unwrap();
        let (origin, driver) = moq_net::origin::Producer::new(Default::default());
        let driver = tokio::spawn(moq_net::clock::run(driver));
        let endpoint = Arc::new(LocalEndpoint {
            endpoint: Endpoint {
                channel: -98770,
                audio_level: Default::default(),
                runtime: tokio::runtime::Handle::current(),
                attached: Mutex::new(None),
            },
            origin,
            connections: AtomicUsize::new(0),
            disconnects: AtomicUsize::new(0),
        });
        let observer = endpoint.origin.consume();
        let measured_level = endpoint.endpoint.audio_level.level.clone();
        let mut config = OutputConfig::new(160, 90, 25, 48_000);
        config.loudness_meter_control = endpoint.endpoint.audio_level.loudness.clone();
        config.audio_level_callback = Some(ff_engine::AudioLevelCallback::new(move |level| {
            *measured_level.lock().unwrap() = Some(level);
        }));
        config.stream_type = StreamType::Custom;
        config.stream_format = "mpegts".into();
        config
            .video_options
            .insert("preset".into(), "ultrafast".into());
        config
            .video_options
            .insert("tune".into(), "zerolatency".into());
        config.encoding_revision = "hls-owner".into();
        let mut hls = OutputDestination {
            id: 1,
            config: config.clone(),
            target: OutputTarget::Hls {
                playlist: directory.join("index.m3u8").to_string_lossy().into_owned(),
                variants: vec![],
                subtitle: Some(HlsSubtitle {
                    name: "Subtitles".into(),
                    language: "en".into(),
                    default: false,
                }),
                segment_seconds: 1,
                list_size: 6,
            },
        };
        hls.config.delivery_enabled = false;
        let mut borrowed = config.clone();
        borrowed.encoding_source = Some((1, 0));
        borrowed.stream_endpoint = Some(endpoint.clone());
        let moq = OutputDestination {
            id: 5,
            config: borrowed,
            target: OutputTarget::Stream { url: String::new() },
        };
        config.destinations = vec![hls.clone(), moq.clone()];
        let worker_directory = directory.clone();
        let worker = tokio::task::spawn_blocking(move || {
            let status = config.output_status.clone();
            let mut playout = Playout::open_parallel(config, 1.0).unwrap();
            for round in 0..4 {
                if round == 1 {
                    hls.config.delivery_enabled = true;
                    status
                        .update_outputs(vec![hls.clone(), moq.clone()])
                        .unwrap();
                } else if round == 2 {
                    status.update_outputs(vec![hls.clone()]).unwrap();
                } else if round == 3 {
                    status
                        .update_outputs(vec![hls.clone(), moq.clone()])
                        .unwrap();
                }
                assert_eq!(
                    playout
                        .play_timed_with_live(
                            media.to_str().unwrap(),
                            Some(1.0),
                            Some(2.0),
                            None,
                            media.to_str(),
                            LogoFade::default(),
                            1.0,
                            &mut None
                        )
                        .unwrap(),
                    ff_engine::ClipResult::Played
                );
                assert_eq!(
                    endpoint.connections.load(Ordering::SeqCst),
                    if round == 3 { 2 } else { 1 }
                );
                if round >= 2 {
                    assert_eq!(endpoint.disconnects.load(Ordering::SeqCst), 1);
                }
                if round >= 1 {
                    assert_eq!(status.snapshot()[&1].phase, "running");
                    assert!(worker_directory.join("index.m3u8").exists());
                }
                assert_eq!(
                    status.snapshot()[&5].phase,
                    if round == 2 { "stopped" } else { "running" },
                    "MoQ status error: {:?}",
                    status.snapshot()[&5].error
                );
            }
            playout.finish().unwrap();
            assert_eq!(endpoint.disconnects.load(Ordering::SeqCst), 2);
        });
        // Exercise the actual encoder -> paced delivery -> native MoQ tracks mapping.
        // The meter must name the same timeline as the imported AAC, not process uptime.
        let observation = tokio::spawn(tokio::time::timeout(Duration::from_secs(6), async move {
            let broadcast = loop {
                if let Ok(broadcast) = observer.request("channels/channel--98770.hang", None).await
                {
                    break broadcast;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            let mut catalogs = broadcast
                .track("catalog.json")
                .unwrap()
                .subscribe(None)
                .await
                .unwrap();
            let audio_name = loop {
                let mut group = catalogs.recv_group().await.unwrap().unwrap();
                let frame = group.read_frame().await.unwrap().unwrap();
                let value: serde_json::Value = serde_json::from_slice(&frame.payload).unwrap();
                let Some(video) = value["video"]["renditions"]
                    .as_object()
                    .and_then(|renditions| renditions.values().next())
                else {
                    continue;
                };
                assert_eq!(video["optimizeForLatency"], true);
                assert_eq!(video["codedWidth"], 160);
                assert_eq!(video["codedHeight"], 90);
                if let Some(name) = value["audio"]["renditions"]
                    .as_object()
                    .and_then(|renditions| renditions.keys().next())
                {
                    break name.clone();
                }
            };
            let mut audio = broadcast
                .track(&audio_name)
                .unwrap()
                .subscribe(None)
                .await
                .unwrap();
            let mut loudness = broadcast
                .track(LOUDNESS_TRACK)
                .unwrap()
                .subscribe(None)
                .await
                .unwrap();
            let mut meter = broadcast
                .track(AUDIO_LEVEL_TRACK)
                .unwrap()
                .subscribe(None)
                .await
                .unwrap();
            let timestamp = loop {
                let mut group = meter.recv_group().await.unwrap().unwrap();
                let frame = group.read_frame().await.unwrap().unwrap();
                let value: serde_json::Value = serde_json::from_slice(&frame.payload).unwrap();
                if let Some(timestamp) = value["timestamp_us"].as_u64() {
                    break timestamp;
                }
            };
            // The meter publishes the latest measurement; the subscription
            // can start in an earlier AAC group. Match against that position
            // in the media, independently of when the observer was scheduled.
            let timestamp = u128::from(timestamp);
            let matching_audio = 'audio: loop {
                let mut group = audio.recv_group().await.unwrap().unwrap();

                while let Some(frame) = group.read_frame().await.unwrap() {
                    let pts = frame.timestamp.as_micros().unwrap();

                    if pts >= timestamp {
                        break 'audio pts;
                    }
                }
            };

            assert!(
                matching_audio - timestamp <= 100_000,
                "meter PTS {timestamp} µs, next AAC PTS {matching_audio} µs"
            );

            loop {
                let mut group = loudness.recv_group().await.unwrap().unwrap();
                let frame = group.read_frame().await.unwrap().unwrap();
                let value: serde_json::Value = serde_json::from_slice(&frame.payload).unwrap();
                if value["short_term_lufs"].as_f64().is_some() {
                    break;
                }
            }
        }));
        let observation = observation.await;
        let delivery = worker.await;

        driver.abort();
        std::fs::remove_dir_all(directory).unwrap();
        observation
            .unwrap()
            .expect("synchronized audio meter was not published");
        delivery.unwrap();
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shared_hls_and_moq_write_media_after_seeking_inside_a_subtitle() {
        use ff_engine::{
            HlsSubtitle, LogoFade, OutputConfig, OutputDestination, OutputTarget, Playout,
            StreamType,
        };
        use std::path::Path;

        let directory = std::env::temp_dir().join(format!("hls-moq-vtt-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let media = directory.join("clip.mp4");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_mix/av_sync.mp4");
        std::fs::copy(fixture, &media).unwrap();
        std::fs::write(
            media.with_extension("vtt"),
            "WEBVTT\n\n00:00:00.000 --> 00:00:20.000\nCue spanning the seek point\n",
        )
        .unwrap();
        let (origin, driver) = moq_net::origin::Producer::new(Default::default());
        let driver = tokio::spawn(moq_net::clock::run(driver));
        let endpoint = Arc::new(LocalEndpoint {
            endpoint: Endpoint {
                channel: -98768,
                audio_level: Default::default(),
                runtime: tokio::runtime::Handle::current(),
                attached: Mutex::new(None),
            },
            origin,
            connections: AtomicUsize::new(0),
            disconnects: AtomicUsize::new(0),
        });
        let mut config = OutputConfig::new(320, 180, 25, 48000);
        config
            .video_options
            .insert("preset".into(), "ultrafast".into());
        config.stream_type = StreamType::Custom;
        config.stream_format = "mpegts".into();
        config.destinations.push(OutputDestination {
            id: 1,
            config: config.clone(),
            target: OutputTarget::Hls {
                playlist: directory.join("index.m3u8").to_string_lossy().into_owned(),
                variants: vec![],
                subtitle: Some(HlsSubtitle {
                    name: "Subtitles".into(),
                    language: "en".into(),
                    default: false,
                }),
                segment_seconds: 2,
                list_size: 6,
            },
        });
        let mut borrowed = config.clone();
        borrowed.destinations.clear();
        borrowed.encoding_source = Some((1, 0));
        borrowed.stream_endpoint = Some(endpoint.clone());
        config.destinations.push(OutputDestination {
            id: 5,
            config: borrowed,
            target: OutputTarget::Stream { url: String::new() },
        });
        let status = config.output_status.clone();
        let output_directory = directory.clone();
        let worker = tokio::task::spawn_blocking(move || {
            let mut playout = Playout::open_parallel(config, 1.0).unwrap();
            let result = playout
                .play_timed_with_live(
                    media.to_str().unwrap(),
                    Some(12.0),
                    Some(6.0),
                    None,
                    media.to_str(),
                    LogoFade::default(),
                    1.0,
                    &mut None,
                )
                .unwrap();
            assert_eq!(result, ff_engine::ClipResult::Played);
            // Check before finish: flushing a broken mux on shutdown can conceal
            // that the live playlist never received any media during playback.
            assert!(
                std::fs::read_dir(&output_directory)
                    .unwrap()
                    .flatten()
                    .any(|entry| {
                        entry
                            .path()
                            .extension()
                            .is_some_and(|extension| extension == "ts")
                            && entry.metadata().unwrap().len() > 0
                    }),
                "HLS did not write live video segments"
            );
            for id in [1, 5] {
                assert_eq!(status.snapshot()[&id].phase, "running");
            }

            let playlist = output_directory.join("index.m3u8");
            let before = std::fs::read_to_string(&playlist).unwrap();
            std::fs::remove_file(media.with_extension("vtt")).unwrap();
            assert_eq!(
                playout
                    .play_timed_with_live(
                        media.to_str().unwrap(),
                        None,
                        Some(6.0),
                        None,
                        media.to_str(),
                        LogoFade::default(),
                        1.0,
                        &mut None,
                    )
                    .unwrap(),
                ff_engine::ClipResult::Played
            );
            assert_ne!(std::fs::read_to_string(playlist).unwrap(), before);
            for id in [1, 5] {
                assert_eq!(status.snapshot()[&id].phase, "running");
            }

            playout.finish().unwrap();
        });
        worker.await.unwrap();
        assert_eq!(endpoint.connections.load(Ordering::SeqCst), 1);
        assert_eq!(endpoint.disconnects.load(Ordering::SeqCst), 1);
        driver.abort();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "real-time MoQ playback with 16 rapid playlist skips"]
    async fn moq_opus_and_shared_video_keep_their_program_clock_after_navigation() {
        use ff_engine::{
            AsyncPlayout, ClipPlaybackOptions, ClipResult, OutputConfig, OutputDestination,
            OutputTarget,
        };

        let directory = tempfile::tempdir().unwrap();
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_mix/av_sync.mp4")
            .to_string_lossy()
            .into_owned();
        let channel = -98776;
        let (origin, driver) = moq_net::origin::Producer::new(Default::default());
        let observer = origin.consume();
        let driver = tokio::spawn(moq_net::clock::run(driver));
        let endpoint = Arc::new(LocalEndpoint {
            endpoint: Endpoint {
                channel,
                audio_level: Default::default(),
                runtime: tokio::runtime::Handle::current(),
                attached: Mutex::new(None),
            },
            origin,
            connections: AtomicUsize::new(0),
            disconnects: AtomicUsize::new(0),
        });
        let mut config = OutputConfig::new(160, 90, 25, 48_000);
        config
            .video_options
            .insert("preset".into(), "veryfast".into());
        config.video_options.insert("tune".into(), "none".into());
        config
            .muxer_options
            .insert("ffplayout_packager".into(), "native".into());
        let mut moq = config.clone();
        moq.encoding_source = Some((1, 0));
        moq.stream_endpoint = Some(endpoint.clone());
        moq.encode_destination_audio = true;
        moq.audio_codec = "libopus".into();
        config.destinations = vec![
            OutputDestination {
                id: 1,
                config: config.clone(),
                target: OutputTarget::Hls {
                    playlist: directory
                        .path()
                        .join("index.m3u8")
                        .to_string_lossy()
                        .into_owned(),
                    variants: vec![],
                    subtitle: None,
                    segment_seconds: 2,
                    list_size: 16,
                },
            },
            OutputDestination {
                id: 5,
                config: moq,
                target: OutputTarget::Stream { url: String::new() },
            },
        ];
        let playout = AsyncPlayout::open_parallel(config, 1.0).await.unwrap();
        let control = playout.playback_control();

        tokio::time::timeout(Duration::from_secs(30), async {
            let read = async {
                let broadcast = loop {
                    if let Ok(broadcast) = observer.request(format!("channels/channel-{channel}.hang"), None).await {
                        break broadcast;
                    }

                    tokio::time::sleep(Duration::from_millis(5)).await;
                };
                let mut readers = tokio::task::JoinSet::new();

                for (name, kind) in [("0.video", moq_mux::container::Kind::Video), ("1.audio", moq_mux::container::Kind::Audio)] {
                    let mut track = broadcast.track(name).unwrap().subscribe(None).await.unwrap();

                    readers.spawn(async move {
                        let mut frames = Vec::new();

                        while let Some(group) = track.recv_group().await.unwrap() {
                            let wire = moq_mux::catalog::hang::Wire::legacy(kind);
                            let mut group = moq_mux::container::GroupConsumer::new(group, wire);

                            while let Some(frame) = group.read().await.unwrap() {
                                frames.push((frame.timestamp.as_micros().unwrap(), std::time::Instant::now()));
                            }
                        }

                        (name, frames)
                    });
                }

                let mut ranges = Vec::new();

                while let Some(result) = readers.join_next().await {
                    let (name, frames) = result.unwrap();
                    assert!(frames.len() > 100, "{name}: {} packets", frames.len());
                    let arrival_gap = frames.windows(2).map(|p| p[1].1.duration_since(p[0].1)).max().unwrap();
                    let mut pts: Vec<_> = frames.into_iter().map(|(pts, _)| pts).collect();
                    // Video arrives in decode order when the encoder uses B-frames.
                    pts.sort_unstable();
                    let pts_gap = pts.windows(2).map(|p| p[1] - p[0]).max().unwrap();
                    eprintln!("{name}: {} packets, maximum PTS gap {pts_gap} us, maximum arrival gap {arrival_gap:?}", pts.len());
                    assert!(pts_gap <= 100_000, "{name} PTS gap {pts_gap} us");
                    ranges.push((pts[0], *pts.last().unwrap()));
                }

                assert_eq!(ranges.len(), 2);
                let start_delta = ranges[0].0.abs_diff(ranges[1].0);
                let end_delta = ranges[0].1.abs_diff(ranges[1].1);
                eprintln!("A/V PTS start delta {start_delta} us, end delta {end_delta} us");
                assert!(start_delta <= 100_000 && end_delta <= 100_000, "{ranges:?}");
            };
            let play = async {
                const SKIPS: usize = 16;
                let mut next_skip = tokio::time::Instant::now() + Duration::from_secs(4);

                for round in 0..=SKIPS {
                    let seek = if round % 2 == 0 { 0.0 } else { 4.0 + round as f64 };

                    let clip = playout.play_clip(&media, ClipPlaybackOptions {
                        seek_seconds: Some(seek),
                        duration_seconds: Some(if round == SKIPS { 5.0 } else { 6.0 }),
                        ..Default::default()
                    });

                    if round == SKIPS {
                        assert_eq!(clip.await.unwrap(), ClipResult::Played);
                    } else {
                        let (result, ()) = tokio::join!(clip, async {
                            tokio::time::sleep_until(next_skip).await;
                            control.begin_navigation().unwrap().commit();
                            next_skip += Duration::from_millis(500);
                        });
                        assert_eq!(result.unwrap(), ClipResult::Skipped, "round {round}");
                    }
                }

                playout.finish().await.unwrap();
            };

            tokio::join!(play, read);
        })
        .await
        .expect("navigation and MoQ playback timed out");

        assert_eq!(endpoint.connections.load(Ordering::SeqCst), 1);
        assert_eq!(endpoint.disconnects.load(Ordering::SeqCst), 1);
        driver.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shared_hls_and_moq_preserve_timing_through_repeated_subtitle_transitions() {
        use ff_engine::{
            AsyncPlayout, ClipResult, HlsSubtitle, OutputConfig, OutputDestination, OutputTarget,
        };
        use std::{collections::BTreeMap, path::Path};

        const CLIPS: usize = 12;
        const CLIP_SECONDS: f64 = 3.0;
        let directory =
            std::env::temp_dir().join(format!("moq-transitions-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_mix/av_sync.mp4");
        let captioned = directory.join("captioned.mp4");
        let plain = directory.join("plain.mp4");
        std::fs::copy(&fixture, &captioned).unwrap();
        std::fs::copy(&fixture, &plain).unwrap();
        let (origin, driver) = moq_net::origin::Producer::new(Default::default());
        let observer = origin.consume();
        let driver = tokio::spawn(moq_net::clock::run(driver));
        let endpoint = Arc::new(LocalEndpoint {
            endpoint: Endpoint {
                channel: -98769,
                audio_level: Default::default(),
                runtime: tokio::runtime::Handle::current(),
                attached: Mutex::new(None),
            },
            origin,
            connections: AtomicUsize::new(0),
            disconnects: AtomicUsize::new(0),
        });
        let mut config = OutputConfig::new(160, 90, 25, 48_000);
        config
            .video_options
            .insert("preset".into(), "ultrafast".into());
        config
            .video_options
            .insert("tune".into(), "zerolatency".into());
        let hls = OutputDestination {
            id: 1,
            config: config.clone(),
            target: OutputTarget::Hls {
                playlist: directory.join("index.m3u8").to_string_lossy().into_owned(),
                variants: vec![],
                subtitle: Some(HlsSubtitle {
                    name: "Subtitles".into(),
                    language: "en".into(),
                    default: false,
                }),
                segment_seconds: 1,
                list_size: 64,
            },
        };
        let mut borrowed = config.clone();
        borrowed.encoding_source = Some((1, 0));
        borrowed.stream_endpoint = Some(endpoint.clone());
        config.destinations = vec![
            hls,
            OutputDestination {
                id: 5,
                config: borrowed,
                target: OutputTarget::Stream { url: String::new() },
            },
        ];
        let status = config.output_status.clone();
        let worker = tokio::spawn(async move {
            let playout = AsyncPlayout::open_parallel(config, 1.0).await.unwrap();
            for round in 0..CLIPS {
                // Alternate actual sidecars and missing sidecars. Bad cues must
                // not disconnect either destination or discard the valid cue.
                let (media, seek) = if round % 2 == 0 {
                    std::fs::write(captioned.with_extension("vtt"), format!(
                        "WEBVTT\n\n00:00:10.000 --> 00:01:00.000\nCaption round {round}\n\n00:00:13.000 --> 00:00:13.000\nInvalid cue\n"
                    )).unwrap();
                    (&captioned, 12.0)
                } else {
                    (&plain, 0.5)
                };
                assert_eq!(
                    playout
                        .play_with_timing_logo_fade_rate_and_audio(
                            media.to_string_lossy(),
                            Some(seek),
                            Some(CLIP_SECONDS),
                            None,
                            Some(media.to_string_lossy().into_owned()),
                            Default::default(),
                            1.0,
                        )
                        .await
                        .unwrap(),
                    ClipResult::Played
                );
                for id in [1, 5] {
                    assert_eq!(
                        status.snapshot()[&id].phase,
                        "running",
                        "round {round}: {:?}",
                        status.snapshot()
                    );
                }
            }
            playout.finish().await.unwrap();
        });
        let consumer = tokio::spawn(async move {
            let broadcast = loop {
                if let Ok(broadcast) = observer.request("channels/channel--98769.hang", None).await
                {
                    break broadcast;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            };
            let mut readers = tokio::task::JoinSet::new();
            for name in ["0.video", "1.audio"] {
                let mut track = broadcast
                    .track(name)
                    .unwrap()
                    .subscribe(None)
                    .await
                    .unwrap();
                readers.spawn(async move {
                    let mut timestamps = Vec::new();
                    while let Some(group) = track.recv_group().await.unwrap() {
                        // The video wire stream also contains empty duration
                        // markers at group boundaries; read actual media frames.
                        let kind = if name == "0.video" {
                            moq_mux::container::Kind::Video
                        } else {
                            moq_mux::container::Kind::Audio
                        };
                        let container = moq_mux::catalog::hang::Wire::legacy(kind);
                        let mut group = moq_mux::container::GroupConsumer::new(group, container);
                        while let Some(frame) = group.read().await.unwrap() {
                            timestamps.push(frame.timestamp.as_micros().unwrap());
                        }
                    }
                    assert!(
                        timestamps.windows(2).all(|pair| pair[0] < pair[1]),
                        "{name} timestamps regressed: {:?}",
                        timestamps
                            .windows(2)
                            .filter(|pair| pair[0] >= pair[1])
                            .take(8)
                            .collect::<Vec<_>>()
                    );
                    assert!(
                        timestamps.len() > 800,
                        "{name}: only {} frames",
                        timestamps.len()
                    );
                    assert!(timestamps.last().unwrap() - timestamps[0] > 34_000_000);
                    *timestamps.last().unwrap()
                });
            }
            let video = readers.join_next().await.unwrap().unwrap();
            let audio = readers.join_next().await.unwrap().unwrap();
            assert!(
                video.abs_diff(audio) < 100_000,
                "A/V tails differ: {video}, {audio}"
            );
        });
        let mut worker = worker;
        match tokio::time::timeout(Duration::from_secs(75), &mut worker).await {
            Ok(result) => result.unwrap(),
            Err(_) => {
                worker.abort();
                consumer.abort();
                driver.abort();
                panic!("repeated clip transitions stalled");
            }
        }
        tokio::time::timeout(Duration::from_secs(5), consumer)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(endpoint.connections.load(Ordering::SeqCst), 1);
        assert_eq!(endpoint.disconnects.load(Ordering::SeqCst), 1);
        // Live HLS deliberately omits ENDLIST. Read a finite snapshot after
        // shutdown so ffprobe neither waits for more segments nor skips history.
        let final_playlist = directory.join("finished.m3u8");
        std::fs::write(
            &final_playlist,
            format!(
                "{}\n#EXT-X-ENDLIST\n",
                std::fs::read_to_string(directory.join("index.m3u8")).unwrap()
            ),
        )
        .unwrap();
        let probe = std::process::Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_packets",
                "-show_entries",
                "packet=codec_type,stream_index,dts_time",
                "-of",
                "json",
            ])
            .arg(&final_playlist)
            .output()
            .unwrap();
        assert!(
            probe.status.success(),
            "{}",
            String::from_utf8_lossy(&probe.stderr)
        );
        let packets: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
        let mut last = BTreeMap::new();
        let mut video_frames = 0;
        for packet in packets["packets"].as_array().unwrap() {
            if let Some(dts) = packet["dts_time"].as_str() {
                let dts = dts.parse::<f64>().unwrap();
                let stream = packet["stream_index"].as_u64().unwrap();
                if let Some(previous) = last.insert(stream, dts) {
                    assert!(dts >= previous, "HLS track {stream} DTS regressed");
                }
            }
            video_frames += usize::from(packet["codec_type"] == "video");
        }
        assert_eq!(
            video_frames,
            CLIPS * 75,
            "HLS lost video across clip boundaries"
        );
        let captions = std::fs::read_dir(&directory)
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "vtt"))
            .filter(|entry| entry.path().file_name().unwrap() != "captioned.vtt")
            .map(|entry| std::fs::read_to_string(entry.path()).unwrap())
            .collect::<String>();
        for round in (0..CLIPS).step_by(2) {
            assert!(
                captions.contains(&format!("Caption round {round}")),
                "missing captions for round {round}"
            );
        }
        assert!(!captions.contains("Invalid cue"));
        driver.abort();
        std::fs::remove_dir_all(directory).unwrap();
    }
}
