use std::{
    cmp,
    collections::HashMap,
    fmt,
    path::Path,
    sync::{
        Arc, Mutex as StdMutex, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use ff_engine::{
    AudioEffectsControl, AudioLevel, LiveIdleTimeout, LiveInputBackend, LiveListenerConfig,
    LiveLoudnessConfig, LogoControl, ManualGraphics, PlaybackControl, TextOverlayState,
};
use log::*;
use serde::{Deserialize, Serialize};
use tokio::{
    process::{Child, ChildStdout},
    sync::{Mutex, RwLock},
    task::JoinHandle,
    time::{Duration, Instant, sleep},
};
use tokio_util::sync::CancellationToken;

use crate::db::storage::Pool;
use crate::{
    ARGS,
    db::{handles, models::Channel},
    file::{init_storage, local::LocalStorage},
    player::{
        graphics::{
            GraphicsPreparer,
            manual::{self, ManualState},
        },
        output::{logo_config, player},
        utils::Media,
    },
    utils::{
        config::PlayoutConfig, errors::ServiceError, logging::Target, system::SystemStat,
        text::text_config,
    },
};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const SUPERVISOR_STOP_TIMEOUT: Duration = Duration::from_secs(15);

pub fn loudness_config(processing: &crate::utils::config::Audio) -> LiveLoudnessConfig {
    LiveLoudnessConfig {
        compressor_ratio: processing.compressor_ratio,
        compressor_attack_ms: processing.compressor_attack_ms,
        compressor_hold_ms: processing.compressor_hold_ms,
        compressor_release_ms: processing.compressor_release_ms,
        compressor_strong_release_ms: processing.compressor_strong_release_ms,
        compressor_knee_db: processing.compressor_knee_db,
        pause_hold_ms: processing.pause_hold_ms,
        pause_return_delay_ms: processing.pause_return_delay_ms,
        output_max_correction_db: processing.loudness_output_max_correction_db,
        output_gain_up_db_per_second: processing.loudness_output_gain_up_db_per_second,
        output_gain_down_db_per_second: processing.loudness_output_gain_down_db_per_second,

        compressor_threshold_dbfs: processing.compressor_threshold_dbfs,
        pause_threshold_dbfs: processing.pause_threshold_dbfs,
        target_lufs: processing.loudness_target_lufs,
        dead_band_lu: processing.loudness_dead_band_lu,
        max_gain_db: processing.loudness_max_gain_db,
        max_attenuation_db: processing.loudness_max_attenuation_db,
        gain_up_db_per_second: processing.loudness_gain_up_db_per_second,
        gain_down_db_per_second: processing.loudness_gain_down_db_per_second,
        silence_gate_lufs: processing.loudness_silence_gate_lufs,
        true_peak_ceiling_dbtp: processing.loudness_true_peak_ceiling_dbtp,
    }
}

/// Defined process units.
#[derive(Clone, Debug, Default, Copy, Eq, Serialize, Deserialize, PartialEq)]
pub enum ProcessUnit {
    #[default]
    Decoder,
    Encoder,
    Ingest,
}

impl fmt::Display for ProcessUnit {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match *self {
            Self::Decoder => write!(f, "Decoder"),
            Self::Encoder => write!(f, "Encoder"),
            Self::Ingest => write!(f, "Ingest"),
        }
    }
}

use ProcessUnit::*;

/// Marks a channel as busy with a command until the guard is dropped.
///
/// Request handlers are futures that the server drops when the client
/// disconnects. Clearing the flag in `Drop` keeps a cancelled command from
/// leaving the channel permanently busy.
#[must_use]
pub struct ProcessingGuard(Arc<AtomicBool>);

impl ProcessingGuard {
    /// Returns `None` when another command is already being processed.
    pub fn acquire(flag: &Arc<AtomicBool>) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| Self(flag.clone()))
    }
}

impl Drop for ProcessingGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

