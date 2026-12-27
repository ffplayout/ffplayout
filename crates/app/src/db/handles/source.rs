use std::collections::BTreeMap;

use ff_engine::SourceInputOptions;

use crate::db::storage::{self, Connection, Pool, QueryResult};
use crate::utils::errors::ProcessError;

/// Creates the per-channel source-options row.
pub async fn insert_source(
    connection: &mut Connection,
    config_id: i32,
) -> Result<QueryResult, ProcessError> {
    Ok(
        storage::query("INSERT INTO config_source (config_id) VALUES (?1)")
            .bind(config_id)
            .execute(connection)
            .await?,
    )
}

pub async fn select_source(
    pool: &Pool,
    config_id: i32,
) -> Result<SourceInputOptions, ProcessError> {
    let (protocol, demuxer): (String, String) = storage::query_as(
        "SELECT protocol_options, demuxer_options FROM config_source WHERE config_id = ?1",
    )
    .bind(config_id)
    .fetch_one(pool)
    .await?;

    Ok(SourceInputOptions {
        protocol_options: parse_source_options(&protocol)?,
        demuxer_options: parse_source_options(&demuxer)?,
    })
}

pub(super) fn parse_source_options(value: &str) -> serde_json::Result<BTreeMap<String, String>> {
    if value.is_empty() {
        return Ok(BTreeMap::new());
    }

    serde_json::from_str(value)
}

pub async fn update_source(
    connection: &mut Connection,
    config_id: i32,
    options: &SourceInputOptions,
) -> Result<(), ProcessError> {
    options.validate_defaults().map_err(ProcessError::Custom)?;

    storage::query(
        "UPDATE config_source SET protocol_options = ?2, demuxer_options = ?3 WHERE config_id = ?1",
    )
    .bind(config_id)
    .bind(serde_json::to_string(&options.protocol_options)?)
    .bind(serde_json::to_string(&options.demuxer_options)?)
    .execute(connection)
    .await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use storage::PoolOptions;

    use super::*;
    use crate::db::{
        handles::{db_migrate, insert_channel},
        models::Channel,
    };

    #[tokio::test]
    async fn inserts_empty_source_options() {
        let pool = PoolOptions::new()
            .max_connections(1)
            .connect(":memory:")
            .await
            .unwrap();
        db_migrate(&pool).await.unwrap();
        let channel = insert_channel(
            &pool,
            Channel {
                name: "input-options-test".to_string(),
                preview_url: String::new(),
                ..Channel::default()
            },
        )
        .await
        .unwrap();
        let config_id: i32 =
            storage::query_scalar("INSERT INTO config (channel_id) VALUES (?1) RETURNING id")
                .bind(channel.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        let mut connection = pool.acquire().await.unwrap();

        insert_source(&mut connection, config_id).await.unwrap();

        let options: (String, String) = storage::query_as(
            "SELECT demuxer_options, protocol_options FROM config_source WHERE config_id = ?1",
        )
        .bind(config_id)
        .fetch_one(&mut *connection)
        .await
        .unwrap();
        assert_eq!(options, ("{}".to_string(), "{}".to_string()));

        storage::query("UPDATE config_source SET protocol_options = '', demuxer_options = '' WHERE config_id = ?1")
            .bind(config_id)
            .execute(&mut *connection)
            .await
            .unwrap();
        drop(connection);

        assert_eq!(
            select_source(&pool, config_id).await.unwrap(),
            SourceInputOptions::default()
        );
    }
}
