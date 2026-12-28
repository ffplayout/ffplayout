use std::{env, fs, sync::atomic::Ordering};

use ffplayout::db::storage;
use ffplayout::utils::config::EncodingSource;

use super::*;

#[tokio::test]
#[serial]
async fn configuration_output_and_preset_routes_cover_crud_and_permissions() {
    let (_, manager, pool) = prepare_config().await;
    let controller = Arc::new(RwLock::new(ChannelController::new()));
    controller.write().await.add(manager.clone());
    let app_state = AppState {
        catalog_imports: Default::default(),
        auth_state: Arc::new(SseAuthState::default()),
        broadcaster: Broadcaster::create(manager.system.clone()),
        controller,
        file_access: Arc::new(FileAccessState::default()),
        mail_queues: Arc::new(Mutex::new(vec![])),
        pool: pool.clone(),
        shutdown: CancellationToken::new(),
        system: manager.system.clone(),
    };
    let _ = init_globales(&pool).await;
    let login_app = Router::new()
        .route("/auth/login", post(login))
        .with_state(app_state.clone());
    let login_response = login_app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/auth/login")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"username": "admin", "password": "admin"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login_response.status(), StatusCode::OK);
    let login_body = to_bytes(login_response.into_body(), usize::MAX)
        .await
        .unwrap();
    let login_json: serde_json::Value = serde_json::from_slice(&login_body).unwrap();
    let admin_token = login_json["access"].as_str().unwrap().to_string();
    let app = path::routes()
        .with_state(app_state.clone())
        .layer(GrantsLayer::with_extractor(extract))
        .layer(axum::Extension(app_state.pool.clone()));

    let unauthorized = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/playout/config/1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    let retry_unauthorized = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/playout/outputs/1/1/retry")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(retry_unauthorized.status(), StatusCode::UNAUTHORIZED);
    let retry_unavailable = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/playout/outputs/1/999999/retry")
                .header("authorization", format!("Bearer {admin_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(retry_unavailable.status(), StatusCode::CONFLICT);

    let config_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/playout/config/1")
                .header("authorization", format!("Bearer {admin_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(config_response.status(), StatusCode::OK);
    let config_body = to_bytes(config_response.into_body(), usize::MAX)
        .await
        .unwrap();
    let mut config: PlayoutConfig = serde_json::from_slice(&config_body).unwrap();

    let patch_audio = |patch: serde_json::Value, restart_if_running: bool| {
        app.clone().oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!(
                    "/api/playout/config/1/audio?restart_if_running={restart_if_running}"
                ))
                .header("authorization", format!("Bearer {admin_token}"))
                .header("content-type", "application/json")
                .body(Body::from(patch.to_string()))
                .unwrap(),
        )
    };
    let audio_before = serde_json::to_value(&config.audio).unwrap();
    let response = patch_audio(
        json!({"compressor_ratio": 4.0, "loudness_scope": "live"}),
        true,
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert!(!manager.is_alive.load(Ordering::SeqCst));
    assert!(manager.supervisor_handle.lock().await.is_none());

    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let update: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(update["requires_restart"], false);
    let mut expected_audio = audio_before.clone();
    expected_audio["compressor_ratio"] = json!(4.0);
    expected_audio["loudness_scope"] = json!("live");
    expected_audio["loudness_enable"] = json!(true);
    assert_eq!(update["audio"], expected_audio);

    // A stopped channel keeps its settings if a competing process command
    // has already acquired the guard.
    let stop = ffplayout::player::controller::ProcessingGuard::acquire(&manager.is_processing);
    assert!(stop.is_some());
    assert_eq!(
        patch_audio(json!({"loudness_scope": "off"}), true)
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    drop(stop);

    for invalid_patch in [
        json!({"volume": null}),
        json!({"volume": 0.5, "pause_return_delay_ms": 0}),
        json!({"loudness_enable": false}),
        json!({"logging": {"ingest_level": "debug"}}),
    ] {
        assert_eq!(
            patch_audio(invalid_patch, false).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }
    let stored = PlayoutConfig::new(&pool, 1, None).await.unwrap();
    assert_eq!(serde_json::to_value(stored.audio).unwrap(), expected_audio);
    assert_eq!(
        serde_json::to_value(&manager.config.read().await.audio).unwrap(),
        expected_audio
    );
    assert_eq!(manager.audio_effects.volume(), config.audio.volume);
    let mut reset = audio_before;
    reset.as_object_mut().unwrap().remove("loudness_enable");
    assert_eq!(
        patch_audio(reset, false).await.unwrap().status(),
        StatusCode::OK
    );

    // The ingest form must not save unrelated edits or output normalization
    // from other settings tabs, nor request a restart for those values.
    let mut ingest_update = config.clone();
    ingest_update.ingest.listeners[0].name = "Renamed live input".into();
    ingest_update.general.stop_threshold += 10.0;
    ingest_update.output.desktop_fullscreen = !config.output.desktop_fullscreen;
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/playout/config/1?scope=ingest")
                .header("authorization", format!("Bearer {admin_token}"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&ingest_update).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let update: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(update["requires_restart"], false);
    let restored = PlayoutConfig::new(&pool, 1, None).await.unwrap();
    assert_eq!(restored.ingest.listeners[0].name, "Renamed live input");
    assert_eq!(
        restored.general.stop_threshold,
        config.general.stop_threshold
    );
    assert_eq!(
        restored.output.desktop_fullscreen,
        config.output.desktop_fullscreen
    );
    config.ingest.listeners[0].name = "Renamed live input".into();

    assert!(config.ingest.listeners[0].auto_takeover);
    config.ingest.listeners[0].auto_takeover = false;
    assert_eq!(config.ingest.listeners[0].idle_timeout_ms, 2000);
    config.ingest.listeners[0].idle_timeout_ms = 5000;
    let timeout_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/playout/config/1")
                .header("authorization", format!("Bearer {admin_token}"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&config).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(timeout_response.status(), StatusCode::OK);
    let body = to_bytes(timeout_response.into_body(), usize::MAX)
        .await
        .unwrap();
    let update: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(update["requires_restart"], false);
    assert!(!handles::select_live_inputs(&pool, 1).await.unwrap()[0].auto_takeover);
    assert!(
        !manager
            .playback_control
            .lock()
            .await
            .live_ingest()
            .automatic(config.ingest.listeners[0].id)
    );
    manager.is_alive.store(true, Ordering::SeqCst);
    let unavailable = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/control/1/ingest")
                .header("authorization", format!("Bearer {admin_token}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"listener_id": 1, "session": "old", "active": true}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unavailable.status(), StatusCode::CONFLICT);
    let message = to_bytes(unavailable.into_body(), usize::MAX).await.unwrap();
    assert!(String::from_utf8_lossy(&message).contains("not connected"));
    manager.is_alive.store(false, Ordering::SeqCst);
    let unauthorized = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/control/1/ingest")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"listener_id": 1, "session": "old", "active": true}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        handles::select_live_inputs(&pool, 1).await.unwrap()[0].idle_timeout_ms,
        5000
    );
    assert_eq!(
        manager.config.read().await.ingest.listeners[0].idle_timeout_ms,
        5000
    );

    let mut invalid_timeout = config.clone();
    invalid_timeout.ingest.listeners[0].idle_timeout_ms = 0;
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/playout/config/1")
                .header("authorization", format!("Bearer {admin_token}"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&invalid_timeout).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        handles::select_live_inputs(&pool, 1).await.unwrap()[0].idle_timeout_ms,
        5000
    );

    let outputs_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/playout/outputs/1")
                .header("authorization", format!("Bearer {admin_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(outputs_response.status(), StatusCode::OK);
    let outputs_body = to_bytes(outputs_response.into_body(), usize::MAX)
        .await
        .unwrap();
    let outputs: Vec<ffplayout::db::models::Output> =
        serde_json::from_slice(&outputs_body).unwrap();
    assert_eq!(outputs.len(), 3);
    assert!(outputs.iter().all(|output| output.channel_id == 1));

    let global_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/global")
                .header("authorization", format!("Bearer {admin_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(global_response.status(), StatusCode::OK);
    let global_body = to_bytes(global_response.into_body(), usize::MAX)
        .await
        .unwrap();
    let global_json: serde_json::Value = serde_json::from_slice(&global_body).unwrap();
    assert!(global_json.get("secret").is_none());
    assert!(global_json.get("smtp_password").is_none());
    assert!(global_json.get("notification_token").is_none());

    let update_global_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/global")
                .header("authorization", format!("Bearer {admin_token}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "smtp_server": "smtp.example.org",
                        "smtp_user": "alerts@example.org",
                        "smtp_password": "secret",
                        "smtp_starttls": true,
                        "smtp_port": 587,
                        "notification_server": "https://push.example.org/",
                        "notification_token": "push-secret"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(update_global_response.status(), StatusCode::OK);
    let global = handles::select_global(&pool).await.unwrap();
    assert_eq!(global.smtp_server, "smtp.example.org");
    assert_eq!(global.smtp_user, "alerts@example.org");
    assert_eq!(global.smtp_password, "secret");
    assert!(global.smtp_starttls);
    assert_eq!(global.smtp_port, 587);
    assert_eq!(global.notification_server, "https://push.example.org");
    assert_eq!(global.notification_token, "push-secret");

    let refreshed_config_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/playout/config/1")
                .header("authorization", format!("Bearer {admin_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(refreshed_config_response.status(), StatusCode::OK);
    let refreshed_config_body = to_bytes(refreshed_config_response.into_body(), usize::MAX)
        .await
        .unwrap();
    let refreshed_config: serde_json::Value =
        serde_json::from_slice(&refreshed_config_body).unwrap();
    assert_eq!(refreshed_config["notification"]["show"], true);

    let runtime_config = manager.config.read().await;
    assert_eq!(
        runtime_config.notification.server,
        "https://push.example.org"
    );
    assert_eq!(runtime_config.notification.token, "push-secret");
    drop(runtime_config);

    let preset = TextPreset {
        name: "HTTP preset".to_string(),
        text: "Initial text".to_string(),
        use_filename: true,
        ..TextPreset::default()
    };
    let add_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/presets/1")
                .header("authorization", format!("Bearer {admin_token}"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&preset).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(add_response.status(), StatusCode::OK);
    let preset_id: i32 =
        storage::query_scalar("SELECT id FROM config_text_presets WHERE name = 'HTTP preset'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let presets_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/presets/1")
                .header("authorization", format!("Bearer {admin_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(presets_response.status(), StatusCode::OK);
    let presets_body = to_bytes(presets_response.into_body(), usize::MAX)
        .await
        .unwrap();
    let presets: Vec<serde_json::Value> = serde_json::from_slice(&presets_body).unwrap();
    assert!(
        presets
            .iter()
            .any(|preset| preset["id"].as_i64() == Some(i64::from(preset_id)))
    );

    let mut updated_preset = preset;
    updated_preset.id = preset_id;
    updated_preset.text = "Updated text".to_string();
    let update_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/presets/1/{preset_id}"))
                .header("authorization", format!("Bearer {admin_token}"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&updated_preset).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(update_response.status(), StatusCode::OK);
    assert_eq!(
        handles::select_preset(&pool, 1, preset_id)
            .await
            .unwrap()
            .text,
        "Updated text"
    );
    updated_preset.persistent = true;
    let persistent_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/control/1/text")
                .header("authorization", format!("Bearer {admin_token}"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&updated_preset).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(persistent_response.status(), StatusCode::OK);
    assert!(
        handles::select_preset(&pool, 1, preset_id)
            .await
            .unwrap()
            .persistent
    );

    updated_preset.persistent = false;
    let transient_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/control/1/text")
                .header("authorization", format!("Bearer {admin_token}"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&updated_preset).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(transient_response.status(), StatusCode::OK);
    assert_eq!(
        handles::select_configuration(&pool, 1)
            .await
            .unwrap()
            .text_preset_id,
        None
    );

    config.audio.loudness_scope = "all".to_string();
    config.audio.compressor_ratio = 4.0;
    config.audio.compressor_attack_ms = 10.0;
    config.audio.compressor_hold_ms = 200.0;
    config.audio.compressor_release_ms = 2400.0;
    config.audio.compressor_strong_release_ms = 1000.0;
    config.audio.compressor_knee_db = 12.0;
    config.audio.pause_hold_ms = 600.0;
    config.audio.pause_return_delay_ms = 4000.0;
    config.audio.loudness_output_max_correction_db = 6.0;
    config.audio.loudness_output_gain_up_db_per_second = 0.2;
    config.audio.loudness_output_gain_down_db_per_second = 0.5;

    config.audio.compressor_threshold_dbfs = -30.0;
    config.audio.pause_threshold_dbfs = -65.0;
    config.mail.subject = "Updated through API".to_string();
    config.notification.topic = "ffplayout-alerts".to_string();
    config.notification.tags = "warning,broadcast".to_string();
    config.text.preset_id = Some(preset_id);
    let update_config_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/playout/config/1")
                .header("authorization", format!("Bearer {admin_token}"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&config).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(update_config_response.status(), StatusCode::OK);
    let stored = handles::select_configuration(&pool, 1).await.unwrap();
    assert_eq!(stored.processing_loudness_scope, "all");
    assert_eq!(stored.processing_compressor_ratio, 4.0);
    assert_eq!(stored.processing_compressor_attack_ms, 10.0);
    assert_eq!(stored.processing_compressor_hold_ms, 200.0);
    assert_eq!(stored.processing_compressor_release_ms, 2400.0);
    assert_eq!(stored.processing_compressor_strong_release_ms, 1000.0);
    assert_eq!(stored.processing_compressor_knee_db, 12.0);
    assert_eq!(stored.processing_pause_hold_ms, 600.0);
    assert_eq!(stored.processing_pause_return_delay_ms, 4000.0);
    assert_eq!(stored.processing_loudness_output_max_correction_db, 6.0);
    assert_eq!(stored.processing_loudness_output_gain_up_db_per_second, 0.2);
    assert_eq!(
        stored.processing_loudness_output_gain_down_db_per_second,
        0.5
    );

    assert_eq!(stored.processing_compressor_threshold_dbfs, -30.0);
    assert_eq!(stored.processing_pause_threshold_dbfs, -65.0);
    assert_eq!(stored.mail_subject, "Updated through API");
    assert_eq!(stored.notification_topic, "ffplayout-alerts");
    assert_eq!(stored.notification_tags, "warning,broadcast");
    assert_eq!(stored.text_preset_id, Some(preset_id));

    let mut invalid = config.clone();
    invalid.mail.subject = "Must roll back".to_string();
    invalid.output.id = i32::MAX;
    let invalid_output_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/playout/config/1")
                .header("authorization", format!("Bearer {admin_token}"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&invalid).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(invalid_output_response.status(), StatusCode::BAD_REQUEST);

    // Invalid transport options must fail before any topic is persisted.
    for (key, value) in [
        ("rtmp_app", "abc\0def"),
        ("tcp_nodelay", "true"),
        ("rtmp_buffer ", "3000"),
    ] {
        let mut invalid = config.clone();
        invalid.mail.subject = "Must not be saved".to_string();
        invalid.output.mode = ffplayout::utils::config::OutputMode::Stream;
        invalid.output.stream_type = ffplayout::utils::config::StreamType::Rtmp;
        invalid.output.stream_url = "rtmp://127.0.0.1/live/test".to_string();
        invalid.output.protocol_options =
            [(key.to_string(), value.to_string())].into_iter().collect();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/playout/config/1")
                    .header("authorization", format!("Bearer {admin_token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&invalid).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body = String::from_utf8_lossy(&body);
        assert!(body.contains("option"), "{body}");
    }
    assert_eq!(
        handles::select_configuration(&pool, 1)
            .await
            .unwrap()
            .mail_subject,
        "Updated through API"
    );

    let mut invalid_preset = config.clone();
    invalid_preset.text.preset_id = Some(i32::MAX);
    let invalid_preset_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/playout/config/1")
                .header("authorization", format!("Bearer {admin_token}"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&invalid_preset).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(invalid_preset_response.status(), StatusCode::BAD_REQUEST);

    let missing_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/presets/999/{preset_id}"))
                .header("authorization", format!("Bearer {admin_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing_response.status(), StatusCode::NOT_FOUND);

    storage::query("UPDATE auth_user SET role_id = 3 WHERE username = 'admin'")
        .execute(&pool)
        .await
        .unwrap();
    let user_login_response = Router::new()
        .route("/auth/login", post(login))
        .with_state(app_state)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/auth/login")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"username": "admin", "password": "admin"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let user_login_body = to_bytes(user_login_response.into_body(), usize::MAX)
        .await
        .unwrap();
    let user_login_json: serde_json::Value = serde_json::from_slice(&user_login_body).unwrap();
    let user_token = user_login_json["access"].as_str().unwrap();
    for (channel, expected) in [(1, StatusCode::CONFLICT), (999, StatusCode::FORBIDDEN)] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/control/{channel}/ingest"))
                    .header("authorization", format!("Bearer {user_token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"listener_id": 1, "session": "old", "active": true}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
    let forbidden_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/presets/999")
                .header("authorization", format!("Bearer {user_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(forbidden_response.status(), StatusCode::FORBIDDEN);

    let retry_forbidden = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/playout/outputs/1/1/retry")
                .header("authorization", format!("Bearer {user_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(retry_forbidden.status(), StatusCode::FORBIDDEN);

    let delete_response = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/presets/1/{preset_id}"))
                .header("authorization", format!("Bearer {admin_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(delete_response.status(), StatusCode::OK);
    assert_eq!(
        handles::select_configuration(&pool, 1)
            .await
            .unwrap()
            .text_preset_id,
        None
    );
}

#[tokio::test]
#[serial]
async fn new_hls_output_uses_native_options_before_validation() {
    let fixture = security_fixture().await;
    let pool = &fixture.state.pool;
    let admin = access_token(&fixture.state, 2).await;
    let mut config = PlayoutConfig::new(pool, 1, None).await.unwrap();
    let mut new_output = config.output.clone();

    config.output.enabled = false;
    config.output.muxer_options.clear();
    new_output.id = 0;
    new_output.hls_playlist_name = "new_hls".into();
    new_output.muxer_options = [("hls_segment_type".into(), "fmp4".into())].into();
    config.outputs.push(new_output);

    let response = fixture
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/playout/config/1")
                .header("authorization", format!("Bearer {admin}"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&config).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();

    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));

    let stored = PlayoutConfig::new(pool, 1, None).await.unwrap();
    let previous = stored
        .outputs
        .iter()
        .find(|output| output.id == config.output.id)
        .unwrap();
    let new_channel = PlayoutConfig::new(pool, 2, None).await.unwrap();

    assert!(previous.muxer_options.is_empty());
    assert_eq!(stored.output.hls_playlist_name, "new_hls");
    assert_eq!(stored.output.muxer_options["ffplayout_packager"], "native");
    assert_eq!(stored.output.muxer_options["hls_segment_type"], "fmp4");
    assert_eq!(
        new_channel.output.muxer_options["ffplayout_packager"],
        "native"
    );
}

#[tokio::test]
#[serial]
async fn config_put_preserves_omitted_recording_audio_and_accepts_explicit_stereo() {
    use ffplayout::utils::config::{OutputAudioMode, OutputMode, StreamType};

    let fixture = security_fixture().await;
    let pool = &fixture.state.pool;
    let admin = access_token(&fixture.state, 2).await;
    let mut config = PlayoutConfig::new(pool, 1, None).await.unwrap();
    let path = env::current_dir()
        .unwrap()
        .join("target")
        .join(format!("recording-audio-api-{}", uuid_for_test()));

    config.audio.program_layout = Some("5.1".into());
    config.output.mode = OutputMode::Stream;
    config.output.stream_type = StreamType::Srt;
    config.output.stream_url = "srt://127.0.0.1:5002".into();
    config.output.muxer_options.clear();
    config.output.audio_mode = Some(OutputAudioMode::StereoAndSurround);
    config.recording.enable = true;
    config.recording.source = EncodingSource::Stream;
    config.recording.source_output_id = Some(config.output.id);
    config.recording.path = path.to_string_lossy().into_owned();
    config.recording.surround_audio = true;
    let save = |payload| {
        fixture.app.clone().oneshot(json_request(
            "PUT",
            "/api/playout/config/1",
            Some(&admin),
            payload,
        ))
    };

    let response = save(serde_json::to_value(&config).unwrap()).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();

    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));

    let mut legacy = serde_json::to_value(&config).unwrap();
    legacy["recording"]
        .as_object_mut()
        .unwrap()
        .remove("surround_audio");
    legacy["general"]["stop_threshold"] = json!(17.0);

    assert_eq!(save(legacy).await.unwrap().status(), StatusCode::OK);
    assert!(
        handles::select_recording(pool, 1)
            .await
            .unwrap()
            .surround_audio
    );

    config.output.audio_mode = Some(OutputAudioMode::Stereo);
    config.recording.surround_audio = false;

    assert_eq!(
        save(serde_json::to_value(&config).unwrap())
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert!(
        !handles::select_recording(pool, 1)
            .await
            .unwrap()
            .surround_audio
    );

    fs::remove_dir(path).unwrap();
}

#[tokio::test]
#[serial]
async fn unwritable_channel_and_recording_paths_are_rejected_before_database_changes() {
    let fixture = security_fixture().await;
    let admin = access_token(&fixture.state, 2).await;
    let root = env::current_dir()
        .unwrap()
        .join("target")
        .join(format!("path-api-{}", uuid_for_test()));

    fs::create_dir_all(&root).unwrap();

    let blocker = root.join("file");

    fs::write(&blocker, b"keep").unwrap();
    // Keep this test's destinations inside a supported application data root.
    storage::query("UPDATE config_global SET logs = ?1")
        .bind(root.to_string_lossy().as_ref())
        .execute(&fixture.state.pool)
        .await
        .unwrap();

    let before = handles::select_channel(&fixture.state.pool, &1)
        .await
        .unwrap();
    let mut changed = before.clone();

    changed.name = "must not persist".into();
    changed.public = root.join("new-public").to_string_lossy().into_owned();
    changed.playlists = blocker.to_string_lossy().into_owned();
    changed.storage = root.join("new-storage").to_string_lossy().into_owned();

    let response = fixture
        .app
        .clone()
        .oneshot(json_request(
            "PATCH",
            "/api/channel/1",
            Some(&admin),
            serde_json::to_value(changed).unwrap(),
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let message: String = serde_json::from_slice(&body).unwrap();

    assert!(message.contains("Playlist") && message.contains("not writable"));

    let after = handles::select_channel(&fixture.state.pool, &1)
        .await
        .unwrap();

    assert_eq!(
        serde_json::to_value(before).unwrap(),
        serde_json::to_value(after).unwrap()
    );
    assert!(!root.join("new-public").exists());
    assert!(!root.join("new-storage").exists());

    let manager = fixture.state.controller.read().await.get(1).unwrap();
    let mut config = manager.config.read().await.clone();
    let before = handles::select_recording(&fixture.state.pool, 1)
        .await
        .unwrap();

    config.recording.enable = true;
    config.recording.source = EncodingSource::Encode;
    config.recording.path = blocker.to_string_lossy().into_owned();

    let response = fixture
        .app
        .clone()
        .oneshot(json_request(
            "PUT",
            "/api/playout/config/1",
            Some(&admin),
            serde_json::to_value(config).unwrap(),
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let message: String = serde_json::from_slice(&body).unwrap();

    assert!(
        message.contains("Recording") && message.contains("not writable"),
        "{message}"
    );

    let after = handles::select_recording(&fixture.state.pool, 1)
        .await
        .unwrap();

    assert_eq!(before.path, after.path);
    assert_eq!(before.enabled, after.enabled);
    assert_eq!(fs::read(&blocker).unwrap(), b"keep");
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);

    fs::remove_dir_all(root).unwrap();
}