#[derive(Clone, Debug)]
pub struct ChannelManager {
    pub id: i32,
    pub db_pool: Pool,
    pub(crate) airing_writer: Arc<Mutex<()>>,
    pub config: Arc<RwLock<PlayoutConfig>>,
    pub(crate) configuration_update: Arc<Mutex<()>>,
    running_config: Arc<StdMutex<Option<Arc<PlayoutConfig>>>>,
    live_listener_labels: Arc<StdMutex<HashMap<i32, (String, String)>>>,
    pub channel: Arc<Mutex<Channel>>,
    pub decoder: Arc<Mutex<Option<Child>>>,
    pub encoder: Arc<Mutex<Option<Child>>>,
    pub ingest: Arc<Mutex<Option<Child>>>,
    pub ingest_reader: Arc<Mutex<Option<ChildStdout>>>,
    pub is_alive: Arc<AtomicBool>,
    pub is_processing: Arc<AtomicBool>,
    pub filter_chain: Option<Arc<Mutex<Vec<String>>>>,
    pub current_date: Arc<Mutex<String>>,
    pub list_init: Arc<AtomicBool>,
    pub(crate) current_media: Arc<Mutex<Option<(Media, Instant)>>>,
    pub(crate) graphics: Arc<GraphicsPreparer>,
    pub current_list: Arc<Mutex<Vec<Media>>>,
    pub filler_list: Arc<Mutex<Vec<Media>>>,
    pub current_index: Arc<AtomicUsize>,
    pub(crate) navigation_target: Arc<Mutex<Option<usize>>>,
    pub filler_index: Arc<AtomicUsize>,
    pub storage: LocalStorage,
    pub supervisor_handle: Arc<Mutex<Option<JoinHandle<()>>>>,
    pub validation_handle: Arc<Mutex<Option<JoinHandle<()>>>>,
    pub metrics_handle: Arc<Mutex<Option<JoinHandle<()>>>>,
    pub task_runner_handle: Arc<Mutex<Option<JoinHandle<()>>>>,
    pub supervisor_token: Arc<Mutex<Option<CancellationToken>>>,
    pub validation_token: Arc<Mutex<Option<CancellationToken>>>,
    pub metrics_token: Arc<Mutex<Option<CancellationToken>>>,
    pub task_runner_token: Arc<Mutex<Option<CancellationToken>>>,
    pub task_generation: Arc<AtomicUsize>,
    pub audio_effects: AudioEffectsControl,
    pub output_status: ff_engine::OutputStatus,
    pub(crate) moq_demand: Arc<crate::moq::Demand>,
    pub(crate) live_output_config: Arc<StdMutex<Option<PlayoutConfig>>>,
    pub live_loudness: ff_engine::LiveLoudnessControl,
    live_idle_timeouts: Arc<StdMutex<HashMap<i32, LiveIdleTimeout>>>,
    pub loudness_meter: ff_engine::LoudnessMeterControl,
    pub audio_level: Arc<StdMutex<Option<AudioLevel>>>,
    pub text_overlay: TextOverlayState,
    pub(crate) manual_graphics: ManualGraphics,
    pub(crate) logo_control: LogoControl,
    pub(crate) manual_state: Arc<ManualState>,
    pub(crate) manual_jobs: Arc<tokio::sync::Semaphore>,
    pub playback_control: Arc<Mutex<PlaybackControl>>,
    pub shutdown: CancellationToken,
    pub system: SystemStat,
}

pub(crate) struct RunningConfigGuard {
    slot: Arc<StdMutex<Option<Arc<PlayoutConfig>>>>,
    config: Arc<PlayoutConfig>,
}

impl Drop for RunningConfigGuard {
    fn drop(&mut self) {
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);

        if slot
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &self.config))
        {
            *slot = None;
        }
    }
}

impl ChannelManager {
    pub async fn new(
        db_pool: Pool,
        channel: Channel,
        config: PlayoutConfig,
        shutdown: CancellationToken,
        system: SystemStat,
    ) -> Result<Self, ServiceError> {
        let channel_extensions = channel.extra_extensions.clone();
        let mut extensions = config.storage.extensions.clone();
        let mut extra_extensions = channel_extensions
            .split(',')
            .map(Into::into)
            .collect::<Vec<String>>();

        extensions.append(&mut extra_extensions);

        let storage = init_storage(config.channel.storage.clone(), extensions).await?;
        let audio_effects = AudioEffectsControl::new(config.audio.volume).unwrap_or_default();
        let live_loudness = ff_engine::LiveLoudnessControl::new(
            config.audio.loudness_scope != "off",
            loudness_config(&config.audio),
        );
        let live_idle_timeouts = config
            .ingest
            .listeners
            .iter()
            .map(|input| {
                LiveIdleTimeout::new(input.idle_timeout_ms)
                    .map(|timeout| (input.id, timeout))
                    .map_err(|error| ServiceError::BadRequest(error.to_string()))
            })
            .collect::<Result<HashMap<_, _>, _>>()?;
        let text_overlay = TextOverlayState::default();
        if let Some(preset) = config.text.preset.as_ref() {
            let text = (!preset.use_filename).then(|| preset.text.clone());
            text_overlay.set(Some(text_config(preset, text, preset.use_filename)));
        }

        let graphics = Arc::new(GraphicsPreparer::new());
        graphics
            .preparation()
            .set_animation_cache_mib(config.processing.graphics_cache_mib)
            .map_err(|error| ServiceError::BadRequest(error.to_string()))?;

        Ok(Self {
            id: channel.id,
            moq_demand: Arc::new(crate::moq::Demand::default()),
            live_output_config: Arc::new(StdMutex::new(None)),
            db_pool,
            airing_writer: Arc::new(Mutex::new(())),
            is_alive: Arc::new(AtomicBool::new(false)),
            live_listener_labels: Arc::new(StdMutex::new(
                config
                    .ingest
                    .listeners
                    .iter()
                    .map(|input| (input.id, (input.name.clone(), input.backend.clone())))
                    .collect(),
            )),
            config: Arc::new(RwLock::new(config)),
            configuration_update: Arc::new(Mutex::new(())),
            running_config: Arc::new(StdMutex::new(None)),
            channel: Arc::new(Mutex::new(channel)),
            list_init: Arc::new(AtomicBool::new(true)),
            current_media: Arc::new(Mutex::new(None)),
            graphics,
            current_list: Arc::new(Mutex::new(vec![Media::default()])),
            filler_list: Arc::new(Mutex::new(vec![])),
            current_index: Arc::new(AtomicUsize::new(0)),
            navigation_target: Arc::new(Mutex::new(None)),
            filler_index: Arc::new(AtomicUsize::new(0)),
            decoder: Arc::new(Mutex::new(None)),
            encoder: Arc::new(Mutex::new(None)),
            ingest: Arc::new(Mutex::new(None)),
            ingest_reader: Arc::new(Mutex::new(None)),
            is_processing: Arc::new(AtomicBool::new(false)),
            filter_chain: None,
            current_date: Arc::new(Mutex::new(String::new())),
            storage,
            supervisor_handle: Arc::new(Mutex::new(None)),
            validation_handle: Arc::new(Mutex::new(None)),
            metrics_handle: Arc::new(Mutex::new(None)),
            task_runner_handle: Arc::new(Mutex::new(None)),
            supervisor_token: Arc::new(Mutex::new(None)),
            validation_token: Arc::new(Mutex::new(None)),
            metrics_token: Arc::new(Mutex::new(None)),
            task_runner_token: Arc::new(Mutex::new(None)),
            task_generation: Arc::new(AtomicUsize::new(0)),
            audio_effects,
            output_status: ff_engine::OutputStatus::default(),
            live_loudness,
            live_idle_timeouts: Arc::new(StdMutex::new(live_idle_timeouts)),
            loudness_meter: ff_engine::LoudnessMeterControl::default(),
            audio_level: Arc::new(StdMutex::new(None)),
            text_overlay,
            manual_graphics: ManualGraphics::default(),
            logo_control: LogoControl::default(),
            manual_state: Arc::new(ManualState::default()),
            manual_jobs: Arc::new(tokio::sync::Semaphore::new(2)),
            playback_control: Arc::new(Mutex::new(PlaybackControl::default())),
            shutdown,
            system,
        })
    }

