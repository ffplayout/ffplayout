use std::{
    fmt,
    path::Path,
    sync::{PoisonError, atomic::Ordering},
    time::Duration,
};

use ff_engine::{
    AsyncPlayout, AudioLevelCallback, ClipPlaybackOptions, ClipResult, EncodingConfig, HlsHealth,
    LogLevel, LogoConfig, LogoFade, OutputConfig, RecordingConfig, TextOverlayState,
};
use log::*;
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;

use crate::{
    file::norm_abs_path,
    player::{
        controller::{ChannelManager, ProcessingGuard, loudness_config},
        graphics::manual,
        input::{SourceIterator, source_generator, source_generator_with_config},
        process_diagnostics::ProcessDiagnostics,
        utils::{Media, sec_to_time},
    },
    utils::{
        config::{
            ENGINE_AUDIO_SAMPLE_RATE, EncodingSource, HLS_COPY_CODEC_SWITCH,
            HLS_COPY_SOURCE_VARIANTS, OutputMode, PlayoutConfig, ProcessMode,
        },
        control::{PlayerCtl, control_state},
        errors::ServiceError,
    },
};

/// Request recovery when an active program stops dispatching video frames.
const PROGRAM_STALL_TIMEOUT: Duration = Duration::from_secs(60);
const PROGRAM_STALL_CHECK_INTERVAL: Duration = Duration::from_secs(5);

pub(crate) fn logo_config(config: &PlayoutConfig) -> Option<LogoConfig> {
    config.processing.add_logo.then(|| LogoConfig {
        high_quality: config.processing.logo_high_quality,
        cache_mib: config.processing.graphics_cache_mib,
        path: config.processing.logo_path.clone(),
        scale: (!config.processing.logo_scale.trim().is_empty())
            .then(|| config.processing.logo_scale.clone()),
        opacity: config.processing.logo_opacity,
        position: config.processing.logo_position.clone(),
    })
}

pub async fn player(manager: ChannelManager) -> Result<(), ServiceError> {
    // Initialize the runtime audio controls from the same configuration that
    // audio updates will see as running.
    let configuration_update = manager.configuration_update.lock().await;
    let config = manager.config.read().await.clone();
    manager
        .graphics
        .preparation()
        .set_animation_cache_mib(config.processing.graphics_cache_mib)
        .map_err(|error| ServiceError::BadRequest(error.to_string()))?;
    let _running_config = manager.track_running_config(config.clone());
    *manager
        .live_output_config
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = None;
    validate_supported_config(&config)?;
    if config.processing.stream_copy {
        drop(configuration_update);

        return play_stream_copy(manager, &config).await;
    }

    manager
        .audio_effects
        .set_volume(config.audio.volume)
        .map_err(engine_error)?;
    if let Ok(mut audio_level) = manager.audio_level.lock() {
        *audio_level = None;
    }
    let mut output_config = engine_output_config(
        &config,
        manager.audio_effects.clone(),
        manager.live_loudness.clone(),
        manager.loudness_meter.clone(),
        manager.audio_level.clone(),
        manager.text_overlay.clone(),
        desktop_control_callback(manager.clone()),
    )?;
    // Source selection and dynamics start with the saved settings for this run.
    manager.live_loudness.update(
        config.audio.loudness_scope != "off",
        loudness_config(&config.audio),
    );
    drop(configuration_update);

    output_config.graphics_preparation = manager.graphics.preparation();
    output_config.manual_graphics = manager.manual_graphics.clone();
    output_config.logo_control = manager.logo_control.clone();
    output_config.output_timing_diagnostics = crate::ARGS.timing_diagnostics;
    let mut moq_attachments = Vec::new();
    manager.output_status.clear();
    output_config.output_status = manager.output_status.clone();
    let parallel = !config.output.discard
        && (config.output.mode != OutputMode::Desktop || !config.output.enabled)
        || !config.outputs.is_empty();
    let moq_demanded = manager.moq_demand.active();
    let playout = if parallel {
        super::instances::open_parallel_playout(
            &config,
            &mut output_config,
            &mut moq_attachments,
            moq_demanded,
            crate::moq::AudioMeterSource::new(
                manager.audio_level.clone(),
                manager.loudness_meter.clone(),
            ),
        )
        .await?
    } else {
        open_playout(&config, output_config.clone()).await?
    };
    manager
        .live_output_config
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_with(|| config.clone());
    let demand_watcher = manager
        .output_status
        .supports_live_updates()
        .then(|| crate::moq::watch_demand(manager.clone(), moq_demanded));
    {
        let saved = manager.config.read().await;
        let mut control = manager.playback_control.lock().await;
        *manager.navigation_target.lock().await = None;
        *control = playout.playback_control();
        control.live_ingest().configure_automatic(
            config
                .ingest
                .listeners
                .iter()
                .chain(&saved.ingest.listeners)
                .map(|input| {
                    (
                        input.id,
                        input.auto_takeover
                            && !matches!(input.backend.as_str(), "ndi" | "decklink"),
                    )
                }),
        );
    }
    if config.output.mode == OutputMode::Desktop {
        #[cfg(feature = "desktop-cpu")]
        info!(channel = config.general.channel_id;
            "Desktop output uses crates/engine winit/softbuffer CPU renderer"
        );
        #[cfg(not(feature = "desktop-cpu"))]
        info!(channel = config.general.channel_id;
            "Desktop output uses crates/engine winit/wgpu renderer"
        );
    }

    // Attach an empty relay as well, so listeners can be added while playing.
    let saved = manager.config.read().await;
    let listeners = manager.live_listener_configs(&saved)?;
    let count = listeners.len();
    ff_engine::set_ingest_log_level(
        manager.id,
        saved
            .logging
            .ingest_level
            .parse()
            .map_err(ServiceError::Conflict)?,
    );
    manager
        .playback_control
        .lock()
        .await
        .live_ingest()
        .update_listeners(listeners.clone());
    let graphics_canvas = (output_config.width, output_config.height);
    playout
        .start_live_listeners(listeners, output_config)
        .await
        .map_err(engine_error)?;
    drop(saved);
    if count > 0 {
        info!(channel = config.general.channel_id; "Started {count} live listener(s)");
    }

    let result = match (parallel, &config.output.mode) {
        (false, OutputMode::HLS) => {
            play_hls(manager.clone(), &config, &playout, graphics_canvas).await
        }
        (true, _) => play_watched(manager.clone(), &config, &playout, graphics_canvas).await,
        _ => play_loop(manager.clone(), &config, &playout, None, graphics_canvas).await,
    };

    drop(demand_watcher);
    manager.logo_control.stop();
    manager.graphics.cancel();
    manual::stop_runtime(&manager).await;
    let finish_result = playout.finish().await.map_err(engine_error);
    manager.graphics.join(config.general.channel_id).await;
    for attachment in moq_attachments {
        if let Err(error) = attachment.finish().await {
            warn!(channel = config.general.channel_id; "MoQ output shutdown: {error}");
        }
    }
    result?;
    finish_result
}

