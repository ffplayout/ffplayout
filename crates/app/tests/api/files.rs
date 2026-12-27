use super::*;
use ffplayout::db::storage;

#[tokio::test]
#[serial]
async fn configured_upload_limit_applies_to_status_and_chunks_after_reload() {
    use ffplayout::{
        middleware::client_ip::client_ip,
        utils::host_config::{HostConfig, LiveHostConfig, LiveHostSettings},
    };

    let fixture = security_fixture().await;
    let path = fixture.root.join("ffplayout.toml");
    let host = |mib| {
        std::fs::write(&path, format!("[uploads]\nmax_file_size_mib = {mib}")).unwrap();

        LiveHostConfig {
            uploads: HostConfig::load(Some(&path)).unwrap().uploads,
            permissions: Default::default(),
            trusted_proxies: Vec::new(),
            log_level: log::LevelFilter::Off,
        }
    };
    let settings = LiveHostSettings::new(host(1));
    let app = path::server_routes()
        .with_state(fixture.state.clone())
        .layer(GrantsLayer::with_extractor(extract))
        .layer(axum::Extension(fixture.state.pool.clone()))
        .layer(axum::middleware::from_fn_with_state(
            settings.clone(),
            client_ip,
        ));
    let token = access_token(&fixture.state, 2).await;
    let uri = "/api/file/1/upload?path=/&file_name=large.mp4&size=1048577&batch_id=example";
    let status_request = || {
        Request::get(uri)
            .header("Authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap()
    };
    let mut multipart = String::new();

    for (name, value) in [
        ("fileName", "large.mp4"),
        ("start", "0"),
        ("end", "1"),
        ("size", "1048577"),
        ("batch_id", "example"),
        ("chunk", "x"),
    ] {
        multipart.push_str(&format!(
            "--probe\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        ));
    }

    multipart.push_str("--probe--\r\n");
    let chunk_request = || {
        Request::put("/api/file/1/upload?path=/")
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "multipart/form-data; boundary=probe")
            .body(Body::from(multipart.clone()))
            .unwrap()
    };

    for request in [status_request(), chunk_request()] {
        let response = app.clone().oneshot(request).await.unwrap();

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();

        assert!(String::from_utf8_lossy(&body).contains("1048576 bytes"));
    }

    settings.replace(host(2));

    for request in [status_request(), chunk_request()] {
        assert_eq!(
            app.clone().oneshot(request).await.unwrap().status(),
            StatusCode::OK
        );
    }
}

#[tokio::test]
#[serial]
async fn selection_browser_enforces_channel_access_and_lists_file_details() {
    let fixture = security_fixture().await;
    tokio::fs::write(fixture.root.join("storage/captions.vtt"), b"plain text")
        .await
        .unwrap();
    tokio::fs::write(fixture.root.join("storage/task.sh"), b"plain text")
        .await
        .unwrap();
    let user = access_token(&fixture.state, 1).await;
    let admin = access_token(&fixture.state, 2).await;

    for (token, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some(user.as_str()), StatusCode::OK),
        (Some(admin.as_str()), StatusCode::OK),
    ] {
        let response = fixture
            .app
            .clone()
            .oneshot(json_request(
                "POST",
                "/api/file/1/browse-selection",
                token,
                json!({"source":""}),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), expected);

        if expected == StatusCode::OK {
            let value: serde_json::Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap())
                    .unwrap();
            assert_eq!(value["files"].as_array().unwrap().len(), 2);
            assert_eq!(value["files"][0]["name"], "captions.vtt");
            assert_eq!(value["files"][0]["size"], 10);
            assert_eq!(value["files"][1]["name"], "task.sh");
            assert_eq!(value["files"][1]["size"], 10);
        }
    }
    // Graphic metadata distinguishes static images from timed sources.
    for (name, width, height, duration) in [
        ("lower-third.png", 3840, 2160, serde_json::Value::Null),
        ("animated-logo.gif", 32, 32, json!(0.6)),
    ] {
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_images")
            .join(name);
        tokio::fs::copy(source, fixture.root.join("storage").join(name))
            .await
            .unwrap();
        let response = fixture
            .app
            .clone()
            .oneshot(json_request(
                "POST",
                "/api/file/1/media-info",
                Some(user.as_str()),
                json!({"source": name}),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.unwrap()).unwrap();
        assert_eq!(value["width"], width);
        assert_eq!(value["height"], height);
        assert_eq!(value["source_duration"], duration);
        assert_eq!(
            value["duration"],
            if duration.is_null() {
                json!(10.0)
            } else {
                duration
            }
        );
    }
    // One second of mono PCM; duration probing must run only for the selected file.
    let samples = 48_000_u32;
    let data_size = samples * 2;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_size).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&samples.to_le_bytes());
    wav.extend_from_slice(&(samples * 2).to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_size.to_le_bytes());
    wav.resize(44 + data_size as usize, 0);
    tokio::fs::write(fixture.root.join("storage/clip.wav"), &wav)
        .await
        .unwrap();
    // A subdirectory with the root's basename must not be stripped by probing.
    tokio::fs::create_dir_all(fixture.root.join("storage/storage"))
        .await
        .unwrap();
    let longer_size = data_size * 2;
    wav[4..8].copy_from_slice(&(36 + longer_size).to_le_bytes());
    wav[40..44].copy_from_slice(&longer_size.to_le_bytes());
    wav.resize(44 + longer_size as usize, 0);
    tokio::fs::write(fixture.root.join("storage/storage/clip.wav"), wav)
        .await
        .unwrap();
    for (channel, source, token, expected) in [
        (1, "clip.wav", None, StatusCode::UNAUTHORIZED),
        (1, "clip.wav", Some(user.as_str()), StatusCode::OK),
        (1, "storage/clip.wav", Some(user.as_str()), StatusCode::OK),
        (2, "clip.wav", Some(user.as_str()), StatusCode::FORBIDDEN),
        (
            1,
            "../secret.wav",
            Some(user.as_str()),
            StatusCode::FORBIDDEN,
        ),
    ] {
        let response = fixture
            .app
            .clone()
            .oneshot(json_request(
                "POST",
                &format!("/api/file/{channel}/media-info"),
                token,
                json!({"source":source}),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
        if expected == StatusCode::OK {
            let value: serde_json::Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.unwrap())
                    .unwrap();

            assert_eq!(value["container"], "wav");
            assert_eq!(
                value["path"],
                fixture
                    .root
                    .join("storage")
                    .join(source)
                    .to_string_lossy()
                    .as_ref()
            );
            assert!(value["size"].as_u64().unwrap() > 44);
            assert_eq!(value["audio_tracks"][0]["codec"], "pcm_s16le");
            assert_eq!(value["audio_tracks"][0]["channels"], 1);
            assert_eq!(value["audio_tracks"][0]["sample_rate"], 48_000);
            assert!(value["video_codec"].is_null());
            assert_eq!(
                value["duration"],
                if source == "storage/clip.wav" {
                    2.0
                } else {
                    1.0
                }
            );
        }
    }

    for (source, expected) in [
        ("/storage/clip.wav", StatusCode::OK),
        ("/storage/../secret.wav", StatusCode::FORBIDDEN),
    ] {
        let response = fixture
            .app
            .clone()
            .oneshot(json_request(
                "POST",
                "/api/file/1/media-info",
                Some(user.as_str()),
                json!({"source": source, "preview_path": true}),
            ))
            .await
            .unwrap();

        assert_eq!(response.status(), expected);
        if expected == StatusCode::OK {
            let value: serde_json::Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.unwrap())
                    .unwrap();

            assert_eq!(value["duration"], 1.0);
        }
    }

    #[cfg(unix)]
    {
        let alias = fixture.root.join("storage-alias");

        std::os::unix::fs::symlink(fixture.root.join("storage"), &alias).unwrap();

        let source = alias.join("clip.wav");
        let response = fixture
            .app
            .clone()
            .oneshot(json_request(
                "POST",
                "/api/file/1/media-info",
                Some(user.as_str()),
                json!({"source": source, "preview_path": true}),
            ))
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    for (options, expected) in [
        (json!({}), StatusCode::OK),
        (
            json!({"demuxer_options": {"probesize": "1000000"}}),
            StatusCode::OK,
        ),
        (
            json!({"demuxer_options": {"format": "mpegts"}}),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let response = fixture
            .app
            .clone()
            .oneshot(json_request(
                "POST",
                "/api/file/1/media-info",
                Some(&user),
                json!({"source": "clip.wav", "input_options": options}),
            ))
            .await
            .unwrap();

        assert_eq!(response.status(), expected);
    }

    let response = fixture
        .app
        .clone()
        .oneshot(json_request(
            "POST",
            "/api/file/2/browse-selection",
            Some(&user),
            json!({"source":""}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    storage::query("UPDATE auth_user SET role_id = 4 WHERE id = 1")
        .execute(&fixture.state.pool)
        .await
        .unwrap();
    let guest = access_token(&fixture.state, 1).await;
    let response = fixture
        .app
        .clone()
        .oneshot(json_request(
            "POST",
            "/api/file/1/browse-selection",
            Some(&guest),
            json!({"source":""}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    storage::query("UPDATE auth_user SET role_id = 2 WHERE id = 1")
        .execute(&fixture.state.pool)
        .await
        .unwrap();
    let channel_admin = access_token(&fixture.state, 1).await;

    for (channel, source, expected) in [
        (1, String::new(), StatusCode::OK),
        (2, String::new(), StatusCode::FORBIDDEN),
        (
            1,
            fixture.root.join("outside").to_string_lossy().into_owned(),
            StatusCode::FORBIDDEN,
        ),
    ] {
        let response = fixture
            .app
            .clone()
            .oneshot(json_request(
                "POST",
                &format!("/api/file/{channel}/browse-selection"),
                Some(&channel_admin),
                json!({"source": source}),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
}

#[tokio::test]
#[serial]
async fn file_routes_enforce_tokens_channels_and_exact_range_responses() {
    let fixture = security_fixture().await;
    tokio::fs::write(fixture.root.join("storage/video.mp4"), b"0123456789")
        .await
        .unwrap();
    tokio::fs::write(fixture.root.join("storage/other.mp4"), b"other")
        .await
        .unwrap();
    let token = access_token(&fixture.state, 1).await;
    let response = fixture
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/file/1/video.mp4")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = fixture
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/file/2/video.mp4")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = fixture
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/file/1/video.mp4")
                .header("authorization", format!("Bearer {token}"))
                .header("range", "bytes=2-4")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()["content-range"], "bytes 2-4/10");
    assert_eq!(response.headers()["content-length"], "3");
    assert_eq!(
        to_bytes(response.into_body(), 100).await.unwrap().as_ref(),
        b"234"
    );
    let response = fixture
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/file/1/video.mp4")
                .header("authorization", format!("Bearer {token}"))
                .header("range", "bytes=99-")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    let response = fixture
        .app
        .clone()
        .oneshot(json_request(
            "POST",
            "/api/file/2/access-token",
            Some(&token),
            json!({"filename":"video.mp4"}),
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = fixture
        .app
        .clone()
        .oneshot(json_request(
            "POST",
            "/api/file/1/access-token",
            Some(&token),
            json!({"filename":"video.mp4"}),
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let value: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.unwrap()).unwrap();
    let access = value["access"].as_str().unwrap();
    let response = fixture
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/file/1/video.mp4?access={access}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(response.into_body(), 100).await.unwrap().as_ref(),
        b"0123456789"
    );

    for uri in [
        format!("/file/1/other.mp4?access={access}"),
        format!("/file/2/video.mp4?access={access}"),
    ] {
        let response = fixture
            .app
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
}

#[tokio::test]
#[serial]
async fn file_and_public_routes_reject_encoded_traversal_and_external_symlinks() {
    let fixture = security_fixture().await;
    let token = access_token(&fixture.state, 1).await;
    tokio::fs::write(fixture.root.join("public/live/stream.m3u8"), b"playlist")
        .await
        .unwrap();
    let response = fixture
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/public/1/live/stream.m3u8")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(response.into_body(), 100).await.unwrap().as_ref(),
        b"playlist"
    );

    for uri in [
        "/file/1/%2e%2e/secret.mp4",
        "/file/1/sub/%2e%2e/%2e%2e/secret.mp4",
        "/public/1/live/%2e%2e/stream.m3u8",
        "/public/1/%2e%2e/secret.m3u8",
        "/public/1/%2Ftmp/secret.m3u8",
    ] {
        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{uri}");
    }

    #[cfg(unix)]
    {
        let outside = fixture.root.join("outside");
        tokio::fs::create_dir_all(&outside).await.unwrap();
        tokio::fs::write(outside.join("secret.mp4"), b"secret")
            .await
            .unwrap();
        tokio::fs::write(outside.join("secret.m3u8"), b"secret")
            .await
            .unwrap();
        std::os::unix::fs::symlink(&outside, fixture.root.join("storage/escape")).unwrap();
        std::os::unix::fs::symlink(&outside, fixture.root.join("public/escape")).unwrap();

        for uri in ["/file/1/escape/secret.mp4", "/public/1/escape/secret.m3u8"] {
            let response = fixture
                .app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(uri)
                        .header("authorization", format!("Bearer {token}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();

            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{uri}");
        }
    }
}
