use std::{
    env,
    net::SocketAddr,
    sync::{Arc, LazyLock, atomic::AtomicBool},
};

use std::time::Duration;

use axum::{Router, middleware};
use lazy_limit::{Duration as LDuration, RuleConfig, init_rate_limiter};
use log::*;
use protect_axum::GrantsLayer;
use tokio::{
    fs::File,
    io::AsyncReadExt,
    net::TcpListener,
    sync::{Mutex, RwLock},
};
use tokio_util::sync::CancellationToken;

#[cfg(feature = "dev-metrics")]
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

use ffplayout::{
    ARGS,
    api::file_access::FileAccessState,
    api::{self, state::AppState},
    db::{db_drop, db_pool, handles, init_globales},
    extract,
    middleware::{client_ip::client_ip, governor::rate_limit},
    player::{
        controller::{ChannelController, ChannelManager},
        utils::{JsonPlaylist, get_date, is_remote, json_validate::validate_playlist},
    },
    sse::{SseAuthState, broadcast::Broadcaster},
    utils::{
        args_parse::init_args,
        channels::initialize_channels,
        config::get_config,
        errors::ProcessError,
        host_config::{LiveHostConfig, LiveHostSettings},
        logging::{Target, host_log_level, init_logging, log_middleware},
        mail::{self, MailQueue},
        playlist::{generate_playlist, read_database_playlist_for_validation},
        setup::setup_token,
        system::SystemStat,
        time_machine::set_mock_time,
    },
};

#[cfg(all(not(debug_assertions), feature = "embed_frontend"))]
use ffplayout::serve::routes::admin_ui_routes;

const HTTP_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
const CATALOG_IMPORT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

// Cargo features are additive. Reference only one allocator even in --all-features builds.
#[cfg(all(
    feature = "jemalloc",
    not(feature = "mimalloc"),
    target_os = "linux",
    target_env = "gnu"
))]
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

#[cfg(all(feature = "mimalloc", target_os = "linux", target_env = "gnu"))]
#[global_allocator]
static ALLOCATOR: rustfs_mimalloc::MiMalloc = rustfs_mimalloc::MiMalloc;

fn env_parse_or<T>(key: &str, default: T) -> T
where
    T: std::str::FromStr,
{
    env::var(key)
        .ok()
        .and_then(|v| v.parse::<T>().ok())
        .unwrap_or(default)
}

pub static MAX_BLOCKING_THREADS: LazyLock<usize> = LazyLock::new(|| {
    let default = ARGS
        .host
        .runtime
        .max_blocking_threads
        .map_or(16, std::num::NonZeroUsize::get);
    env_parse_or::<std::num::NonZeroUsize>(
        "MAX_BLOCKING_THREADS",
        std::num::NonZeroUsize::new(default).expect("positive thread count"),
    )
    .get()
});

fn main() -> Result<(), ProcessError> {
    ff_engine::configure_device_runtimes(ff_engine::DeviceRuntimePaths {
        ndi_library: ARGS.host.devices.ndi_library.clone(),
        decklink_library: ARGS.host.devices.decklink_library.clone(),
    });

    #[cfg(feature = "dev-metrics")]
    tracing_subscriber::registry()
        // Do not install console_subscriber's formatting layer. Winit emits
        // high-frequency tracing spans that are not application log records.
        .with(
            console_subscriber::ConsoleLayer::builder()
                .with_default_env()
                .spawn(),
        )
        .init();

    #[cfg(any(feature = "desktop", feature = "desktop-cpu"))]
    {
        ff_engine::run_desktop_on_main_thread(run_async_main)
            .map_err(|error| ProcessError::Custom(format!("Desktop runtime failed: {error:#}")))?
    }

    #[cfg(not(any(feature = "desktop", feature = "desktop-cpu")))]
    run_async_main()
}

fn run_async_main() -> Result<(), ProcessError> {
    tokio::runtime::Builder::new_multi_thread()
        .max_blocking_threads(*MAX_BLOCKING_THREADS)
        .name("ff-tokio-runtime")
        .thread_name("ff-tokio-worker")
        .enable_all()
        .build()?
        .block_on(async_main())
}