async fn play_stream_copy(
    manager: ChannelManager,
    config: &PlayoutConfig,
) -> Result<(), ServiceError> {
    use ff_engine::{CopyTarget, FolderClipResult, PlaybackControl, StreamCopy};

    let id = config.general.channel_id;
    let control = PlaybackControl::default();
    let mut targets = Vec::new();
    let mut fixed_variants = None;
    let mut fixed_audio = Vec::new();

    for output in config.active_outputs() {
        let mut engine = OutputConfig::new(1920, 1080, 25, ENGINE_AUDIO_SAMPLE_RATE);
        if output.has_configured_copy_ladder() {
            let output = config.configured_copy_output(output);
            let frame_rate = ff_engine::program_frame_rate(output.fps)
                .ok_or_else(|| ServiceError::Conflict("invalid program frame rate".into()))?;
            engine = OutputConfig::with_frame_rate(
                output.width,
                output.height,
                frame_rate,
                ENGINE_AUDIO_SAMPLE_RATE,
            )
            .with_encoding(
                output.video_codec.clone(),
                output.video_options.clone(),
                output.audio_codec.clone(),
                output.audio_options.clone(),
                u64::from(output.audio_bitrate) * 1_000,
            );
            fixed_variants = Some(output.hls_streams().map_err(ServiceError::Conflict)?);
            fixed_audio = output
                .hls_copy_audio(config.processing.stream_copy_audio_track)
                .map_err(ServiceError::Conflict)?;
        }
        engine.channel_id = Some(id);
        engine.ffmpeg_log_level = config
            .logging
            .ffmpeg_level
            .parse()
            .map_err(ServiceError::Conflict)?;
        engine.ingest_log_level = config
            .logging
            .ingest_level
            .parse()
            .map_err(ServiceError::Conflict)?;
        engine
            .ffmpeg_ignore_lines
            .clone_from(&config.logging.ignore_lines);
        engine.protocol_options.clone_from(&output.protocol_options);
        engine.muxer_options = output.engine_muxer_options();

        if output.mode == OutputMode::HLS
            && let Some(value) = output.muxer_options.get(HLS_COPY_CODEC_SWITCH)
        {
            engine
                .muxer_options
                .insert(HLS_COPY_CODEC_SWITCH.into(), value.clone());
        }

        engine.metadata_options.clone_from(&output.metadata_options);

        let target = match output.mode {
            OutputMode::HLS => CopyTarget::Hls {
                path: hls_output_target(config, output, &mut engine)?,
                segment_seconds: output.hls_segment_duration,
                list_size: output.hls_list_size,
            },
            OutputMode::Stream => CopyTarget::Stream {
                path: output.stream_url.trim().into(),
                muxer: output.copy_stream_muxer().into(),
            },
            _ => {
                return Err(ServiceError::Conflict(
                    "unsupported stream copy output".into(),
                ));
            }
        };

        engine.output_status = manager.output_status.clone();
        targets.push((output.id, target, engine));
    }

    manager.output_status.clear();
    *manager.navigation_target.lock().await = None;
    *manager.playback_control.lock().await = control.clone();

    let mut copy = StreamCopy::new(targets, control).map_err(engine_error)?;

    copy.select_audio_track(config.processing.stream_copy_audio_track)
        .map_err(engine_error)?;

    if config
        .active_outputs()
        .any(crate::utils::config::Output::copy_transcode_fallback)
    {
        copy.enable_transcode_fallback().map_err(engine_error)?;
    }

    if config.active_outputs().any(|output| {
        output.mode == OutputMode::HLS
            && output
                .muxer_options
                .get(HLS_COPY_SOURCE_VARIANTS)
                .is_some_and(|value| value == "1")
    }) {
        copy.enable_hls_source_variants().map_err(engine_error)?;
    }

    if let Some(variants) = fixed_variants {
        copy.configure_hls_copy_ladder(variants)
            .map_err(engine_error)?;
        if !fixed_audio.is_empty() {
            copy.configure_hls_copy_audio(fixed_audio)
                .map_err(engine_error)?;
        }
    }

    copy.set_filler(
        config
            .storage
            .filler_path
            .is_file()
            .then(|| config.storage.filler_path.to_string_lossy().into_owned()),
    );
    let history = start_airing_history(&manager, config).await;
    let mut sources = source_generator_with_config(manager.clone(), config).await;
    let mut playback_result = Ok(());
    let folder = config.processing.mode == ProcessMode::Folder;
    let mut retry = false;

    info!(channel = id; "Stream copy mode active, source audio track {}", config.processing.stream_copy_audio_track);

    while manager.is_alive.load(Ordering::SeqCst) && !copy.stopping() {
        let candidate = match &mut sources {
            SourceIterator::Folder(folder) if retry => folder.next_candidate().await,
            _ => sources.next().await,
        };
        retry = false;

        let Some(node) = candidate else {
            if folder
                && !copy.stopping()
                && !manager.shutdown.is_cancelled()
                && manager.is_alive.load(Ordering::SeqCst)
            {
                playback_result = Err(ServiceError::Conflict(
                    "stream copy found no playable files in the channel folder".into(),
                ));
            }

            break;
        };

        if node.skip || !manager.is_alive.load(Ordering::SeqCst) {
            continue;
        }

        if !node.audio.is_empty() || node.graphics.is_some() {
            playback_result = Err(ServiceError::Conflict(
                "stream copy cannot use external audio or playlist graphics".into(),
            ));

            break;
        }

        let unavailable = node.source.is_empty()
            || (!crate::player::utils::is_remote(&node.source)
                && !Path::new(&node.source).is_file());
        let use_filler = unavailable && config.storage.filler_path.is_file();
        let seek = if use_filler { 0.0 } else { node.seek };
        let duration = node.out - node.seek;
        let deadline = node.fallback_deadline;
        let source = if use_filler {
            config.storage.filler_path.to_string_lossy().into_owned()
        } else {
            node.source.clone()
        };
        let options = if use_filler {
            ff_engine::SourceInputOptions::default()
        } else {
            node.effective_input_options.clone()
        };

        let occurrence = if unavailable || node.is_placeholder {
            None
        } else {
            node.occurrence.clone()
        };
        let mut airing = None;

        let display_path = crate::player::utils::media_path_for_log(&source);
        let report_start = async |started, mode: Option<&str>| {
            *manager.current_media.lock().await = Some((node, started));

            if let Some(mode) = mode {
                info!(channel = id; "[{mode}] Play {} for {}", display_path, sec_to_time(duration));
            }

            dispatch_clip_task(&manager, config).await;
        };

        let playback = if let Some(deadline) = deadline {
            report_start(Instant::now(), None).await;

            tokio::task::spawn_blocking(move || {
                let result = copy.pad_until(deadline).map(|()| FolderClipResult::Played);

                (copy, result, source)
            })
        } else {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let playback = tokio::task::spawn_blocking(move || {
                let on_start = move |encoded| {
                    let _ = tx.send((Instant::now(), encoded));
                };
                let result = if folder {
                    copy.play_folder_clip_with_mode(&source, &options, duration, on_start)
                } else {
                    copy.play_clip_with_mode(&source, &options, seek, duration, on_start)
                        .map(|completed| {
                            if completed {
                                FolderClipResult::Played
                            } else {
                                FolderClipResult::Interrupted
                            }
                        })
                };

                (copy, result, source)
            });

            if let Ok((started, encoded)) = rx.await {
                if let (Some(history), Some(occurrence)) = (&history, &occurrence) {
                    airing = history.start(occurrence);
                }

                let mode = if encoded {
                    "Stream encode"
                } else {
                    "Stream copy"
                };

                report_start(started, Some(mode)).await;
            }

            playback
        };

        let (returned, result, source) = playback.await.map_err(engine_error)?;

        copy = returned;

        if let (Some(history), Some(airing)) = (&history, airing) {
            let outcome = match &result {
                Ok(FolderClipResult::Played)
                    if occurrence
                        .as_ref()
                        .is_some_and(|item| seek - item.planned_in > 0.1) =>
                {
                    "partial"
                }
                Ok(FolderClipResult::Played) => "played",
                Ok(FolderClipResult::Skipped(_)) => "skipped",
                Ok(FolderClipResult::Interrupted) | Err(_) => "interrupted",
            };
            history.end(airing, outcome);
        }

        match result {
            Ok(FolderClipResult::Skipped(error)) => {
                warn!(channel = id; "Skipping folder clip {} in stream copy: {error:#}", crate::player::utils::media_path_for_log(&source));
                retry = true;
            }
            Ok(_) => {}
            Err(error) => {
                if manager.is_alive.load(Ordering::SeqCst) && !copy.stopping() {
                    playback_result = Err(engine_error(error));
                }

                break;
            }
        }
    }

    let finish = tokio::task::spawn_blocking(move || copy.finish())
        .await
        .map_err(engine_error)?
        .map_err(engine_error);

    if let Err(error) = &playback_result {
        for output in config.active_outputs() {
            manager.output_status.fail(output.id, error);
        }
    }

    playback_result.and(finish)
}