    pub async fn update_channel(self, other: &Channel) {
        let mut channel = self.channel.lock().await;

        channel.name.clone_from(&other.name);
        channel.preview_url.clone_from(&other.preview_url);
        channel.extra_extensions.clone_from(&other.extra_extensions);
        channel.active.clone_from(&other.active);
        channel.last_date.clone_from(&other.last_date);
        channel.time_shift.clone_from(&other.time_shift);
        channel.timezone.clone_from(&other.timezone);

        let channel_storage = channel.storage.clone();
        let channel_extensions = channel.extra_extensions.clone();

        drop(channel);

        let s_path = Path::new(&channel_storage);
        let mut extensions = self.config.read().await.storage.extensions.clone();
        let mut extra_extensions = channel_extensions
            .split(',')
            .map(Into::into)
            .collect::<Vec<String>>();

        extensions.append(&mut extra_extensions);
        *self.storage.root.write().await = s_path.to_path_buf();
        *self.storage.extensions.write().await = extensions;
    }

    pub async fn update_config(&self, new_config: PlayoutConfig) -> Result<(), ServiceError> {
        self.update_config_inner(new_config, false).await
    }

    pub(crate) async fn update_logo_config(
        &self,
        new_config: PlayoutConfig,
    ) -> Result<(), ServiceError> {
        self.update_config_inner(new_config, true).await
    }

    async fn update_config_inner(
        &self,
        new_config: PlayoutConfig,
        refresh_logo: bool,
    ) -> Result<(), ServiceError> {
        if new_config
            .ingest
            .listeners
            .iter()
            .any(|input| input.idle_timeout_ms == 0)
        {
            return Err(ServiceError::BadRequest(
                "live idle timeout must be greater than zero".to_string(),
            ));
        }

        let mut config = self.config.write().await;
        let running = self.running_config();
        let previous_logo = logo_config(&config);
        let updated_logo = logo_config(&new_config);
        self.graphics
            .preparation()
            .set_animation_cache_mib(new_config.processing.graphics_cache_mib)
            .map_err(|error| ServiceError::BadRequest(error.to_string()))?;

        if (refresh_logo || previous_logo != updated_logo) && self.is_alive.load(Ordering::SeqCst) {
            let program = running.as_deref().unwrap_or(&config);
            let canvas = program
                .program
                .as_ref()
                .map_or((program.output.width, program.output.height), |program| {
                    (program.width, program.height)
                });
            self.logo_control
                .request(
                    updated_logo,
                    canvas,
                    Some(new_config.general.channel_id),
                    self.graphics.preparation(),
                )
                .map_err(|error| {
                    ServiceError::Conflict(format!("Logo update unavailable: {error:#}"))
                })?;
        }

        {
            let mut timeouts = self
                .live_idle_timeouts
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            timeouts.retain(|id, _| {
                new_config
                    .ingest
                    .listeners
                    .iter()
                    .any(|input| input.id == *id)
            });

            for input in &new_config.ingest.listeners {
                if let Some(timeout) = timeouts.get(&input.id) {
                    timeout
                        .set_millis(input.idle_timeout_ms)
                        .map_err(|error| ServiceError::BadRequest(error.to_string()))?;
                } else {
                    timeouts.insert(
                        input.id,
                        LiveIdleTimeout::new(input.idle_timeout_ms)
                            .map_err(|error| ServiceError::BadRequest(error.to_string()))?,
                    );
                }
            }
        }
        let ingest = self.playback_control.lock().await.live_ingest();
        ingest.configure_automatic(new_config.ingest.listeners.iter().map(|input| {
            (
                input.id,
                input.auto_takeover && !matches!(input.backend.as_str(), "ndi" | "decklink"),
            )
        }));
        ingest.update_listeners(self.live_listener_configs(&new_config)?);
        if running.is_some() && config.logging.ingest_level != new_config.logging.ingest_level {
            ff_engine::set_ingest_log_level(
                self.id,
                new_config
                    .logging
                    .ingest_level
                    .parse()
                    .map_err(ServiceError::Conflict)?,
            );
        }
        *self
            .live_listener_labels
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = new_config
            .ingest
            .listeners
            .iter()
            .map(|input| (input.id, (input.name.clone(), input.backend.clone())))
            .collect();
        *config = new_config;

        Ok(())
    }