/// Write panics to the application log before the process ends.
///
/// Release builds abort on panic, which stops every channel at once. Without
/// this hook the reason only reaches stderr and is missing from the log files
/// and mail notifications that operators look at.
fn log_panics() {
    let default_hook = std::panic::take_hook();

    std::panic::set_hook(Box::new(move |panic| {
        let thread = std::thread::current();

        error!(
            "Fatal error in thread {}: {panic}",
            thread.name().unwrap_or("unnamed")
        );
        log::logger().flush();
        default_hook(panic);
    }));
}

async fn async_main() -> Result<(), ProcessError> {
    #[cfg(unix)]
    let mut reload_signal = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;

    log_panics();

    ffplayout::api::auth::init_jwt_crypto();

    #[cfg(feature = "processing-bench")]
    ff_engine::set_processing_bench_interval(Duration::from_secs(
        ARGS.processing_bench_report_interval(),
    ));

    if ARGS.drop_db {
        return db_drop().await;
    }

    let pool = db_pool().await?;

    let init = init_args(&pool).await?;

    if ARGS.init || ARGS.dump_config || ARGS.import_config.is_some() {
        return Ok(());
    }

    set_mock_time(&ARGS.fake_time)?;
    init_globales(&pool).await?;
    let system = SystemStat::new();
    let shutdown = CancellationToken::new();

    let app_state = AppState {
        auth_state: Arc::new(SseAuthState::default()),
        broadcaster: Broadcaster::create(system.clone()),
        controller: Arc::new(RwLock::new(ChannelController::new())),
        catalog_imports: Default::default(),
        file_access: Arc::new(FileAccessState::default()),
        mail_queues: Arc::new(Mutex::new(vec![])),
        pool: pool.clone(),
        shutdown: shutdown.clone(),
        system: system.clone(),
    };

    // Logger handle should be kept alive until the end.
    let settings = LiveHostSettings::new(live_host_config(&ARGS));
    let _logger = init_logging(app_state.mail_queues.clone(), settings.clone())?;
    if let Some(conn) = &ARGS.listen {
        let moq_server =
            match ffplayout::moq::Server::start(pool.clone(), app_state.controller.clone()).await {
                Ok(server) => Some(server),
                Err(error) => {
                    warn!(target: Target::Console.as_str(), "MoQ unavailable: {error:#}");
                    None
                }
            };

        let setup_required = !handles::select_global(&pool).await?.setup_completed;

        if setup_required {
            info!(
                target: Target::Console.as_str(),
                "Initial setup is pending. Setup token: {}",
                setup_token()
            );
        } else {
            initialize_channels(
                &pool,
                app_state.controller.clone(),
                app_state.mail_queues.clone(),
                shutdown.clone(),
                system.clone(),
                init,
            )
            .await?;
        }

        init_rate_limiter!(
            default: RuleConfig::new(LDuration::seconds(1), 16), // 16 req/s globally
            max_memory: Some(64 * 1024 * 1024), // 64MB max memory
            routes: [
                ("/auth/", RuleConfig::new(LDuration::minutes(1), 3).match_prefix(true)), // 3 req/min
            ]
        )
        .await;

        let listener = TcpListener::bind(conn)
            .await
            .map_err(|e| ProcessError::Input(format!("Failed to bind {conn}: {e}")))?;

        let app = Router::new()
            .merge(api::path::server_routes())
            .with_state(app_state.clone())
            .layer(GrantsLayer::with_extractor(extract))
            .layer(axum::Extension(app_state.pool.clone()))
            .layer(middleware::from_fn(log_middleware))
            .layer(middleware::from_fn(rate_limit))
            // Added last, so it runs first: the layers above need the client IP.
            .layer(middleware::from_fn_with_state(settings.clone(), client_ip));

        #[cfg(all(not(debug_assertions), feature = "embed_frontend"))]
        let app = app.merge(admin_ui_routes());

        info!(target: Target::Console.as_str(), "Running ffplayout, listen on http://{conn}");

        // Peer addresses are needed to decide whether forwarding headers can be trusted.
        let service = app.into_make_service_with_connect_info::<SocketAddr>();
        let http_shutdown = CancellationToken::new();
        let server = axum::serve(listener, service)
            .with_graceful_shutdown(http_shutdown.clone().cancelled_owned())
            .into_future();

        tokio::pin!(server);
        #[cfg(target_os = "linux")]
        sd_notify::notify(&[sd_notify::NotifyState::Ready])?;

        #[cfg(unix)]
        let reload = reload_host_config(&mut reload_signal, settings, &_logger);
        #[cfg(not(unix))]
        let reload = std::future::pending::<()>();
        tokio::pin!(reload);

        let server_result = tokio::select! {
            result = &mut server => Some(result),
            _ = shutdown_signal() => None,
            _ = &mut reload => None,
            _ = shutdown.cancelled() => {
                info!(target: Target::Console.as_str(), "Shutdown requested by desktop player");
                None
            }
        };

        app_state.catalog_imports.begin_shutdown();
        // Let running requests finish. Event streams never end on their own,
        // so the wait is bounded.
        http_shutdown.cancel();

        if server_result.is_none()
            && tokio::time::timeout(HTTP_SHUTDOWN_TIMEOUT, &mut server)
                .await
                .is_err()
        {
            debug!("HTTP connections were still open at shutdown");
        }

        if let Some(server) = moq_server {
            server.stop().await;
        }

        if tokio::time::timeout(
            CATALOG_IMPORT_SHUTDOWN_TIMEOUT,
            app_state.catalog_imports.wait_for_shutdown(),
        )
        .await
        .is_err()
        {
            warn!(target: Target::Console.as_str(), "Media import is still stopping");
        }

        if let Some(result) = server_result {
            result.map_err(|e| ProcessError::Custom(e.to_string()))?;
        }
    } else if let Some(channel_ids) = &ARGS.channel {
        for (index, channel_id) in channel_ids.iter().enumerate() {
            let config = get_config(&pool, *channel_id).await?;
            let channel = handles::select_channel(&pool, channel_id).await?;
            let manager = ChannelManager::new(
                pool.clone(),
                channel,
                config.clone(),
                shutdown.clone(),
                system.clone(),
            )
            .await?;

            if ARGS.foreground {
                let m_queue = Arc::new(Mutex::new(MailQueue::new(
                    *channel_id,
                    config.mail,
                    config.notification,
                )));

                app_state.controller.write().await.add(manager.clone());
                app_state.mail_queues.lock().await.push(m_queue);

                manager.foreground_start(index).await?;
            } else if ARGS.generate.is_some() {
                // Generate playlists in the selected backend.
                generate_playlist(manager, None, ARGS.host.permissions.playlists).await?;
            } else if ARGS.validate {
                let start_sec = config.playlist.start_sec.unwrap_or_default();
                let date = get_date(false, start_sec, false, &config.channel.timezone);
                let playlist = if config.playlist.database {
                    read_database_playlist_for_validation(&pool, &config, date).await?
                } else {
                    let mut playlist_path = config.channel.playlists.clone();

                    if playlist_path.is_dir() || is_remote(&playlist_path.to_string_lossy()) {
                        let d: Vec<&str> = date.split('-').collect();
                        playlist_path = playlist_path
                            .join(d[0])
                            .join(d[1])
                            .join(date.clone())
                            .with_extension("json");
                    }

                    debug!("Read: <span class=\"log-addr\">{playlist_path:?}</span>");

                    let mut f = File::options()
                        .read(true)
                        .write(false)
                        .open(&playlist_path)
                        .await?;

                    let mut contents = String::new();
                    f.read_to_string(&mut contents).await?;

                    serde_json::from_str::<JsonPlaylist>(&contents)?
                };

                validate_playlist(
                    config,
                    Arc::new(Mutex::new(Vec::new())),
                    playlist,
                    Arc::new(AtomicBool::new(true)),
                    CancellationToken::new(),
                )
                .await;
            } else if ARGS.test_mail {
                mail::send_mail(
                    &config.mail,
                    "This is just a test email...".to_string(),
                    false,
                )
                .await?;
            }
        }
    } else if !ARGS.user_set {
        error!(
            target: Target::Console.as_str(),
            "Run ffplayout with correct parameters! For example:\n    -l 127.0.0.1:8787\n    --channel 1 2 --foreground\n    --channel 1 --generate 2025-01-20 - 2025-01-25\nRun ffplayout -h for more information."
        );
    }

    let managers = app_state.controller.read().await.managers.clone();

    for manager in &managers {
        manager.channel.lock().await.active = false;
        manager.stop_all(false).await;
        manager.stop_supervisor().await;
    }

    pool.close().await;

    Ok(())
}