async fn dispatch_clip_task(manager: &ChannelManager, config: &PlayoutConfig) {
    let id = config.general.channel_id;

    if config.task.enable {
        if config.task.path.is_file() {
            manager.spawn_task_runner().await;
        } else {
            error!(channel = id;
                "<span class=\"log-cmd\">{:?}</span> executable not exists!",
                config.task.path
            );
        }
    }
}

/// Play with a watchdog on the program clock of the parallel outputs.
async fn play_watched(
    manager: ChannelManager,
    config: &PlayoutConfig,
    playout: &AsyncPlayout,
    graphics_canvas: (u32, u32),
) -> Result<(), ServiceError> {
    let watchdog = program_watchdog(
        config.general.channel_id,
        manager.output_status.clone(),
        PROGRAM_STALL_TIMEOUT,
        PROGRAM_STALL_CHECK_INTERVAL,
        playout.playback_control(),
    );

    tokio::select! {
        result = watchdog => result,
        result = play_loop(manager, config, playout, None, graphics_canvas) => result,
    }
}

/// Request recovery after the first program frame has armed the watchdog.
/// The supervisor restarts only after the previous engine worker exits.
async fn program_watchdog(
    channel_id: i32,
    output_status: ff_engine::OutputStatus,
    timeout: Duration,
    check_interval: Duration,
    playback_control: ff_engine::PlaybackControl,
) -> Result<(), ServiceError> {
    loop {
        sleep(check_interval).await;

        let Some(age) = output_status.program_frame_age() else {
            continue;
        };

        if age > timeout {
            error!(channel = channel_id;
                "Playout produced no frames for <span class=\"log-number\">{:.3}s</span>; requesting playout restart",
                age.as_secs_f32()
            );
            playback_control.restart_playout();

            return Err(ServiceError::Conflict("Playout stalled".to_string()));
        }
    }
}

