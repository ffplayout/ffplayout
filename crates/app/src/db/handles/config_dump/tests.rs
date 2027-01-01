use std::collections::BTreeSet;

use crate::db::handles::{create_channel_records, db_migrate, select_global};
use crate::db::storage;

use super::*;

async fn pool() -> Pool {
    let pool = storage::PoolOptions::new()
        .max_connections(1)
        .connect(":memory:")
        .await
        .unwrap();

    db_migrate(&pool).await.unwrap();

    pool
}

#[tokio::test]
async fn full_settings_roundtrip() {
    let source = pool().await;
    let target = pool().await;
    let original = export(&source).await.unwrap();

    restore(&target, original.clone()).await.unwrap();
    assert_eq!(export(&target).await.unwrap(), original);
}

#[tokio::test]
async fn restores_exports_from_before_recording_audio_selection() {
    let source = populated().await;
    let target = pool().await;
    let expected = export(&source).await.unwrap();
    let mut legacy = expected.clone();
    legacy.version = SQLITE_DUMP_VERSION;
    legacy.schema_version = 9;

    for recording in legacy.tables.get_mut("config_recording").unwrap() {
        assert_eq!(recording.remove("surround_audio"), Some(Value::from(0)));
    }

    restore(&target, legacy).await.unwrap();

    assert_eq!(export(&target).await.unwrap(), expected);
}

#[tokio::test]
async fn restores_settings_from_before_stream_copy() {
    let source = pool().await;
    let target = pool().await;
    let expected = export(&source).await.unwrap();
    let mut legacy = expected.clone();
    legacy.version = SQLITE_DUMP_VERSION;
    legacy.schema_version = 10;
    for processing in legacy.tables.get_mut("config_processing").unwrap() {
        assert_eq!(processing.remove("stream_copy"), Some(Value::from(0)));
        assert_eq!(
            processing.remove("stream_copy_audio_track"),
            Some(Value::from(1))
        );
    }

    for table in tables::MEDIA_CATALOG_TABLES {
        assert!(legacy.tables.remove(table).unwrap().is_empty());
    }

    restore(&target, legacy).await.unwrap();

    assert_eq!(export(&target).await.unwrap(), expected);
}

#[tokio::test]
async fn rejects_current_dumps_missing_stream_copy_settings() {
    let source = pool().await;
    let target = pool().await;
    let mut dump = export(&source).await.unwrap();
    dump.tables.get_mut("config_processing").unwrap()[0].remove("stream_copy");

    let error = restore(&target, dump).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Invalid fields in settings table config_processing"),
        "{error}"
    );
}

#[tokio::test]
async fn deleted_template_targets_stay_missing_after_recreation_and_restore() {
    let source = pool().await;
    let restored = pool().await;

    storage::raw_sql(
        r#"INSERT INTO media_series (channel_id, name, name_key) VALUES (1, 'Old', 'old');
           INSERT INTO media_categories (channel_id, name, ui_color)
               VALUES (1, 'Keep', '#123456'), (1, 'Old', '#123456');
           INSERT INTO schedule_templates (channel_id, name, revision, slots)
               VALUES (1, 'Weekly', 'r1', '[
                   {"weekday":1,"title":"Show","minutes":30,"selector":{"kind":"series","id":1}},
                   {"weekday":2,"title":"News","minutes":15,"selector":{"kind":"category","id":2}}
               ]');
           DELETE FROM media_series WHERE id = 1;
           DELETE FROM media_categories WHERE id = 2;"#,
    )
    .execute(&source)
    .await
    .unwrap();

    let dump = export(&source).await.unwrap();

    restore(&restored, dump).await.unwrap();

    for database in [&source, &restored] {
        let series: i64 = storage::query_scalar(
            "INSERT INTO media_series (channel_id, name, name_key) VALUES (1, 'New', 'new') RETURNING id",
        )
        .fetch_one(database)
        .await
        .unwrap();
        let category: i64 = storage::query_scalar(
            "INSERT INTO media_categories (channel_id, name, ui_color) VALUES (1, 'New', '#123456') RETURNING id",
        )
        .fetch_one(database)
        .await
        .unwrap();

        assert!(series > 1);
        assert!(category > 2);
    }
}

