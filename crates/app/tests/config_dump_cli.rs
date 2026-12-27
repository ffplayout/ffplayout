use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use ffplayout::db::storage::{self, OpenOptions, PoolOptions};
use ffplayout::db::{
    handles::{self, config_dump},
    models::ConfigDump,
};

fn run(directory: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ffplayout"))
        .current_dir(directory)
        .args(args)
        .output()
        .unwrap()
}

#[tokio::test]
async fn json_cli_export_import_preserves_settings_and_protects_existing_database() {
    let root = std::env::temp_dir().join(format!("ffplayout-json-cli-{}", uuid::Uuid::new_v4()));

    fs::create_dir(&root).unwrap();

    let source = root.join("source.db");
    let target = root.join("restored.db");
    let source_pool = PoolOptions::new()
        .max_connections(1)
        .connect_with(OpenOptions::new().filename(&source).create_if_missing(true))
        .await
        .unwrap();

    handles::db_migrate(&source_pool).await.unwrap();
    storage::query("UPDATE config_global SET smtp_password='private-cli-secret'")
        .execute(&source_pool)
        .await
        .unwrap();
    source_pool.close().await;

    let dumped = run(&root, &["--db", source.to_str().unwrap(), "--dump-config"]);

    assert!(dumped.status.success(), "{dumped:?}");
    assert!(!String::from_utf8_lossy(&dumped.stdout).contains("private-cli-secret"));

    let file = root.join("ffplayout.json");
    let expected: ConfigDump = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();

    assert_eq!(expected.version, 2);
    assert_eq!(expected.schema_version, 1);
    assert!(expected.tables["config_global"][0]["smtp_password"] == "private-cli-secret");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );

        fs::set_permissions(&file, fs::Permissions::from_mode(0o666)).unwrap();

        let repeated_dump = run(&root, &["--db", source.to_str().unwrap(), "--dump-config"]);

        assert!(repeated_dump.status.success(), "{repeated_dump:?}");
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    let imported = run(
        &root,
        &[
            "--db",
            target.to_str().unwrap(),
            "--import-config",
            file.to_str().unwrap(),
        ],
    );

    assert!(imported.status.success(), "{imported:?}");

    let pool = PoolOptions::new()
        .max_connections(1)
        .connect_with(OpenOptions::new().filename(&target))
        .await
        .unwrap();

    assert_eq!(config_dump::export(&pool).await.unwrap(), expected);
    pool.close().await;

    let repeated = run(
        &root,
        &[
            "--db",
            target.to_str().unwrap(),
            "--import-config",
            file.to_str().unwrap(),
        ],
    );

    assert!(!repeated.status.success());
    assert!(String::from_utf8_lossy(&repeated.stderr).contains("fresh"));

    let selected = run(
        &root,
        &[
            "--db",
            source.to_str().unwrap(),
            "--dump-config",
            "--channel",
            "1",
        ],
    );

    assert!(!selected.status.success());
    assert!(String::from_utf8_lossy(&selected.stderr).contains("cannot be used with"));
    assert!(!root.join("ffplayout_1.json").exists());
    fs::write(root.join("old.toml"), "[general]\nstop_threshold=11\n").unwrap();

    let invalid = run(
        &root,
        &[
            "--db",
            root.join("invalid.db").to_str().unwrap(),
            "--import-config",
            root.join("old.toml").to_str().unwrap(),
        ],
    );

    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("Invalid JSON settings dump"));
    assert!(!String::from_utf8_lossy(&invalid.stderr).contains("panicked"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn drop_database_conflicts_with_other_operations() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("test.db");

    for operation in [
        &["--init"][..],
        &["--listen", "127.0.0.1:0"],
        &["--list-channels"],
        &["--channel", "1"],
        &["--generate", "2026-12-27"],
    ] {
        let mut args = vec!["--db", db.to_str().unwrap(), "--drop-db"];
        args.extend_from_slice(operation);
        let result = run(directory.path(), &args);
        assert_eq!(result.status.code(), Some(2), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("cannot be used with"));
        assert!(!db.exists());
    }
}

#[tokio::test]
async fn rejected_sqlite_database_and_its_directory_stay_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("legacy.db");
    let pool = PoolOptions::new()
        .connect_with(OpenOptions::new().filename(&path).create_if_missing(true))
        .await
        .unwrap();
    storage::raw_sql(
        "CREATE TABLE config_global (secret TEXT);
         INSERT INTO config_global VALUES ('fixture');
         CREATE TABLE _sqlx_migrations (version INTEGER PRIMARY KEY);",
    )
    .execute(&pool)
    .await
    .unwrap();
    storage::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .fetch_all(&pool)
        .await
        .unwrap();
    pool.close().await;
    drop(pool);

    // Checkpoint first, then set the SQLite file-format version bytes for rollback journaling.
    for suffix in ["legacy.db-wal", "legacy.db-shm", "legacy.db-tshm"] {
        let sidecar = directory.path().join(suffix);
        if sidecar.exists() {
            fs::remove_file(sidecar).unwrap();
        }
    }
    let mut before = fs::read(&path).unwrap();
    before[18..20].copy_from_slice(&[1, 1]);
    fs::write(&path, &before).unwrap();

    for command in ["--list-channels", "--dump-config"] {
        let result = run(directory.path(), &["--db", path.to_str().unwrap(), command]);
        assert!(!result.status.success());
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("new database file"),
            "{result:?}"
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }
}

#[tokio::test]
async fn large_media_catalog_can_be_exported_and_imported() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("catalog.db");
    let target = directory.path().join("restored.db");
    let pool = PoolOptions::new()
        .connect_with(OpenOptions::new().filename(&source).create_if_missing(true))
        .await
        .unwrap();
    handles::db_migrate(&pool).await.unwrap();
    let mut transaction = pool.begin().await.unwrap();
    storage::query(
        "INSERT INTO media_sources (id, channel_id, path, name) VALUES (1, 1, '/media', 'Media')",
    )
    .execute(&mut *transaction)
    .await
    .unwrap();

    let description = "a".repeat(1024 * 1024);
    for id in 1..=33 {
        storage::query(
            "INSERT INTO media_files (source_id, filename, name, description, file_hash)
             VALUES (1, ?1, 'Clip', ?2, 'fixture-hash')",
        )
        .bind(format!("clip-{id}.mp4"))
        .bind(&description)
        .execute(&mut *transaction)
        .await
        .unwrap();
    }
    transaction.commit().await.unwrap();
    pool.close().await;
    drop(pool);

    let result = run(
        directory.path(),
        &["--db", source.to_str().unwrap(), "--dump-config"],
    );
    assert!(result.status.success(), "{result:?}");
    let file = directory.path().join("ffplayout.json");
    assert!(fs::metadata(&file).unwrap().len() > 32 * 1024 * 1024);

    let result = run(
        directory.path(),
        &[
            "--db",
            target.to_str().unwrap(),
            "--import-config",
            file.to_str().unwrap(),
        ],
    );
    assert!(result.status.success(), "{result:?}");

    let pool = PoolOptions::new()
        .connect_with(OpenOptions::new().filename(&target))
        .await
        .unwrap();
    let count: i64 = storage::query_scalar("SELECT COUNT(*) FROM media_files")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 33);
}