async fn play_hls(
    manager: ChannelManager,
    config: &PlayoutConfig,
    playout: &AsyncPlayout,
    graphics_canvas: (u32, u32),
) -> Result<(), ServiceError> {
    let hls_duration = u64::from(config.output.hls_segment_duration);
    let hls_health = playout
        .hls_health()
        .ok_or_else(|| ServiceError::Conflict("HLS output has no health monitor".to_string()))?;
    let watchdog_token = CancellationToken::new();
    let mut watchdog = tokio::spawn(hls_watchdog(
        config.general.channel_id,
        hls_health,
        Duration::from_secs(hls_duration),
        playout.playback_control(),
        watchdog_token.clone(),
    ));

    let result = tokio::select! {
        result = &mut watchdog => {
            result??;
            Ok(())
        }
        result = play_loop(manager, config, playout, Some(watchdog_token.clone()), graphics_canvas) => result,
    };

    watchdog_token.cancel();
    result
}

async fn hls_watchdog(
    channel_id: i32,
    hls_health: HlsHealth,
    hls_time: Duration,
    playback_control: ff_engine::PlaybackControl,
    cancel_token: CancellationToken,
) -> Result<(), ServiceError> {
    let mut init = true;
    let timeout = hls_time * 3;

    loop {
        if cancel_token.is_cancelled() {
            break;
        }
        let sleep_time = if init {
            init = false;
            timeout
        } else {
            hls_time
        };

        tokio::select! {
            _ = cancel_token.cancelled() => break,
            _ = sleep(sleep_time) => {}
        }

        if cancel_token.is_cancelled() {
            break;
        }

        let age = hls_health.last_muxed_age();
        if age > timeout {
            error!(channel = channel_id;
                "HLS muxer made no progress for <span class=\"log-number\">{:.3}s</span>; restarting playout",
                age.as_secs_f32()
            );
            playback_control.restart_playout();
            return Err(ServiceError::Conflict("HLS muxer stalled".to_string()));
        }
    }

    Ok(())
}

async fn start_airing_history(
    manager: &ChannelManager,
    config: &PlayoutConfig,
) -> Option<crate::db::handles::airings::History> {
    if config.playlist.database && config.processing.mode == ProcessMode::Playlist {
        Some(
            crate::db::handles::airings::History::new(
                manager.db_pool.clone(),
                config.general.channel_id,
                manager.airing_writer.clone(),
            )
            .await,
        )
    } else {
        None
    }
}

async fn play_loop(
    manager: ChannelManager,
    config: &PlayoutConfig,
    playout: &AsyncPlayout,
    cancel_token: Option<CancellationToken>,
    graphics_canvas: (u32, u32),
) -> Result<(), ServiceError> {
    let id = config.general.channel_id;
    let diagnostics = crate::ARGS
        .process_diagnostics
        .then(|| ProcessDiagnostics::new(manager.id, playout.playback_control()));
    let history = start_airing_history(&manager, config).await;
    let mut node_sources = source_generator(manager.clone()).await;
    manager.graphics.resume();
    manual::begin_restore(&manager).await;

    while let Some(node) = node_sources.next().await {
        if cancel_token
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
            || !manager.is_alive.load(Ordering::SeqCst)
        {
            break;
        }

        if node.skip {
            continue;
        }

        *manager.current_media.lock().await = Some((node.clone(), Instant::now()));

        if let Some(diagnostics) = &diagnostics {
            diagnostics
                .clip_boundary(&config.processing.mode, &node)
                .await;
        }

        // An empty source is intentional when playlist and configured filler
        // are both unavailable: ff-engine then generates black video/silence.
        // Keep that implementation detail out of the player input, but make
        // it explicit in the operator-facing log.
        let display_source = if node.source.is_empty() {
            "dummy-generation"
        } else {
            &node.source
        };

        if node.fallback_deadline.is_some() {
            info!(channel = id; "Pad program to the broadcast day boundary");
        } else if node.audio.is_empty() {
            info!(channel = id;
                "Play for <span class=\"log-number\">{}</span>: <span class=\"log-addr\">{}</span>",
                sec_to_time(node.out - node.seek),
                display_source
            );
        } else {
            info!(channel = id;
                "Play for <span class=\"log-number\">{}</span>: <span class=\"log-addr\">{}</span> + audio: <span class=\"log-addr\">{}</span>",
                sec_to_time(node.out - node.seek),
                display_source,
                node.audio
            );
        }

        dispatch_clip_task(&manager, config).await;

        let duration = playout_duration(&node);
        let is_ad = node.ad;
        let airing = match (&history, &node.occurrence) {
            (Some(history), Some(occurrence))
                if !node.is_placeholder && !node.source.is_empty() =>
            {
                history.start(occurrence)
            }
            _ => None,
        };
        let result = playout
            .play_clip(
                node.source.clone(),
                ClipPlaybackOptions {
                    input_options: node.effective_input_options.clone(),
                    seek_seconds: (node.seek > 0.0).then_some(node.seek),
                    duration_seconds: duration,
                    fallback_deadline: node.fallback_deadline,
                    external_audio_path: (!node.audio.is_empty()).then(|| node.audio.clone()),
                    subtitles_media_path: subtitle_media_path(config, &node.source),
                    logo_fade: LogoFade {
                        fade_in: !is_ad && node.last_ad,
                        fade_out: !is_ad && node.next_ad,
                    },
                    playout_rate: 1.0,
                    graphics: manager.graphics.for_clip(
                        &node,
                        &config.storage.path,
                        graphics_canvas,
                        id,
                    ),
                },
            )
            .await;

        if let (Some(history), Some(airing)) = (&history, airing) {
            let outcome = match &result {
                Ok(ClipResult::Played)
                    if node
                        .occurrence
                        .as_ref()
                        .is_some_and(|item| node.seek - item.planned_in > 0.1) =>
                {
                    "partial"
                }
                Ok(ClipResult::Played) => "played",
                Ok(ClipResult::Skipped) => "skipped",
                Ok(ClipResult::LiveEnded) => "live",
                Ok(ClipResult::Fallback { .. }) => "fallback",
                Ok(ClipResult::Stopped) | Err(_) => "interrupted",
            };
            history.end(airing, outcome);
        }

        match result.map_err(engine_error)? {
            ClipResult::LiveEnded => {
                info!(channel = id;
                    "Live input ended; reinitialize playlist at current time"
                );
                manager.list_init.store(true, Ordering::SeqCst);
                node_sources = source_generator(manager.clone()).await;
                continue;
            }
            ClipResult::Played | ClipResult::Fallback { .. } => {}
            ClipResult::Skipped => {
                // Global shutdown also uses `skip_current` to interrupt the
                // decoder. That expected cleanup must not look like a manual
                // skip in the log.
                if manager.is_alive.load(Ordering::SeqCst) {
                    debug!(channel = id; "Skipped current clip by control command");
                }
            }
            ClipResult::Stopped => {
                // Only the desktop output ever produces `Stopped` (the user
                // closed the player window or pressed Escape). Returning
                // `Ok(())` here alone would make the channel supervisor
                // treat this as "finished without error" and immediately
                // restart the channel/window. Explicitly deactivate the
                // channel and request the process-wide shutdown. Returning
                // lets `player()` finish the engine before `main` stops all
                // remaining channels.
                info!(channel = id;
                    "Desktop player window closed; shutting down ffplayout"
                );
                manager.channel.lock().await.active = false;
                request_shutdown(&manager.shutdown);
                return Ok(());
            }
        }

        if let Some(token) = &cancel_token {
            tokio::select! {
                _ = token.cancelled() => break,
                _ = sleep(Duration::from_millis(1)) => {}
            }
        }
    }

    Ok(())
}

