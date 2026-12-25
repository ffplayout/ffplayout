use std::{path::PathBuf, sync::atomic::Ordering};

use serial_test::serial;

use ffplayout::{
    db::handles,
    player::{
        controller::ChannelManager,
        output::player,
        utils::{get_delta, is_close, time_in_seconds},
    },
    utils::{
        config::{PlayoutConfig, ProcessMode::Playlist},
        system::SystemStat,
        time_machine::set_mock_time,
    },
};

async fn prepare_config() -> (PlayoutConfig, ChannelManager) {
    let pool = ffplayout::db::pool_options()
        .connect("sqlite::memory:")
        .await
        .unwrap();
    handles::db_migrate(&pool).await.unwrap();

    let current_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets")
        .canonicalize()
        .unwrap();
    let hls = current_path.join("hls");
    let log = current_path.join("log");
    let playlists = current_path.join("playlists");
    let storage = current_path.join("storage");
    let filler = current_path.join("storage/media_filler/filler_0.mp4");

    sqlx::query(
        r#"
        UPDATE config_global SET public = $1, logs = $2, playlists = $3, storage = $4;
        UPDATE channels SET public = $1, playlists = $3, storage = $4;
        UPDATE config_storage SET filler = $5;
        UPDATE config_output SET width = 1024, height = 576, active = 0;
        UPDATE config_output SET active = 1 WHERE id = 4;
        "#,
    )
    .bind(hls.to_string_lossy().as_ref())
    .bind(log.to_string_lossy().as_ref())
    .bind(playlists.to_string_lossy().as_ref())
    .bind(storage.to_string_lossy().as_ref())
    .bind(filler.to_string_lossy().as_ref())
    .execute(&pool)
    .await
    .unwrap();

    let mut config = PlayoutConfig::new(&pool, 1, None).await.unwrap();
    let channel = handles::select_channel(&pool, &1).await.unwrap();

    config.general.skip_validation = true;
    config.mail.recipient = "".into();
    config.processing.mode = Playlist;
    config.ingest.listeners.clear();

    let manager = ChannelManager::new(
        pool,
        channel,
        config.clone(),
        tokio_util::sync::CancellationToken::new(),
        SystemStat::new(),
    )
    .await
    .expect("test storage should initialize");

    (config, manager)
}

async fn timed_stop(sec: u64, manager: ChannelManager) {
    tokio::time::sleep(tokio::time::Duration::from_secs(sec)).await;

    println!("Timed stop of process, after {sec:?} seconds");

    manager.channel.lock().await.active = false;
    manager.stop_all(false).await;
}

#[tokio::test]
#[serial]
#[ignore]
async fn playlist_missing() {
    let (mut config, manager) = prepare_config().await;

    config.playlist.day_start = "00:00:00".into();
    config.playlist.start_sec = Some(0.0);
    config.playlist.length = "24:00:00".into();
    config.playlist.length_sec = Some(86400.0);

    manager.update_config(config.clone()).await.unwrap();

    manager.is_alive.store(true, Ordering::SeqCst);
    manager.list_init.store(true, Ordering::SeqCst);

    let manager_clone = manager.clone();

    set_mock_time(&Some("2023-02-07T23:59:45+01:00".to_string())).unwrap();

    tokio::spawn(timed_stop(17, manager_clone));

    if let Err(e) = player(manager.clone()).await {
        eprintln!("{e:?}");
    };

    let playlist_date = &*manager.current_date.lock().await;

    let (delta, total_delta) = get_delta(&config, &time_in_seconds(&config.channel.timezone));
    assert!(is_close(delta, 0.0, 2.0));
    assert!(is_close(total_delta, 0.0, 3.0) || is_close(total_delta, 86400.0, 3.0));

    assert_eq!(playlist_date, "2023-02-08");
}

