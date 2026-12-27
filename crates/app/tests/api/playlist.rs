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
    assert_eq!(active["program"][0]["source"], "current.mp4");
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

    assert_eq!(stored["program"][0]["source"], "edited.mp4");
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