async fn open_playout(
    config: &PlayoutConfig,
    mut output_config: OutputConfig,
) -> Result<AsyncPlayout, ServiceError> {
    let fallback_duration = config.storage.filler_path.metadata().map_or(10.0, |_| 10.0);

    match config.output.mode {
        OutputMode::HLS => {
            let hls_streams = config
                .output
                .hls_streams()
                .map_err(ServiceError::Conflict)?;
            let hls_subtitle = config
                .processing
                .hls_subtitle()
                .map_err(ServiceError::Conflict)?;
            let hls_muxer_streams = if hls_subtitle.is_some()
                || hls_streams.len() > 1
                || config.output.hls_shared_audio()
            {
                hls_streams
            } else {
                Vec::new()
            };

            AsyncPlayout::open_hls(
                hls_playlist_target(config, &mut output_config)?,
                output_config,
                fallback_duration,
                hls_muxer_streams,
                hls_subtitle,
                config.output.hls_segment_duration,
                config.output.hls_list_size,
            )
            .await
            .map_err(engine_error)
        }
        OutputMode::Stream => {
            AsyncPlayout::open_stream(output_url(config)?, output_config, fallback_duration)
                .await
                .map_err(engine_error)
        }
        OutputMode::Desktop => open_desktop_playout(output_config, fallback_duration).await,
        OutputMode::Moq | OutputMode::Device => Err(ServiceError::Conflict(
            "MoQ and device outputs require the parallel output path".into(),
        )),
    }
}

#[cfg(any(feature = "desktop", feature = "desktop-cpu"))]
pub(super) async fn open_desktop_playout(
    output_config: OutputConfig,
    fallback_duration: f64,
) -> Result<AsyncPlayout, ServiceError> {
    AsyncPlayout::open_desktop(output_config, fallback_duration)
        .await
        .map_err(engine_error)
}

#[cfg(not(any(feature = "desktop", feature = "desktop-cpu")))]
pub(super) async fn open_desktop_playout(
    _output_config: OutputConfig,
    _fallback_duration: f64,
) -> Result<AsyncPlayout, ServiceError> {
    Err(ServiceError::Conflict(
        "desktop output is not available because ffplayout was built without the desktop feature"
            .to_string(),
    ))
}

pub(super) fn engine_output_config(
    config: &PlayoutConfig,
    audio_effects: ff_engine::AudioEffectsControl,
    live_loudness: ff_engine::LiveLoudnessControl,
    loudness_meter: ff_engine::LoudnessMeterControl,
    audio_level: std::sync::Arc<std::sync::Mutex<Option<ff_engine::AudioLevel>>>,
    text_overlay_state: TextOverlayState,
    desktop_control_callback: ff_engine::DesktopControlCallback,
) -> Result<OutputConfig, ServiceError> {
    let output = config.output.for_playout();
    let width = config
        .program
        .as_ref()
        .map_or(output.width, |program| program.width);
    let height = config
        .program
        .as_ref()
        .map_or(output.height, |program| program.height);
    if width == 0 || height == 0 {
        return Err(ServiceError::Conflict(
            "output size must be greater than zero".to_string(),
        ));
    }
    if !output.fps.is_finite() || output.fps <= 0.0 {
        return Err(ServiceError::Conflict(
            "output fps must be a positive number".to_string(),
        ));
    }
    let fps = config
        .program
        .as_ref()
        .map_or(output.fps, |program| program.fps);
    let frame_rate = ff_engine::program_frame_rate(fps)
        .ok_or_else(|| ServiceError::Conflict("invalid program frame rate".into()))?;

    let logo = logo_config(config);
    let ffmpeg_log_level = config
        .logging
        .ffmpeg_level
        .parse::<LogLevel>()
        .map_err(ServiceError::Conflict)?;
    let ingest_log_level = config
        .logging
        .ingest_level
        .parse::<LogLevel>()
        .map_err(ServiceError::Conflict)?;

    let recording = recording_config(config)?;

    Ok(
        OutputConfig::with_frame_rate(width, height, frame_rate, ENGINE_AUDIO_SAMPLE_RATE)
            .with_program_audio_layout(
                config
                    .audio
                    .program_audio_layout()
                    .map_err(ServiceError::Conflict)?,
            )
            .with_audio_effects(audio_effects)
            .with_loudness_scope(match config.audio.loudness_scope.as_str() {
                "all" => ff_engine::LoudnessScope::All,
                "live" => ff_engine::LoudnessScope::Live,
                _ => ff_engine::LoudnessScope::Off,
            })
            .with_live_loudness_control(live_loudness)
            .with_loudness_meter_control(loudness_meter)
            .with_audio_level_callback(Some(AudioLevelCallback::new(move |level| {
                if let Ok(mut audio_level) = audio_level.lock() {
                    *audio_level = Some(level);
                }
            })))
            .with_logo(logo)
            .with_text_overlay_state(text_overlay_state)
            .with_desktop_fullscreen(output.desktop_fullscreen)
            .with_desktop_control_callback(desktop_control_callback)
            .with_logging(ffmpeg_log_level, ingest_log_level)
            .with_ffmpeg_ignore_lines(config.logging.ignore_lines.clone())
            .with_channel_id(config.general.channel_id)
            .with_stream_type(output.stream_type.engine_stream_type())
            .with_audio_output_mode(output.program_audio_mode().engine())
            .with_audio_track_settings(output.audio_track("stereo"), output.audio_track("5.1"))
            .with_stream_format(output.stream_format.clone())
            .with_encoding(
                output.video_codec.clone(),
                output.video_options.clone(),
                output.audio_codec.clone(),
                output.audio_options.clone(),
                u64::from(output.audio_bitrate) * 1_000,
            )
            .with_protocol_options(output.protocol_options.clone())
            .with_muxer_options(output.engine_muxer_options())
            .with_metadata_options(output.metadata_options.clone())
            .with_recording(recording),
    )
}

