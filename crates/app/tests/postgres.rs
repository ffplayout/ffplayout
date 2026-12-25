use std::time::Duration;

use ffplayout::{
    db::{
        handles::{self, config_dump},
        models::{Channel, GraphicLayer, User},
        pool_options,
    },
    utils::config::PlayoutConfig,
};
use serde_json::json;
use sqlx::{AnyPool, types::Json};

#[tokio::test]
#[ignore = "requires FFPLAYOUT_TEST_POSTGRES_URL for an empty disposable PostgreSQL database"]
async fn postgres_starts_imports_and_serves_channel_settings() {
    let url = std::env::var("FFPLAYOUT_TEST_POSTGRES_URL").unwrap();
    assert!(url.starts_with("postgres://") || url.starts_with("postgresql://"));

    let sqlite = pool_options()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let postgres = pool_options().connect(&url).await.unwrap();

    assert!(handles::db_migrate(&sqlite).await.unwrap());
    assert!(handles::db_migrate(&postgres).await.unwrap());
    assert!(!handles::db_migrate(&postgres).await.unwrap());

    let user = User {
        mail: Some("operator@example.test".into()),
        username: "operator".into(),
        password: "example test password".into(),
        role_id: Some(1),
        channel_ids: Some(vec![1]),
        ..Default::default()
    };

    handles::insert_user(&sqlite, user).await.unwrap();
    let exported = config_dump::export(&sqlite).await.unwrap();

    check_import_rollback(&postgres, &exported).await;

    config_dump::restore(&postgres, exported.clone())
        .await
        .unwrap();
    assert_eq!(config_dump::export(&postgres).await.unwrap(), exported);

    let operator = handles::select_login(&postgres, "operator").await.unwrap();
    assert_eq!(operator.channel_ids, Some(vec![1]));

    handles::insert_refresh_token(&postgres, "initial", "session", operator.id, 100, 1)
        .await
        .unwrap();
    let (first, second) = tokio::join!(
        handles::rotate_refresh_token(&postgres, "initial", "first", operator.id, 100, 2),
        handles::rotate_refresh_token(&postgres, "initial", "second", operator.id, 100, 2),
    );
    let outcomes = [first.unwrap(), second.unwrap()];

    assert!(outcomes.contains(&handles::RefreshRotation::Rotated));
    assert!(outcomes.contains(&handles::RefreshRotation::Reused));

    check_logout_during_rotation(&postgres, operator.id).await;

    let root = tempfile::tempdir().unwrap();
    let path = root.path().to_str().unwrap();
    sqlx::query("UPDATE config_global SET logs = $1 WHERE id = 1")
        .bind(path)
        .execute(&postgres)
        .await
        .unwrap();

    let channel = handles::create_channel_records(
        &postgres,
        Channel {
            name: "PostgreSQL channel".into(),
            storage: path.into(),
            playlists: path.into(),
            public: path.into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(channel.id > 1);

    let mut config = PlayoutConfig::new(&postgres, channel.id, None)
        .await
        .unwrap();
    config.processing.add_logo = true;

    handles::update_configuration(&postgres, config.general.id, config)
        .await
        .unwrap();
    assert!(
        handles::select_configuration(&postgres, channel.id)
            .await
            .unwrap()
            .processing_add_logo
    );

    let layer = GraphicLayer {
        layer_id: 1,
        name: "Logo".into(),
        settings: Json(json!({"source": "logo.png"})),
        running: true,
        visible: true,
    };
    let revision = handles::store_graphic_layers(&postgres, channel.id, 0, &[layer])
        .await
        .unwrap();
    let (actual, layers) = handles::select_graphic_layers(&postgres, channel.id)
        .await
        .unwrap();

    assert_eq!(actual, revision);
    assert_eq!(layers[0].name, "Logo");
    assert!(layers[0].visible);

    let target = pool_options()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();

    handles::db_migrate(&target).await.unwrap();
    let exported = config_dump::export(&postgres).await.unwrap();

    config_dump::restore(&target, exported.clone())
        .await
        .unwrap();
    assert_eq!(config_dump::export(&target).await.unwrap(), exported);

    let config_file = root.path().join("ffplayout.toml");
    let host = ffplayout::utils::host_config::HostConfig {
        database: ffplayout::utils::host_config::Database {
            backend: ffplayout::utils::host_config::DatabaseBackend::Postgres,
            url: Some(url),
            path: None,
        },
        ..Default::default()
    };

    std::fs::write(&config_file, toml::to_string(&host).unwrap()).unwrap();

    let listed = std::process::Command::new(env!("CARGO_BIN_EXE_ffplayout"))
        .current_dir(root.path())
        .env_remove("DB")
        .arg("--config")
        .arg(config_file)
        .arg("--list-channels")
        .output()
        .unwrap();

    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    assert!(String::from_utf8_lossy(&listed.stdout).contains("PostgreSQL channel"));
}

async fn check_import_rollback(postgres: &AnyPool, exported: &ffplayout::db::models::ConfigDump) {
    let last_preset_id = || {
        sqlx::query_scalar::<_, i64>("SELECT last_value FROM config_text_presets_id_seq")
            .fetch_one(postgres)
    };
    let before = last_preset_id().await.unwrap();
    let mut partial = exported.clone();
    let presets = partial.tables.get_mut("config_text_presets").unwrap();

    assert_eq!(presets.pop().unwrap()["id"], before);

    // Fail at commit, after the import has restarted the identity sequences.
    sqlx::raw_sql(
        "CREATE FUNCTION fail_import_commit() RETURNS trigger LANGUAGE plpgsql
         AS $$ BEGIN RAISE EXCEPTION 'test: reject commit'; END; $$;
         CREATE CONSTRAINT TRIGGER fail_import_commit AFTER INSERT ON config_text_presets
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fail_import_commit();",
    )
    .execute(postgres)
    .await
    .unwrap();

    let error = config_dump::restore(postgres, partial).await.unwrap_err();

    assert!(error.to_string().contains("test: reject commit"), "{error}");
    assert_eq!(last_preset_id().await.unwrap(), before);

    sqlx::raw_sql(
        "DROP TRIGGER fail_import_commit ON config_text_presets;
         DROP FUNCTION fail_import_commit();",
    )
    .execute(postgres)
    .await
    .unwrap();
}

async fn check_logout_during_rotation(postgres: &AnyPool, user_id: i32) {
    handles::insert_refresh_token(postgres, "logout-old", "logout-family", user_id, 100, 1)
        .await
        .unwrap();

    let mut rotation = postgres.begin().await.unwrap();

    sqlx::query("SELECT id FROM auth_user WHERE id = $1 FOR NO KEY UPDATE")
        .bind(user_id)
        .execute(&mut *rotation)
        .await
        .unwrap();
    sqlx::query("UPDATE auth_refresh_tokens SET revoked_at = 2 WHERE jti = 'logout-old'")
        .execute(&mut *rotation)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO auth_refresh_tokens
        (jti, family_id, user_id, expires_at, created_at)
        VALUES ('logout-next', 'logout-family', $1, 100, 2)",
    )
    .bind(user_id)
    .execute(&mut *rotation)
    .await
    .unwrap();

    let pool = postgres.clone();
    let logout = tokio::spawn(async move {
        handles::revoke_refresh_family(&pool, "logout-old", user_id, 3).await
    });

    // Make sure logout actually overlaps the uncommitted rotation.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM pg_stat_activity
                 WHERE datname = current_database() AND wait_event_type = 'Lock'
                 AND (query LIKE 'SELECT id FROM auth_user WHERE id = %'
                   OR query LIKE 'UPDATE auth_refresh_tokens SET revoked_at = %'))",
            )
            .fetch_one(postgres)
            .await
            .unwrap();

            if waiting {
                break;
            }

            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("logout to wait for the in-flight rotation");

    rotation.commit().await.unwrap();

    assert!(logout.await.unwrap().unwrap());
    assert_eq!(
        sqlx::query_scalar::<_, Option<i64>>(
            "SELECT revoked_at FROM auth_refresh_tokens WHERE jti = 'logout-next'",
        )
        .fetch_one(postgres)
        .await
        .unwrap(),
        Some(3),
    );
}