fn live_host_config(args: &ffplayout::utils::args_parse::Args) -> LiveHostConfig {
    LiveHostConfig {
        uploads: args.host.uploads,
        permissions: args.host.permissions,
        trusted_proxies: args.trusted_proxy.clone(),
        log_level: host_log_level(args.log_level.as_deref()),
    }
}

#[cfg(unix)]
async fn reload_host_config(
    signal: &mut tokio::signal::unix::Signal,
    settings: LiveHostSettings,
    logger: &flexi_logger::LoggerHandle,
) {
    use ffplayout::utils::{args_parse::reload_args, logging::host_log_specification};

    let mut source = ARGS.host.source.clone();

    while signal.recv().await.is_some() {
        let path = source.clone();
        let args = match tokio::task::spawn_blocking(move || reload_args(path.as_deref())).await {
            Ok(Ok(args)) => args,
            Ok(Err(error)) => {
                eprintln!("Host configuration reload rejected: {error}");
                continue;
            }
            Err(error) => {
                eprintln!("Host configuration reload failed: {error}");
                continue;
            }
        };
        let next = live_host_config(&args);
        let previous = settings.snapshot();
        let mut applied = Vec::new();

        if next.log_level != previous.log_level {
            logger.set_new_spec(host_log_specification(next.log_level));
            applied.push("logging.level");
        }

        if next.permissions != previous.permissions {
            applied.push("permissions");
        }

        if next.trusted_proxies != previous.trusted_proxies {
            applied.push("server.trusted_proxies");
        }

        if next.uploads != previous.uploads {
            applied.push("uploads.max_file_size_mib");
        }

        settings.replace(next);
        source = args.host.source.clone();

        let restart = restart_required(&args);

        if applied.is_empty() {
            eprintln!("Host configuration reload completed; no live settings changed");
        } else {
            eprintln!("Host configuration reloaded: {}", applied.join(", "));
        }

        if !restart.is_empty() {
            eprintln!(
                "Host configuration changes pending restart: {}",
                restart.join(", ")
            );
        }
    }

    std::future::pending::<()>().await;
}