pub(super) fn recording_config(
    config: &PlayoutConfig,
) -> Result<Option<RecordingConfig>, ServiceError> {
    let recording = &config.recording;
    if !recording.enable {
        return Ok(None);
    }

    match recording.source {
        EncodingSource::Stream => {
            if !matches!(config.output.mode, OutputMode::Stream | OutputMode::Moq) {
                return disable_incompatible_recording(
                    config,
                    "source \"stream\" requires stream output",
                );
            }
            if recording.source_output_id != Some(config.output.id) {
                return disable_incompatible_recording(
                    config,
                    "the configured stream source is not the active output",
                );
            }
            Ok(Some(
                RecordingConfig::new(recording.path.clone(), recording.segment_duration)
                    .with_channel_id(Some(config.general.channel_id))
                    .with_surround_audio(recording.surround_audio)
                    .with_retention_days(recording.retention_days)
                    .with_minimum_free_space_gb(recording.minimum_free_space_gb),
            ))
        }
        EncodingSource::HlsVariant => {
            if config.output.mode != OutputMode::HLS {
                return disable_incompatible_recording(
                    config,
                    "source \"hls_variant\" requires HLS output",
                );
            }
            if recording.source_output_id != Some(config.output.id) {
                return disable_incompatible_recording(
                    config,
                    "the configured HLS source is not the active output",
                );
            }
            let stream_index = config
                .output
                .hls_streams()
                .map_err(ServiceError::Conflict)?
                .iter()
                .position(|variant| variant.name == recording.variant)
                .ok_or_else(|| {
                    ServiceError::Conflict("recording HLS variant is unavailable".to_string())
                })?;
            Ok(Some(
                RecordingConfig::new(recording.path.clone(), recording.segment_duration)
                    .with_channel_id(Some(config.general.channel_id))
                    .with_surround_audio(recording.surround_audio)
                    .with_video_stream_index(stream_index)
                    .with_retention_days(recording.retention_days)
                    .with_minimum_free_space_gb(recording.minimum_free_space_gb),
            ))
        }
        EncodingSource::Encode => Ok(Some(
            RecordingConfig::new(recording.path.clone(), recording.segment_duration)
                .with_channel_id(Some(config.general.channel_id))
                .with_retention_days(recording.retention_days)
                .with_minimum_free_space_gb(recording.minimum_free_space_gb)
                .with_encode(EncodingConfig {
                    width: if recording.width == 0 {
                        config
                            .program
                            .as_ref()
                            .map_or(config.output.width, |program| program.width)
                    } else {
                        recording.width
                    },
                    height: if recording.height == 0 {
                        config
                            .program
                            .as_ref()
                            .map_or(config.output.height, |program| program.height)
                    } else {
                        recording.height
                    },
                    video_codec: recording.video_codec.clone(),
                    video_options: recording.video_options.clone(),
                    audio_codec: recording.audio_codec.clone(),
                    audio_options: recording.audio_options.clone(),
                    audio_bitrate: u64::from(recording.audio_bitrate) * 1_000,
                }),
        )),
    }
}

fn disable_incompatible_recording(
    config: &PlayoutConfig,
    reason: &str,
) -> Result<Option<RecordingConfig>, ServiceError> {
    warn!(channel = config.general.channel_id;
        "Recording disabled for this run: {reason}; active output is {}",
        config.output.mode
    );
    Ok(None)
}

pub(super) fn desktop_control_callback(
    manager: ChannelManager,
) -> ff_engine::DesktopControlCallback {
    let runtime = tokio::runtime::Handle::current();
    let pool = manager.db_pool.clone();

    ff_engine::DesktopControlCallback::new(move |command| {
        let manager = manager.clone();
        let pool = pool.clone();
        let control = match command {
            ff_engine::DesktopControlCommand::Back => PlayerCtl::Back,
            ff_engine::DesktopControlCommand::Next => PlayerCtl::Next,
            ff_engine::DesktopControlCommand::Reset => PlayerCtl::Reset,
        };

        let Some(processing) = ProcessingGuard::acquire(&manager.is_processing) else {
            return;
        };

        runtime.spawn(async move {
            let _processing = processing;

            if let Err(error) = control_state(&pool, &manager, &control).await {
                error!(channel = manager.id; "desktop control failed: {error}");
            }
        });
    })
}

fn validate_supported_config(config: &PlayoutConfig) -> Result<(), ServiceError> {
    if config.output.discard {
        if config.processing.stream_copy {
            return Err(ServiceError::Conflict(
                "the null output is unavailable in stream copy mode".into(),
            ));
        }

        config
            .output
            .for_playout()
            .validate()
            .map_err(ServiceError::Conflict)?;
    } else {
        config.validate_outputs().map_err(ServiceError::Conflict)?;
    }

    let audio = &config.audio;
    if !audio.volume.is_finite() || !(0.0..=1.5).contains(&audio.volume) {
        return Err(ServiceError::Conflict(
            "audio volume must be between 0.0 and 1.5".to_string(),
        ));
    }
    Ok(())
}