#[tokio::test]
#[serial]
#[ignore]
async fn playlist_next_missing() {
    let (mut config, manager) = prepare_config().await;

    config.playlist.day_start = "00:00:00".into();
    config.playlist.start_sec = Some(0.0);
    config.playlist.length = "24:00:00".into();
    config.playlist.length_sec = Some(86400.0);

    manager.update_config(config.clone()).await.unwrap();

    manager.is_alive.store(true, Ordering::SeqCst);
    manager.list_init.store(true, Ordering::SeqCst);

    let manager_clone = manager.clone();

    set_mock_time(&Some("2023-02-09T23:59:45+01:00".to_string())).unwrap();

    tokio::spawn(timed_stop(17, manager_clone));

    if let Err(e) = player(manager.clone()).await {
        eprintln!("{e:?}");
    };

    let playlist_date = &*manager.current_date.lock().await;

    let (delta, total_delta) = get_delta(&config, &time_in_seconds(&config.channel.timezone));
    assert!(is_close(delta, 0.0, 2.0));
    assert!(is_close(total_delta, 0.0, 3.0) || is_close(total_delta, 86400.0, 3.0));

    assert_eq!(playlist_date, "2023-02-10");
}

#[tokio::test]
#[serial]
#[ignore]
async fn playlist_to_short() {
    let (mut config, manager) = prepare_config().await;

    config.playlist.day_start = "06:00:00".into();
    config.playlist.start_sec = Some(21600.0);
    config.playlist.length = "24:00:00".into();
    config.playlist.length_sec = Some(86400.0);

    manager.update_config(config.clone()).await.unwrap();

    manager.is_alive.store(true, Ordering::SeqCst);
    manager.list_init.store(true, Ordering::SeqCst);

    let manager_clone = manager.clone();

    set_mock_time(&Some("2024-01-31T05:59:40+01:00".to_string())).unwrap();

    tokio::spawn(timed_stop(22, manager_clone));

    if let Err(e) = player(manager.clone()).await {
        eprintln!("{e:?}");
    };

    let playlist_date = &*manager.current_date.lock().await;

    let (delta, total_delta) = get_delta(&config, &time_in_seconds(&config.channel.timezone));
    assert!(is_close(delta, 0.0, 2.0));
    assert!(is_close(total_delta, 0.0, 3.0) || is_close(total_delta, 86400.0, 3.0));

    assert_eq!(playlist_date, "2024-01-31");
}

#[tokio::test]
#[serial]
#[ignore]
async fn playlist_to_short_last_out() {
    let (mut config, manager) = prepare_config().await;

    config.playlist.day_start = "06:00:00".into();
    config.playlist.start_sec = Some(21600.0);
    config.playlist.length = "24:00:00".into();
    config.playlist.length_sec = Some(86400.0);

    manager.update_config(config.clone()).await.unwrap();

    manager.is_alive.store(true, Ordering::SeqCst);
    manager.list_init.store(true, Ordering::SeqCst);

    let manager_clone = manager.clone();

    set_mock_time(&Some("2025-10-06T05:59:25+02:00".to_string())).unwrap();

    tokio::spawn(timed_stop(37, manager_clone));

    if let Err(e) = player(manager.clone()).await {
        eprintln!("{e:?}");
    };

    let playlist_date = &*manager.current_date.lock().await;

    let (delta, total_delta) = get_delta(&config, &time_in_seconds(&config.channel.timezone));
    assert!(is_close(delta, 0.0, 2.0));
    assert!(is_close(total_delta, 0.0, 3.0) || is_close(total_delta, 86400.0, 3.0));

    assert_eq!(playlist_date, "2025-10-06");
}

#[tokio::test]
#[serial]
#[ignore]
async fn playlist_init_after_list_end() {
    let (mut config, manager) = prepare_config().await;

    config.playlist.day_start = "06:00:00".into();
    config.playlist.start_sec = Some(21600.0);
    config.playlist.length = "24:00:00".into();
    config.playlist.length_sec = Some(86400.0);

    manager.update_config(config.clone()).await.unwrap();

    manager.is_alive.store(true, Ordering::SeqCst);
    manager.list_init.store(true, Ordering::SeqCst);

    let manager_clone = manager.clone();

    set_mock_time(&Some("2024-01-31T05:59:47+01:00".to_string())).unwrap();

    tokio::spawn(timed_stop(15, manager_clone));

    if let Err(e) = player(manager.clone()).await {
        eprintln!("{e:?}");
    };

    let playlist_date = &*manager.current_date.lock().await;

    let (delta, total_delta) = get_delta(&config, &time_in_seconds(&config.channel.timezone));
    assert!(is_close(delta, 0.0, 2.0));
    assert!(is_close(total_delta, 0.0, 3.0) || is_close(total_delta, 86400.0, 3.0));

    assert_eq!(playlist_date, "2024-01-31");
}

