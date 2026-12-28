use std::{
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

#[cfg(feature = "tokio")]
use std::thread::{self, JoinHandle};

use anyhow::{Context, Result, anyhow};

// GPU rendering takes precedence when both desktop backends are enabled.
#[cfg(all(feature = "desktop-cpu", feature = "desktop-gpu"))]
use softbuffer as _;

// This feature's dependency is used by the live_transcription example.
#[cfg(feature = "transcription-example")]
use transcribe_rs as _;

#[cfg(feature = "tokio")]
use tokio::sync::{mpsc, oneshot};

mod analysis;
mod audio_mixer;
mod benchmark;
mod control_live;
mod control_playback;
mod graphics;
mod input;
#[cfg(feature = "desktop-base")]
mod loudness_preview;
pub mod media_preview;
mod output;
mod playout;
mod utils;

pub use analysis::audio_level::{AudioFrameCallback, AudioLevel, AudioLevelCallback};
pub use analysis::loudness::{LoudnessMeterControl, LoudnessMetrics};
use audio_mixer::program::{ProgramAudioOutput, ProgramAudioState};
pub use audio_mixer::{
    AudioEffectsControl, BufferedLoudnessAnalysis, LiveDynamicsProcessor, LiveLoudnessConfig,
    LiveLoudnessControl, LiveLoudnessMeasurement, LiveLoudnessMetrics, LiveLoudnessProcessor,
    LoudnessScope,
};
pub use control_live::{
    LiveIngestControl, LiveInputStatus, LiveListenerFailure, LiveListenerHealth, LiveListenerPhase,
};
pub use control_playback::{LiveSession, NavigationBlocked, PlaybackControl, PlaylistNavigation};
pub use ff_devices::capture::discover as discover_capture_devices;
pub use ff_devices::{
    DeckLinkDevice, DeviceRuntimePaths, configure_device_runtimes, decklink_devices,
    decklink_supports_rate,
};
pub use ff_hls::SHARED_AUDIO_NAME as HLS_SHARED_AUDIO_NAME;
pub use ff_hls::SURROUND_AUDIO_NAME as HLS_SURROUND_AUDIO_NAME;
pub use ff_hls::http::{HlsHttpAuth, parse_hls_http_directory};
pub use graphics::clip::{ClipGraphics, ClipGraphicsPreparation};
pub use graphics::logo_control::LogoControl;
pub use graphics::manual::{ManualChange, ManualGraphics};
pub use input::live::{
    DEFAULT_LIVE_IDLE_TIMEOUT_MS, LiveIdleTimeout, LiveInputBackend, LiveListenerConfig,
    LiveReceiver, live_protocol_available, spawn_live_listeners, spawn_rtmp_listener,
};
use input::live::{LiveEnded, LiveOverrideOutput};
#[cfg(all(feature = "desktop-base", feature = "tokio"))]
pub use output::desktop::thread::run_on_main_thread as run_desktop_on_main_thread;
pub use output::forwarding::ForwardMode;
pub use output::parallel::CopyTracks;
pub use output::parallel::{
    DeviceBackend, EncodedFrame, EncodedStream, OutputDestination, OutputEndpoint, OutputState,
    OutputStatus, OutputTarget, OwnedEncodedFrame, PacketSink,
};
pub use output::resolved_variant_playlist_path;
pub use output::stream_copy::{CopyTarget, FolderClipResult, StreamCopy};
use output::{FrameOutput, Output, PlaybackStopped};
use playout::{
    FallbackEnd, PlaybackRestart, PlaybackSkipped, Timeline, write_fallback, write_fallback_until,
};
pub use utils::source::SourceInputOptions;
pub use utils::{
    clock,
    config::{
        AudioOptions, AudioOutputMode, AudioTrackSettings, DesktopControlCallback,
        DesktopControlCommand, EncodingConfig, HlsCopyAudioTrack, HlsSubtitle, HlsVariant,
        HlsVariantFormat, LogLevel, LogoConfig, OutputConfig, OutputSize, ProgramAudioLayout,
        RecordingConfig, RecordingEncodeConfig, RgbaColor, StreamType, TextBackgroundConfig,
        TextConfig, TextOverlayState, TextPosition, TextScroll, TextWeight, VideoOptionChoice,
        VideoOptionKind, VideoOptionSpec, VideoOptionVisibility, VideoOptions,
        audio_codec_uses_bitrate, program_frame_rate, validate_audio_options,
        validate_audio_options_for_layout, validate_input_protocol_options,
        validate_live_demuxer_options, validate_output_metadata, validate_output_protocol_options,
        validate_video_options, video_codec_uses_bitrate, video_option_defaults,
        video_option_specs,
    },
    ffmpeg_capabilities::{
        FfmpegCapabilities, FfmpegCodec, FfmpegFeatureSet, FfmpegMediaType, FfmpegMuxer,
        FfmpegOutputTarget, ffmpeg_capabilities, native_hls_copy_uses_fmp4, native_hls_uses_fmp4,
        validate_muxer_options,
    },
    helper::is_live_input,
    logging,
    logging::{clear_channel_ingest_log_level, set_ingest_log_level},
    media_info::{
        AudioStream as EngineAudioStream, MediaInfo, MediaProbe as EngineMediaProbe, ProbeFormat,
        SilenceDetection, VideoStream as EngineVideoStream, detect_audio_silence,
        detect_audio_silence_with_cancel, detect_source_audio_silence_with_cancel,
        print_media_info, probe_media, probe_media_info, probe_media_with_options,
    },
};

pub fn available_font_families() -> Vec<String> {
    graphics::text_adapter::available_font_families()
}

/// Sets the report interval for the optional `processing-bench` feature.
/// Has no effect when that feature is disabled.
pub fn set_processing_bench_interval(interval: Duration) {
    benchmark::set_report_interval(interval);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipResult {
    Played,
    Skipped,
    LiveEnded,
    Fallback { reason: String },
    Stopped,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LogoFade {
    pub fade_in: bool,
    pub fade_out: bool,
}

/// Per-occurrence playback options. Graphics must be prepared before submitting
/// playback; omitting them preserves the existing logo/text-only path.
pub struct ClipPlaybackOptions {
    pub input_options: SourceInputOptions,
    pub seek_seconds: Option<f64>,
    pub duration_seconds: Option<f64>,
    /// For an empty source, fill the program clock up to this deadline.
    pub fallback_deadline: Option<Instant>,
    pub external_audio_path: Option<String>,
    pub subtitles_media_path: Option<String>,
    pub logo_fade: LogoFade,
    pub playout_rate: f64,
    pub graphics: Option<ClipGraphics>,
}

impl Default for ClipPlaybackOptions {
    fn default() -> Self {
        Self {
            input_options: SourceInputOptions::default(),
            seek_seconds: None,
            duration_seconds: None,
            fallback_deadline: None,
            external_audio_path: None,
            subtitles_media_path: None,
            logo_fade: LogoFade::default(),
            playout_rate: 1.0,
            graphics: None,
        }
    }
}

pub struct Playout {
    config: OutputConfig,
    output: Output,
    program_audio: ProgramAudioState,
    program_graphics: graphics::source::ProgramGraphicsState,
    timeline: Timeline,
    fallback_duration: f64,
    playback_control: PlaybackControl,
}

#[derive(Clone)]
pub struct HlsHealth {
    last_muxed_at: Arc<Mutex<Instant>>,
}

impl HlsHealth {
    pub(crate) fn new() -> Self {
        Self {
            last_muxed_at: Arc::new(Mutex::new(Instant::now())),
        }
    }

    pub fn last_muxed_age(&self) -> Duration {
        self.last_muxed_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .elapsed()
    }

    pub(crate) fn mark_muxed(&self) {
        *self
            .last_muxed_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }
}

#[derive(Clone)]
struct PlayOptions<'a> {
    input_options: &'a SourceInputOptions,
    seek_seconds: Option<f64>,
    duration_seconds: Option<f64>,
    fallback_end: Option<FallbackEnd>,
    external_audio_path: Option<&'a str>,
    subtitles_media_path: Option<&'a str>,
    logo_fade: LogoFade,
    graphics: Option<ClipGraphics>,
}

#[cfg(feature = "tokio")]
pub struct AsyncPlayout {
    commands: mpsc::Sender<AsyncCommand>,
    completion: Option<WorkerCompletion>,
    playback_control: PlaybackControl,
    hls_health: Option<HlsHealth>,
}

/// How to wait for the playout worker to finish.
#[cfg(feature = "tokio")]
enum WorkerCompletion {
    Thread(JoinHandle<()>),
}

#[cfg(feature = "tokio")]
impl AsyncPlayout {
    pub async fn open_parallel(config: OutputConfig, fallback_duration: f64) -> Result<Self> {
        Self::open_with(move || Playout::open_parallel(config, fallback_duration)).await
    }

    pub async fn open(
        output_url: impl Into<String>,
        config: OutputConfig,
        fallback_duration: f64,
    ) -> Result<Self> {
        let output_url = output_url.into();
        Self::open_with(move || Playout::open(&output_url, config, fallback_duration)).await
    }

    pub async fn open_stream(
        output_url: impl Into<String>,
        config: OutputConfig,
        fallback_duration: f64,
    ) -> Result<Self> {
        let output_url = output_url.into();
        Self::open_with(move || Playout::open_stream(&output_url, config, fallback_duration)).await
    }

    pub async fn open_hls(
        playlist: impl Into<String>,
        config: OutputConfig,
        fallback_duration: f64,
        hls_variants: Vec<HlsVariant>,
        hls_subtitle: Option<HlsSubtitle>,
        hls_segment_seconds: u32,
        hls_list_size: u32,
    ) -> Result<Self> {
        let playlist = playlist.into();
        let hls_health = HlsHealth::new();
        let worker_health = hls_health.clone();
        let mut playout = Self::open_with(move || {
            Playout::open_hls_with_health(
                &playlist,
                config,
                fallback_duration,
                &hls_variants,
                hls_subtitle,
                hls_segment_seconds,
                hls_list_size,
                worker_health,
            )
        })
        .await?;
        playout.hls_health = Some(hls_health);

        Ok(playout)
    }

    #[cfg(feature = "desktop-base")]
    pub async fn open_desktop(config: OutputConfig, fallback_duration: f64) -> Result<Self> {
        Self::open_with(move || Playout::open_desktop(config, fallback_duration)).await
    }

    async fn open_with<F>(open: F) -> Result<Self>
    where
        F: FnOnce() -> Result<Playout> + Send + 'static,
    {
        let (commands, command_rx) = mpsc::channel(2);
        let (ready_tx, ready_rx) = oneshot::channel();
        let playback_control = PlaybackControl::default();
        let worker_playback_control = playback_control.clone();

        let worker = thread::spawn(move || match open() {
            Ok(mut playout) => {
                playout.playback_control = worker_playback_control;
                let _ = ready_tx.send(Ok(()));
                run_async_playout_worker(playout, command_rx);
            }
            Err(error) => {
                let _ = ready_tx.send(Err(error));
            }
        });

        // Own the cancellation guard before the await: opening can itself be cancelled.
        let playout = Self {
            commands,
            completion: Some(WorkerCompletion::Thread(worker)),
            playback_control,
            hls_health: None,
        };
        ready_rx
            .await
            .context("playout worker stopped during open")??;
        Ok(playout)
    }

    pub fn playback_control(&self) -> PlaybackControl {
        self.playback_control.clone()
    }

    pub fn hls_health(&self) -> Option<HlsHealth> {
        self.hls_health.clone()
    }

    pub async fn play(&self, path: impl Into<String>) -> Result<ClipResult> {
        self.play_with_seek(path, None).await
    }

    pub async fn play_with_seek(
        &self,
        path: impl Into<String>,
        seek_seconds: Option<f64>,
    ) -> Result<ClipResult> {
        self.play_clip(
            path,
            ClipPlaybackOptions {
                seek_seconds,
                ..Default::default()
            },
        )
        .await
    }

    pub async fn play_with_timing_and_logo_fade(
        &self,
        path: impl Into<String>,
        seek_seconds: Option<f64>,
        duration_seconds: Option<f64>,
        subtitles_media_path: Option<String>,
        logo_fade: LogoFade,
    ) -> Result<ClipResult> {
        self.play_with_timing_logo_fade_and_rate(
            path,
            seek_seconds,
            duration_seconds,
            subtitles_media_path,
            logo_fade,
            1.0,
        )
        .await
    }

    pub async fn play_with_timing_logo_fade_and_rate(
        &self,
        path: impl Into<String>,
        seek_seconds: Option<f64>,
        duration_seconds: Option<f64>,
        subtitles_media_path: Option<String>,
        logo_fade: LogoFade,
        playout_rate: f64,
    ) -> Result<ClipResult> {
        self.play_with_timing_logo_fade_rate_and_audio(
            path,
            seek_seconds,
            duration_seconds,
            None,
            subtitles_media_path,
            logo_fade,
            playout_rate,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn play_with_timing_logo_fade_rate_and_audio(
        &self,
        path: impl Into<String>,
        seek_seconds: Option<f64>,
        duration_seconds: Option<f64>,
        external_audio_path: Option<String>,
        subtitles_media_path: Option<String>,
        logo_fade: LogoFade,
        playout_rate: f64,
    ) -> Result<ClipResult> {
        self.play_clip(
            path,
            ClipPlaybackOptions {
                input_options: SourceInputOptions::default(),
                seek_seconds,
                duration_seconds,
                fallback_deadline: None,
                external_audio_path,
                subtitles_media_path,
                logo_fade,
                playout_rate,
                graphics: None,
            },
        )
        .await
    }

    pub async fn play_clip(
        &self,
        path: impl Into<String>,
        options: ClipPlaybackOptions,
    ) -> Result<ClipResult> {
        let path = path.into();
        let (response, result) = oneshot::channel();

        self.commands
            .send(AsyncCommand::Play {
                path,
                options,
                response,
            })
            .await
            .map_err(|_| anyhow!("playout worker stopped"))?;

        result.await.context("playout worker stopped during play")?
    }

    pub async fn start_live_listeners(
        &self,
        inputs: Vec<LiveListenerConfig>,
        config: OutputConfig,
    ) -> Result<()> {
        validate_playout_rates(&config)?;

        for input in &inputs {
            if input.backend.device().is_none() && !live_protocol_available(input.backend) {
                return Err(anyhow!(
                    "{} live input is unavailable in this build",
                    input.backend
                ));
            }
        }

        let (response, result) = oneshot::channel();
        self.commands
            .send(AsyncCommand::StartLiveListeners {
                inputs,
                config: Box::new(config),
                response,
            })
            .await
            .map_err(|_| anyhow!("playout worker stopped"))?;

        result
            .await
            .context("playout worker stopped while starting live listeners")?
    }

    pub async fn finish(mut self) -> Result<()> {
        self.playback_control.request_shutdown();
        let (response, result) = oneshot::channel();
        self.commands
            .send(AsyncCommand::Finish { response })
            .await
            .map_err(|_| anyhow!("playout worker stopped"))?;

        let finish_result = result
            .await
            .context("playout worker stopped during finish")?;

        if let Some(WorkerCompletion::Thread(worker)) = self.completion.take()
            && worker.join().is_err()
            && finish_result.is_ok()
        {
            return Err(anyhow!("playout worker panicked during finish"));
        }

        finish_result
    }
}

#[cfg(feature = "tokio")]
impl Drop for AsyncPlayout {
    fn drop(&mut self) {
        if self.completion.is_some() {
            self.playback_control.request_shutdown();
        }
    }
}

#[cfg(feature = "tokio")]
enum AsyncCommand {
    Play {
        path: String,
        options: ClipPlaybackOptions,
        response: oneshot::Sender<Result<ClipResult>>,
    },
    StartLiveListeners {
        inputs: Vec<LiveListenerConfig>,
        config: Box<OutputConfig>,
        response: oneshot::Sender<Result<()>>,
    },
    Finish {
        response: oneshot::Sender<Result<()>>,
    },
}

#[cfg(feature = "tokio")]
fn run_async_playout_worker(mut playout: Playout, mut commands: mpsc::Receiver<AsyncCommand>) {
    let mut live = None;
    let mut finish_response = None;

    while let Some(command) = commands.blocking_recv() {
        if playout.playback_control.is_shutdown() && !matches!(command, AsyncCommand::Finish { .. })
        {
            continue;
        }

        match command {
            AsyncCommand::Play {
                path,
                options,
                response,
            } => {
                let result = playout.play_clip(&path, options, &mut live);
                let _ = response.send(result);
                // A closed desktop window reports `Stopped`, but the owner
                // still sends `Finish` immediately afterwards. Keep this
                // worker alive so that command can explicitly release the
                // window and its WGPU resources before process shutdown.
            }
            AsyncCommand::StartLiveListeners {
                inputs,
                config,
                response,
            } => {
                drop(live.take());
                live = Some(input::live::spawn_controlled_live_listeners(
                    inputs,
                    *config,
                    playout.playback_control.live_ingest(),
                ));
                if let Some(receiver) = live.as_ref() {
                    receiver.set_benchmark(benchmark::current());
                }
                let _ = response.send(Ok(()));
            }
            AsyncCommand::Finish { response } => {
                finish_response = Some(response);
                break;
            }
        }
    }
    // Also finalize after cancellation or channel disconnection, and abort the
    // listener before flushing output so it cannot retain more decoded frames.
    drop(live);
    let channel_id = playout.config.channel_id.unwrap_or_default();
    let result = playout.finish();

    if let Some(response) = finish_response {
        let _ = response.send(result);
    } else if let Err(error) = result {
        log::warn!(channel = channel_id; "failed to finalize abandoned playout: {error:#}");
    }
}

impl Playout {
    pub fn open_parallel(config: OutputConfig, fallback_duration: f64) -> Result<Self> {
        Self::validate_fallback_duration(fallback_duration)?;
        init_ffmpeg(&config)?;
        let output = Output::open_parallel(&config)?;

        Ok(Self::with_output(config, output, fallback_duration))
    }

    pub fn open(output_url: &str, config: OutputConfig, fallback_duration: f64) -> Result<Self> {
        Self::validate_fallback_duration(fallback_duration)?;
        init_ffmpeg(&config)?;
        let output = Output::open(output_url, &config)?;

        Ok(Self::with_output(config, output, fallback_duration))
    }

    pub fn open_stream(
        output_url: &str,
        config: OutputConfig,
        fallback_duration: f64,
    ) -> Result<Self> {
        Self::validate_fallback_duration(fallback_duration)?;
        init_ffmpeg(&config)?;
        let output = Output::open_stream(output_url, &config)?;

        Ok(Self::with_output(config, output, fallback_duration))
    }

    #[cfg(feature = "desktop-base")]
    pub fn open_desktop(config: OutputConfig, fallback_duration: f64) -> Result<Self> {
        Self::validate_fallback_duration(fallback_duration)?;
        init_ffmpeg(&config)?;
        let output = Output::open_desktop(&config)?;

        Ok(Self::with_output(config, output, fallback_duration))
    }

    pub fn open_hls(
        playlist: &str,
        config: OutputConfig,
        fallback_duration: f64,
        hls_variants: &[HlsVariant],
        hls_subtitle: Option<HlsSubtitle>,
        hls_segment_seconds: u32,
        hls_list_size: u32,
    ) -> Result<Self> {
        Self::open_hls_with_health(
            playlist,
            config,
            fallback_duration,
            hls_variants,
            hls_subtitle,
            hls_segment_seconds,
            hls_list_size,
            HlsHealth::new(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn open_hls_with_health(
        playlist: &str,
        config: OutputConfig,
        fallback_duration: f64,
        hls_variants: &[HlsVariant],
        hls_subtitle: Option<HlsSubtitle>,
        hls_segment_seconds: u32,
        hls_list_size: u32,
        hls_health: HlsHealth,
    ) -> Result<Self> {
        Self::validate_fallback_duration(fallback_duration)?;
        init_ffmpeg(&config)?;
        let output = Output::open_hls(
            playlist,
            &config,
            hls_variants,
            hls_subtitle,
            hls_segment_seconds,
            hls_list_size,
            hls_health,
        )?;

        Ok(Self::with_output(config, output, fallback_duration))
    }

    fn validate_fallback_duration(fallback_duration: f64) -> Result<()> {
        if !fallback_duration.is_finite() || fallback_duration <= 0.0 {
            return Err(anyhow!("fallback duration must be a positive number"));
        }

        Ok(())
    }

    fn with_output(config: OutputConfig, output: Output, fallback_duration: f64) -> Self {
        #[cfg(feature = "desktop-base")]
        if !output.is_desktop() {
            benchmark::start(config.channel_id);
        }
        #[cfg(not(feature = "desktop-base"))]
        benchmark::start(config.channel_id);

        config.manual_graphics.reset_program_clock();

        Self {
            config,
            output,
            program_audio: ProgramAudioState::default(),
            program_graphics: graphics::source::ProgramGraphicsState::default(),
            timeline: Timeline::new(),
            fallback_duration,
            playback_control: PlaybackControl::default(),
        }
    }

    pub fn play(&mut self, path: &str) -> Result<ClipResult> {
        self.play_with_seek(path, None)
    }

    /// Play directly through the desktop output with experimental loudness lookahead.
    /// Only the requested audio/video preview is buffered; no intermediate file is created.
    /// Enabling `dynamics` selects the example's experimental AGC/compressor chain
    /// and adds its short audio/video preview independently of `lookahead`.
    #[cfg(feature = "desktop-base")]
    pub fn play_with_loudness_preview(
        &mut self,
        path: &str,
        loudness: LiveLoudnessConfig,
        measurement: LiveLoudnessMeasurement,
        lookahead: Duration,
        dynamics: bool,
        show_stats: bool,
    ) -> Result<(ClipResult, LiveLoudnessMetrics)> {
        let config = self.config.clone();
        let playback_control = self.playback_control.clone();
        let fallback_duration = self.fallback_duration;
        let mut timeline = self.timeline;
        let path = path.to_owned();
        let benchmark = benchmark::start(config.channel_id);
        let processor = LiveLoudnessProcessor::new(config.sample_rate, loudness)?;
        let dynamics = dynamics
            .then(|| LiveDynamicsProcessor::new(config.sample_rate, loudness))
            .transpose()?;
        let stats = show_stats
            .then(|| loudness_preview::AudioStatsOverlay::new(config.sample_rate))
            .transpose()?;
        let operation = self.output.run_desktop(benchmark, move |output| {
            let mut preview = loudness_preview::LoudnessPreview::new(
                output,
                processor,
                measurement,
                lookahead,
                config.sample_rate,
                config.video_time_base,
            );
            preview.set_dynamics(dynamics);
            preview.set_stats(stats);
            let result = play_to_output(
                &path,
                &config,
                &mut timeline,
                &mut preview,
                fallback_duration,
                &playback_control,
                PlayOptions {
                    input_options: &Default::default(),
                    seek_seconds: None,
                    duration_seconds: None,
                    fallback_end: None,
                    external_audio_path: None,
                    subtitles_media_path: None,
                    logo_fade: LogoFade::default(),
                    graphics: None,
                },
            );
            let result = result.and_then(|result| {
                if !matches!(result, ClipResult::Stopped | ClipResult::Skipped) {
                    preview.finish()?;
                }

                Ok((result, preview.metrics()))
            });

            (result, timeline)
        });

        match operation {
            Ok((result, timeline)) => {
                self.timeline = timeline;

                result
            }
            Err(error) if error.downcast_ref::<PlaybackStopped>().is_some() => {
                Ok((ClipResult::Stopped, LiveLoudnessMetrics::default()))
            }
            Err(error) => Err(error),
        }
    }

    pub fn play_with_seek(&mut self, path: &str, seek_seconds: Option<f64>) -> Result<ClipResult> {
        self.play_timed_with_live(
            path,
            seek_seconds,
            None,
            None,
            Some(path),
            LogoFade::default(),
            1.0,
            &mut None,
        )
    }

    pub fn play_with_live(
        &mut self,
        path: &str,
        seek_seconds: Option<f64>,
        live: &mut Option<LiveReceiver>,
    ) -> Result<ClipResult> {
        self.play_timed_with_live(
            path,
            seek_seconds,
            None,
            None,
            Some(path),
            LogoFade::default(),
            1.0,
            live,
        )
    }

    pub fn play_with_timing_and_logo_fade(
        &mut self,
        path: &str,
        seek_seconds: Option<f64>,
        duration_seconds: Option<f64>,
        logo_fade: LogoFade,
    ) -> Result<ClipResult> {
        self.play_timed_with_live(
            path,
            seek_seconds,
            duration_seconds,
            None,
            Some(path),
            logo_fade,
            1.0,
            &mut None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn play_timed_with_live(
        &mut self,
        path: &str,
        seek_seconds: Option<f64>,
        duration_seconds: Option<f64>,
        external_audio_path: Option<&str>,
        subtitles_media_path: Option<&str>,
        logo_fade: LogoFade,
        playout_rate: f64,
        live: &mut Option<LiveReceiver>,
    ) -> Result<ClipResult> {
        self.play_clip(
            path,
            ClipPlaybackOptions {
                input_options: SourceInputOptions::default(),
                seek_seconds,
                duration_seconds,
                fallback_deadline: None,
                external_audio_path: external_audio_path.map(str::to_string),
                subtitles_media_path: subtitles_media_path.map(str::to_string),
                logo_fade,
                playout_rate,
                graphics: None,
            },
            live,
        )
    }

    pub fn play_clip(
        &mut self,
        path: &str,
        options: ClipPlaybackOptions,
        live: &mut Option<LiveReceiver>,
    ) -> Result<ClipResult> {
        let ClipPlaybackOptions {
            input_options,
            seek_seconds,
            duration_seconds,
            fallback_deadline,
            external_audio_path,
            subtitles_media_path,
            logo_fade,
            playout_rate,
            graphics,
        } = options;
        self.output.set_playout_rate(playout_rate);

        #[cfg(feature = "desktop-base")]
        if self.output.is_desktop() {
            let config = self.config.clone();
            let fallback_duration = self.fallback_duration;
            let playback_control = self.playback_control.clone();
            let mut timeline = self.timeline;
            let path = path.to_string();
            let mut live_for_worker = live.take();
            let mut program_audio = std::mem::take(&mut self.program_audio);
            let mut program_graphics = std::mem::take(&mut self.program_graphics);
            let benchmark = benchmark::start(config.channel_id);

            if let Some(live) = live_for_worker.as_ref() {
                live.set_benchmark(Some(benchmark.clone()));
            }

            let fallback_end = fallback_deadline.map(|deadline| {
                self.output
                    .desktop_media_time_at(deadline)
                    .map_or(FallbackEnd::Deadline(deadline), FallbackEnd::ProgramTimeUs)
            });
            let operation = self.output.run_desktop(benchmark, move |output| {
                let result = play_program_clip(
                    output,
                    &mut program_audio,
                    &mut program_graphics,
                    &mut live_for_worker,
                    &path,
                    &config,
                    &mut timeline,
                    fallback_duration,
                    &playback_control,
                    PlayOptions {
                        input_options: &input_options,
                        seek_seconds,
                        duration_seconds,
                        fallback_end,
                        external_audio_path: external_audio_path.as_deref(),
                        subtitles_media_path: subtitles_media_path.as_deref(),
                        logo_fade,
                        graphics,
                    },
                );

                if matches!(&result, Ok(ClipResult::LiveEnded))
                    && let Some(live) = live_for_worker.as_ref()
                {
                    live.reanchor_timeline(&mut timeline);
                }
                (
                    result,
                    timeline,
                    live_for_worker,
                    program_audio,
                    program_graphics,
                )
            });

            return match operation {
                Ok((result, timeline, live_for_worker, program_audio, program_graphics)) => {
                    self.program_audio = program_audio;
                    self.program_graphics = program_graphics;
                    self.timeline = timeline;
                    *live = live_for_worker;
                    result
                }
                Err(error) if error.downcast_ref::<PlaybackStopped>().is_some() => {
                    Ok(ClipResult::Stopped)
                }
                Err(error) => Err(error),
            };
        }

        let result = play_program_clip(
            &mut self.output,
            &mut self.program_audio,
            &mut self.program_graphics,
            live,
            path,
            &self.config,
            &mut self.timeline,
            self.fallback_duration,
            &self.playback_control,
            PlayOptions {
                input_options: &input_options,
                seek_seconds,
                duration_seconds,
                fallback_end: fallback_deadline.map(FallbackEnd::Deadline),
                external_audio_path: external_audio_path.as_deref(),
                subtitles_media_path: subtitles_media_path.as_deref(),
                logo_fade,
                graphics,
            },
        );

        if matches!(&result, Ok(ClipResult::LiveEnded))
            && let Some(live) = live.as_ref()
        {
            live.reanchor_timeline(&mut self.timeline);
        }

        result
    }

    pub fn finish(self) -> Result<()> {
        let result = self.output.finish();
        benchmark::finish();
        result
    }
}

fn validate_playout_rates(config: &OutputConfig) -> Result<()> {
    anyhow::ensure!(
        config.video_time_base.numerator() > 0 && config.video_time_base.denominator() > 0,
        "playout frame rate must be a positive FFmpeg frame rate"
    );
    anyhow::ensure!(
        (1..=i32::MAX as u32).contains(&config.sample_rate),
        "playout sample rate must be a positive FFmpeg sample rate"
    );

    Ok(())
}

fn init_ffmpeg(config: &OutputConfig) -> Result<()> {
    validate_playout_rates(config)?;

    graphics::text_adapter::init();
    ffmpeg_next::init().context("failed to initialize FFmpeg")?;
    logging::init(
        config.ffmpeg_log_level,
        config.ingest_log_level,
        &config.ffmpeg_ignore_lines,
        config.channel_id,
    );

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn play_program_clip<O: FrameOutput>(
    output: &mut O,
    state: &mut ProgramAudioState,
    graphics: &mut graphics::source::ProgramGraphicsState,
    live: &mut Option<LiveReceiver>,
    path: &str,
    config: &OutputConfig,
    timeline: &mut Timeline,
    fallback_duration: f64,
    playback_control: &PlaybackControl,
    mut options: PlayOptions<'_>,
) -> Result<ClipResult> {
    let mut graphics = graphics::program::ProgramGraphicsOutput::new(output, graphics, config);
    graphics.set_clip(options.graphics.take(), timeline.video_pts());
    let mut output = ProgramAudioOutput::new(&mut graphics, state, config)?;
    let result = if let Some(live) = live.as_mut() {
        let mut live_output = LiveOverrideOutput::new(&mut output, live, playback_control);
        play_to_output(
            path,
            config,
            timeline,
            &mut live_output,
            fallback_duration,
            playback_control,
            options,
        )
    } else {
        play_to_output(
            path,
            config,
            timeline,
            &mut output,
            fallback_duration,
            playback_control,
            options,
        )
    };

    if result
        .as_ref()
        .is_ok_and(|result| !matches!(result, ClipResult::Stopped))
    {
        output.finish()?;
    }

    result
}

fn play_to_output<O: FrameOutput>(
    path: &str,
    config: &OutputConfig,
    timeline: &mut Timeline,
    output: &mut O,
    fallback_duration: f64,
    playback_control: &PlaybackControl,
    options: PlayOptions<'_>,
) -> Result<ClipResult> {
    let start = *timeline;
    match playout::play_clip_with_source_options(
        path,
        options.external_audio_path,
        options.input_options,
        config,
        timeline,
        output,
        options.seek_seconds,
        options.duration_seconds,
        options.subtitles_media_path,
        options.logo_fade,
        playback_control,
    ) {
        Ok(()) => Ok(ClipResult::Played),
        Err(error) if error.downcast_ref::<PlaybackRestart>().is_some() => Err(error),
        Err(error) if error.downcast_ref::<PlaybackSkipped>().is_some() => Ok(ClipResult::Skipped),
        Err(error) if error.downcast_ref::<LiveEnded>().is_some() => Ok(ClipResult::LiveEnded),
        Err(error) if error.downcast_ref::<PlaybackStopped>().is_some() => Ok(ClipResult::Stopped),
        Err(error) => {
            if playback_control.restart_or_shutdown_requested() {
                playout::check_playback_control(playback_control)?;
            }

            let reason = format!("{error:#}");
            let (duration, fallback_start) = options
                .duration_seconds
                .filter(|duration| duration.is_finite() && *duration > 0.0)
                .map_or((fallback_duration, *timeline), |duration| (duration, start));

            if !path.is_empty() {
                log::error!(channel = config.channel_id.unwrap_or_default();
                    "failed while playing {path}: {reason}; starting fallback"
                );
            }

            let fallback = match options.fallback_end {
                Some(end) if path.is_empty() => {
                    write_fallback_until(config, timeline, output, end, playback_control)
                }
                _ => write_fallback(
                    path,
                    config,
                    timeline,
                    output,
                    fallback_start,
                    duration,
                    playback_control,
                ),
            };

            match fallback {
                Ok(()) => {
                    timeline.finish_logo_fade(options.logo_fade);

                    Ok(ClipResult::Fallback { reason })
                }
                Err(fallback_error) => classify_fallback_error(fallback_error, path, error),
            }
        }
    }
}

fn classify_fallback_error(
    error: anyhow::Error,
    path: &str,
    playback_error: anyhow::Error,
) -> Result<ClipResult> {
    if error.downcast_ref::<PlaybackRestart>().is_some() {
        Err(error)
    } else if error.downcast_ref::<PlaybackSkipped>().is_some() {
        Ok(ClipResult::Skipped)
    } else if error.downcast_ref::<LiveEnded>().is_some() {
        Ok(ClipResult::LiveEnded)
    } else if error.downcast_ref::<PlaybackStopped>().is_some() {
        Ok(ClipResult::Stopped)
    } else {
        let context = format!(
            "playback failed: {playback_error:#}; failed to generate fallback for {path}: {error:#}"
        );

        Err(playback_error.context(context))
    }
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "tokio")]
    use std::{env, process};

    use super::{
        ClipResult, PlaybackControl, PlaybackRestart, PlaybackSkipped, classify_fallback_error,
    };

    #[cfg(all(feature = "tokio", not(feature = "ndi-output")))]
    #[test]
    fn unavailable_device_does_not_prevent_async_listener_start() {
        use std::{
            thread,
            time::{Duration, Instant},
        };

        use super::{
            AsyncPlayout, LiveInputBackend, LiveListenerConfig, LiveListenerFailure,
            LiveListenerPhase, OutputConfig,
        };

        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();

        runtime.block_on(async {
            let config = OutputConfig::new(64, 64, 25, 48_000);
            let playout = AsyncPlayout::open_parallel(config.clone(), 1.0)
                .await
                .unwrap();
            let control = playout.playback_control().live_ingest();
            let listener = LiveListenerConfig {
                id: 1,
                priority: 0,
                idle_timeout: Default::default(),
                backend: LiveInputBackend::Ndi,
                url: "unavailable".into(),
                options: Default::default(),
                demuxer_options: Default::default(),
            };

            playout
                .start_live_listeners(vec![listener], config)
                .await
                .unwrap();

            let deadline = Instant::now() + Duration::from_secs(2);

            loop {
                let health = control.listener_health()[&1];

                if health.phase == LiveListenerPhase::Stopped {
                    assert_eq!(health.last_error, Some(LiveListenerFailure::Unavailable));
                    break;
                }

                assert!(
                    Instant::now() < deadline,
                    "NDI listener did not report its status"
                );
                thread::sleep(Duration::from_millis(5));
            }

            playout.finish().await.unwrap();
        });
    }

    #[cfg(feature = "tokio")]
    #[test]
    fn restarting_async_listeners_preserves_the_replacement_status() {
        use super::{AsyncPlayout, LiveInputBackend, LiveListenerConfig, OutputConfig};

        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();

        runtime.block_on(async {
            let config = OutputConfig::new(64, 64, 25, 48_000);
            let playout = AsyncPlayout::open_parallel(config.clone(), 1.0)
                .await
                .unwrap();
            let control = playout.playback_control().live_ingest();
            let listener = |id| LiveListenerConfig {
                id,
                priority: 0,
                idle_timeout: Default::default(),
                backend: LiveInputBackend::Rtmp,
                // Rejected before opening a socket. Only the relay lifecycle is under test.
                url: format!("file:///listener-{id}.flv"),
                options: Default::default(),
                demuxer_options: Default::default(),
            };

            playout
                .start_live_listeners(vec![listener(1)], config.clone())
                .await
                .unwrap();
            assert!(control.listener_health().contains_key(&1));

            playout
                .start_live_listeners(vec![listener(2)], config)
                .await
                .unwrap();
            assert_eq!(
                control.listener_health().into_keys().collect::<Vec<_>>(),
                [2]
            );

            playout.finish().await.unwrap();
            assert!(control.listener_health().is_empty());
        });
    }

    #[test]
    fn decoded_clip_graphics_preserve_seek_timestamps_audio_and_duration() {
        use crate::{
            ProgramAudioState, audio_mixer::LoudnessScope, graphics::source::ProgramGraphicsState,
            output::FrameOutput, playout::Timeline,
        };
        use ffmpeg_next::frame;

        #[derive(Default)]
        struct Capture {
            video: Vec<(i64, Vec<u8>)>,
            audio: usize,
        }
        impl FrameOutput for Capture {
            fn audio_frame_size(&self) -> usize {
                1024
            }
            fn encode_audio(&mut self, frame: &frame::Audio) -> anyhow::Result<()> {
                self.audio += frame.samples();

                Ok(())
            }
            fn encode_video(&mut self, frame: &frame::Video) -> anyhow::Result<()> {
                let pixels = (0..frame.height() as usize)
                    .flat_map(|row| {
                        frame.data(0)
                            [row * frame.stride(0)..row * frame.stride(0) + frame.width() as usize]
                            .iter()
                            .copied()
                    })
                    .collect();
                self.video.push((frame.pts().unwrap(), pixels));

                Ok(())
            }
        }
        ffmpeg_next::init().unwrap();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_sorted/Cyan_00-00-30.mp4");
        for scope in [LoudnessScope::Off, LoudnessScope::All] {
            let config = crate::OutputConfig::new(32, 16, 25, 48_000).with_loudness_scope(scope);
            let mut captures = Vec::new();
            for enabled in [false, true] {
                let mut capture = Capture::default();
                let mut audio = ProgramAudioState::default();
                let mut graphics = ProgramGraphicsState::default();
                let mut timeline = Timeline::new();
                timeline.reanchor(125, 240_000);
                let result = super::play_program_clip(
                    &mut capture,
                    &mut audio,
                    &mut graphics,
                    &mut None,
                    path.to_str().unwrap(),
                    &config,
                    &mut timeline,
                    1.0,
                    &PlaybackControl::default(),
                    super::PlayOptions {
                        input_options: &Default::default(),
                        seek_seconds: Some(1.0),
                        duration_seconds: Some(0.4),
                        fallback_end: None,
                        external_audio_path: None,
                        subtitles_media_path: None,
                        logo_fade: Default::default(),
                        graphics: enabled.then(|| crate::graphics::clip::tests::fixture((32, 16))),
                    },
                )
                .unwrap();
                assert_eq!(result, ClipResult::Played);
                captures.push(capture);
            }
            assert_eq!(captures[0].audio, captures[1].audio);
            assert_eq!(captures[0].video.len(), 10);
            assert_eq!(captures[1].video.len(), 10);
            for index in 0..10 {
                assert_eq!(captures[0].video[index].0, captures[1].video[index].0);
                if index == 0 || index >= 8 {
                    assert_eq!(captures[0].video[index].1, captures[1].video[index].1);
                } else {
                    assert_ne!(captures[0].video[index].1, captures[1].video[index].1);
                }
            }
        }
    }

    #[test]
    fn failure_after_partial_playback_does_not_add_a_second_full_slot() {
        use crate::{LogoFade, OutputConfig, output::FrameOutput, playout::Timeline};
        use anyhow::{Result, anyhow};
        use ffmpeg_next::frame;
        #[derive(Default)]
        struct FailOnce {
            video: Vec<i64>,
            audio: usize,
            failed: bool,
        }
        impl FrameOutput for FailOnce {
            fn audio_frame_size(&self) -> usize {
                1024
            }
            fn encode_video(&mut self, frame: &frame::Video) -> Result<()> {
                if self.video.len() == 5 && !self.failed {
                    self.failed = true;
                    return Err(anyhow!(
                        "injected decoder/output failure after partial playback"
                    ));
                }
                self.video.push(frame.pts().unwrap());
                Ok(())
            }
            fn encode_audio(&mut self, frame: &frame::Audio) -> Result<()> {
                self.audio += frame.samples();
                Ok(())
            }
        }
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests_assets/storage/media_mix/with_audio.mp4"
        );
        let mut output = FailOnce::default();
        let result = super::play_to_output(
            path,
            &OutputConfig::new(64, 36, 25, 48_000),
            &mut Timeline::new(),
            &mut output,
            10.0,
            &PlaybackControl::default(),
            super::PlayOptions {
                input_options: &Default::default(),
                seek_seconds: Some(2.0),
                duration_seconds: Some(1.0),
                fallback_end: None,
                external_audio_path: None,
                subtitles_media_path: None,
                logo_fade: LogoFade::default(),
                graphics: None,
            },
        )
        .unwrap();
        assert!(matches!(result, ClipResult::Fallback { .. }));
        assert!(output.failed);
        assert_eq!(output.video, (0..25).collect::<Vec<_>>());
        assert_eq!(output.audio, 48_000);
    }

    #[test]
    fn restart_during_fallback_remains_a_playout_restart() {
        let result = classify_fallback_error(
            anyhow::Error::new(PlaybackRestart),
            "unavailable.mp4",
            anyhow::anyhow!("original failure"),
        );

        assert!(result.unwrap_err().is::<PlaybackRestart>());
    }

    #[test]
    fn playlist_reset_during_fallback_reinitializes_playout() {
        let result = classify_fallback_error(
            anyhow::Error::new(PlaybackSkipped),
            "unavailable.mp4",
            anyhow::anyhow!("original failure"),
        );

        assert_eq!(result.unwrap(), ClipResult::Skipped);
    }

    #[test]
    fn fallback_failure_preserves_the_original_playback_error() {
        let result = classify_fallback_error(
            anyhow::anyhow!("all output encoding groups have failed"),
            "valid.mp4",
            anyhow::anyhow!("encoding group queue exceeded its bounded capacity"),
        );
        let error = result.unwrap_err();
        let displayed = error.to_string();
        assert!(displayed.contains("encoding group queue exceeded"));
        assert!(displayed.contains("all output encoding groups have failed"));
        assert!(displayed.contains("valid.mp4"));
        assert_eq!(
            error.root_cause().to_string(),
            "encoding group queue exceeded its bounded capacity"
        );
    }

    #[test]
    fn restart_request_is_independent_from_skip_request() {
        let control = PlaybackControl::default();
        control.restart_playout();

        assert!(control.take_restart());
        assert!(!control.take_skip_current());
        assert!(!control.take_restart());
    }

    #[cfg(feature = "tokio")]
    #[test]
    fn dropping_async_playout_discards_queued_work_and_finishes_worker() {
        use super::*;
        let directory = env::temp_dir().join(format!("ffplayout-drop-worker-{}", process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("output.mkv");
        let playback_control = PlaybackControl::default();
        let worker_control = playback_control.clone();
        let (commands, command_rx) = mpsc::channel(2);
        let (release, gate) = std::sync::mpsc::channel();
        let (done, finished) = std::sync::mpsc::channel();
        let worker = thread::spawn(move || {
            // Wait until the caller has dropped its owner with queued work.
            gate.recv().unwrap();
            let mut playout = Playout::open(
                path.to_str().unwrap(),
                OutputConfig::new(32, 32, 25, 48_000),
                1.0,
            )
            .unwrap();
            playout.playback_control = worker_control;
            run_async_playout_worker(playout, command_rx);
            done.send(()).unwrap();
        });
        let owner = AsyncPlayout {
            commands,
            completion: Some(WorkerCompletion::Thread(worker)),
            playback_control: playback_control.clone(),
            hls_health: None,
        };
        let mut responses = Vec::new();

        for _ in 0..2 {
            let (response, result) = oneshot::channel();
            owner
                .commands
                .try_send(AsyncCommand::Play {
                    path: String::new(),
                    options: ClipPlaybackOptions {
                        duration_seconds: Some(3600.0),
                        ..Default::default()
                    },
                    response,
                })
                .unwrap();
            responses.push(result);
        }
        drop(owner);
        assert!(playback_control.is_shutdown());
        release.send(()).unwrap();
        finished.recv_timeout(Duration::from_secs(5)).unwrap();

        for mut response in responses {
            assert!(matches!(
                response.try_recv(),
                Err(oneshot::error::TryRecvError::Closed)
            ));
        }
        std::fs::remove_dir_all(directory).unwrap();
    }
}