fn subtitle_media_path(config: &PlayoutConfig, source: &str) -> Option<String> {
    if !config.processing.vtt_enable {
        return None;
    }

    let sidecar = Path::new(source).with_extension("vtt");
    if sidecar.is_file() {
        return Some(source.to_string());
    }

    config.processing.vtt_dummy.as_ref().and_then(|dummy| {
        let (dummy_path, _, _) = norm_abs_path(&config.storage.path, dummy).ok()?;
        dummy_path
            .is_file()
            .then(|| dummy_path.to_string_lossy().to_string())
    })
}

pub(super) fn output_url(config: &PlayoutConfig) -> Result<String, ServiceError> {
    let output = config.output.for_playout();
    let url = output.stream_url.trim();
    if url.is_empty() {
        Err(ServiceError::Conflict(
            "stream output URL must not be empty".to_string(),
        ))
    } else {
        Ok(url.to_string())
    }
}

pub(super) fn hls_playlist_target(
    config: &PlayoutConfig,
    engine: &mut OutputConfig,
) -> Result<String, ServiceError> {
    hls_output_target(config, &config.output, engine)
}

fn hls_output_target(
    config: &PlayoutConfig,
    output: &crate::utils::config::Output,
    engine: &mut OutputConfig,
) -> Result<String, ServiceError> {
    let playlist_name = output.hls_playlist_name.trim();
    if let Some(target) = output.hls_http_url().map_err(ServiceError::Conflict)? {
        engine.hls_http_auth = output.hls_http_auth(config.general.channel_id);

        return target
            .join(&format!("{playlist_name}.m3u8"))
            .map(|url| url.to_string())
            .map_err(|_| ServiceError::Conflict("Invalid HLS HTTP target".into()));
    }

    let relative_path = format!("live/{playlist_name}.m3u8");
    let (path, _, _) = norm_abs_path(&config.channel.public, &relative_path)?;
    let parent = path.parent().ok_or_else(|| {
        ServiceError::Conflict("HLS playlist path must include a parent directory".to_string())
    })?;
    if !parent.is_dir() {
        std::fs::create_dir_all(parent)?;
    }

    Ok(path.to_string_lossy().into_owned())
}

fn playout_duration(node: &Media) -> Option<f64> {
    (node.out > node.seek).then_some(node.out - node.seek)
}

pub(super) fn engine_error(error: impl fmt::Display) -> ServiceError {
    // `{:#}` keeps the whole cause chain of nested errors.
    ServiceError::Conflict(format!("{error:#}"))
}

fn request_shutdown(shutdown: &CancellationToken) {
    shutdown.cancel();
}

#[cfg(test)]
mod tests {
    use ff_engine::{
        AudioEffectsControl, DesktopControlCallback, LiveLoudnessConfig, LiveLoudnessControl,
        LoudnessMeterControl, TextOverlayState,
    };
    use tokio_util::sync::CancellationToken;

    use crate::player::utils::Media;
    use crate::utils::config::{EncodingSource, OutputMode, PlayoutConfig};