    pub(crate) fn live_listener_configs(
        &self,
        config: &PlayoutConfig,
    ) -> Result<Vec<LiveListenerConfig>, ServiceError> {
        config
            .ingest
            .listeners
            .iter()
            .filter(|input| input.enabled)
            .map(|input| {
                Ok(LiveListenerConfig {
                    id: input.id,
                    priority: input.priority,
                    idle_timeout: self.live_idle_timeout(input.id, input.idle_timeout_ms)?,
                    backend: LiveInputBackend::from_name(&input.backend).ok_or_else(|| {
                        ServiceError::BadRequest("invalid live input backend".into())
                    })?,
                    url: input.identifier.clone(),
                    options: input.options.clone(),
                    demuxer_options: input.demuxer_options.clone(),
                })
            })
            .collect()
    }

    pub(crate) fn live_idle_timeout(
        &self,
        id: i32,
        milliseconds: u32,
    ) -> Result<LiveIdleTimeout, ServiceError> {
        let mut timeouts = self
            .live_idle_timeouts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);

        if let Some(timeout) = timeouts.get(&id) {
            return Ok(timeout.clone());
        }

        let timeout = LiveIdleTimeout::new(milliseconds)
            .map_err(|error| ServiceError::BadRequest(error.to_string()))?;
        timeouts.insert(id, timeout.clone());