#[tokio::test]
async fn restores_media_catalog_with_metadata_and_custom_attributes() {
    let source = pool().await;
    storage::raw_sql(
        r#"INSERT INTO media_sources (id, channel_id, path, name)
            VALUES (17, 1, 'programs', 'Programs');
           INSERT INTO media_categories (id, channel_id, name, ui_color)
            VALUES (70, 1, 'Interview', '#718096');
           INSERT INTO media_files (id, source_id, filename, name, duration_ms, width, height, size_bytes, file_hash, metadata, description, created_at, category_id, episode)
            VALUES (24, 17, 'episode.mp4', 'Episode 1', 42500, 1280, 720, 950272, 'sample-hash',
                    '{"codec":"h264"}', 'Interview', 1767225600000, 70, 1);
           INSERT INTO media_files (id, source_id, filename, name, file_hash)
            VALUES (25, 17, 'second.mp4', 'Episode 2', 'second-hash');
           INSERT INTO media_attributes (id, key, name, input_type, options)
            VALUES (31, 'tags', 'Tags', 'multiselect', '{"choices":[{"value":"interview","label":"Interview"}]}'),
                   (32, 'review_date', 'Review date', 'date', '{}');
           INSERT INTO media_file_attributes (file_id, attribute_id, value)
            VALUES (24, 31, '["interview"]'), (25, 31, '[]'), (24, 32, '"2026-12-28"');
           INSERT INTO playlists (id, channel_id, date, revision, created_at, updated_at)
            VALUES (17, 1, '2026-12-28', 'revision', 1767225600000, 1767225600000);
           INSERT INTO playlist_items (playlist_id, id, position, media_file_id, clip)
            VALUES (17, '8d8150ad-0380-41bd-b261-374641014f58', 0, 24,
                    '{"source":"programs/episode.mp4","in":0,"out":42.5,"duration":42.5}');
           INSERT INTO playout_airings (id, channel_id, broadcast_date, item_id, media_file_id, started_at)
            VALUES ('history', 1, '2026-12-28', '8d8150ad-0380-41bd-b261-374641014f58', 24, 1767225600000);"#,
    )
    .execute(&source)
    .await
    .unwrap();

    let dump = export(&source).await.unwrap();
    let file = &dump.tables["media_files"][0];
    assert_eq!(file["duration_ms"], 42500);
    assert_eq!(file["category_id"], 70);
    assert_eq!(file["episode"], 1);
    assert_eq!(file["width"], 1280);
    assert_eq!(file["height"], 720);
    assert_eq!(file["created_at"], 1767225600000_i64);
    assert_eq!(dump.tables["playlist_items"][0]["media_file_id"], 24);

    let mut invalid = dump.clone();
    invalid.tables.get_mut("media_files").unwrap()[0]
        .insert("filename".into(), Value::from("../episode.mp4"));
    let bad_target = pool().await;
    assert!(
        restore(&bad_target, invalid)
            .await
            .unwrap_err()
            .to_string()
            .contains("Invalid media filename")
    );

    let target = pool().await;
    restore(&target, dump.clone()).await.unwrap();
    assert_eq!(export(&target).await.unwrap(), dump);

    let mut incomplete = dump.clone();
    incomplete.tables.remove("playout_airings");
    assert!(restore(&bad_target, incomplete).await.is_err());
    let mut incomplete = dump.clone();
    incomplete.tables.get_mut("config_playlist").unwrap()[0].remove("database");
    assert!(restore(&bad_target, incomplete).await.is_err());

    let mut before_epg = dump.clone();
    before_epg.tables.get_mut("config_playlist").unwrap()[0].remove("public_epg");
    let private = pool().await;
    restore(&private, before_epg).await.unwrap();
    assert_eq!(
        export(&private).await.unwrap().tables["config_playlist"][0]["public_epg"],
        0
    );

    let mut previous = dump.clone();
    previous.tables.remove("media_archive");
    let previous_target = pool().await;
    assert!(restore(&previous_target, previous.clone()).await.is_err());

    previous.schema_version = 1;
    let item = &mut previous.tables.get_mut("playlist_items").unwrap()[0];
    item.remove("media_archive_id");
    item.remove("audio_archive_id");
    previous.tables.get_mut("playout_airings").unwrap()[0].remove("media_archive_id");

    for row in previous.tables.get_mut("media_files").unwrap() {
        row.remove("created_at");
    }

    let digest = "0123456789abcdef0123456789abcdef";
    previous.tables.get_mut("media_files").unwrap()[0].insert(
        "file_hash".into(),
        Value::from(format!("xxh3-128-sampled-v1:{digest}")),
    );
    restore(&previous_target, previous).await.unwrap();
    let migrated = export(&previous_target).await.unwrap();
    assert_eq!(
        migrated.tables["playlist_items"],
        dump.tables["playlist_items"]
    );
    assert_eq!(
        migrated.tables["playout_airings"],
        dump.tables["playout_airings"]
    );
    assert!(migrated.tables["media_files"][0]["created_at"].is_null());
    assert_eq!(migrated.tables["media_files"][0]["file_hash"], digest);

    let missing_hash = storage::query(
        "INSERT INTO media_files (source_id, filename, name) VALUES (17, 'second.mp4', 'Episode 2')",
    )
    .execute(&target)
    .await;
    assert!(missing_hash.is_err());

    let empty_hash = storage::query("UPDATE media_files SET file_hash = ' ' WHERE id = 24")
        .execute(&target)
        .await;
    assert!(empty_hash.is_err());

    let duplicate = storage::query(
        "INSERT INTO media_file_attributes (file_id, attribute_id, value) VALUES (24, 31, '[]')",
    )
    .execute(&target)
    .await;
    assert!(duplicate.is_err());

    storage::query("DELETE FROM playlists WHERE id = 17")
        .execute(&target)
        .await
        .unwrap();
    storage::query("DELETE FROM media_sources WHERE id = 17")
        .execute(&target)
        .await
        .unwrap();
    let after = export(&target).await.unwrap();
    for table in ["media_sources", "media_files", "media_file_attributes"] {
        assert!(after.tables[table].is_empty());
    }
    assert_eq!(
        after.tables["media_attributes"],
        dump.tables["media_attributes"]
    );
}

