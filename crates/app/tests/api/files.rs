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
async fn storage_relative_preview_keeps_a_folder_named_like_the_storage_root() {
    let fixture = security_fixture().await;
    let storage = fixture.root.join("storage");
    let nested = storage.join("storage");
    let user = access_token(&fixture.state, 1).await;

    tokio::fs::create_dir(&nested).await.unwrap();
    tokio::fs::write(storage.join("clip.mp4"), b"root clip")
        .await
        .unwrap();
    tokio::fs::write(nested.join("clip.mp4"), b"nested clip")
        .await
        .unwrap();

    let response = fixture
        .app
        .clone()
        .oneshot(json_request(
            "POST",
            "/api/file/1/access-token",
            Some(&user),
            json!({"filename":"storage/clip.mp4","storage_relative":true}),
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let response: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.unwrap()).unwrap();
    let access = response["access"].as_str().unwrap();
    let uri = format!("/file/1/storage/clip.mp4?access={access}");
    let request = |uri: &str| Request::get(uri).body(Body::empty()).unwrap();

    let response = fixture
        .app
        .clone()
        .oneshot(request(&format!("{uri}&storage_relative=true")))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(response.into_body(), 100).await.unwrap().as_ref(),
        b"nested clip"
    );
    assert_eq!(
        fixture
            .app
            .clone()
            .oneshot(request(&uri))
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    let invalid = fixture
        .app
        .clone()
        .oneshot(json_request(
            "POST",
            "/api/file/1/access-token",
            Some(&user),
            json!({"filename":"storage/../clip.mp4","storage_relative":true}),
        ))
        .await
        .unwrap();

    assert_eq!(invalid.status(), StatusCode::FORBIDDEN);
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

#[tokio::test]
#[serial]
async fn catalog_import_stream_replays_file_results_and_respects_authorization() {
    let fixture = security_fixture().await;
    let clip = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests_assets/storage/media_mix/no_audio.mp4");
    tokio::fs::copy(clip, fixture.root.join("storage/catalog.mp4"))
        .await
        .unwrap();
    let admin = access_token(&fixture.state, 2).await;
    let regular = access_token(&fixture.state, 1).await;

    let start = |token| {
        json_request(
            "POST",
            "/api/file/1/catalog-import",
            Some(token),
            json!({"source": "catalog.mp4"}),
        )
    };
    let response = fixture.app.clone().oneshot(start(&regular)).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = fixture.app.clone().oneshot(start(&admin)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let job: String =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();

    for (token, expected) in [(&admin, StatusCode::OK), (&regular, StatusCode::FORBIDDEN)] {
        let latest = Request::get("/api/file/1/catalog-import")
            .header("Authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let response = fixture.app.clone().oneshot(latest).await.unwrap();

        assert_eq!(response.status(), expected);
        if expected == StatusCode::OK {
            let latest: String =
                serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap())
                    .unwrap();

            assert_eq!(latest, job);
        }
    }

    let read = |after| {
        Request::get(format!("/api/file/1/catalog-import/{job}?after={after}"))
            .header("Authorization", format!("Bearer {admin}"))
            .body(Body::empty())
            .unwrap()
    };
    let response = fixture.app.clone().oneshot(read(0)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let events = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        to_bytes(response.into_body(), 4096),
    )
    .await
    .unwrap()
    .unwrap();
    let events = String::from_utf8_lossy(&events);
    let records: Vec<serde_json::Value> = events
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(|body| serde_json::from_str(body).unwrap())
        .collect();

    assert_eq!(records[0]["status"], "started");
    assert_eq!(records[0]["current"], 0);
    assert_eq!(records[0]["total"], 1);
    assert_eq!(records[1]["current"], 1);
    assert_eq!(records[1]["total"], 1);
    assert!(events.contains("\"status\":\"imported\""), "{events}");
    assert!(events.contains("No audio stream"), "{events}");
    assert!(events.contains("catalog.mp4"));
    assert!(events.contains("\"status\":\"finished\""));

    let response = fixture.app.clone().oneshot(read(2)).await.unwrap();
    let remaining = to_bytes(response.into_body(), 4096).await.unwrap();
    let remaining = String::from_utf8_lossy(&remaining);
    assert!(remaining.contains("\"status\":\"finished\""));
    assert!(!remaining.contains("catalog.mp4"));

    for (token, expected) in [(&admin, StatusCode::OK), (&regular, StatusCode::FORBIDDEN)] {
        let response = fixture
            .app
            .clone()
            .oneshot(json_request(
                "GET",
                "/api/file/1/catalog-import/active",
                Some(token),
                json!(null),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
        if expected == StatusCode::OK {
            let body = to_bytes(response.into_body(), 4096).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
                json!(null)
            );
        }
    }

    let response = fixture.app.clone().oneshot(start(&admin)).await.unwrap();
    let repeated: String =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    let response = fixture
        .app
        .clone()
        .oneshot(
            Request::get(format!("/api/file/1/catalog-import/{repeated}"))
                .header("Authorization", format!("Bearer {admin}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        to_bytes(response.into_body(), 4096),
    )
    .await
    .unwrap()
    .unwrap();
    let events = String::from_utf8_lossy(&body);
    assert!(events.contains("\"status\":\"updated\""), "{events}");
    assert!(events.contains("No audio stream"), "{events}");

    let response = fixture
        .app
        .clone()
        .oneshot(
            Request::get("/api/file/1/catalog")
                .header("Authorization", format!("Bearer {admin}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let listing: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(
        listing["items"][0]["validation_issues"],
        json!(["No audio stream"])
    );

    let thumbnail = listing["items"][0]["thumbnail"].as_str().unwrap();
    let preview = |token: Option<&str>| {
        let uri = format!("/file/1/{thumbnail}?storage_relative=true");
        let mut request = Request::get(uri);
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }

        request.body(Body::empty()).unwrap()
    };

    let response = fixture.app.clone().oneshot(preview(None)).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let response = fixture
        .app
        .clone()
        .oneshot(preview(Some(&admin)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 1_048_576).await.unwrap();
    assert_eq!(&bytes[8..12], b"WEBP");
}

#[tokio::test]
#[serial]
async fn media_catalog_views_keep_files_and_entry_values_channel_scoped() {
    let fixture = security_fixture().await;
    storage::raw_sql(
        r#"INSERT INTO media_sources (id, channel_id, path, name) VALUES
            (1, 1, 'Programs', 'Programs'), (2, 2, 'Other', 'Other');
        INSERT INTO media_files (id, source_id, filename, name, file_hash, duration_ms) VALUES
            (1, 1, 'a.mp4', 'News episode – Ärzte [live]', 'hash1', 1500),
            (2, 2, 'b.mp4', 'Private episode', 'hash2', 2000);
        INSERT INTO media_attributes (id, key, name, input_type) VALUES
            (1, 'secret', 'Private field', 'password');
        INSERT INTO media_file_attributes (file_id, attribute_id, value) VALUES (1, 1, '"file secret"');
        INSERT INTO media_attribute_types (id, key, name, fields) VALUES (1, 'speaker', 'Speaker',
            '[null,42,{"key":" "},{"key":"name","name":"Name","input_type":"text"},
              {"key":"name","name":"Duplicate"},{"key":"secret","input_type":"password","options":{"placeholder":"Private"}}]');
        INSERT INTO media_attribute_entries (id, type_id, values_json) VALUES
            (1, 1, '{"name":"Ada","secret":"entry secret"}'), (2, 1, '{"name":"Other channel"}'),
            (3, 1, '{"name":"Unassigned"}');
        INSERT INTO media_file_attribute_entries (file_id, entry_id) VALUES (1, 1), (2, 2);"#,
    )
    .execute(&fixture.state.pool)
    .await
    .unwrap();

    let user = access_token(&fixture.state, 1).await;
    let admin = access_token(&fixture.state, 2).await;
    let get = |path: &str, token: &str| {
        let request = Request::get(path)
            .header("Authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let app = fixture.app.clone();

        async move {
            let response = app.oneshot(request).await.unwrap();
            let status = response.status();
            let body = to_bytes(response.into_body(), 16384).await.unwrap();

            (
                status,
                serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            )
        }
    };

    let (status, data) = get("/api/file/1/catalog?search=NEWS", &user).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    assert_eq!(data["items"].as_array().unwrap().len(), 1);
    assert_eq!(data["total"], 1);
    assert_eq!(data["page_size"], 50);
    assert_eq!(data["items"][0]["duration_ms"], 1500);
    assert_eq!(data["next_offset"], serde_json::Value::Null);
    assert_eq!(
        get("/api/file/2/catalog", &user).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        get("/api/file/1/catalog/2", &user).await.0,
        StatusCode::NOT_FOUND
    );

    for search in ["%C3%A4rzte", "%5BLIVE%5D"] {
        let (status, matches) = get(&format!("/api/file/1/catalog?search={search}"), &user).await;

        assert_eq!(status, StatusCode::OK, "{matches}");
        assert_eq!(matches["items"][0]["id"], 1);
    }

    let (_, literal) = get("/api/file/1/catalog?search=.%2A", &user).await;
    assert_eq!(literal["items"], json!([]));

    let (status, empty_page) = get("/api/file/1/catalog?search=NEWS&offset=1", &user).await;
    assert_eq!(status, StatusCode::OK, "{empty_page}");
    assert_eq!(empty_page["items"], json!([]));
    assert_eq!(empty_page["previous_offset"], 0);

    let (status, detail) = get("/api/file/1/catalog/1", &user).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["filename"], "a.mp4");
    assert_eq!(detail["attributes"][0]["value"], serde_json::Value::Null);
    assert_eq!(detail["entries"][0]["values"], json!({"name":"Ada"}));

    let (_, overview) = get("/api/file/1/catalog-attributes", &user).await;
    assert_eq!(overview["types"][0]["name"], "Speaker");

    let (_, field) = get("/api/file/1/catalog-attributes/fields/1", &user).await;
    assert_eq!(field["input_type"], "password");

    let path = "/api/file/1/catalog-attributes/types/1";
    let (_, detail) = get(path, &user).await;
    assert_eq!(
        detail["fields"],
        json!([
            {"key":"name","name":"Name","input_type":"text"},
            {"key":"secret","input_type":"password"}
        ])
    );
    assert_eq!(detail["entries"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        detail["entries"]["items"][0]["values"],
        json!({"name":"Ada"})
    );

    let (_, detail) = get(path, &admin).await;
    assert_eq!(detail["entries"]["items"].as_array().unwrap().len(), 3);
}

#[tokio::test]
#[serial]
async fn catalog_definitions_and_filename_rules_validate_permissions_and_targets() {
    let fixture = security_fixture().await;
    let user = access_token(&fixture.state, 1).await;
    let admin = access_token(&fixture.state, 2).await;
    let send = |method: &'static str, path: &'static str, token: &str, body| {
        fixture
            .app
            .clone()
            .oneshot(json_request(method, path, Some(token), body))
    };
    let fields = "/api/file/1/catalog-attributes/fields";
    let types = "/api/file/1/catalog-attributes/types";
    let rules = "/api/file/1/catalog-filename-rules";
    let field = json!({"key":"series","name":"Series","input_type":"text"});
    let definition = json!({
        "key":"speaker","name":"Speaker","fields":[
            {"key":"first_name","name":"First name","input_type":"text"},
            {"key":"last_name","name":"Last name","input_type":"text"}
        ]
    });
    let config = json!([{
        "pattern":"^(?P<series>[^#]+)#(?P<title>[^#]+)#(?P<speaker>.+)$",
        "captures":{"series":{"attribute":"series"}, "title":{"file_field":"name"},
            "speaker":{"entry_type":"speaker","separator":","}}
    }]);

    assert_eq!(
        send("POST", fields, &user, field.clone())
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send("PUT", rules, &user, config.clone())
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send("PUT", rules, &admin, config.clone())
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send("POST", fields, &admin, field).await.unwrap().status(),
        StatusCode::CREATED
    );
    assert_eq!(
        send("POST", types, &admin, definition)
            .await
            .unwrap()
            .status(),
        StatusCode::CREATED
    );
    assert_eq!(
        send("PUT", rules, &admin, config).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );

    let field_path = "/api/file/1/catalog-attributes/fields/1";
    let type_path = "/api/file/1/catalog-attributes/types/1";
    let field_update = json!({"key":"series","name":"Edited series","input_type":"text","options":{"placeholder":"Series"}});
    assert_eq!(
        send("PUT", field_path, &user, field_update.clone())
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send("PUT", field_path, &admin, field_update)
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );

    let removed = json!({"key":"speaker","name":"Speakers","fields":[
        {"key":"last_name","name":"Surname","input_type":"text"}
    ]});
    assert_eq!(
        send("PUT", type_path, &admin, removed)
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    let revised = json!({"key":"speaker","name":"Speakers","fields":[
        {"key":"first_name","name":"Given name","input_type":"text","options":{"placeholder":"Ada"}},
        {"key":"last_name","name":"Surname","input_type":"text"}
    ]});
    assert_eq!(
        send("PUT", type_path, &admin, revised)
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    let response = send(
        "GET",
        "/api/file/1/catalog-attributes/types/1?edit=true",
        &admin,
        json!(null),
    )
    .await
    .unwrap();
    let edited: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(edited["name"], "Speakers");
    assert_eq!(edited["fields"][0]["options"]["placeholder"], "Ada");

    let invalid = json!([{"pattern":"^title$", "captures":{"title":{"file_field":"name"}}}]);
    assert_eq!(
        send("PUT", rules, &admin, invalid).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );

    let response = send("GET", rules, &admin, json!(null)).await.unwrap();
    let result: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();

    assert_eq!(
        result[0]["captures"]["speaker"],
        json!({"entry_type":"speaker","separator":","})
    );
    assert_eq!(result[0]["captures"]["series"]["attribute"], "series");

    assert_eq!(
        send(
            "PUT",
            field_path,
            &admin,
            json!({"key":"show","name":"Show","input_type":"text"})
        )
        .await
        .unwrap()
        .status(),
        StatusCode::NO_CONTENT
    );
    let response = send("GET", rules, &admin, json!(null)).await.unwrap();
    let result: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(result[0]["captures"]["series"]["attribute"], "show");
    assert_eq!(
        send("DELETE", field_path, &user, json!(null))
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    storage::raw_sql(
        r#"INSERT INTO media_attribute_entries (type_id, values_json)
           VALUES (1, '{"first_name":"Ada","last_name":"Example"}');"#,
    )
    .execute(&fixture.state.pool)
    .await
    .unwrap();
    let renamed = json!({"key":"presenter","name":"Presenters","removed_fields":["last_name"],"fields":[
        {"previous_key":"first_name","key":"given_name","name":"Given name","input_type":"text"}
    ]});
    assert_eq!(
        send("PUT", type_path, &admin, renamed)
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    let response = send("GET", type_path, &admin, json!(null)).await.unwrap();
    let detail: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(detail["key"], "presenter");
    assert_eq!(
        detail["entries"]["items"][0]["values"],
        json!({"given_name":"Ada"})
    );

    for path in [field_path, type_path] {
        assert_eq!(
            send("DELETE", path, &admin, json!(null))
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
    }
    let response = send("GET", rules, &admin, json!(null)).await.unwrap();
    let result: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(
        result[0]["captures"],
        json!({"title":{"file_field":"name"}})
    );
}

#[tokio::test]
#[serial]
async fn catalog_import_excludes_configured_and_generated_folders() {
    let fixture = security_fixture().await;
    let admin = access_token(&fixture.state, 2).await;
    let user = access_token(&fixture.state, 1).await;
    let settings = "/api/file/1/catalog-excluded-folders";
    let import = "/api/file/1/catalog-import";

    let request = |method: &str, path: &str, token: &str, body| {
        fixture
            .app
            .clone()
            .oneshot(json_request(method, path, Some(token), body))
    };

    let response = request("GET", settings, &admin, json!(null)).await.unwrap();
    let value: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(
        value,
        json!({"reserved":["00-thumbnails","00-sprites"], "folders":[]})
    );
    assert_eq!(
        request("PUT", settings, &user, json!(["Archive/Raw"]))
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request("PUT", settings, &admin, json!(["../Archive"]))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(
            "PUT",
            settings,
            &admin,
            json!(["Archive/Raw", "00-*", "Archive/20??"])
        )
        .await
        .unwrap()
        .status(),
        StatusCode::NO_CONTENT
    );

    for folder in [
        "Archive/Raw/Subfolder",
        "Archive/RawCut",
        "Archive/2026/Subfolder",
        "00-private/Subfolder",
        "Archive/00-retained",
        "00-thumbnails",
        "00-sprites",
    ] {
        let path = fixture.root.join("storage").join(folder);
        tokio::fs::create_dir_all(&path).await.unwrap();
        tokio::fs::write(path.join("clip.mp4"), b"invalid media fixture")
            .await
            .unwrap();
    }

    tokio::fs::write(
        fixture.root.join("storage/00-kept.mp4"),
        b"invalid media fixture",
    )
    .await
    .unwrap();

    let read_job = |source: &str| {
        let body = json!({"source": source});
        let app = fixture.app.clone();
        let token = admin.clone();

        async move {
            let response = app
                .clone()
                .oneshot(json_request("POST", import, Some(&token), body))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let id: String =
                serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap())
                    .unwrap();
            let response = app
                .oneshot(json_request(
                    "GET",
                    &format!("{import}/{id}"),
                    Some(&token),
                    json!(null),
                ))
                .await
                .unwrap();
            let events = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                to_bytes(response.into_body(), 4096),
            )
            .await
            .unwrap()
            .unwrap();

            String::from_utf8(events.to_vec()).unwrap()
        }
    };
    let events = read_job("").await;

    assert!(events.contains("\"total\":3"), "{events}");
    assert!(events.contains("Archive/RawCut/clip.mp4"), "{events}");
    assert!(events.contains("Archive/00-retained/clip.mp4"), "{events}");
    assert!(events.contains("00-kept.mp4"), "{events}");
    assert!(!events.contains("00-private") && !events.contains("Archive/2026"));
    assert!(
        !events.contains("Archive/Raw/")
            && !events.contains("00-thumbnails")
            && !events.contains("00-sprites")
    );

    let direct = read_job("00-private/Subfolder/clip.mp4").await;
    assert!(
        direct.contains("Path is excluded from media imports"),
        "{direct}"
    );

    let read_files = || async {
        let response = request("GET", "/api/file/1/catalog", &admin, json!(null))
            .await
            .unwrap();
        serde_json::from_slice::<serde_json::Value>(
            &to_bytes(response.into_body(), 8192).await.unwrap(),
        )
        .unwrap()
    };
    let files = read_files().await;
    let kept = files["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["filename"] == "00-kept.mp4")
        .unwrap();
    let path = format!("/api/file/1/catalog/{}", kept["id"]);
    let edit = json!({"name":"New title","description":"Edited description"});
    assert_eq!(
        request("PUT", &path, &user, edit.clone())
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request("PUT", &path, &admin, edit).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    let response = request("GET", &path, &admin, json!(null)).await.unwrap();
    let entry: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(entry["name"], "New title");
    assert_eq!(entry["description"], "Edited description");

    let shared_poster = fixture.root.join("storage/00-thumbnails/shared.webp");
    tokio::fs::write(&shared_poster, b"poster fixture")
        .await
        .unwrap();
    storage::raw_sql(
        "UPDATE media_files SET thumbnail_path = '00-thumbnails/shared.webp'
         WHERE filename = '00-kept.mp4' OR source_id IN (
             SELECT id FROM media_sources WHERE path = 'Archive/RawCut'
         );",
    )
    .execute(&fixture.state.pool)
    .await
    .unwrap();

    tokio::fs::remove_file(fixture.root.join("storage/Archive/RawCut/clip.mp4"))
        .await
        .unwrap();
    let events = read_job("Archive/RawCut").await;
    assert!(events.contains("\"status\":\"removed\""), "{events}");
    assert_eq!(read_files().await["total"], 2);
    assert!(shared_poster.is_file());

    assert_eq!(
        request("DELETE", &path, &user, json!(null))
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request("DELETE", &path, &admin, json!(null))
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert!(fixture.root.join("storage/00-kept.mp4").is_file());
    assert!(!shared_poster.exists());
    assert_eq!(read_files().await["total"], 1);
}