        Ok(timeout)
    }

    pub(crate) fn track_running_config(&self, config: PlayoutConfig) -> RunningConfigGuard {
        *self
            .live_listener_labels
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = config
            .ingest
            .listeners
            .iter()
            .map(|input| (input.id, (input.name.clone(), input.backend.clone())))
            .collect();
        let config = Arc::new(config);
        *self
            .running_config
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&config));

        RunningConfigGuard {
            slot: Arc::clone(&self.running_config),
            config,
        }
    }

    pub(crate) fn running_config(&self) -> Option<Arc<PlayoutConfig>> {
        self.running_config
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Keep restart-only source selection tied to the active player while
    /// retaining live updates to the rest of the configuration.
    pub(crate) async fn playback_config(&self) -> PlayoutConfig {
        let mut config = self.config.read().await.clone();

        if let Some(running) = self.running_config() {
            config.processing.mode = running.processing.mode.clone();
            config.processing.stream_copy = running.processing.stream_copy;
            config.processing.stream_copy_audio_track = running.processing.stream_copy_audio_track;
        }

        config
    }

    pub(crate) async fn stream_copy_active(&self) -> bool {
        if let Some(running) = self.running_config() {
            return running.processing.stream_copy;
        }

        self.config.read().await.processing.stream_copy
    }

    pub(crate) fn running_listener_label(&self, id: i32) -> Option<(String, String)> {
        self.live_listener_labels
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id)
            .cloned()
    }

    pub async fn start(&self) -> Result<(), ServiceError> {
        if self.is_alive.swap(true, Ordering::SeqCst) {
            return Ok(()); // runs already, don't start multiple instances
        }

        if let Err(error) = handles::update_player(&self.db_pool, self.id, true).await {
            self.is_alive.store(false, Ordering::SeqCst);
            return Err(error.into());
        }

        self.abort_supervisor().await;
        self.spawn_dev_metrics_snapshot().await;

        let generation = self.next_task_generation();
        self.log_dev_task("supervisor", "start", generation).await;
        let token = Self::replace_token(&self.supervisor_token).await;
        let self_clone = self.clone();
        let channel_id = self.id;

        let handle = tokio::spawn(Box::pin(supervisor_loop(
            self_clone, token, channel_id, generation,
        )));

        *self.supervisor_handle.lock().await = Some(handle);

        Ok(())
    }

    pub async fn foreground_start(&self, index: usize) -> Result<(), ServiceError> {
        if self.is_alive.swap(true, Ordering::SeqCst) {
            return Ok(()); // runs already, don't start multiple instances
        }

        if let Err(error) = handles::update_player(&self.db_pool, self.id, true).await {
            self.is_alive.store(false, Ordering::SeqCst);
            return Err(error.into());
        }

        self.list_init.store(true, Ordering::SeqCst);

        self.abort_supervisor().await;
        self.spawn_dev_metrics_snapshot().await;

        let generation = self.next_task_generation();
        self.log_dev_task("supervisor", "start", generation).await;
        let token = Self::replace_token(&self.supervisor_token).await;
        let self_clone = self.clone();
        let channel_id = self.id;

        if index + 1 == ARGS.channel.clone().unwrap_or_default().len() {
            let result = run_channel(self_clone).await;
            self.is_alive.store(false, Ordering::SeqCst);
            result?;
        } else {
            let handle = tokio::spawn(async move {
                if token.is_cancelled() {
                    self_clone.is_alive.store(false, Ordering::SeqCst);
                    return;
                }

                if let Err(e) = run_channel(self_clone.clone()).await {
                    error!(target: Target::All.as_str(), channel = channel_id; "Run channel <span class=\"log-number\">{channel_id}</span> failed: {e}");
                };
                self_clone.is_alive.store(false, Ordering::SeqCst);
            });

            *self.supervisor_handle.lock().await = Some(handle);
        }

        Ok(())
    }

    fn next_task_generation(&self) -> usize {
        self.task_generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    async fn log_dev_task(&self, task: &str, event: &str, generation: usize) {
        if cfg!(feature = "dev-metrics") {
            debug!(channel = self.id; "<span class=\"log-gray\">[Dev Metrics]</span> task=<span class=\"log-addr\">{task}</span> event=<span class=\"log-addr\">{event}</span> generation=<span class=\"log-number\">{generation}</span>");
        }
    }

    async fn replace_token(slot: &Arc<Mutex<Option<CancellationToken>>>) -> CancellationToken {
        let token = CancellationToken::new();
        let mut guard = slot.lock().await;

        if let Some(old_token) = guard.replace(token.clone()) {
            old_token.cancel();
        }

        token
    }

    async fn spawn_dev_metrics_snapshot(&self) {
        self.stop_task("metrics", &self.metrics_handle, &self.metrics_token)
            .await;

        if !cfg!(feature = "dev-metrics") {
            return;
        }

        let generation = self.next_task_generation();
        self.log_dev_task("metrics", "start", generation).await;
        let token = Self::replace_token(&self.metrics_token).await;
        let manager = self.clone();
        let system = self.system.clone();
        let handle = tokio::spawn(Box::pin(metrics_snapshot_loop(
            manager, system, token, generation,
        )));

        *self.metrics_handle.lock().await = Some(handle);
    }

    async fn stop_task(
        &self,
        task_name: &str,
        handle: &Arc<Mutex<Option<JoinHandle<()>>>>,
        token: &Arc<Mutex<Option<CancellationToken>>>,
    ) {
        let had_token = if let Some(token) = token.lock().await.take() {
            token.cancel();
            true
        } else {
            false
        };

        if had_token {
            self.log_dev_task(task_name, "cancel_requested", 0).await;
        }

        if let Some(mut task) = handle.lock().await.take() {
            tokio::select! {
                _ = &mut task => {
                    self.log_dev_task(task_name, "joined", 0).await;
                }
                _ = sleep(Duration::from_secs(2)) => {
                    self.log_dev_task(task_name, "abort_fallback", 0).await;
                    task.abort();
                    let _ = task.await;
                }
            }
        }
    }

    pub async fn abort_supervisor(&self) {
        self.stop_task(
            "supervisor",
            &self.supervisor_handle,
            &self.supervisor_token,
        )
        .await;
    }

    /// Wait for the active playout run to return and release its engine resources.
    ///
    /// `stop_all` requests that the current clip is skipped before this method
    /// is called. Cancelling its token interrupts retry waits without dropping
    /// an active `player`; only the timeout below may abort that task.
    pub async fn stop_supervisor(&self) {
        if let Some(token) = self.supervisor_token.lock().await.take() {
            token.cancel();
        }

        let task = self.supervisor_handle.lock().await.take();

        if let Some(mut task) = task {
            match tokio::time::timeout(SUPERVISOR_STOP_TIMEOUT, &mut task).await {
                Ok(_) => {
                    self.log_dev_task("supervisor", "joined", 0).await;
                }
                Err(_) => {
                    warn!(channel = self.id;
                        "Playout did not stop within {} seconds; aborting supervisor task",
                        SUPERVISOR_STOP_TIMEOUT.as_secs()
                    );
                    task.abort();
                    let _ = task.await;
                }
            }
        }
    }

    pub async fn stop_validation(&self) {
        self.stop_task("validator", &self.validation_handle, &self.validation_token)
            .await;
    }

    pub async fn stop_dev_metrics_snapshot(&self) {
        self.stop_task("metrics", &self.metrics_handle, &self.metrics_token)
            .await;
    }

    pub async fn spawn_task_runner(&self) {
        self.stop_task(
            "task_runner",
            &self.task_runner_handle,
            &self.task_runner_token,
        )
        .await;

        let token = Self::replace_token(&self.task_runner_token).await;
        let manager = self.clone();
        let handle = tokio::spawn(async move {
            crate::utils::task_runner::run(manager, token).await;
        });
        *self.task_runner_handle.lock().await = Some(handle);
    }

    pub async fn spawn_validation(
        &self,
        config: PlayoutConfig,
        current_list: Arc<Mutex<Vec<Media>>>,
        playlist: crate::player::utils::JsonPlaylist,
        is_alive: Arc<AtomicBool>,
    ) {
        self.stop_validation().await;

        let generation = self.next_task_generation();
        self.log_dev_task("validator", "start", generation).await;
        let token = Self::replace_token(&self.validation_token).await;
        let manager = self.clone();
        let handle = tokio::spawn(async move {
            crate::player::utils::json_validate::validate_playlist(
                config,
                current_list,
                playlist,
                is_alive,
                token.clone(),
            )
            .await;

            let event = if token.is_cancelled() {
                "done_cancelled"
            } else {
                "done"
            };
            manager.log_dev_task("validator", event, generation).await;
        });

        *self.validation_handle.lock().await = Some(handle);
    }

    pub async fn stop(&self, unit: ProcessUnit) {
        self.storage.stop_watch().await;

        let child = match unit {
            Decoder => &self.decoder,
            Encoder => &self.encoder,
            Ingest => &self.ingest,
        };

        if let Some(p) = child.lock().await.as_mut()
            && let Err(e) = p.kill().await
            && !e.to_string().contains("exited process")
        {
            error!("Failed to kill {unit} process: {e}");
        }

        self.wait(unit).await;
    }

    /// Wait for process to proper close.
    /// This prevents orphaned/zombi processes in system
    pub async fn wait(&self, unit: ProcessUnit) {
        let child = match unit {
            Decoder => &self.decoder,
            Encoder => &self.encoder,
            Ingest => &self.ingest,
        };

        if let Some(proc) = child.lock().await.as_mut() {
            let mut counter = 0;
            loop {
                match proc.try_wait() {
                    Ok(Some(_)) => {
                        break;
                    }
                    Ok(None) => {
                        if counter > 300 {
                            break;
                        }
                        tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;

                        counter += 1;
                    }
                    Err(e) => {
                        if !e.to_string().contains("exited process") {
                            error!(target: Target::All.as_str(), channel = self.id; "{unit}: {e}");
                        }
                    }
                }
            }
        }

        *child.lock().await = None;

        tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
    }

    /// No matter what is running, terminate them all.
    pub async fn stop_all(&self, permanent: bool) {
        let channel_id = self.id;

        if permanent {
            if self.is_alive.load(Ordering::SeqCst) {
                debug!(target: Target::All.as_str(), channel = channel_id; "Deactivate playout and stop all child processes from channel: <span class=\"log-number\">{channel_id}</span>");
            }

            if let Err(e) = handles::update_player(&self.db_pool, channel_id, false).await {
                error!(target: Target::All.as_str(), channel = channel_id; "Player status cannot be written: {e}");
            };

            self.stop_dev_metrics_snapshot().await;
        } else {
            debug!(target: Target::All.as_str(), channel = channel_id; "Stop all child processes from channel: <span class=\"log-number\">{channel_id}</span>");
        }

        self.is_alive.store(false, Ordering::SeqCst);
        self.logo_control.stop();
        self.graphics.cancel();
        manual::stop_runtime(self).await;
        self.playback_control.lock().await.skip_current();
        // Restarts and shutdown must also cancel an in-flight validator, not
        // only permanent stops. Its blocking FFmpeg analysis owns resources.
        self.stop_validation().await;
        self.graphics.join(channel_id).await;
        self.stop_task(
            "task_runner",
            &self.task_runner_handle,
            &self.task_runner_token,
        )
        .await;

        for unit in [Decoder, Encoder, Ingest] {
            self.stop(unit).await;
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ChannelController {
    pub managers: Vec<ChannelManager>,
}

impl ChannelController {
    pub fn new() -> Self {
        Self { managers: vec![] }
    }

    pub fn add(&mut self, manager: ChannelManager) {
        self.managers.push(manager);
    }

    pub fn get(&self, id: i32) -> Option<ChannelManager> {
        self.managers.iter().find(|m| m.id == id).cloned()
    }

    pub fn remove(&mut self, id: i32) {
        let mut indices = Vec::new();

        for (i, manager) in self.managers.iter().enumerate() {
            let channel_id = manager.id;
            if channel_id == id {
                indices.push(i);
            }
        }

        indices.reverse();

        for i in indices {
            self.managers.remove(i);
        }
    }
}

fn next_retry_delay(previous: Duration, run_time: Duration) -> Duration {
    if run_time < Duration::from_secs(60) {
        cmp::min(previous * 2, Duration::from_secs(180))
    } else {
        Duration::from_secs(1)
    }
}

async fn supervisor_loop(
    manager: ChannelManager,
    token: CancellationToken,
    channel_id: i32,
    generation: usize,
) {
    let mut retry_delay = Duration::from_millis(500);

    loop {
        if token.is_cancelled() || manager.shutdown.is_cancelled() {
            break;
        }

        if !manager.channel.lock().await.active {
            break;
        }

        manager.is_alive.store(true, Ordering::SeqCst);
        manager.list_init.store(true, Ordering::SeqCst);

        let timer = Instant::now();
        let result = run_channel(manager.clone()).await;
        let run_time = timer.elapsed();

        if token.is_cancelled()
            || manager.shutdown.is_cancelled()
            || !manager.is_alive.load(Ordering::SeqCst)
            || !manager.channel.lock().await.active
        {
            break;
        }

        manager.stop_all(false).await;

        if token.is_cancelled()
            || manager.shutdown.is_cancelled()
            || !manager.channel.lock().await.active
        {
            break;
        }

        retry_delay = next_retry_delay(retry_delay, run_time);

        let retry_seconds = retry_delay.as_secs();
        let unit = if retry_seconds == 1 {
            "second"
        } else {
            "seconds"
        };
        let retry_msg =
            format!("Retry in <span class=\"log-number\">{retry_seconds}</span> {unit}");
        let run_seconds = run_time.as_secs_f64();

        match result {
            Err(e) => error!(target: Target::All.as_str(), channel = channel_id;
                "Run channel <span class=\"log-number\">{channel_id}</span> failed after {run_seconds:.1}s: {e} | {retry_msg}"),
            Ok(()) => warn!(target: Target::All.as_str(), channel = channel_id;
                "Channel <span class=\"log-number\">{channel_id}</span> ended unexpectedly while still active | {retry_msg}"),
        }

        tokio::select! {
            _ = token.cancelled() => break,
            _ = manager.shutdown.cancelled() => break,
            _ = sleep(retry_delay) => {}
        }
    }

    let event = if token.is_cancelled() {
        "done_cancelled"
    } else {
        "done"
    };
    manager.log_dev_task("supervisor", event, generation).await;
    trace!("Async start done");
}

async fn metrics_snapshot_loop(
    manager: ChannelManager,
    system: SystemStat,
    token: CancellationToken,
    generation: usize,
) {
    loop {
        tokio::select! {
            _ = token.cancelled() => break,
            _ = sleep(Duration::from_secs(180)) => {
                let metrics = tokio::runtime::Handle::current().metrics();
                let (thread_count, rss) = system.process_snapshot().await;
                #[cfg(tokio_unstable)]
                debug!(

                    channel = manager.id;
                    "<span class=\"log-gray\">[Dev Metrics]</span> task=<span class=\"log-addr\">runtime_snapshot</span> event=<span class=\"log-addr\">tick</span> generation=<span class=\"log-number\">{generation}</span> tokio_alive=<span class=\"log-number\">{}</span> tokio_workers=<span class=\"log-number\">{}</span> global_queue_depth=<span class=\"log-number\">{}</span> blocking_queue_depth=<span class=\"log-number\">{}</span> threads=<span class=\"log-number\">{thread_count}</span> rss=<span class=\"log-number\">{rss}</span>",
                    metrics.num_alive_tasks(),
                    metrics.num_workers(),
                    metrics.global_queue_depth(),
                    metrics.blocking_queue_depth(),
                );
                #[cfg(not(tokio_unstable))]
                debug!(

                    channel = manager.id;
                    "<span class=\"log-gray\">[Dev Metrics]</span> task=<span class=\"log-addr\">runtime_snapshot</span> event=<span class=\"log-addr\">tick</span> generation=<span class=\"log-number\">{generation}</span> tokio_alive=<span class=\"log-number\">{}</span> tokio_workers=<span class=\"log-number\">{}</span> global_queue_depth=<span class=\"log-number\">{}</span> threads=<span class=\"log-number\">{thread_count}</span> rss=<span class=\"log-number\">{rss}</span>",
                    metrics.num_alive_tasks(),
                    metrics.num_workers(),
                    metrics.global_queue_depth(),
                );
            }
        }
    }

    let event = if token.is_cancelled() {
        "done_cancelled"
    } else {
        "done"
    };
    manager.log_dev_task("metrics", event, generation).await;
}

async fn run_channel(manager: ChannelManager) -> Result<(), ServiceError> {
    let config = {
        let guard = manager.config.read().await;
        guard.clone()
    };

    let filler_list = manager.filler_list.clone();
    let channel_id = config.general.channel_id;

    debug!(target: Target::All.as_str(), channel = channel_id; "Start ffplayout v{VERSION}, channel: <span class=\"log-number\">{channel_id}</span>");

    let need_fill = {
        let list = filler_list.lock().await;
        list.is_empty()
    };

    if need_fill {
        // Fill filler list, can also be a single file.
        // INFO: Was running in a thread, but when it runs in a tokio task and
        // after start a filler is needed, the first one will be ignored because the list is not filled.
        manager
            .storage
            .fill_filler_list(&config, Some(filler_list.clone()))
            .await;
    }

    // 4. Player starten
    player(manager).await
}

#[cfg(test)]
mod tests {
    use crate::{
        test_support::channel_manager,
        utils::config::{OutputMode, ProcessMode},
    };

    use super::*;

    #[test]
    fn retries_grow_to_three_minutes_and_reset_after_a_stable_run() {
        let mut delay = Duration::from_millis(500);

        for expected in [1, 2, 4, 8, 16, 32, 64, 128, 180, 180] {
            delay = next_retry_delay(delay, Duration::ZERO);
            assert_eq!(delay, Duration::from_secs(expected));
        }

        assert_eq!(
            next_retry_delay(delay, Duration::from_millis(59_999)),
            Duration::from_secs(180)
        );
        delay = next_retry_delay(delay, Duration::from_secs(60));
        assert_eq!(delay, Duration::from_secs(1));
        assert_eq!(
            next_retry_delay(delay, Duration::ZERO),
            Duration::from_secs(2)
        );
    }

    #[tokio::test]
    async fn supervisor_throttles_empty_sources_and_errors_and_cancels_retry_waits() {
        for fail in [false, true] {
            for shutdown in [false, true] {
                let (manager, pool) = channel_manager().await;
                let root = manager.storage.root.read().await.clone();
                {
                    let mut config = manager.config.write().await;
                    config.processing.mode = ProcessMode::Folder;
                    config.processing.add_logo = false;
                    config.output.mode = OutputMode::Stream;
                    config.output.discard = true;
                    config.outputs.clear();
                    config.ingest.listeners.clear();
                    if fail {
                        config.audio.volume = f64::NAN;
                    }
                }
                manager.channel.lock().await.active = true;
                manager.is_alive.store(true, Ordering::SeqCst);
                let result =
                    tokio::time::timeout(Duration::from_secs(5), run_channel(manager.clone()))
                        .await
                        .unwrap();
                assert_eq!(
                    result.is_err(),
                    fail,
                    "exercise both normal EOF and error returns"
                );
                manager.is_alive.store(false, Ordering::SeqCst);
                manager.start().await.unwrap();
                tokio::time::timeout(Duration::from_secs(5), async {
                    while manager.is_alive.load(Ordering::SeqCst) {
                        sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .expect("returned run must enter retry cleanup");
                sleep(Duration::from_millis(100)).await;
                assert!(
                    !manager.is_alive.load(Ordering::SeqCst),
                    "must not restart immediately"
                );
                assert!(
                    !manager
                        .supervisor_handle
                        .lock()
                        .await
                        .as_ref()
                        .unwrap()
                        .is_finished()
                );
                // Only a new player run can apply this config value to the runtime control.
                assert_ne!(manager.audio_effects.volume(), 0.25);
                manager.config.write().await.audio.volume = 0.25;
                tokio::time::timeout(Duration::from_secs(5), async {
                    while manager.audio_effects.volume() != 0.25
                        || manager.is_alive.load(Ordering::SeqCst)
                    {
                        sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .expect("retry must start a new run and return to backoff");
                sleep(Duration::from_millis(100)).await;
                if shutdown {
                    manager.shutdown.cancel();
                    let task = manager.supervisor_handle.lock().await.take().unwrap();
                    tokio::time::timeout(Duration::from_millis(500), task)
                        .await
                        .unwrap()
                        .unwrap();
                } else {
                    tokio::time::timeout(Duration::from_millis(500), manager.stop_supervisor())
                        .await
                        .expect("stop must interrupt the retry delay");
                }
                assert!(!manager.is_alive.load(Ordering::SeqCst));
                pool.close().await;
                tokio::fs::remove_dir_all(root).await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn temporary_stop_cancels_and_joins_the_validator() {
        let (manager, pool) = channel_manager().await;
        let root = manager.config.read().await.storage.path.clone();
        let token = CancellationToken::new();
        let worker_token = token.clone();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        *manager.validation_token.lock().await = Some(token.clone());
        *manager.validation_handle.lock().await = Some(tokio::spawn(async move {
            worker_token.cancelled().await;
            done_tx.send(()).unwrap();
        }));
        manager.stop_all(false).await;
        assert!(token.is_cancelled());
        done_rx.await.unwrap();
        assert!(manager.validation_handle.lock().await.is_none());
        pool.close().await;
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn saving_idle_timeout_updates_the_existing_runtime_control() {
        let (manager, _pool) = channel_manager().await;
        let mut saved = manager.config.read().await.clone();
        let listener = saved.ingest.listeners.first_mut().unwrap();
        let id = listener.id;
        let control = manager
            .live_idle_timeout(id, listener.idle_timeout_ms)
            .unwrap();
        let untouched = manager.live_idle_timeout(777, 9000).unwrap();
        listener.idle_timeout_ms = 4500;
        manager.update_config(saved.clone()).await.unwrap();
        assert_eq!(control.duration(), Duration::from_millis(4500));
        assert_eq!(untouched.duration(), Duration::from_millis(9000));
        // A stale startup snapshot must reuse the latest live control.
        assert_eq!(
            manager.live_idle_timeout(id, 2000).unwrap().duration(),
            control.duration()
        );
        saved.ingest.listeners[0].idle_timeout_ms = 0;
        assert!(manager.update_config(saved).await.is_err());
        assert_eq!(control.duration(), Duration::from_millis(4500));
        tokio::fs::remove_dir_all(manager.storage.root.read().await.clone())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn playout_status_reports_runtime_volume() {
        let (manager, _pool) = channel_manager().await;
        let desktop_volume = manager.audio_effects.clone();

        desktop_volume.set_volume(0.25).unwrap();

        let status = crate::player::utils::get_data_map(&manager).await;

        assert_eq!(status["volume"], 0.25);

        tokio::fs::remove_dir_all(manager.storage.root.read().await.clone())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn saving_listener_changes_updates_labels_and_replaces_the_desired_set() {
        let (manager, pool) = channel_manager().await;
        let mut saved = manager.config.read().await.clone();
        let id = saved.ingest.listeners[0].id;
        let _running = manager.track_running_config(saved.clone());
        let ingest = manager.playback_control.lock().await.live_ingest();
        saved.ingest.listeners[0].auto_takeover = false;
        saved.ingest.listeners[0].enabled = true;
        saved.ingest.listeners[0].name = "New name".into();
        manager.update_config(saved.clone()).await.unwrap();
        assert!(!ingest.automatic(id));
        assert_eq!(manager.running_listener_label(id).unwrap().0, "New name");
        let status = crate::player::utils::get_data_map(&manager).await;
        assert!(ingest.snapshot().is_empty(), "no publisher is connected");
        assert_eq!(status["ingest_inputs"][0]["name"], "New name");
        assert_eq!(status["ingest_inputs"][0]["ready"], false);
        assert_eq!(status["ingest_inputs"][0]["session"], "");

        saved.ingest.listeners[0].name = "Renamed while waiting".into();
        manager.update_config(saved.clone()).await.unwrap();
        assert_eq!(
            crate::player::utils::get_data_map(&manager).await["ingest_inputs"][0]["name"],
            "Renamed while waiting"
        );

        saved.ingest.listeners[0].enabled = false;
        manager.update_config(saved.clone()).await.unwrap();
        assert!(
            crate::player::utils::get_data_map(&manager).await["ingest_inputs"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        saved.ingest.listeners.clear();
        manager.update_config(saved).await.unwrap();
        assert!(manager.running_listener_label(id).is_none());
        assert!(ingest.automatic(id));
        pool.close().await;
        tokio::fs::remove_dir_all(manager.storage.root.read().await.clone())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn failed_start_restores_not_running_state() {
        let (manager, pool) = channel_manager().await;
        pool.close().await;

        assert!(manager.start().await.is_err());
        assert!(!manager.is_alive.load(Ordering::SeqCst));
        assert!(manager.supervisor_handle.lock().await.is_none());
        tokio::fs::remove_dir_all(manager.storage.root.read().await.clone())
            .await
            .unwrap();
    }
}