#[tokio::test]
#[serial]
#[ignore]
async fn playlist_change_at_midnight() {
    let (mut config, manager) = prepare_config().await;

    config.playlist.day_start = "00:00:00".into();
    config.playlist.start_sec = Some(0.0);
    config.playlist.length = "24:00:00".into();
    config.playlist.length_sec = Some(86400.0);

    manager.update_config(config.clone()).await.unwrap();

    manager.is_alive.store(true, Ordering::SeqCst);
    manager.list_init.store(true, Ordering::SeqCst);

    let manager_clone = manager.clone();

    set_mock_time(&Some("2023-02-08T23:59:45+01:00".to_string())).unwrap();

    tokio::spawn(timed_stop(17, manager_clone));

    if let Err(e) = player(manager.clone()).await {
        eprintln!("{e:?}");
    };

    let playlist_date = &*manager.current_date.lock().await;

    let (delta, total_delta) = get_delta(&config, &time_in_seconds(&config.channel.timezone));
    assert!(is_close(delta, 0.0, 2.0));
    assert!(is_close(total_delta, 0.0, 3.0) || is_close(total_delta, 86400.0, 3.0));

    assert_eq!(playlist_date, "2023-02-09");
}

#[tokio::test]
#[serial]
#[ignore]
async fn playlist_change_before_midnight() {
    let (mut config, manager) = prepare_config().await;

    config.playlist.day_start = "23:59:45".into();
    config.playlist.start_sec = Some(0.0);
    config.playlist.length = "24:00:00".into();
    config.playlist.length_sec = Some(86400.0);

    manager.update_config(config.clone()).await.unwrap();

    manager.is_alive.store(true, Ordering::SeqCst);
    manager.list_init.store(true, Ordering::SeqCst);

    let manager_clone = manager.clone();

    set_mock_time(&Some("2023-02-09T23:59:30+01:00".to_string())).unwrap();

    tokio::spawn(timed_stop(17, manager_clone));

    if let Err(e) = player(manager.clone()).await {
        eprintln!("{e:?}");
    };

    let playlist_date = &*manager.current_date.lock().await;

    let (delta, _) = get_delta(&config, &time_in_seconds(&config.channel.timezone));
    assert!(is_close(delta, 0.0, 2.0));

    assert_eq!(playlist_date, "2023-02-09");
}

#[tokio::test]
#[serial]
#[ignore]
async fn playlist_change_at_six() {
    let (mut config, manager) = prepare_config().await;

    config.playlist.day_start = "06:00:00".into();
    config.playlist.start_sec = Some(21600.0);
    config.playlist.length = "24:00:00".into();
    config.playlist.length_sec = Some(86400.0);

    manager.update_config(config.clone()).await.unwrap();

    manager.is_alive.store(true, Ordering::SeqCst);
    manager.list_init.store(true, Ordering::SeqCst);

    let manager_clone = manager.clone();

    set_mock_time(&Some("2023-02-09T05:59:45+01:00".to_string())).unwrap();

    tokio::spawn(timed_stop(17, manager_clone));

    if let Err(e) = player(manager.clone()).await {
        eprintln!("{e:?}");
    };

    let playlist_date = &*manager.current_date.lock().await;

    let (delta, total_delta) = get_delta(&config, &time_in_seconds(&config.channel.timezone));
    assert!(is_close(delta, 0.0, 2.0));
    assert!(is_close(total_delta, 0.0, 3.0) || is_close(total_delta, 86400.0, 3.0));

    assert_eq!(playlist_date, "2023-02-09");
}
