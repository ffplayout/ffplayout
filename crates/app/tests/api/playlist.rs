use super::*;
use ffplayout::db::storage;

#[cfg(unix)]
#[tokio::test]
#[serial]
async fn atomic_playlist_save_refuses_to_split_hard_links() {
    let fixture = security_fixture().await;
    let user = access_token(&fixture.state, 1).await;
    let month = fixture.root.join("playlists/2026/11");
    let original = month.join("2026-11-16.json");
    let alias = month.join("2026-11-17.json");

    std::fs::create_dir_all(&month).unwrap();
    std::fs::write(&original, br#"{"date":"2026-11-16","program":[]}"#).unwrap();
    std::fs::hard_link(&original, &alias).unwrap();

    let response = fixture.app.clone().oneshot(json_request(
        "POST",
        "/api/playlist/1",
        Some(&user),
        json!({"date": "2026-11-16", "program": [{"source": "new.mp4", "in": 0, "out": 30, "duration": 30}]}),
    )).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();

    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "{}",
        String::from_utf8_lossy(&body)
    );
    assert!(String::from_utf8_lossy(&body).contains("hard-linked playlist"));
    assert_eq!(
        std::fs::read(original).unwrap(),
        br#"{"date":"2026-11-16","program":[]}"#
    );
    assert_eq!(
        std::fs::read(alias).unwrap(),
        br#"{"date":"2026-11-16","program":[]}"#
    );
    assert_eq!(std::fs::read_dir(month).unwrap().count(), 2);
}

