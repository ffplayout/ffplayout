use turso_sql::sqlite::{SqlitePool, SqliteQueryResult};

use crate::{db::GlobalSettings, utils::errors::ProcessError};

pub async fn select_global(pool: &SqlitePool) -> Result<GlobalSettings, ProcessError> {
    const QUERY: &str = "SELECT id, secret, logs, playlists, public, storage, shared,
        smtp_server, smtp_user, smtp_password, smtp_starttls, smtp_port,
        notification_server, notification_token, setup_completed
        FROM config_global WHERE id = 1";

    let result = turso_sql::query_as(QUERY).fetch_one(pool).await?;

    Ok(result)
}

pub async fn update_global(
    pool: &SqlitePool,
    global: GlobalSettings,
) -> Result<SqliteQueryResult, ProcessError> {
    const QUERY: &str = "UPDATE config_global SET logs = $2, playlists = $3, public = $4, storage = $5, shared = $6,
            smtp_server = $7, smtp_user = $8, smtp_password = $9, smtp_starttls = $10,
            smtp_port = $11, notification_server = $12, notification_token = $13 WHERE id = 1";

    let result = turso_sql::query(QUERY)
        .bind(global.id)
        .bind(global.logs)
        .bind(global.playlists)
        .bind(global.public)
        .bind(global.storage)
        .bind(global.shared)
        .bind(global.smtp_server)
        .bind(global.smtp_user)
        .bind(global.smtp_password)
        .bind(global.smtp_starttls)
        .bind(global.smtp_port)
        .bind(global.notification_server)
        .bind(global.notification_token)
        .execute(pool)
        .await?;

    Ok(result)
}

/// Updates settings that are safe to change from the authenticated web UI.
/// Filesystem paths remain local, setup-time configuration managed by `-i`.
pub async fn update_global_runtime_settings(
    pool: &SqlitePool,
    global: GlobalSettings,
) -> Result<SqliteQueryResult, ProcessError> {
    const QUERY: &str =
        "UPDATE config_global SET smtp_server = $1, smtp_user = $2, smtp_password = $3,
            smtp_starttls = $4, smtp_port = $5, notification_server = $6,
            notification_token = $7 WHERE id = 1";

    let result = turso_sql::query(QUERY)
        .bind(global.smtp_server)
        .bind(global.smtp_user)
        .bind(global.smtp_password)
        .bind(global.smtp_starttls)
        .bind(global.smtp_port)
        .bind(global.notification_server)
        .bind(global.notification_token)
        .execute(pool)
        .await?;

    Ok(result)
}

pub async fn mark_setup_completed(pool: &SqlitePool) -> Result<SqliteQueryResult, ProcessError> {
    const QUERY: &str = "UPDATE config_global SET setup_completed = 1 WHERE id = 1";

    Ok(turso_sql::query(QUERY).execute(pool).await?)
}