    use super::{engine_output_config, playout_duration, recording_config, request_shutdown};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "opens a local RTMP listener and requires the ffmpeg CLI"]
    async fn rtmp_live_takeover_resumes_the_updated_database_playlist() {
        use std::{net::TcpListener, path::Path, sync::atomic::Ordering, time::Duration};

        use crate::{
            db::handles::playlists,
            player::utils::{get_date, time_in_seconds},
            test_support::channel_manager,
            utils::config::{LiveInput, ProcessMode},
        };

        let (manager, pool) = channel_manager().await;
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let url = format!("rtmp://127.0.0.1:{port}/live/program");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_sorted/DarkGray_00-00-10.mp4");
        let (date, config) = {
            let mut config = manager.config.write().await;
            config.channel.timezone = Some(jiff::tz::TimeZone::UTC);
            config.processing.mode = ProcessMode::Playlist;
            config.general.skip_validation = true;
            config.playlist.database = true;
            config.playlist.start_sec = Some(
                (time_in_seconds(&config.channel.timezone) - 1.0)
                    .max(0.0)
                    .floor(),
            );
            config.output.mode = OutputMode::HLS;
            config.output.width = 160;
            config.output.height = 90;
            config.output.video_codec = "libx264".into();
            config.output.audio_codec = "aac".into();
            config.output.hls_segment_duration = 1;
            config.ingest.listeners = vec![LiveInput {
                id: 1,
                backend: "rtmp".into(),
                identifier: url.clone(),
                enabled: true,
                idle_timeout_ms: 1000,
                ..LiveInput::default()
            }];
            let date = get_date(
                true,
                config.playlist.start_sec.unwrap(),
                false,
                &config.channel.timezone,
            );

            (date, config.clone())
        };
        let clips: Vec<_> = (0..8).map(|_| serde_json::json!({
            "source": fixture, "title": "Original program", "in": 0.0, "out": 10.0, "duration": 10.0
        })).collect();
        let schedule =
            serde_json::from_value(serde_json::json!({"date": date, "program": clips})).unwrap();

        playlists::save(&pool, &config, schedule, Default::default())
            .await
            .unwrap();
        manager.is_alive.store(true, Ordering::SeqCst);
        let playback = tokio::spawn(super::player(manager.clone()));

        let result = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if manager
                    .current_media
                    .lock()
                    .await
                    .as_ref()
                    .is_some_and(|(item, _)| item.title.as_deref() == Some("Original program"))
                {
                    break;
                }
                assert!(
                    !playback.is_finished(),
                    "Playout stopped before the first clip"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }

            let mut sender = tokio::process::Command::new("ffmpeg");
            sender
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-re",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=c=white:s=160x90:r=25",
                    "-f",
                    "lavfi",
                    "-i",
                    "anullsrc=r=44100:cl=stereo",
                    "-t",
                    "4",
                    "-c:v",
                    "libx264",
                    "-preset",
                    "ultrafast",
                    "-tune",
                    "zerolatency",
                    "-c:a",
                    "aac",
                    "-f",
                    "flv",
                    &url,
                ])
                .kill_on_drop(true);
            let mut sender = sender.spawn().unwrap();

            loop {
                if manager.playback_control.lock().await.live_active() {
                    break;
                }
                assert!(
                    sender.try_wait().unwrap().is_none(),
                    "RTMP sender exited before takeover"
                );
                tokio::time::sleep(Duration::from_millis(40)).await;
            }

            let mut replacement = playlists::load(&pool, 1, &date).await.unwrap().unwrap();
            for item in &mut replacement.program {
                item.clip.title = Some("Updated database program".into());
            }
            playlists::save(&pool, &config, replacement, Default::default())
                .await
                .unwrap();

            assert!(sender.wait().await.unwrap().success());

            loop {
                let media = manager.current_media.lock().await.clone();
                if let Some((item, _)) = media
                    && item.title.as_deref() == Some("Updated database program")
                {
                    assert!(!manager.playback_control.lock().await.live_active());
                    assert!(item.seek > 0.0 && !item.is_placeholder);

                    break;
                }

                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        })
        .await;

        manager.is_alive.store(false, Ordering::SeqCst);
        manager.playback_control.lock().await.skip_current();
        tokio::time::timeout(Duration::from_secs(10), playback)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        result.expect("Timed out waiting for live takeover or resumed program");

        let _history_drained = manager.airing_writer.lock().await;
        let live_interruptions: i64 = crate::db::storage::query_scalar(
            "SELECT COUNT(*) FROM playout_airings WHERE channel_id = 1 AND outcome = 'live'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();

        assert_eq!(live_interruptions, 1);
    }

    #[test]
    fn rebuilding_output_config_preserves_live_audio_settings() {
        let mut config = recording_test_config(OutputMode::HLS, EncodingSource::Stream);
        config.recording.enable = false;
        config.audio.loudness_scope = "off".into();
        config.logging.ffmpeg_level = "warning".into();
        config.logging.ingest_level = "warning".into();
        let current = LiveLoudnessConfig {
            compressor_ratio: 5.0,
            ..LiveLoudnessConfig::default()
        };
        let control = LiveLoudnessControl::new(true, current);

        engine_output_config(
            &config,
            AudioEffectsControl::default(),
            control.clone(),
            LoudnessMeterControl::default(),
            Default::default(),
            TextOverlayState::default(),
            DesktopControlCallback::new(|_| {}),
        )
        .unwrap();

        let settings = control.settings();

        assert!(settings.enabled);
        assert_eq!(settings.config.compressor_ratio, 5.0);
    }

    fn recording_test_config(mode: OutputMode, source: EncodingSource) -> PlayoutConfig {
        let mut config = PlayoutConfig::default();
        config.general.channel_id = 1;
        config.output.id = 3;
        config.output.mode = mode;
        config.output.width = 1280;
        config.output.height = 720;
        config.recording.enable = true;
        config.recording.source = source;
        config.recording.source_output_id = Some(3);
        config.recording.path = "/tmp/recordings".to_string();
        config.recording.segment_duration = 300;
        config.recording.video_codec = "libx264".to_string();
        config.recording.audio_codec = "aac".to_string();
        config.recording.audio_bitrate = 128;
        config
    }

    #[test]
    fn full_placeholder_keeps_explicit_duration() {
        let node = Media {
            out: 12.0,
            duration: 12.0,
            is_placeholder: true,
            ..Media::default()
        };

        assert_eq!(playout_duration(&node), Some(12.0));
    }

    #[test]
    fn shorter_placeholder_slot_is_trimmed() {
        let node = Media {
            out: 5.0,
            duration: 12.0,
            is_placeholder: true,
            ..Media::default()
        };

        assert_eq!(playout_duration(&node), Some(5.0));
    }

    #[test]
    fn regular_clip_keeps_loop_duration() {
        let node = Media {
            out: 20.0,
            duration: 12.0,
            ..Media::default()
        };

        assert_eq!(playout_duration(&node), Some(20.0));
    }

    #[test]
    fn desktop_stop_requests_process_shutdown() {
        let shutdown = CancellationToken::new();

        request_shutdown(&shutdown);

        assert!(shutdown.is_cancelled());
    }

    #[test]
    fn desktop_override_disables_stream_copy_recording() {
        let config = recording_test_config(OutputMode::Desktop, EncodingSource::Stream);

        assert!(recording_config(&config).unwrap().is_none());
    }

    #[test]
    fn desktop_override_disables_hls_variant_recording() {
        let config = recording_test_config(OutputMode::Desktop, EncodingSource::HlsVariant);

        assert!(recording_config(&config).unwrap().is_none());
    }

    #[test]
    fn desktop_override_keeps_dedicated_recording_encode() {
        let config = recording_test_config(OutputMode::Desktop, EncodingSource::Encode);

        let recording = recording_config(&config).unwrap().unwrap();
        assert!(recording.encode.is_some());
    }

    #[test]
    fn moq_output_can_copy_its_encoded_packets_to_recording() {
        let config = recording_test_config(OutputMode::Moq, EncodingSource::Stream);
        let recording = recording_config(&config).unwrap().unwrap();
        assert!(recording.encode.is_none());
    }

    #[test]
    fn inactive_copy_source_disables_recording() {
        let mut config = recording_test_config(OutputMode::Stream, EncodingSource::Stream);
        config.recording.source_output_id = Some(2);

        assert!(recording_config(&config).unwrap().is_none());
    }

    #[tokio::test]
    async fn program_watchdog_waits_for_the_first_frame_and_reports_a_stall() {
        use std::time::Duration;

        use super::program_watchdog;

        let status = ff_engine::OutputStatus::default();
        let watchdog = tokio::spawn(program_watchdog(
            1,
            status.clone(),
            Duration::from_millis(60),
            Duration::from_millis(10),
            ff_engine::PlaybackControl::default(),
        ));

        // Not armed: a playout that has not produced a frame yet is starting.
        tokio::time::sleep(Duration::from_millis(150)).await;

        assert!(!watchdog.is_finished());

        // Frames keep it quiet.
        for _ in 0..10 {
            status.mark_program_frame();
            tokio::time::sleep(Duration::from_millis(15)).await;
        }

        assert!(!watchdog.is_finished());

        let stalled = tokio::time::timeout(Duration::from_secs(3), watchdog)
            .await
            .unwrap()
            .unwrap();

        assert!(stalled.is_err());
    }
}