#[tokio::test]
#[serial]
async fn infinite_playlist_editor_saves_to_the_active_file() {
    let fixture = security_fixture().await;
    let user = access_token(&fixture.state, 1).await;
    let manager = fixture.state.controller.read().await.get(1).unwrap();
    manager.config.write().await.playlist.infinit = true;

    for (date, source) in [
        ("2000-12-31", "old.mp4"),
        ("2001-01-01", "current.mp4"),
        ("9999-01-01", "future.mp4"),
    ] {
        let response = fixture.app.clone().oneshot(json_request(
            "POST",
            "/api/playlist/1",
            Some(&user),
            json!({"date": date, "program": [{"source": source, "in": 0.0, "out": 30.0, "duration": 30.0}]}),
        )).await.unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    let read = |query: &str| {
        fixture.app.clone().oneshot(json_request(
            "GET",
            &format!("/api/playlist/1?{query}"),
            Some(&user),
            json!({}),
        ))
    };
    let response = read("active=true").await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let mut active: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(active["date"], "2001-01-01");
    assert_eq!(
        active["program"][0]["source"],
        json!(fixture.root.join("storage/current.mp4"))
    );
    assert!(active["loop_start"].is_i64());

    active["program"][0]["source"] = json!("edited.mp4");
    let response = fixture
        .app
        .clone()
        .oneshot(json_request("POST", "/api/playlist/1", Some(&user), active))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let response = read("date=2001-01-01").await.unwrap();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let stored: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(
        stored["program"][0]["source"],
        json!(fixture.root.join("storage/edited.mp4"))
    );
    assert!(stored.get("loop_start").is_none());
    assert_eq!(
        read("date=2001-01-02").await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
#[serial]
async fn playlist_dates_cannot_escape_the_channel_directory() {
    let fixture = security_fixture().await;
    let user = access_token(&fixture.state, 1).await;
    let victim = fixture.root.join("victim-x.json");
    let new_target = fixture.root.join("new-directory/playlist-x");

    tokio::fs::write(&victim, b"unchanged").await.unwrap();

    let dates = [
        fixture.root.join("victim-x").to_string_lossy().into_owned(),
        new_target.to_string_lossy().into_owned(),
        "2026-11-/../../../victim-x".into(),
        "2026-11-16/../../victim-x".into(),
        r"C:\temp\playlist-x".into(),
        "2026-02-30".into(),
        "2026-1-2".into(),
        "2026-11-16.json".into(),
        "invalid".into(),
        String::new(),
    ];

    for date in dates {
        let response = fixture
            .app
            .clone()
            .oneshot(json_request(
                "POST",
                "/api/playlist/1",
                Some(&user),
                json!({"date": date, "program": []}),
            ))
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{date}");

        // Encoded separators reach the date extractor as part of one value.
        let encoded = date
            .replace('%', "%25")
            .replace('/', "%2F")
            .replace('\\', "%5C");

        for (method, uri) in [
            ("GET", format!("/api/playlist/1?date={encoded}")),
            ("DELETE", format!("/api/playlist/1/{encoded}")),
        ] {
            if method == "DELETE" && date.is_empty() {
                continue;
            }

            let response = fixture
                .app
                .clone()
                .oneshot(json_request(method, &uri, Some(&user), json!({})))
                .await
                .unwrap();

            assert_eq!(
                response.status(),
                StatusCode::BAD_REQUEST,
                "{method}: {date}"
            );
        }

        assert_eq!(tokio::fs::read(&victim).await.unwrap(), b"unchanged");
        assert!(!fixture.root.join("new-directory").exists());
        assert!(!fixture.root.join("playlists/2026").exists());
    }
}

#[tokio::test]
#[serial]
async fn playlist_crud_preserves_channel_authorization_and_valid_dates() {
    let fixture = security_fixture().await;
    let user = access_token(&fixture.state, 1).await;
    let body = json!({"channel": "Test", "date": "2024-02-29", "program": []});

    for (channel, token, expected) in [
        (1, None, StatusCode::UNAUTHORIZED),
        (2, Some(user.as_str()), StatusCode::FORBIDDEN),
        (1, Some(user.as_str()), StatusCode::OK),
    ] {
        let response = fixture
            .app
            .clone()
            .oneshot(json_request(
                "POST",
                &format!("/api/playlist/{channel}"),
                token,
                body.clone(),
            ))
            .await
            .unwrap();

        assert_eq!(response.status(), expected);
    }

    let target = fixture.root.join("playlists/2024/02/2024-02-29.json");

    assert!(target.is_file());

    for (method, uri, body) in [
        (
            "POST",
            "/api/playlist/1",
            json!({"channel": "Updated", "date": "2024-02-29", "program": []}),
        ),
        ("GET", "/api/playlist/1?date=2024-02-29", json!({})),
        ("DELETE", "/api/playlist/1/2024-02-29", json!({})),
    ] {
        let response = fixture
            .app
            .clone()
            .oneshot(json_request(method, uri, Some(&user), body))
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);

        if method == "GET" {
            let data = to_bytes(response.into_body(), 8192).await.unwrap();
            let loaded: serde_json::Value = serde_json::from_slice(&data).unwrap();

            assert_eq!(loaded["channel"], "Updated");
            assert_eq!(loaded["date"], "2024-02-29");
        }
    }

    assert!(!target.exists());
}

#[tokio::test]
#[serial]
async fn saving_json_playlists_writes_absolute_video_and_audio_paths() {
    let fixture = security_fixture().await;
    let user = access_token(&fixture.state, 1).await;
    let storage = fixture.root.join("storage");
    let absolute_video = storage.join("shows/already-absolute.mp4");
    let remote_audio = "https://example.invalid/audio.aac";
    let live_url = "srt://example.invalid:5000";
    let document = json!({
        "date": "2026-11-16",
        "program": [
            {"source":"./shows/clip.mp4","audio":"audio/voice.wav","in":0,"out":2,"duration":2},
            {"source":absolute_video,"audio":remote_audio,"in":0,"out":2,"duration":2},
            {"source":live_url,"in":0,"out":2,"duration":2},
            {"source":"","in":0,"out":2,"duration":2}
        ]
    });

    let response = fixture
        .app
        .clone()
        .oneshot(json_request(
            "POST",
            "/api/playlist/1",
            Some(&user),
            document,
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let target = fixture.root.join("playlists/2026/11/2026-11-16.json");
    let stored: serde_json::Value =
        serde_json::from_slice(&tokio::fs::read(target).await.unwrap()).unwrap();

    assert_eq!(
        stored["program"][0]["source"],
        json!(storage.join("shows/clip.mp4"))
    );
    assert_eq!(
        stored["program"][0]["audio"],
        json!(storage.join("audio/voice.wav"))
    );
    assert_eq!(stored["program"][1]["source"], json!(absolute_video));
    assert_eq!(stored["program"][1]["audio"], remote_audio);
    assert_eq!(stored["program"][2]["source"], live_url);
    assert_eq!(stored["program"][3]["source"], "");
}

#[tokio::test]
#[serial]
async fn playlist_fixed_json_target_still_validates_the_date() {
    let fixture = security_fixture().await;
    let user = access_token(&fixture.state, 1).await;
    let manager = fixture.state.controller.read().await.get(1).unwrap();
    let target = fixture.root.join("fixed.JSON");

    manager.config.write().await.channel.playlists = target.clone();

    for (date, expected) in [
        ("invalid", StatusCode::BAD_REQUEST),
        ("2026-11-16", StatusCode::OK),
    ] {
        let response = fixture
            .app
            .clone()
            .oneshot(json_request(
                "POST",
                "/api/playlist/1",
                Some(&user),
                json!({"date": date, "program": []}),
            ))
            .await
            .unwrap();

        assert_eq!(response.status(), expected);
        assert_eq!(target.exists(), expected == StatusCode::OK);
    }
    for date in ["2026-11-16", "2026-11-17"] {
        let response = fixture
            .app
            .clone()
            .oneshot(json_request(
                "DELETE",
                &format!("/api/playlist/1/{date}"),
                Some(&user),
                json!({}),
            ))
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(target.is_file());
    }
}

#[cfg(unix)]
#[tokio::test]
#[serial]
async fn playlist_symlinks_outside_the_root_are_rejected_before_access() {
    use std::os::unix::fs::symlink;

    let fixture = security_fixture().await;
    let user = access_token(&fixture.state, 1).await;
    let root = fixture.root.join("playlists");
    let outside = fixture.root.join("other-channel");
    let victim = outside.join("2026-11-16.json");

    tokio::fs::create_dir_all(&outside).await.unwrap();
    tokio::fs::write(&victim, b"unchanged").await.unwrap();
    tokio::fs::create_dir_all(root.join("2026")).await.unwrap();
    symlink(&outside, root.join("2026/11")).unwrap();
    tokio::fs::create_dir_all(root.join("2027/11"))
        .await
        .unwrap();
    symlink(&victim, root.join("2027/11/2027-11-16.json")).unwrap();
    symlink(&outside, root.join("2028")).unwrap();

    for date in ["2026-11-16", "2026-11-17", "2027-11-16", "2028-11-16"] {
        let manager = fixture.state.controller.read().await.get(1).unwrap();

        manager.config.write().await.general.generate = Some(vec![date.into()]);
        assert!(matches!(
            ffplayout::utils::generator::playlist_generator(&manager, None, Default::default())
                .await,
            Err(ffplayout::utils::errors::ServiceError::Forbidden(_))
        ));

        for (method, uri, body) in [
            (
                "POST",
                "/api/playlist/1".into(),
                json!({"date": date, "program": []}),
            ),
            ("GET", format!("/api/playlist/1?date={date}"), json!({})),
            ("DELETE", format!("/api/playlist/1/{date}"), json!({})),
            (
                "POST",
                format!("/api/playlist/1/generate/{date}"),
                json!({"template": {"sources": []}}),
            ),
        ] {
            let response = fixture
                .app
                .clone()
                .oneshot(json_request(method, &uri, Some(&user), body))
                .await
                .unwrap();

            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{method} {uri}");
            assert_eq!(tokio::fs::read(&victim).await.unwrap(), b"unchanged");
            assert!(!outside.join("2026-11-17.json").exists());
            assert!(!outside.join("11").exists());
        }
    }
}

#[cfg(unix)]
#[tokio::test]
#[serial]
async fn playlist_root_and_internal_symlinks_support_shared_days() {
    use std::os::unix::fs::symlink;

    let fixture = security_fixture().await;
    let user = access_token(&fixture.state, 1).await;
    let manager = fixture.state.controller.read().await.get(1).unwrap();
    let root = fixture.root.join("playlists");
    let root_link = fixture.root.join("playlist-link");
    let source = root.join("archive/11/shared.json");
    let alias = root.join("2026/11/2026-11-16.json");

    tokio::fs::create_dir_all(root.join("archive/11"))
        .await
        .unwrap();
    tokio::fs::write(&source, br#"{"date":"2026-11-16","program":[]}"#)
        .await
        .unwrap();
    symlink("archive", root.join("2026")).unwrap();
    symlink("shared.json", &alias).unwrap();
    symlink("shared.json", root.join("2026/11/2026-11-18.json")).unwrap();
    symlink(&root, &root_link).unwrap();
    manager.config.write().await.channel.playlists = root_link;

    for (method, uri, body) in [
        ("GET", "/api/playlist/1?date=2026-11-16", json!({})),
        (
            "POST",
            "/api/playlist/1",
            json!({"channel": "Updated", "date":"2026-11-16", "program":[]}),
        ),
        ("DELETE", "/api/playlist/1/2026-11-16", json!({})),
        (
            "POST",
            "/api/playlist/1/generate/2026-11-17",
            json!({"template": {"sources": []}}),
        ),
    ] {
        let response = fixture
            .app
            .clone()
            .oneshot(json_request(method, uri, Some(&user), body))
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK, "{method} {uri}");
    }

    let shared: serde_json::Value =
        serde_json::from_slice(&tokio::fs::read(&source).await.unwrap()).unwrap();

    assert_eq!(shared["channel"], "Updated");
    assert!(!alias.exists());
    assert!(root.join("2026/11/2026-11-18.json").is_file());
    assert!(root.join("archive/11/2026-11-17.json").is_file());
}

#[tokio::test]
#[serial]
async fn playlist_generation_rejects_invalid_dates_before_creating_paths() {
    let fixture = security_fixture().await;
    let user = access_token(&fixture.state, 1).await;

    for date in ["invalid", "2026-02-30", "2026-11-%2F..%2F..%2Fescape-x"] {
        let response = fixture
            .app
            .clone()
            .oneshot(json_request(
                "POST",
                &format!("/api/playlist/1/generate/{date}"),
                Some(&user),
                json!({"template": {"sources": []}}),
            ))
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{date}");
        assert!(!fixture.root.join("playlists/2026").exists());
    }
}

#[cfg(unix)]
#[tokio::test]
#[serial]
async fn dangling_playlist_links_are_contained_and_can_be_removed_or_written() {
    use std::os::unix::fs::symlink;

    let fixture = security_fixture().await;
    let user = access_token(&fixture.state, 1).await;
    let root = fixture.root.join("playlists");
    let month = root.join("2026/11");
    let source = month.join("shared.json");
    let outside = fixture.root.join("missing.json");

    tokio::fs::create_dir_all(&month).await.unwrap();
    symlink("shared.json", month.join("2026-11-16.json")).unwrap();
    symlink("shared.json", month.join("2026-11-17.json")).unwrap();
    symlink(&outside, month.join("2026-11-18.json")).unwrap();
    symlink("2026-11-20.json", month.join("2026-11-19.json")).unwrap();
    symlink("2026-11-19.json", month.join("2026-11-20.json")).unwrap();

    for (method, uri, body, expected) in [
        (
            "GET",
            "/api/playlist/1?date=2026-11-16",
            json!({}),
            StatusCode::NO_CONTENT,
        ),
        (
            "DELETE",
            "/api/playlist/1/2026-11-16",
            json!({}),
            StatusCode::OK,
        ),
        (
            "POST",
            "/api/playlist/1",
            json!({"date":"2026-11-17","program":[]}),
            StatusCode::OK,
        ),
        (
            "POST",
            "/api/playlist/1",
            json!({"date":"2026-11-18","program":[]}),
            StatusCode::FORBIDDEN,
        ),
        (
            "DELETE",
            "/api/playlist/1/2026-11-18",
            json!({}),
            StatusCode::FORBIDDEN,
        ),
    ] {
        let response = fixture
            .app
            .clone()
            .oneshot(json_request(method, uri, Some(&user), body))
            .await
            .unwrap();

        assert_eq!(response.status(), expected, "{method} {uri}");
    }

    let response = fixture
        .app
        .clone()
        .oneshot(json_request(
            "POST",
            "/api/playlist/1",
            Some(&user),
            json!({"date":"2026-11-19","program":[]}),
        ))
        .await
        .unwrap();

    assert!(!response.status().is_success());
    assert!(!month.join("2026-11-16.json").is_symlink());
    assert!(source.is_file());
    assert!(month.join("2026-11-17.json").is_symlink());
    assert!(month.join("2026-11-18.json").is_symlink());
    assert!(!outside.exists());
}

#[tokio::test]
#[serial]
async fn source_defaults_and_clip_overrides_round_trip_and_reject_invalid_options() {
    let fixture = security_fixture().await;
    let admin = access_token(&fixture.state, 2).await;
    let config_response = fixture
        .app
        .clone()
        .oneshot(json_request(
            "GET",
            "/api/playout/config/1",
            Some(&admin),
            json!({}),
        ))
        .await
        .unwrap();
    let mut config: serde_json::Value = serde_json::from_slice(
        &to_bytes(config_response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    config["source"] = json!({"demuxer_options": {"probesize": "5000000"}});
    let save_config = |config| {
        fixture.app.clone().oneshot(json_request(
            "PUT",
            "/api/playout/config/1",
            Some(&admin),
            config,
        ))
    };

    let response = save_config(config.clone()).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();

    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));

    let stored = ffplayout::db::handles::source::select_source(&fixture.state.pool, 1)
        .await
        .unwrap();

    assert_eq!(stored.demuxer_options["probesize"], "5000000");

    let mut legacy_config = config.clone();
    legacy_config.as_object_mut().unwrap().remove("source");
    assert_eq!(
        save_config(legacy_config).await.unwrap().status(),
        StatusCode::OK
    );
    let unchanged = ffplayout::db::handles::source::select_source(&fixture.state.pool, 1)
        .await
        .unwrap();
    assert_eq!(unchanged, stored);

    config["source"]["protocol_options"] = json!({"rw_timeout": "0"});
    assert_eq!(
        save_config(config).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );

    let mut playlist = json!({
        "date": "2026-11-16",
        "program": [{
            "source": "rtsp://camera.example/live",
            "duration": 30, "in": 0, "out": 30,
            "input_options": {"demuxer_options": {"rtsp_transport": "tcp"}}
        }]
    });
    let save_playlist = |playlist| {
        fixture.app.clone().oneshot(json_request(
            "POST",
            "/api/playlist/1",
            Some(&admin),
            playlist,
        ))
    };

    assert_eq!(
        save_playlist(playlist.clone()).await.unwrap().status(),
        StatusCode::OK
    );
    playlist["program"][0]["source"] = json!("local.mp4");

    let response = save_playlist(playlist).await.unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let error: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();

    assert_eq!(error["code"], "invalid_input_options");
    assert_eq!(error["clip_index"], 0);
    assert!(error["detail"].as_str().unwrap().contains("rtsp_transport"));

    let response = fixture
        .app
        .clone()
        .oneshot(json_request(
            "GET",
            "/api/playlist/1?date=2026-11-16",
            Some(&admin),
            json!({}),
        ))
        .await
        .unwrap();
    let saved: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();

    assert_eq!(saved["program"][0]["source"], "rtsp://camera.example/live");
    assert_eq!(
        saved["program"][0]["input_options"]["demuxer_options"]["rtsp_transport"],
        "tcp"
    );
}

#[tokio::test]
#[serial]
async fn malformed_clip_options_do_not_hide_the_rest_of_a_playlist() {
    let fixture = security_fixture().await;
    let user = access_token(&fixture.state, 1).await;
    let month = fixture.root.join("playlists/2026/11");
    let playlist = json!({
        "date": "2026-11-16",
        "program": [
            {"source": "broken.mp4", "in": 0, "out": 30, "duration": 30,
             "input_options": {"demuxer_options": {"probesize": 1000000}}},
            {"source": "good.mp4", "in": 0, "out": 30, "duration": 30}
        ]
    });

    tokio::fs::create_dir_all(&month).await.unwrap();
    tokio::fs::write(month.join("2026-11-16.json"), playlist.to_string())
        .await
        .unwrap();

    let response = fixture
        .app
        .clone()
        .oneshot(json_request(
            "GET",
            "/api/playlist/1?date=2026-11-16",
            Some(&user),
            json!({}),
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let mut loaded: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();

    assert_eq!(
        loaded["program"][0]["input_options"],
        playlist["program"][0]["input_options"]
    );
    assert_eq!(loaded["program"][1]["source"], "good.mp4");

    let save = |value| {
        fixture
            .app
            .clone()
            .oneshot(json_request("POST", "/api/playlist/1", Some(&user), value))
    };

    assert_eq!(
        save(loaded.clone()).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );

    loaded["program"][0]
        .as_object_mut()
        .unwrap()
        .remove("input_options");

    assert_eq!(save(loaded).await.unwrap().status(), StatusCode::OK);
}

#[tokio::test]
#[serial]
async fn host_permission_denials_apply_to_media_and_playlist_mutations_for_every_role() {
    use ffplayout::utils::host_config::{MediaPermissions, Permissions, PlaylistPermissions};

    let fixture = security_fixture_with_permissions(Permissions {
        media: MediaPermissions {
            upload: false,
            delete: false,
            ..Default::default()
        },
        playlists: PlaylistPermissions {
            write: true,
            update: false,
            delete: false,
        },
    })
    .await;
    storage::raw_sql("INSERT INTO auth_user (id, mail, username, password, role_id) VALUES (3, 'channel@example.org', 'channel', 'unchanged', 2); INSERT INTO auth_user_channels (channel_id, user_id) VALUES (1, 3)")
        .execute(&fixture.state.pool).await.unwrap();
    let admin = access_token(&fixture.state, 2).await;
    let date = "2026-12-06";
    let save = |token: &str, source: &str| {
        json_request(
            "POST",
            "/api/playlist/1",
            Some(token),
            json!({"date": date, "program": [{"source": source, "in": 0.0, "out": 30.0, "duration": 30.0}]}),
        )
    };

    assert_eq!(
        fixture
            .app
            .clone()
            .oneshot(save(&admin, "original.mp4"))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    for id in [1, 2, 3] {
        let token = access_token(&fixture.state, id).await;
        let requests = [
            save(&token, "replacement.mp4"),
            json_request(
                "DELETE",
                "/api/playlist/1/2026-12-06",
                Some(&token),
                json!(null),
            ),
            json_request(
                "POST",
                "/api/file/1/remove",
                Some(&token),
                json!({"source": "media.mp4"}),
            ),
            Request::put("/api/file/1/upload?path=/")
                .header("Authorization", format!("Bearer {token}"))
                .header("Content-Type", "multipart/form-data; boundary=example")
                .body(Body::from("invalid multipart body"))
                .unwrap(),
            Request::get("/api/file/1/upload?path=/&file_name=media.mp4&size=1&batch_id=example")
                .header("Authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        ];

        for request in requests {
            let uri = request.uri().clone();
            let response = fixture.app.clone().oneshot(request).await.unwrap();

            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{uri}");
        }
    }

    let response = fixture
        .app
        .clone()
        .oneshot(json_request(
            "GET",
            "/api/playlist/1?date=2026-12-06",
            Some(&admin),
            json!(null),
        ))
        .await
        .unwrap();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();

    assert!(String::from_utf8_lossy(&body).contains("original.mp4"));
}

#[tokio::test]
#[serial]
async fn host_permission_protects_playlist_paths_from_media_moves_and_deletes() {
    use ffplayout::utils::host_config::{Permissions, PlaylistPermissions};

    let fixture = security_fixture_with_permissions(Permissions {
        playlists: PlaylistPermissions {
            write: false,
            delete: false,
            ..Default::default()
        },
        ..Default::default()
    })
    .await;
    let token = access_token(&fixture.state, 2).await;
    let nested = fixture.root.join("storage/schedules/playlists");
    let overridden = fixture.root.join("storage/overridden-playlists");
    let manager = fixture.state.controller.read().await.get(2).unwrap();

    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(nested.join("keep.json"), b"{}").unwrap();
    std::fs::create_dir_all(&overridden).unwrap();
    std::fs::write(overridden.join("keep.json"), b"{}").unwrap();
    std::fs::write(fixture.root.join("storage/discard.mp4"), b"media").unwrap();
    storage::query("UPDATE channels SET playlists = ?1 WHERE id = 2")
        .bind(nested.to_str().unwrap())
        .execute(&fixture.state.pool)
        .await
        .unwrap();
    manager.config.write().await.channel.playlists = overridden.clone();

    for (endpoint, data) in [
        ("remove", json!({"source": "schedules", "recursive": true})),
        ("rename", json!({"source": "schedules", "target": "moved"})),
        (
            "rename",
            json!({"source": "discard.mp4", "target": "schedules/playlists"}),
        ),
        (
            "remove",
            json!({"source": "overridden-playlists/keep.json"}),
        ),
        (
            "rename",
            json!({"source": "overridden-playlists", "target": "moved"}),
        ),
    ] {
        let response = fixture
            .app
            .clone()
            .oneshot(json_request(
                "POST",
                &format!("/api/file/1/{endpoint}"),
                Some(&token),
                data,
            ))
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{endpoint}");
    }

    for request in [
        json_request(
            "POST",
            "/api/playlist/1/generate/2026-12-06",
            Some(&token),
            json!({}),
        ),
        Request::put("/api/file/1/import?file=list.m3u&date=2026-12-06")
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "multipart/form-data; boundary=example")
            .body(Body::from("invalid multipart body"))
            .unwrap(),
    ] {
        let response = fixture.app.clone().oneshot(request).await.unwrap();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    let response = fixture
        .app
        .clone()
        .oneshot(json_request(
            "POST",
            "/api/file/1/remove",
            Some(&token),
            json!({"source": "discard.mp4"}),
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert!(nested.join("keep.json").is_file());
    assert!(overridden.join("keep.json").is_file());
}

#[tokio::test]
#[serial]
async fn existing_router_reads_reloaded_host_permissions_and_proxies() {
    use std::net::{IpAddr, SocketAddr};

    use axum::{Extension, extract::ConnectInfo, middleware, routing::get};
    use ffplayout::{
        middleware::client_ip::{TrustedProxy, client_ip},
        utils::host_config::{LiveHostConfig, LiveHostSettings, Permissions},
    };

    let fixture = security_fixture().await;
    let token = access_token(&fixture.state, 2).await;
    let settings = LiveHostSettings::new(LiveHostConfig {
        uploads: Default::default(),
        permissions: Permissions::default(),
        trusted_proxies: Vec::new(),
        log_level: log::LevelFilter::Info,
    });
    let app = path::server_routes()
        .with_state(fixture.state.clone())
        .route(
            "/client-ip",
            get(|Extension(ip): Extension<real::RealIp>| async move { ip.ip().to_string() }),
        )
        .layer(GrantsLayer::with_extractor(extract))
        .layer(Extension(fixture.state.pool.clone()))
        .layer(middleware::from_fn_with_state(settings.clone(), client_ip));
    let client_request = || {
        Request::get("/client-ip")
            .header("X-Forwarded-For", "192.0.2.18")
            .extension(ConnectInfo(
                "198.51.100.5:9999".parse::<SocketAddr>().unwrap(),
            ))
            .body(Body::empty())
            .unwrap()
    };
    let save = || {
        json_request(
            "POST",
            "/api/playlist/1",
            Some(&token),
            json!({
                "date": "2026-12-06", "program": [{"source": "media.mp4", "in": 0.0, "out": 30.0, "duration": 30.0}]
            }),
        )
    };

    let response = app.clone().oneshot(client_request()).await.unwrap();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();

    assert_eq!(body.as_ref(), b"198.51.100.5");
    assert_eq!(
        app.clone().oneshot(save()).await.unwrap().status(),
        StatusCode::OK
    );

    let mut next = (*settings.snapshot()).clone();
    next.permissions.playlists.update = false;
    next.trusted_proxies
        .push(TrustedProxy::parse("198.51.100.0/24").unwrap());

    settings.replace(next);

    let response = app.clone().oneshot(client_request()).await.unwrap();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();

    assert_eq!(
        String::from_utf8_lossy(&body).parse::<IpAddr>().unwrap(),
        "192.0.2.18".parse::<IpAddr>().unwrap()
    );
    assert_eq!(
        app.oneshot(save()).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
#[serial]
async fn global_admin_cannot_remove_playlist_protection_through_channel_settings() {
    use ffplayout::utils::host_config::{Permissions, PlaylistPermissions};

    let fixture = security_fixture_with_permissions(Permissions {
        playlists: PlaylistPermissions {
            delete: false,
            ..Default::default()
        },
        ..Default::default()
    })
    .await;
    let token = access_token(&fixture.state, 2).await;
    let original = fixture.root.join("storage/schedules");

    std::fs::create_dir_all(&original).unwrap();
    storage::query("UPDATE channels SET playlists = ?1 WHERE id = 2")
        .bind(original.to_str().unwrap())
        .execute(&fixture.state.pool)
        .await
        .unwrap();

    let mut channel = handles::select_channel(&fixture.state.pool, &2)
        .await
        .unwrap();
    channel.playlists = fixture
        .root
        .join("other-schedules")
        .to_string_lossy()
        .into_owned();

    for request in [
        json_request("PATCH", "/api/channel/2", Some(&token), json!(channel)),
        json_request("DELETE", "/api/channel/2", Some(&token), json!(null)),
        json_request(
            "POST",
            "/api/file/1/remove",
            Some(&token),
            json!({"source": "schedules", "recursive": true}),
        ),
    ] {
        let response = fixture.app.clone().oneshot(request).await.unwrap();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    assert!(original.is_dir());
}

#[tokio::test]
#[serial]
async fn database_json_import_links_catalog_paths_and_preserves_planned_repetitions() {
    let fixture = security_fixture().await;
    let token = access_token(&fixture.state, 1).await;
    let manager = fixture.state.controller.read().await.get(1).unwrap();

    manager.config.write().await.playlist.database = true;
    storage::raw_sql(
        "INSERT INTO media_sources (id, channel_id, path, name) VALUES
            (800, 1, 'shows', 'Shows'), (801, 1, '.', 'Root'), (802, 2, 'shows', 'Other');
         INSERT INTO media_files (id, source_id, filename, name, file_hash) VALUES
            (810, 800, 'start.mp4', 'Start', 'start'), (811, 801, 'voice.wav', 'Voice', 'voice'),
            (812, 801, 'start.mp4', 'Root', 'root'), (813, 802, 'other.mp4', 'Other', 'other');",
    )
    .execute(&fixture.state.pool)
    .await
    .unwrap();

    let upload = |content: &str| {
        let request = Request::put("/api/file/1/import?file=day.json&date=2026-11-16")
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "multipart/form-data; boundary=example")
            .body(Body::from(format!(
                "--example\r\nContent-Disposition: form-data; name=\"day.json\"; filename=\"day.json\"\r\n\
                 Content-Type: application/json\r\n\r\n{content}\r\n--example--\r\n"
            )))
            .unwrap();

        fixture.app.clone().oneshot(request)
    };
    let read = || async {
        let request = json_request(
            "GET",
            "/api/playlist/1?date=2026-11-16",
            Some(&token),
            json!(null),
        );
        let response = fixture.app.clone().oneshot(request).await.unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        serde_json::from_slice::<serde_json::Value>(
            &to_bytes(response.into_body(), usize::MAX).await.unwrap(),
        )
        .unwrap()
    };
    let clip = json!({
        "source":"shows/start.mp4","audio":"voice.wav","title":"Intro",
        "in":0.125,"out":4.5,"duration":10.0,"ad":true,
        "graphics":[{"name":"Logo"}],
        "input_options":{"protocol_options":{},"demuxer_options":{"probesize":"1000000"}}
    });
    let mut playlist = json!({"channel":"Other","date":"2026-01-01","program":[clip,clip]});
    playlist["program"][0]["source"] = json!(fixture.root.join("storage/shows/start.mp4"));
    playlist["program"][1]["audio"] = json!("./voice.wav");
    let file = playlist.to_string();

    let response = upload(&file).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();

    assert_eq!(status, StatusCode::OK, "{body:?}");

    let first = read().await;
    let item = &first["program"][0];

    assert_eq!(first["date"], "2026-11-16");
    assert!(item["item_id"].is_string());
    assert_eq!(first["program"].as_array().unwrap().len(), 2);
    assert_ne!(first["program"][1]["item_id"], item["item_id"]);

    for imported in first["program"].as_array().unwrap() {
        assert_eq!(imported["media_file_id"], 810);
        assert_eq!(imported["audio_file_id"], 811);
    }

    for (field, value) in clip.as_object().unwrap() {
        assert_eq!(&item[field], value, "{field}");
    }

    assert_eq!(upload(&file).await.unwrap().status(), StatusCode::OK);
    assert_eq!(read().await, first);

    let mut extended = playlist.clone();
    let mut cut = clip.clone();
    cut["in"] = json!(1.5);
    extended["program"].as_array_mut().unwrap().push(cut);

    assert_eq!(
        upload(&extended.to_string()).await.unwrap().status(),
        StatusCode::OK
    );

    let appended = read().await;

    assert_ne!(appended["revision"], first["revision"]);
    assert_eq!(appended["program"].as_array().unwrap().len(), 3);
    assert_eq!(appended["program"][0], *item);
    assert_eq!(appended["program"][1], first["program"][1]);
    assert_eq!(appended["program"][2]["in"], 1.5);
    assert_eq!(appended["program"][2]["media_file_id"], 810);
    assert_eq!(upload(&file).await.unwrap().status(), StatusCode::OK);
    assert_eq!(read().await, appended);
    assert_eq!(upload("{").await.unwrap().status(), StatusCode::BAD_REQUEST);

    playlist["program"][0]["input_options"]["demuxer_options"]["probesize"] = json!(1000000);

    assert_eq!(
        upload(&playlist.to_string()).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(read().await, appended);

    let block = "b00e2d17-9eea-4be3-95aa-34ed138c821d";
    let mut grouped = appended.clone();
    grouped["blocks"] = json!([{"id":block,"title":"Intro"}]);
    grouped["program"][0]["block_id"] = json!(block);
    grouped["program"][1]["block_id"] = json!(block);
    let save = json_request("POST", "/api/playlist/1", Some(&token), grouped);

    assert_eq!(
        fixture.app.clone().oneshot(save).await.unwrap().status(),
        StatusCode::OK
    );

    let before = read().await;

    assert_eq!(upload(&file).await.unwrap().status(), StatusCode::OK);
    assert_eq!(read().await, before);

    let mut paths = json!({"date":"2026-11-16", "program":[]});

    for source in [
        "shows/other.mp4",
        "https://example.org/shows/start.mp4",
        "../shows/start.mp4",
        "new.mp4",
    ] {
        paths["program"].as_array_mut().unwrap().push(json!({
            "source":source, "in":0, "out":5, "duration":5
        }));
    }
    let extra = paths.to_string();

    assert_eq!(upload(&extra).await.unwrap().status(), StatusCode::OK);

    let unlinked = read().await;

    assert_eq!(unlinked["blocks"], before["blocks"]);
    assert_eq!(unlinked["program"][0], before["program"][0]);

    for (index, original) in paths["program"].as_array().unwrap().iter().enumerate() {
        let imported = &unlinked["program"][3 + index];

        assert_eq!(imported["source"], original["source"]);
        assert!(imported.get("media_file_id").is_none());
    }

    storage::query(
        "INSERT INTO media_files (id, source_id, filename, name, file_hash) VALUES
        (814, 801, 'new.mp4', 'New', 'new')",
    )
    .execute(&fixture.state.pool)
    .await
    .unwrap();

    assert_eq!(upload(&extra).await.unwrap().status(), StatusCode::OK);

    let linked = read().await;

    assert_eq!(linked["program"].as_array().unwrap().len(), 7);
    assert_eq!(
        linked["program"][6]["item_id"],
        unlinked["program"][6]["item_id"]
    );
    assert_eq!(linked["program"][6]["media_file_id"], 814);
    assert_eq!(upload(&extra).await.unwrap().status(), StatusCode::OK);
    assert_eq!(read().await, linked);
    assert!(
        !fixture
            .root
            .join("playlists/2026/11/2026-11-16.json")
            .exists()
    );
}

#[tokio::test]
#[serial]
async fn playlist_responses_find_names_for_media_cataloged_after_saving() {
    let fixture = security_fixture().await;
    let token = access_token(&fixture.state, 1).await;
    let manager = fixture.state.controller.read().await.get(1).unwrap();
    let request = |method: &str, path: &str, body: serde_json::Value| {
        let app = fixture.app.clone();
        let request = json_request(method, path, Some(&token), body);

        async move { app.oneshot(request).await.unwrap() }
    };
    let document = json!({
        "date": "2026-11-16",
        "program": [
            {"source":"./shows/clip.mp4","in":0,"out":2,"duration":2},
            {"source":fixture.root.join("storage/shows/clip.mp4"),"in":1,"out":3,"duration":3},
            {"source":"shows/clip.mp4","title":"Custom clip title","in":0,"out":2,"duration":2},
            {"source":"private/clip.mp4","in":0,"out":2,"duration":2},
            {"source":"https://example.invalid/shows/clip.mp4","in":0,"out":2,"duration":2}
        ]
    });

    for database in [false, true] {
        manager.config.write().await.playlist.database = database;
        let response = request("POST", "/api/playlist/1", document.clone()).await;

        assert_eq!(response.status(), StatusCode::OK);
    }

    storage::raw_sql(
        "INSERT INTO media_sources (id, channel_id, path, name) VALUES
            (800, 1, 'shows', 'Shows'), (801, 2, 'private', 'Private');
         INSERT INTO media_files (source_id, filename, name, file_hash) VALUES
            (800, 'clip.mp4', 'Catalog name', 'clip'), (801, 'clip.mp4', 'Another channel', 'private');",
    )
    .execute(&fixture.state.pool)
    .await
    .unwrap();

    for database in [false, true] {
        manager.config.write().await.playlist.database = database;
        let response = request("GET", "/api/playlist/1?date=2026-11-16", json!(null)).await;

        assert_eq!(response.status(), StatusCode::OK);

        let loaded: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();

        assert_eq!(loaded["program"][0]["media_name"], "Catalog name");
        assert_eq!(loaded["program"][1]["media_name"], "Catalog name");
        assert_eq!(loaded["program"][2]["title"], "Custom clip title");
        assert!(loaded["program"][0].get("media_file_id").is_none());
        assert!(loaded["program"][3].get("media_name").is_none());
        assert!(loaded["program"][4].get("media_name").is_none());

        let portable = request(
            "GET",
            "/api/playlist/1?date=2026-11-16&portable=true",
            json!(null),
        )
        .await;
        let exported: serde_json::Value =
            serde_json::from_slice(&to_bytes(portable.into_body(), usize::MAX).await.unwrap())
                .unwrap();

        assert!(exported["program"][0].get("media_name").is_none());
    }
}

#[tokio::test]
#[serial]
async fn database_playlists_keep_references_order_and_revision_checks() {
    let fixture = security_fixture().await;
    let token = access_token(&fixture.state, 1).await;
    let manager = fixture.state.controller.read().await.get(1).unwrap();
    manager.config.write().await.playlist.database = true;

    storage::raw_sql(
        "INSERT INTO media_sources (id, channel_id, path, name) VALUES
            (800, 1, 'shows', 'Shows'), (801, 2, 'private', 'Private');
         INSERT INTO media_files (id, source_id, filename, name, file_hash) VALUES
            (810, 800, 'start.mp4', 'Start', 'start'), (811, 801, 'private.mp4', 'Private', 'private');
         UPDATE media_files SET duration_ms = 4999 WHERE id = 810;",
    )
    .execute(&fixture.state.pool)
    .await
    .unwrap();

    let endpoint = "/api/playlist/1";
    let query = "/api/playlist/1?date=2026-11-16";
    let request = |method: &str, path: &str, body: serde_json::Value| {
        let app = fixture.app.clone();
        let request = json_request(method, path, Some(&token), body);

        async move { app.oneshot(request).await.unwrap() }
    };
    tokio::fs::write(fixture.root.join("storage/closing.mp4"), b"fixture")
        .await
        .unwrap();
    let block = "b00e2d17-9eea-4be3-95aa-34ed138c821d";
    let original = json!({
        "date": "2026-11-16",
        "blocks": [{"id":block,"title":"Feature"}],
        "program":[
            {"block_id":block,"source":"shows/start.mp4","in":0.125,"out":2.25,"duration":15},
            {"block_id":block,"source":"credits.mp4","in":0,"out":6,"duration":6,"ad":true},
            {"source":"closing.mp4","audio":fixture.root.join("storage/shows/start.mp4"),"in":2,"out":5,"duration":5}
        ]
    });
    let response = request("POST", endpoint, original.clone()).await;
    assert_eq!(response.status(), StatusCode::OK);

    let response = request("POST", endpoint, original).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);

    let response = request("GET", query, json!(null)).await;
    assert_eq!(response.status(), StatusCode::OK);

    let document: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    let revision = document["revision"].as_str().unwrap();
    let item_id = document["program"][0]["item_id"].clone();

    assert_eq!(document["program"][0]["source"], "shows/start.mp4");
    assert_eq!(document["program"][0]["media_file_id"], 810);
    assert_eq!(document["program"][0]["media_name"], "Start");
    assert_eq!(document["program"][0]["in"], 0.125);
    assert_eq!(document["program"][1]["source"], "credits.mp4");
    assert!(document["program"][1].get("media_name").is_none());
    assert_eq!(document["program"][1]["warnings"], json!(["missing"]));
    assert_eq!(document["program"][2]["source"], "closing.mp4");
    assert_eq!(document["program"][2]["audio"], "shows/start.mp4");
    assert_eq!(document["program"][2]["audio_file_id"], 810);
    assert!(document["program"][2].get("warnings").is_none());

    // A directory occupying a previously missing path is still not playable.
    tokio::fs::create_dir(fixture.root.join("storage/credits.mp4"))
        .await
        .unwrap();
    let response = request("GET", query, json!(null)).await;
    let with_directory: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(with_directory["program"][1]["warnings"], json!(["missing"]));

    let mut invalid = document.clone();
    invalid["program"][0]["media_file_id"] = json!(811);
    let response = request("POST", endpoint, invalid).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let mut invalid = document.clone();
    invalid["program"].as_array_mut().unwrap().swap(1, 2);
    let response = request("POST", endpoint, invalid).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let mut edited = document.clone();
    edited["program"][0]["out"] = json!(3.0);
    edited["program"][0]["title"] = json!("Opening clip");
    edited["program"][0]["media_name"] = json!("Ignored client value");
    let response = request("POST", endpoint, edited).await;
    assert_eq!(response.status(), StatusCode::OK);

    storage::query(
        "UPDATE media_files SET filename = 'renamed.mp4', name = 'New catalog name', duration_ms = 4500 WHERE id = 810",
    )
    .execute(&fixture.state.pool)
    .await
    .unwrap();

    let response = request("GET", query, json!(null)).await;
    let renamed: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();

    assert_eq!(renamed["program"][0]["source"], "shows/renamed.mp4");
    assert_eq!(renamed["program"][0]["media_name"], "New catalog name");
    assert_eq!(renamed["program"][0]["title"], "Opening clip");
    assert_eq!(renamed["program"][0]["out"], 3.0);
    assert_eq!(renamed["program"][0]["item_id"], item_id);
    assert!(renamed["program"][0].get("warnings").is_none());
    assert_eq!(renamed["program"][2]["audio"], "shows/renamed.mp4");
    assert_eq!(renamed["program"][2]["warnings"], json!(["trim_too_long"]));
    assert_eq!(renamed["program"][2]["out"], 5.0);
    assert_eq!(renamed["blocks"][0]["title"], "Feature");

    let response = request("GET", "/api/file/1/catalog/810/usage", json!(null)).await;
    assert_eq!(response.status(), StatusCode::OK);

    let usage: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();

    assert_eq!(usage["scheduled"][1]["offset"], 8.875);
    assert_eq!(usage["scheduled"][1]["as_audio"], true);
    assert_eq!(usage["in_history"], false);

    let response = request("GET", &format!("{query}&portable=true"), json!(null)).await;
    let portable: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();

    assert!(portable.get("blocks").is_none());
    assert!(portable["program"][0].get("media_file_id").is_none());
    assert_eq!(portable["program"][0]["source"], "shows/renamed.mp4");
    assert!(
        !fixture
            .root
            .join("playlists/2026/11/2026-11-16.json")
            .exists()
    );

    let delete = "/api/playlist/1/2026-11-16";
    let response = request(
        "DELETE",
        &format!("{delete}?revision={revision}"),
        json!(null),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let revision = renamed["revision"].as_str().unwrap();
    let response = request(
        "DELETE",
        &format!("{delete}?revision={revision}"),
        json!(null),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    storage::query(
        "INSERT INTO playout_airings (id, channel_id, broadcast_date, item_id, media_file_id, started_at)
         VALUES ('aired', 1, '2026-11-16', 'item', 810, 1)",
    ).execute(&fixture.state.pool).await.unwrap();
    let response = request("GET", "/api/file/1/catalog/810/usage", json!(null)).await;
    let usage: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(usage["in_history"], true);
    assert_eq!(usage["playlists"], json!([]));
    let response = request("DELETE", "/api/file/1/catalog/810", json!(null)).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let admin = access_token(&fixture.state, 2).await;
    let response = fixture
        .app
        .clone()
        .oneshot(json_request(
            "DELETE",
            "/api/file/1/catalog/810",
            Some(&admin),
            json!(null),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
}

#[tokio::test]
#[serial]
async fn weekly_template_previews_fixed_starts_and_dst_without_writing_the_draft() {
    use ffplayout::db::storage;

    let fixture = security_fixture().await;
    let token = access_token(&fixture.state, 1).await;
    let manager = fixture.state.controller.read().await.get(1).unwrap();
    {
        let mut config = manager.config.write().await;
        config.channel.timezone = Some(jiff::tz::TimeZone::get("Europe/Berlin").unwrap());
        config.playlist.start_sec = Some(21_600.0);
    }

    storage::raw_sql(
        "INSERT INTO media_sources (id, channel_id, path, name) VALUES (910, 1, 'shows', 'Shows');
         INSERT INTO media_series (id, channel_id, name, name_key) VALUES (920, 1, 'Show', 'show');
         INSERT INTO media_files (id, source_id, filename, name, file_hash, duration_ms, validation_status, series_id, season, episode) VALUES
            (930, 910, 'a.mp4', 'Episode 1', 'a', 45000, 'valid', 920, 1, 1),
            (931, 910, 'b.mp4', 'Episode 2', 'b', 45000, 'valid', 920, 1, 2),
            (932, 910, 'c.mp4', 'Episode 3', 'c', 45000, 'issues', 920, 1, 3);",
    )
    .execute(&fixture.state.pool)
    .await
    .unwrap();

    let request = |method: &str, path: &str, body: serde_json::Value| {
        let app = fixture.app.clone();
        let request = json_request(method, path, Some(&token), body);

        async move { app.oneshot(request).await.unwrap() }
    };
    let endpoint = "/api/schedule/1/templates";
    let response = request("PUT", endpoint, json!({
        "id": 0, "name": "Weekly", "revision": "",
        "slots": [
            {"weekday":1,"title":"Episode","fixed_start":"06:02","minutes":1,"selector":{"kind":"series","id":920}},
            {"weekday":1,"title":"Too early","fixed_start":"06:01","minutes":1,"selector":{"kind":"series","id":920}},
            {"weekday":6,"title":"Clock change","fixed_start":"02:30","minutes":1,"selector":{"kind":"series","id":920}}
        ]
    })).await;
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();

    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));

    let template: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let mut stale = template.clone();
    stale["revision"] = json!("stale");

    assert_eq!(
        request("PUT", endpoint, stale).await.status(),
        StatusCode::CONFLICT
    );

    let preview = "/api/schedule/1/preview";
    let response = request(
        "POST",
        preview,
        json!({
            "name":"Weekly","date":"2026-03-30","slots":template["slots"],
            "program":[{"source":"shows/a.mp4","media_file_id":930,"in":0,"out":45,"duration":45}]
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let plan: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();

    assert_eq!(plan["program"][0]["source"], "");
    assert_eq!(plan["program"][0]["out"], 75.0);
    assert_eq!(plan["program"][1]["media_file_id"], 931);
    assert_eq!(plan["blocks"][0]["title"], "Episode");
    assert_eq!(plan["notices"][0]["code"], "short_slot");
    assert_eq!(plan["notices"][1]["code"], "overlap");
    assert!(
        !fixture
            .root
            .join("playlists/2026/03/2026-03-30.json")
            .exists()
    );

    // The last aired episode can be archived while earlier ones are still available.
    storage::raw_sql(
        "UPDATE media_files SET validation_status='valid' WHERE id=932;
         INSERT INTO media_archive (id,channel_id,path,filename,name,description,file_hash,series_id,season,episode,attributes,missing_since,archived_at)
         VALUES (945,1,'shows','old.mp4','Old','','hash',920,1,2,'{}',1,2);
         INSERT INTO playout_airings (id,channel_id,broadcast_date,item_id,media_archive_id,started_at,outcome)
         VALUES ('aired',1,'2026-03-29','slot',945,1,'played');",
    ).execute(&fixture.state.pool).await.unwrap();
    let response = request(
        "GET",
        "/api/schedule/1/recent-media?date=2026-03-30&days=7&with_episodes=true",
        json!(null),
    )
    .await;
    let history: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(history["ids"], json!([]));
    assert_eq!(history["latest"]["920"], json!({"season":1,"episode":2}));
    let response = request(
        "POST",
        preview,
        json!({"name":"Weekly","date":"2026-03-30","slots":template["slots"],"repeat_days":7}),
    )
    .await;
    let plan: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(plan["program"][1]["media_file_id"], 932);

    // A broadcast day beginning on Saturday includes early Sunday morning.
    for date in ["2026-03-28", "2026-10-24"] {
        let response = request(
            "POST",
            preview,
            json!({"name":"Weekly","date":date,"slots":template["slots"]}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);

        let plan: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();

        assert_eq!(plan["program"], json!([]));
        assert_eq!(plan["notices"][0]["code"], "local_time");
    }
}

#[tokio::test]
#[serial]
async fn xmltv_requires_opt_in_and_only_exports_database_schedules() {
    use axum::http::header;
    use ffplayout::utils::config::ProcessMode;

    let fixture = security_fixture().await;
    let url = "/public/1/epg.xml?from=2026-03-29&days=2";
    let request = || Request::get(url).body(Body::empty()).unwrap();
    let disabled = fixture.app.clone().oneshot(request()).await.unwrap();
    assert_eq!(disabled.status(), StatusCode::NOT_FOUND);

    let app = fixture.app.clone();
    let manager = fixture.state.controller.read().await.get(1).unwrap();
    manager.config.write().await.playlist.public_epg = true;
    assert_eq!(
        app.clone().oneshot(request()).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    {
        let mut config = manager.config.write().await;
        config.playlist.database = true;
        config.playlist.start_sec = Some(3600.0);
        config.channel.timezone = Some(jiff::tz::TimeZone::get("Europe/Berlin").unwrap());
    }
    manager.config.write().await.processing.mode = ProcessMode::Folder;
    assert_eq!(
        app.clone().oneshot(request()).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    manager.config.write().await.processing.mode = ProcessMode::Playlist;

    let json_day = fixture.root.join("playlists/2026/03/2026-03-30.json");
    std::fs::create_dir_all(json_day.parent().unwrap()).unwrap();
    std::fs::write(&json_day, r#"{"date":"2026-03-30","program":[{"source":"file.mp4","title":"JSON-ONLY","in":0,"out":2,"duration":2}]}"#).unwrap();

    storage::raw_sql(
        "INSERT INTO media_sources (id, channel_id, path, name) VALUES (10, 1, '.', 'Root');
         INSERT INTO media_files (id, source_id, filename, name, file_hash, description)
         VALUES (10, 10, 'story.mp4', 'Catalog name', 'hash', 'Story & interview');",
    )
    .execute(&fixture.state.pool)
    .await
    .unwrap();
    let admin = access_token(&fixture.state, 2).await;
    let mut schedule = json!({
        "date": "2026-03-29",
        "program": [
            {"source": "/private/first.mp4", "title": "News & <Weather>", "in": 60, "out": 3660, "duration": 4000},
            {"source": "/private/ads.mp4", "title": "Sponsor", "in": 0, "out": 30, "duration": 30, "ad": true},
            {"source": "https://private.invalid/token/stream.m3u8", "in": 0, "out": 10, "duration": 10},
            {"source": "/private/Report.mp4", "in": 0, "out": 5, "duration": 5},
            {"source": "story.mp4", "media_file_id": 10, "in": 0, "out": 5, "duration": 5}
        ]
    });
    let save = |schedule| {
        fixture.app.clone().oneshot(json_request(
            "POST",
            "/api/playlist/1",
            Some(&admin),
            schedule,
        ))
    };
    let saved = save(schedule.clone()).await.unwrap();
    assert_eq!(saved.status(), StatusCode::OK);
    let saved: serde_json::Value =
        serde_json::from_slice(&to_bytes(saved.into_body(), usize::MAX).await.unwrap()).unwrap();

    let response = app.clone().oneshot(request()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/xml; charset=utf-8"
    );
    let etag = response.headers()[header::ETAG].clone();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let xml = std::str::from_utf8(&body).unwrap();
    assert!(xml.contains("start=\"20260329010000 +0100\" stop=\"20260329030000 +0200\""));
    assert!(xml.contains("<title>News &amp; &lt;Weather&gt;</title>"));
    assert!(xml.contains("<title>Advertisement</title>"));
    assert!(xml.contains("<title>Report</title>"));
    assert!(xml.contains("<title>Catalog name</title>"));
    assert!(xml.contains("<desc>Story &amp; interview</desc>"));
    assert!(!xml.contains("JSON-ONLY"));
    assert!(
        !xml.contains("/private") && !xml.contains("private.invalid") && !xml.contains("Sponsor")
    );

    if let Some(dtd) = std::env::var_os("FFPLAYOUT_TEST_XMLTV_DTD") {
        let xml_file = fixture.root.join("guide.xml");
        std::fs::copy(dtd, fixture.root.join("xmltv.dtd")).unwrap();
        std::fs::write(&xml_file, &body).unwrap();
        assert!(
            std::process::Command::new("xmllint")
                .args(["--nonet", "--noout", "--valid"])
                .arg(xml_file)
                .status()
                .unwrap()
                .success()
        );
    }

    let conditional = || {
        Request::get(url)
            .header(header::IF_NONE_MATCH, &etag)
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        app.clone().oneshot(conditional()).await.unwrap().status(),
        StatusCode::NOT_MODIFIED
    );
    schedule["revision"] = saved["revision"].clone();
    schedule["program"][0]["title"] = json!("Updated");
    let saved = save(schedule).await.unwrap();

    assert_eq!(saved.status(), StatusCode::OK);

    let saved: serde_json::Value =
        serde_json::from_slice(&to_bytes(saved.into_body(), usize::MAX).await.unwrap()).unwrap();
    let revision = saved["revision"].as_str().unwrap();
    let updated = app.clone().oneshot(conditional()).await.unwrap();
    assert_eq!(updated.status(), StatusCode::OK);
    let updated_etag = updated.headers()[header::ETAG].clone();

    assert_ne!(updated_etag, etag);

    manager.config.write().await.playlist.length_sec = Some(120.0);

    let shorter = app.clone().oneshot(conditional()).await.unwrap();
    let shorter = to_bytes(shorter.into_body(), usize::MAX).await.unwrap();
    let shorter = std::str::from_utf8(&shorter).unwrap();

    assert!(
        shorter.contains("stop=\"20260329010200 +0100\""),
        "{shorter}"
    );
    assert_eq!(shorter.matches("<programme ").count(), 1);

    manager.config.write().await.playlist.length_sec = Some(86_400.0);

    let delete = Request::delete(format!("/api/playlist/1/2026-03-29?revision={revision}"))
        .header(header::AUTHORIZATION, format!("Bearer {admin}"))
        .body(Body::empty())
        .unwrap();

    assert_eq!(
        fixture.app.clone().oneshot(delete).await.unwrap().status(),
        StatusCode::OK
    );

    let empty = app.clone().oneshot(request()).await.unwrap();

    assert_ne!(empty.headers()[header::ETAG], updated_etag);

    let empty = to_bytes(empty.into_body(), usize::MAX).await.unwrap();

    assert!(!std::str::from_utf8(&empty).unwrap().contains("<programme "));

    let excessive = app
        .oneshot(
            Request::get("/public/1/epg.xml?days=8")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(excessive.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[serial]
async fn xmltv_publication_is_saved_per_channel_and_revoked_before_cache_lookup() {
    use axum::http::header;
    use ffplayout::utils::config::get_config;

    let fixture = security_fixture().await;
    let admin = access_token(&fixture.state, 2).await;
    let user = access_token(&fixture.state, 1).await;
    let save = |token: &str, data| {
        fixture.app.clone().oneshot(json_request(
            "PUT",
            "/api/playout/config/1",
            Some(token),
            data,
        ))
    };
    let feed = |id| {
        fixture.app.clone().oneshot(
            Request::get(format!("/public/{id}/epg.xml"))
                .body(Body::empty())
                .unwrap(),
        )
    };
    let mut config = get_config(&fixture.state.pool, 1).await.unwrap();
    assert!(!config.playlist.public_epg);
    config.playlist.database = true;
    config.processing.mode = ffplayout::utils::config::ProcessMode::Playlist;
    let saved = save(&admin, json!(config)).await.unwrap();
    assert_eq!(saved.status(), StatusCode::OK);
    assert_eq!(feed(1).await.unwrap().status(), StatusCode::NOT_FOUND);

    let mut config = get_config(&fixture.state.pool, 1).await.unwrap();
    config.playlist.public_epg = true;
    assert_eq!(
        save(&user, json!(config)).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let response = save(&admin, json!(config)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let result: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(result["requires_restart"], false);
    assert!(
        get_config(&fixture.state.pool, 1)
            .await
            .unwrap()
            .playlist
            .public_epg
    );
    assert_eq!(feed(2).await.unwrap().status(), StatusCode::NOT_FOUND);
    let published = feed(1).await.unwrap();
    assert_eq!(published.status(), StatusCode::OK);

    config.playlist.public_epg = false;
    let response = save(&admin, json!(config)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let result: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(result["requires_restart"], false);
    let cached = fixture
        .app
        .clone()
        .oneshot(
            Request::get("/public/1/epg.xml")
                .header(header::IF_NONE_MATCH, &published.headers()[header::ETAG])
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cached.status(), StatusCode::NOT_FOUND);

    config.playlist.database = false;
    config.playlist.public_epg = true;
    assert_eq!(
        save(&admin, json!(config)).await.unwrap().status(),
        StatusCode::OK
    );
    assert!(
        !get_config(&fixture.state.pool, 1)
            .await
            .unwrap()
            .playlist
            .public_epg
    );
}