#[tokio::test]
async fn restores_reusable_typed_entries_and_keeps_them_after_file_deletion() {
    let source = pool().await;
    storage::raw_sql(
        r#"INSERT INTO media_attribute_types (id, key, name, fields)
            VALUES (1, 'speaker', 'Speaker',
                    '[{"key":"first_name","name":"First name","input_type":"text"},
                      {"key":"last_name","name":"Last name","input_type":"text"}]');
           INSERT INTO media_attribute_entries (id, type_id, position, values_json)
            VALUES (1, 1, 2, '{"first_name":"Ada","last_name":"Example"}'),
                   (2, 1, 1, '{"first_name":"Sam","last_name":"Example"}');
           INSERT INTO media_sources (id, channel_id, path, name)
            VALUES (1, 1, 'media', 'Programs');
           INSERT INTO media_files (id, source_id, filename, name, file_hash)
            VALUES (1, 1, 'first.mp4', 'First', 'first-hash'),
                   (2, 1, 'second.mp4', 'Second', 'second-hash');
           INSERT INTO media_file_attribute_entries (file_id, entry_id)
            VALUES (1, 1), (2, 1);"#,
    )
    .execute(&source)
    .await
    .unwrap();

    let dump = export(&source).await.unwrap();
    let target = pool().await;
    restore(&target, dump.clone()).await.unwrap();
    assert_eq!(export(&target).await.unwrap(), dump);

    let entry_order: Vec<i64> = storage::query_scalar(
        "SELECT id FROM media_attribute_entries WHERE type_id = 1 ORDER BY position, id",
    )
    .fetch_all(&target)
    .await
    .unwrap();
    assert_eq!(entry_order, vec![2, 1]);

    storage::query("UPDATE media_attribute_entries SET values_json = ?1 WHERE id = 1")
        .bind(r#"{"first_name":"Ada","last_name":"Updated"}"#)
        .execute(&target)
        .await
        .unwrap();
    let names: Vec<String> = storage::query_scalar(
        "SELECT json_extract(entry.values_json, '$.last_name')
         FROM media_file_attribute_entries AS link
         JOIN media_attribute_entries AS entry ON entry.id = link.entry_id
         ORDER BY link.file_id",
    )
    .fetch_all(&target)
    .await
    .unwrap();
    assert_eq!(names, ["Updated", "Updated"]);

    storage::query("DELETE FROM media_sources WHERE id = 1")
        .execute(&target)
        .await
        .unwrap();
    let after = export(&target).await.unwrap();
    assert!(after.tables["media_file_attribute_entries"].is_empty());
    assert_eq!(after.tables["media_attribute_entries"].len(), 2);
}

#[tokio::test]
async fn restores_channel_filename_extraction_rules() {
    let source = pool().await;
    let rules = serde_json::json!([{
        "pattern": r"^(?P<series>[^#]+)#(?P<name>[^#]+)#(?P<speakers>[^#]+)$",
        "captures": {
            "series": { "attribute": "series" },
            "name": { "file_field": "name" },
            "speakers": { "entry_type": "speaker", "separator": "," }
        }
    }])
    .to_string();
    storage::query("INSERT INTO config_media (channel_id, filename_rules) VALUES (1, ?1)")
        .bind(&rules)
        .execute(&source)
        .await
        .unwrap();

    crate::db::handles::media_catalog::save_excluded_folders(
        &source,
        1,
        vec!["Archive/Raw".into()],
    )
    .await
    .unwrap();
    let dump = export(&source).await.unwrap();
    let target = pool().await;
    restore(&target, dump.clone()).await.unwrap();
    let actual: String =
        storage::query_scalar("SELECT filename_rules FROM config_media WHERE channel_id = 1")
            .fetch_one(&target)
            .await
            .unwrap();
    let folders = crate::db::handles::media_catalog::excluded_folders(&target, 1)
        .await
        .unwrap();

    assert_eq!(actual, rules);
    assert_eq!(folders, ["Archive/Raw"]);

    let mut previous = dump;
    previous.tables.remove("media_archive");
    previous.tables.get_mut("config_media").unwrap()[0].remove("excluded_folders");
    let previous_target = pool().await;

    restore(&previous_target, previous).await.unwrap();
    assert!(
        crate::db::handles::media_catalog::excluded_folders(&previous_target, 1)
            .await
            .unwrap()
            .is_empty()
    );

    assert!(
        storage::query("UPDATE config_media SET filename_rules = '{}' WHERE channel_id = 1")
            .execute(&target)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn rejects_turso_dumps_missing_the_media_catalog() {
    let source = pool().await;
    let mut previous = export(&source).await.unwrap();
    for table in tables::MEDIA_CATALOG_TABLES {
        previous.tables.remove(table);
    }

    let target = pool().await;
    let error = restore(&target, previous).await.unwrap_err();
    assert!(
        error.to_string().contains("missing or unknown tables"),
        "{error}"
    );
}

async fn populated() -> Pool {
    let pool = pool().await;

    storage::raw_sql(
        "UPDATE config_global SET smtp_server='smtp.private.test', smtp_password='private-password', notification_token='private-token', setup_completed=1;
         UPDATE channels SET name='Original channel', timezone='Europe/Berlin', active=1;
         UPDATE config_processing SET logo='missing-but-configured.png', add_logo=1, graphics_cache_mib=512;
         UPDATE config_recording SET enabled=1, source_output_id=(SELECT id FROM config_output WHERE name='hls' LIMIT 1), path='/recordings/custom';
         UPDATE config_output SET encoding_source_id=(SELECT id FROM config_output WHERE name='hls' LIMIT 1), share_encoding=1 WHERE name='stream';
         UPDATE config_source SET demuxer_options='{\"probesize\":\"1000000\"}';
         UPDATE config_text_presets SET text='Custom preset', font_size=48 WHERE id=(SELECT MIN(id) FROM config_text_presets);
         UPDATE config_live_input SET name='Custom RTMP', idle_timeout_ms=4321, auto_takeover=0;
         INSERT INTO config_live_input(id,config_id,name,backend,identifier,takeover_mode) VALUES(144,1,'Custom SRT','srt','srt://0.0.0.0:9999','connection');
         INSERT INTO auth_user(id,mail,username,password,role_id,two_factor) VALUES(67,'admin@test.invalid','restored-admin','stored-password-hash',1,1);
         INSERT INTO auth_user_channels(id,user_id,channel_id) VALUES(81,67,1);
         INSERT INTO config_graphics_state(channel_id,revision) VALUES(1,12);
         INSERT INTO config_graphics(channel_id,layer_id,name,settings,running,visible) VALUES(1,42,'Lower third','{\"source\":\"lower-third.png\"}',1,0);
         INSERT INTO config_graphics_schedule(channel_id,layer_id,position,appointment) VALUES(1,42,0,'{\"enabled\":true,\"date\":\"2026-11-28\",\"start_time\":\"10:00\",\"duration_seconds\":30}');
         INSERT INTO config_output_audio(id,output_id,position,title) SELECT 92,id,0,'Custom audio' FROM config_output WHERE name='hls' LIMIT 1;
         INSERT INTO auth_refresh_tokens(jti,family_id,user_id,expires_at,created_at) VALUES('omitted-session','omitted-family',67,9999999999,1);"
    ).execute(&pool).await.unwrap();

    pool
}

#[tokio::test]
async fn restores_every_persistent_table_with_sparse_ids_and_relationships() {
    let source = populated().await;

    create_channel_records(
        &source,
        crate::db::models::Channel {
            name: "Another channel".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Keep gaps and non-default IDs in every relationship, including encoder links
    // that are not represented by a database foreign key.
    let mut transaction = source.begin().await.unwrap();

    storage::raw_sql(
        "PRAGMA defer_foreign_keys = ON;
         UPDATE channels SET id=id+1000;
         UPDATE config_graphics SET channel_id=channel_id+1000;
         UPDATE config_graphics_state SET channel_id=channel_id+1000;
         UPDATE config_graphics_schedule SET channel_id=channel_id+1000;
         UPDATE config SET id=id+1000;
         UPDATE auth_user SET id=id+1000;
         UPDATE config_text_presets SET id=id+1000;
         UPDATE config_output SET id=id+1000;
         UPDATE config_output SET encoding_source_id=encoding_source_id+1000
            WHERE encoding_source_id IS NOT NULL;",
    )
    .execute(&mut *transaction)
    .await
    .unwrap();
    transaction.commit().await.unwrap();

    let target = pool().await;
    let target_secret: String = storage::query_scalar("SELECT secret FROM config_global")
        .fetch_one(&target)
        .await
        .unwrap();
    let dump = export(&source).await.unwrap();

    let serialized = serde_json::to_vec(&dump).unwrap();
    let mut imported: ConfigDump = serde_json::from_slice(&serialized).unwrap();

    assert!(!dump.tables["auth_user"][0].contains_key("access_version"));

    imported.version = SQLITE_DUMP_VERSION;
    imported.schema_version = 11;
    let user = &mut imported.tables.get_mut("auth_user").unwrap()[0];

    user.insert("access_version".into(), Value::from(0));

    restore(&target, imported).await.unwrap();

    assert_eq!(export(&target).await.unwrap(), dump);
    assert_ne!(
        storage::query_scalar::<i64>("SELECT access_version FROM auth_user")
            .fetch_one(&target)
            .await
            .unwrap(),
        0
    );
    assert!(select_global(&target).await.unwrap().setup_completed);
    assert_eq!(
        storage::query_scalar::<String>("SELECT secret FROM config_global")
            .fetch_one(&target)
            .await
            .unwrap(),
        target_secret
    );
    assert_eq!(
        storage::query_scalar::<i64>("SELECT COUNT(*) FROM auth_refresh_tokens")
            .fetch_one(&target)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        storage::query_scalar::<String>("SELECT password FROM auth_user")
            .fetch_one(&target)
            .await
            .unwrap(),
        "stored-password-hash"
    );
}

#[tokio::test]
async fn rejects_invalid_dumps_and_rolls_back_all_tables() {
    let source = populated().await;
    let valid = export(&source).await.unwrap();

    for kind in 0..14 {
        let target = pool().await;
        let before = export(&target).await.unwrap();
        let mut dump = valid.clone();

        match kind {
            0 => dump.version += 1,
            1 => {
                dump.tables.remove("config_recording");
            }
            2 => {
                dump.tables.get_mut("config_output").unwrap()[0]
                    .insert("encoding_source_id".into(), Value::from(999999));
            }
            3 => {
                dump.tables.get_mut("config_graphics").unwrap()[0]
                    .insert("settings".into(), Value::from("invalid JSON"));
            }
            4 => {
                dump.tables.get_mut("config_global").unwrap()[0]
                    .insert("secret".into(), Value::from("must-not-import"));
            }
            5 => {
                dump.tables.get_mut("config_audio").unwrap().clear();
            }
            6 => {
                dump.tables.get_mut("channels").unwrap()[0]
                    .insert("id".into(), Value::from("invalid id"));
            }
            7 => {
                dump.tables.get_mut("auth_user").unwrap()[0]
                    .insert("role_id".into(), Value::from(999));
            }
            8 => {
                let duplicate = dump.tables["channels"][0].clone();

                dump.tables.get_mut("channels").unwrap().push(duplicate);
            }
            9 => {
                dump.tables.get_mut("config_general").unwrap()[0]
                    .insert("unknown\";DELETE FROM channels;--".into(), Value::from(1));
            }
            10 => {
                dump.tables.get_mut("config_recording").unwrap()[0]
                    .insert("config_id".into(), Value::Null);
            }
            11 => {
                dump.tables.get_mut("auth_user").unwrap()[0].insert("id".into(), Value::from(-1));
            }
            12 => {
                dump.tables.get_mut("auth_user_channels").unwrap()[0]
                    .insert("user_id".into(), Value::from(999999));
            }
            _ => {
                let id = Value::from(i64::from(i32::MAX) + 1);

                dump.tables.get_mut("auth_user").unwrap()[0].insert("id".into(), id.clone());
                dump.tables.get_mut("auth_user_channels").unwrap()[0].insert("user_id".into(), id);
            }
        }

        assert!(
            restore(&target, dump).await.is_err(),
            "accepted invalid case {kind}"
        );
        assert_eq!(
            export(&target).await.unwrap(),
            before,
            "partial writes in case {kind}"
        );
    }
}

#[tokio::test]
async fn refuses_existing_installations_even_without_users() {
    let source = populated().await;
    let dump = export(&source).await.unwrap();
    let target = pool().await;

    storage::query("UPDATE config_audio SET volume=0.4")
        .execute(&target)
        .await
        .unwrap();

    let before = export(&target).await.unwrap();

    assert!(
        restore(&target, dump)
            .await
            .unwrap_err()
            .to_string()
            .contains("fresh")
    );
    assert_eq!(export(&target).await.unwrap(), before);
}

#[tokio::test]
async fn table_allowlist_covers_schema_except_sessions_and_migration_state() {
    let pool = pool().await;
    let tables: Vec<String> = storage::query_scalar(
        "SELECT name FROM sqlite_master WHERE type='table'
         AND name NOT GLOB 'sqlite_*' AND name NOT GLOB '__turso_internal_seq_*' ORDER BY name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let actual: BTreeSet<_> = tables
        .iter()
        .filter(|table| !matches!(table.as_str(), "_ff_migrations" | "auth_refresh_tokens"))
        .map(String::as_str)
        .collect();

    assert_eq!(actual, tables::TABLES.iter().copied().collect());
}

#[tokio::test]
async fn concurrent_imports_cannot_replace_an_already_restored_installation() {
    let source = populated().await;
    let target = pool().await;
    let dump = export(&source).await.unwrap();
    let (first, second) = tokio::join!(restore(&target, dump.clone()), restore(&target, dump));

    assert_ne!(
        first.is_ok(),
        second.is_ok(),
        "exactly one import must commit"
    );
    assert_eq!(
        storage::query_scalar::<String>("SELECT username FROM auth_user")
            .fetch_one(&target)
            .await
            .unwrap(),
        "restored-admin"
    );
}

#[tokio::test]
async fn rejects_invalid_structured_settings_and_encoding_cycles() {
    let source = populated().await;
    let valid = export(&source).await.unwrap();

    for (table, column, text) in [
        ("config", "program_format", "invalid JSON"),
        (
            "config",
            "program_format",
            r#"{"width":"invalid","height":1080,"fps":25}"#,
        ),
        ("config_source", "demuxer_options", r#"{"probesize":42}"#),
        ("config_live_input", "options", "[]"),
        ("config_recording", "audio_options", "null"),
        ("config_output", "muxer_options", "invalid JSON"),
        ("config_output_audio", "encoder_options", "[]"),
        ("config_graphics", "settings", "[]"),
        ("config_output_audio", "channel_map", "null"),
        ("config_output_audio", "channel_map", r#"{"FL":2}"#),
    ] {
        let target = pool().await;
        let before = export(&target).await.unwrap();
        let mut dump = valid.clone();

        dump.tables.get_mut(table).unwrap()[0].insert(column.into(), Value::from(text));
        assert!(
            restore(&target, dump)
                .await
                .unwrap_err()
                .to_string()
                .contains(&format!("{table}.{column}"))
        );
        assert_eq!(export(&target).await.unwrap(), before);
    }

    for indirect in [false, true] {
        let target = pool().await;
        let before = export(&target).await.unwrap();
        let mut dump = valid.clone();
        let outputs = dump.tables.get_mut("config_output").unwrap();
        let first = outputs[0]["id"].clone();
        let second = outputs[1]["id"].clone();

        outputs[0].insert("share_encoding".into(), Value::from(1));
        outputs[0].insert(
            "encoding_source_id".into(),
            if indirect { second } else { first.clone() },
        );

        if indirect {
            outputs[1].insert("share_encoding".into(), Value::from(1));
            outputs[1].insert("encoding_source_id".into(), first);
        }

        assert!(
            restore(&target, dump)
                .await
                .unwrap_err()
                .to_string()
                .contains("cycle")
        );
        assert_eq!(export(&target).await.unwrap(), before);
    }
}

#[tokio::test]
async fn rejects_settings_with_duplicate_ndi_source_names() {
    let source = populated().await;
    let target = pool().await;
    let mut dump = export(&source).await.unwrap();
    let outputs = dump.tables.get_mut("config_output").unwrap();

    for (row, name) in outputs.iter_mut().zip(["Studio", " studio "]) {
        row.insert("active".into(), Value::from(1));
        row.insert("name".into(), Value::from("device"));
        row.insert("device_backend".into(), Value::from("ndi"));
        row.insert("device_identifier".into(), Value::from(name));
    }

    let error = restore(&target, dump).await.unwrap_err();

    assert!(error.to_string().contains("Duplicate NDI source name"));
}

#[tokio::test]
async fn restores_settings_exported_before_ingest_forwarding_and_graphics_schedules() {
    let source = populated().await;
    let target = pool().await;
    let mut expected = export(&source).await.unwrap();

    expected
        .tables
        .get_mut("config_graphics_schedule")
        .unwrap()
        .clear();

    let mut old_dump = expected.clone();
    old_dump.version = SQLITE_DUMP_VERSION;
    old_dump.schema_version = 8;

    old_dump.tables.remove("config_graphics_schedule");

    for output in old_dump.tables.get_mut("config_output").unwrap() {
        output.remove("forward_listener_id");
        output.remove("forward_mode");
    }

    restore(&target, old_dump).await.unwrap();

    assert_eq!(export(&target).await.unwrap().tables, expected.tables);
}

#[tokio::test]
async fn import_compatibility_is_independent_of_migration_numbering() {
    let source = populated().await;
    let target = pool().await;
    let mut dump = export(&source).await.unwrap();

    // An older installation exported the same settings under migration revision 8.
    dump.schema_version = 8;
    dump.ffplayout_version = "3.0.0".into();

    restore(&target, dump.clone()).await.unwrap();

    let restored = export(&target).await.unwrap();

    assert_eq!(restored.schema_version, 1);
    assert_eq!(restored.tables, dump.tables);

    // Neither an incompatible format nor incompatible fields may bypass validation.
    let fresh = pool().await;
    let before = export(&fresh).await.unwrap();

    dump.version += 1;
    assert!(restore(&fresh, dump.clone()).await.is_err());
    dump.version -= 1;
    dump.tables.get_mut("config").unwrap()[0].remove("program_format");
    assert!(restore(&fresh, dump).await.is_err());
    assert_eq!(export(&fresh).await.unwrap(), before);
    assert!(
        restore(&target, before)
            .await
            .unwrap_err()
            .to_string()
            .contains("fresh")
    );
}

#[tokio::test]
async fn exports_application_version_and_accepts_dumps_without_it() {
    let source = pool().await;
    let target = pool().await;
    let dump = export(&source).await.unwrap();

    assert_eq!(dump.ffplayout_version, env!("CARGO_PKG_VERSION"));

    let mut json = serde_json::to_value(&dump).unwrap();

    json.as_object_mut().unwrap().remove("ffplayout_version");

    let older_dump: ConfigDump = serde_json::from_value(json).unwrap();

    assert!(older_dump.ffplayout_version.is_empty());
    restore(&target, older_dump).await.unwrap();
    assert_eq!(export(&target).await.unwrap().tables, dump.tables);
}

#[tokio::test]
async fn validates_program_dimensions_and_frame_rate_before_import() {
    use crate::utils::config::{PlayoutConfig, ProgramFormat};

    let source = populated().await;
    let valid = export(&source).await.unwrap();

    for (width, height, fps) in [
        (0, 1080, 25.0),
        (1920, 0, 25.0),
        (1920, 1080, 0.0),
        (1920, 1080, -25.0),
        (1920, 1080, 0.5),
        (1920, 1080, f64::from(i32::MAX) + 1.0),
    ] {
        let program = ProgramFormat { width, height, fps };
        let target = pool().await;
        let before = export(&target).await.unwrap();
        let mut dump = valid.clone();
        let config = PlayoutConfig {
            program: Some(program.clone()),
            ..Default::default()
        };

        dump.tables.get_mut("config").unwrap()[0].insert(
            "program_format".into(),
            Value::from(serde_json::to_string(&program).unwrap()),
        );
        assert_eq!(
            config.validate_outputs().unwrap_err(),
            "invalid program format"
        );
        assert!(
            restore(&target, dump)
                .await
                .unwrap_err()
                .to_string()
                .contains("config.program_format")
        );
        assert_eq!(export(&target).await.unwrap(), before);
    }

    for (width, height, fps) in [
        (1, 1, 1.0),
        (1920, 1080, 29.97),
        (1920, 1080, f64::from(i32::MAX)),
    ] {
        let program = ProgramFormat { width, height, fps };
        let target = pool().await;
        let mut dump = valid.clone();

        dump.tables.get_mut("config").unwrap()[0].insert(
            "program_format".into(),
            Value::from(serde_json::to_string(&program).unwrap()),
        );
        restore(&target, dump.clone()).await.unwrap();
        assert_eq!(export(&target).await.unwrap(), dump);
    }

    // Non-finite values cannot appear in JSON, but runtime validation still rejects them.
    for fps in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let program = ProgramFormat {
            width: 1920,
            height: 1080,
            fps,
        };

        assert!(program.validate().is_err());
    }
}