#[cfg(unix)]
fn restart_required(args: &ffplayout::utils::args_parse::Args) -> Vec<&'static str> {
    [
        (args.listen != ARGS.listen, "server.listen"),
        (args.db != ARGS.db, "database.path"),
        (args.logs != ARGS.logs, "logging.directory"),
        (
            args.log_to_console != ARGS.log_to_console,
            "logging.to_console",
        ),
        (
            args.log_timestamp != ARGS.log_timestamp,
            "logging.timestamp",
        ),
        (
            args.log_backup_count != ARGS.log_backup_count,
            "logging.backup_count",
        ),
        (args.host.moq != ARGS.host.moq, "moq"),
        (args.host.runtime != ARGS.host.runtime, "runtime"),
        (args.host.devices != ARGS.host.devices, "devices"),
        (
            args.host.diagnostics != ARGS.host.diagnostics,
            "diagnostics",
        ),
    ]
    .into_iter()
    .filter_map(|(changed, name)| changed.then_some(name))
    .collect()
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            error!(target: Target::Console.as_str(), "Failed to listen for Ctrl-C: {error}");
        }
    };

    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("Failed to listen for SIGTERM");

        tokio::select! {
            _ = ctrl_c => info!(target: Target::Console.as_str(), "Shutdown signal received"),
            _ = terminate.recv() => info!(target: Target::Console.as_str(), "Shutdown signal received"),
        }
    }

    #[cfg(not(unix))]
    {
        ctrl_c.await;
        info!(target: Target::Console.as_str(), "Shutdown signal received");
    }
}
