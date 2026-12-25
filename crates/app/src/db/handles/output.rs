use std::collections::HashSet;

use sqlx::{Any, AnyConnection, AnyPool, Executor, Row, any::AnyQueryResult};

use crate::{
    db::models::Output,
    utils::{
        config::{MOQ_CANVAS_2D, OutputAudioMode},
        errors::ProcessError,
    },
};

pub async fn select_outputs(pool: &AnyPool, channel: i32) -> Result<Vec<Output>, ProcessError> {
    const SQLITE_AUDIO: &str = "
        (SELECT group_concat(channel_layout, ',' ORDER BY position)
         FROM config_output_audio
         WHERE output_id = output.id AND source = 'program' AND source_index = 0) AS audio_layouts,
        (SELECT json_group_object(channel_layout, json_object(
            'title', title, 'language', language, 'codec', codec, 'bitrate', bitrate,
            'encoder_options', CASE WHEN trim(encoder_options) IN ('', '{}')
                THEN NULL ELSE json(encoder_options) END,
            'channel_map', json(channel_map)))
         FROM config_output_audio
         WHERE output_id = output.id AND source = 'program' AND source_index = 0
           AND channel_layout IN ('stereo', '5.1')) AS audio_tracks";
    const POSTGRES_AUDIO: &str = "
        (SELECT string_agg(channel_layout, ',' ORDER BY position)
         FROM config_output_audio
         WHERE output_id = output.id AND source = 'program' AND source_index = 0) AS audio_layouts,
        COALESCE((SELECT jsonb_object_agg(channel_layout, jsonb_build_object(
            'title', title, 'language', language, 'codec', codec, 'bitrate', bitrate,
            'encoder_options', CASE WHEN trim(encoder_options) IN ('', '{}')
                THEN NULL ELSE encoder_options::jsonb END,
            'channel_map', channel_map::jsonb))
         FROM config_output_audio
         WHERE output_id = output.id AND source = 'program' AND source_index = 0
           AND channel_layout IN ('stereo', '5.1')), '{}'::jsonb)::text AS audio_tracks";
    let mut connection = pool.acquire().await?;
    let audio = if connection.backend_name() == "PostgreSQL" {
        POSTGRES_AUDIO
    } else {
        SQLITE_AUDIO
    };
    let query = format!("SELECT output.id, output.config_id, output.active, output.name, output.hls_variants, output.stream_url,
        output.stream_type, output.stream_format, output.hls_playlist_name, output.hls_segment_duration,
        output.hls_list_size, output.desktop_fullscreen, output.width, output.height, output.fps,
        output.video_codec, output.video_options, output.audio_codec, output.audio_bitrate,
        output.muxer_options, output.audio_options, output.protocol_options, output.device_backend,
        output.device_identifier, output.device_options, output.metadata_options, output.priority,
        output.label, output.encoding_source_id, output.encoding_variant, output.forward_listener_id,
        output.forward_mode,
        CAST(output.configured AS BIGINT) AS configured,
        CAST(output.inherit_resolution AS BIGINT) AS inherit_resolution,
        CAST(output.public_moq AS BIGINT) AS public_moq,
        CAST(output.share_encoding AS BIGINT) AS share_encoding, config.channel_id, {audio}
        FROM config_output output JOIN config ON config.id = output.config_id
        WHERE config.channel_id = $1 ORDER BY output.priority, output.id");
    let result = sqlx::query_as(sqlx::AssertSqlSafe(query))
        .bind(channel)
        .fetch_all(&mut *connection)
        .await?;

    Ok(result)
}

pub async fn insert_output<'e, E>(
    executor: E,
    config_id: i32,
    output: &Output,
    active: bool,
) -> Result<i32, ProcessError>
where
    E: Executor<'e, Database = Any>,
{
    const QUERY: &str = "INSERT INTO config_output (config_id, active, name, hls_variants, stream_url, stream_type, stream_format, hls_playlist_name, hls_segment_duration, hls_list_size, desktop_fullscreen, width, height, fps, video_codec, video_options, protocol_options, muxer_options, metadata_options, audio_codec, audio_options, audio_bitrate) VALUES($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22) RETURNING id";

    let output_id = sqlx::query(QUERY)
        .bind(config_id)
        .bind(i64::from(active))
        .bind(&output.name)
        .bind(&output.hls_variants)
        .bind(&output.stream_url)
        .bind(&output.stream_type)
        .bind(&output.stream_format)
        .bind(&output.hls_playlist_name)
        .bind(output.hls_segment_duration)
        .bind(output.hls_list_size)
        .bind(i64::from(output.desktop_fullscreen))
        .bind(output.width)
        .bind(output.height)
        .bind(output.fps)
        .bind(&output.video_codec)
        .bind(&output.video_options)
        .bind(&output.protocol_options)
        .bind(&output.muxer_options)
        .bind(&output.metadata_options)
        .bind(&output.audio_codec)
        .bind(&output.audio_options)
        .bind(output.audio_bitrate)
        .fetch_one(executor)
        .await?
        .get("id");

    Ok(output_id)
}

#[allow(clippy::too_many_arguments)]
pub async fn update_output(
    pool: &AnyPool,
    id: i32,
    channel_id: i32,
    hls_variants: &str,
    stream_url: &str,
    stream_type: Option<&str>,
    stream_format: Option<&str>,
    hls_playlist_name: Option<&str>,
    hls_segment_duration: Option<i64>,
    hls_list_size: Option<i64>,
    desktop_fullscreen: bool,
    width: i64,
    height: i64,
    fps: f64,
    video_codec: Option<&str>,
    video_options: &str,
    protocol_options: &str,
    muxer_options: &str,
    metadata_options: &str,
    audio_codec: Option<&str>,
    audio_options: &str,
    audio_bitrate: Option<i64>,
) -> Result<AnyQueryResult, ProcessError> {
    let mut connection = pool.acquire().await?;
    update_output_on(
        &mut connection,
        id,
        channel_id,
        hls_variants,
        stream_url,
        stream_type,
        stream_format,
        hls_playlist_name,
        hls_segment_duration,
        hls_list_size,
        desktop_fullscreen,
        width,
        height,
        fps,
        video_codec,
        video_options,
        protocol_options,
        muxer_options,
        metadata_options,
        audio_codec,
        audio_options,
        audio_bitrate,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn update_output_on(
    connection: &mut AnyConnection,
    id: i32,
    channel_id: i32,
    hls_variants: &str,
    stream_url: &str,
    stream_type: Option<&str>,
    stream_format: Option<&str>,
    hls_playlist_name: Option<&str>,
    hls_segment_duration: Option<i64>,
    hls_list_size: Option<i64>,
    desktop_fullscreen: bool,
    width: i64,
    height: i64,
    fps: f64,
    video_codec: Option<&str>,
    video_options: &str,
    protocol_options: &str,
    muxer_options: &str,
    metadata_options: &str,
    audio_codec: Option<&str>,
    audio_options: &str,
    audio_bitrate: Option<i64>,
) -> Result<AnyQueryResult, ProcessError> {
    const QUERY: &str = "UPDATE config_output SET hls_variants = $3, stream_url = $4, stream_type = $5, stream_format = $6, hls_playlist_name = $7, hls_segment_duration = $8, hls_list_size = $9, desktop_fullscreen = $10, width = $11, height = $12, fps = $13, video_codec = $14, video_options = $15, protocol_options = $16, muxer_options = $17, metadata_options = $18, audio_codec = $19, audio_options = $20, audio_bitrate = $21 WHERE id = $1 AND config_id = (SELECT id FROM config WHERE channel_id = $2)";

    let result = sqlx::query(QUERY)
        .bind(id)
        .bind(channel_id)
        .bind(hls_variants)
        .bind(stream_url)
        .bind(stream_type)
        .bind(stream_format)
        .bind(hls_playlist_name)
        .bind(hls_segment_duration)
        .bind(hls_list_size)
        .bind(i64::from(desktop_fullscreen))
        .bind(width)
        .bind(height)
        .bind(fps)
        .bind(video_codec)
        .bind(video_options)
        .bind(protocol_options)
        .bind(muxer_options)
        .bind(metadata_options)
        .bind(audio_codec)
        .bind(audio_options)
        .bind(audio_bitrate)
        .execute(connection)
        .await?;

    Ok(result)
}

/// Persist the enabled collection atomically; old disabled presets remain available.
pub async fn save_outputs_on(
    connection: &mut AnyConnection,
    config_id: i32,
    config: &mut crate::utils::config::PlayoutConfig,
) -> Result<(), ProcessError> {
    sqlx::query("UPDATE config_output SET active = 0, configured = 0, forward_listener_id = NULL WHERE config_id = $1")
        .bind(config_id)
        .execute(&mut *connection)
        .await?;
    // The update above acquires the SQLite write lock before checking other channels.
    let mut directories = HashSet::new();
    for output in config.active_outputs() {
        if let Some(directory) = output.hls_http_url().map_err(ProcessError::Input)?
            && !directories.insert(directory)
        {
            return Err(ProcessError::Input(
                "HLS upload directory is already in use".into(),
            ));
        }
    }
    if !directories.is_empty() {
        let occupied = sqlx::query_scalar::<_, String>(
            "SELECT muxer_options FROM config_output WHERE config_id != $1 AND active = 1 AND name = 'hls'",
        )
        .bind(config_id)
        .fetch_all(&mut *connection)
        .await?;

        if occupied
            .iter()
            .filter_map(|options| {
                let options: serde_json::Value = serde_json::from_str(options).ok()?;
                ff_engine::parse_hls_http_directory(options.get("hls_http_url")?.as_str()?).ok()
            })
            .any(|directory| directories.contains(&directory))
        {
            return Err(ProcessError::Input(
                "HLS upload directory is already in use by another channel".into(),
            ));
        }
    }

    let names: Vec<_> = config
        .active_outputs()
        .filter_map(|output| output.ndi_source_name())
        .collect();
    if !names.is_empty() {
        let identifiers = sqlx::query_scalar::<_, String>(
            "SELECT device_identifier FROM config_output
             WHERE config_id != $1 AND active = 1 AND name = 'device' AND device_backend = 'ndi'",
        )
        .bind(config_id)
        .fetch_all(&mut *connection)
        .await?;
        let mut occupied: HashSet<_> = identifiers
            .iter()
            .map(|name| name.trim().to_ascii_lowercase())
            .collect();

        for name in names {
            if !occupied.insert(name.to_ascii_lowercase()) {
                return Err(ProcessError::Input(format!(
                    "NDI source name {name:?} is already in use"
                )));
            }
        }
    }

    let channel_id: i32 = sqlx::query_scalar("SELECT channel_id FROM config WHERE id = $1")
        .bind(config_id)
        .fetch_one(&mut *connection)
        .await?;

    for output in std::iter::once(&mut config.output).chain(config.outputs.iter_mut()) {
        output.apply_creation_defaults();
        output
            .hls_http_auth(channel_id)
            .map_err(ProcessError::Input)?;
        output.share_encoding = output.encoding_source_id.is_some();
        let record = Output {
            id: output.id,
            audio_layouts: None,
            audio_tracks: String::new(),
            channel_id,
            active: output.enabled,
            label: output.label.clone(),
            configured: true,
            inherit_resolution: output.inherit_resolution,
            share_encoding: output.share_encoding,
            encoding_source_id: output.encoding_source_id,
            forward_listener_id: output.forward_listener_id,
            forward_mode: output.forward_mode.as_str().into(),
            encoding_variant: output.encoding_variant.clone(),
            public_moq: output.public_moq,
            runtime_status: None,
            runtime_error: None,
            runtime_retryable: false,
            runtime_stream_copy: false,
            runtime_copy_tracks: None,
            name: output.mode.to_string(),
            hls_variants: output.hls_variants.join(";"),
            stream_url: output.stream_url.clone(),
            device_backend: output.device_backend.clone(),
            device_identifier: output.device_identifier.trim().into(),
            device_options: serde_json::to_string(&output.device_options)?,
            stream_type: Some(
                serde_json::to_value(output.stream_type)?
                    .as_str()
                    .unwrap_or("rtmp")
                    .to_string(),
            ),
            stream_format: Some(output.stream_format.clone()),
            hls_playlist_name: Some(output.hls_playlist_name.clone()),
            hls_segment_duration: Some(i64::from(output.hls_segment_duration)),
            hls_list_size: Some(i64::from(output.hls_list_size)),
            desktop_fullscreen: output.desktop_fullscreen,
            width: i64::from(output.width),
            height: i64::from(output.height),
            fps: output.fps,
            video_codec: Some(output.video_codec.clone()),
            video_options: serde_json::to_string(&output.video_options)?,
            protocol_options: serde_json::to_string(&output.protocol_options)?,
            muxer_options: serde_json::to_string(&output.muxer_options)?,
            metadata_options: serde_json::to_string(&output.metadata_options)?,
            audio_codec: Some(output.audio_codec.clone()),
            audio_options: serde_json::to_string(&output.audio_options)?,
            audio_bitrate: Some(i64::from(output.audio_bitrate)),
        };

        if output.id == 0 {
            output.id = insert_output(&mut *connection, config_id, &record, output.enabled).await?;
        } else {
            let result = update_output_on(
                connection,
                output.id,
                channel_id,
                &record.hls_variants,
                &record.stream_url,
                record.stream_type.as_deref(),
                record.stream_format.as_deref(),
                record.hls_playlist_name.as_deref(),
                record.hls_segment_duration,
                record.hls_list_size,
                record.desktop_fullscreen,
                record.width,
                record.height,
                record.fps,
                record.video_codec.as_deref(),
                &record.video_options,
                &record.protocol_options,
                &record.muxer_options,
                &record.metadata_options,
                record.audio_codec.as_deref(),
                &record.audio_options,
                record.audio_bitrate,
            )
            .await?;
            if result.rows_affected() != 1 {
                return Err(ProcessError::Custom(format!(
                    "Output {} does not belong to channel {channel_id}",
                    output.id
                )));
            }
        }
        sqlx::query(
            "UPDATE config_output SET active = $4, name = $3, configured = 1, label = $5, inherit_resolution = $6, share_encoding = $7, encoding_source_id = $8, encoding_variant = $9, public_moq = $10, forward_listener_id = $11, forward_mode = $12, device_backend = $13, device_identifier = $14, device_options = $15 WHERE id = $1 AND config_id = $2",
        )
        .bind(output.id)
        .bind(config_id)
        .bind(&record.name)
        .bind(i64::from(output.enabled))
        .bind(&output.label)
        .bind(i64::from(output.inherit_resolution))
        .bind(i64::from(output.share_encoding))
        .bind(output.encoding_source_id)
        .bind(&output.encoding_variant)
        .bind(i64::from(output.public_moq))
        .bind(output.forward_listener_id)
        .bind(&record.forward_mode)
        .bind(&record.device_backend)
        .bind(&record.device_identifier)
        .bind(&record.device_options)
        .execute(&mut *connection)
        .await?;

        let audio_mode = output.audio_mode.or_else(|| {
            output
                .audio_tracks
                .as_ref()
                .is_some_and(|tracks| tracks.contains_key("stereo"))
                .then_some(OutputAudioMode::Stereo)
        });

        if let Some(mode) = audio_mode {
            save_output_audio_mode(connection, output.id, mode).await?;
        }
        if let Some(tracks) = &output.audio_tracks {
            for layout in audio_mode.unwrap_or_default().layouts() {
                let Some(track) = tracks.get(*layout) else {
                    continue;
                };
                let bitrate = track
                    .bitrate
                    .map(i64::try_from)
                    .transpose()
                    .map_err(|error| ProcessError::Custom(error.to_string()))?;
                let encoder_options = track
                    .encoder_options
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?
                    .unwrap_or_else(|| "{}".into());
                let result = sqlx::query(
                    "UPDATE config_output_audio
                     SET title = $3, language = $4, codec = $5, bitrate = $6,
                         encoder_options = $7, channel_map = $8
                     WHERE output_id = $1 AND channel_layout = $2
                         AND source = 'program' AND source_index = 0",
                )
                .bind(output.id)
                .bind(layout)
                .bind(&track.title)
                .bind(&track.language)
                .bind(track.codec.as_deref())
                .bind(bitrate)
                .bind(encoder_options)
                .bind(serde_json::to_string(&track.channel_map)?)
                .execute(&mut *connection)
                .await?;

                if result.rows_affected() != 1 {
                    return Err(ProcessError::Custom(format!(
                        "Could not update audio track {layout:?} for output {}",
                        output.id
                    )));
                }
            }
        }
    }

    sqlx::query("UPDATE config SET program_format = $2 WHERE id = $1")
        .bind(config_id)
        .bind(
            config
                .program
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
        )
        .execute(&mut *connection)
        .await?;

    Ok(())
}

async fn save_output_audio_mode(
    connection: &mut AnyConnection,
    output_id: i32,
    mode: OutputAudioMode,
) -> Result<(), ProcessError> {
    let rows: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT source, source_index, channel_layout FROM config_output_audio
         WHERE output_id = $1 ORDER BY position",
    )
    .bind(output_id)
    .fetch_all(&mut *connection)
    .await?;
    let layouts: Vec<_> = rows.iter().map(|(_, _, layout)| layout.as_str()).collect();

    if layouts == mode.layouts() {
        return Ok(());
    }

    if !rows.is_empty()
        && (rows
            .iter()
            .any(|(source, index, _)| source != "program" || *index != 0)
            || OutputAudioMode::from_layouts(&layouts.join(",")).is_none())
    {
        return Err(ProcessError::Custom(
            "Output has custom audio tracks".into(),
        ));
    }

    for existing in &layouts {
        if !mode.layouts().contains(existing) {
            sqlx::query(
                "DELETE FROM config_output_audio WHERE output_id = $1 AND channel_layout = $2",
            )
            .bind(output_id)
            .bind(*existing)
            .execute(&mut *connection)
            .await?;
        }
    }

    // At most one track survives a preset change. Move it before inserting
    // the new track so position and default-track constraints stay valid.
    for (position, layout) in mode.layouts().iter().enumerate() {
        if !layouts.contains(layout) {
            continue;
        }

        let result = sqlx::query(
            "UPDATE config_output_audio SET position = $3, default_track = $4
             WHERE output_id = $1 AND channel_layout = $2",
        )
        .bind(output_id)
        .bind(layout)
        .bind(position as i64)
        .bind(position == 0)
        .execute(&mut *connection)
        .await?;

        if result.rows_affected() != 1 {
            return Err(ProcessError::Custom(format!(
                "Could not reorder audio track {layout:?} for output {output_id}"
            )));
        }
    }

    for (position, layout) in mode.layouts().iter().enumerate() {
        if layouts.contains(layout) {
            continue;
        }

        sqlx::query(
            "INSERT INTO config_output_audio (output_id, position, channel_layout, default_track)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(output_id)
        .bind(position as i64)
        .bind(layout)
        .bind(position == 0)
        .execute(&mut *connection)
        .await?;
    }

    Ok(())
}

pub async fn select_program_format(
    pool: &AnyPool,
    config_id: i32,
) -> Result<Option<crate::utils::config::ProgramFormat>, ProcessError> {
    let value: Option<String> =
        sqlx::query_scalar("SELECT program_format FROM config WHERE id = $1")
            .bind(config_id)
            .fetch_one(pool)
            .await?;

    Ok(value
        .map(|value| serde_json::from_str(&value))
        .transpose()?)
}

pub struct MoqPlaybackSettings {
    pub public_moq: bool,
    pub canvas_2d: bool,
}

/// Playback settings follow the saved output independently of encoder restarts.
pub async fn moq_playback_settings(
    pool: &AnyPool,
    channel: i32,
) -> Result<Option<MoqPlaybackSettings>, ProcessError> {
    let row: Option<(crate::db::values::DbBool, String)> = sqlx::query_as(
        "SELECT CAST(public_moq AS BIGINT), muxer_options FROM config_output
         WHERE config_id = (SELECT id FROM config WHERE channel_id = $1)
               AND active = 1 AND name = 'moq'
         LIMIT 1",
    )
    .bind(channel)
    .fetch_optional(pool)
    .await?;

    Ok(row.map(|(public_moq, options)| MoqPlaybackSettings {
        public_moq: public_moq.into(),
        canvas_2d: serde_json::from_str::<serde_json::Value>(&options).is_ok_and(|value| {
            value
                .get(MOQ_CANVAS_2D)
                .is_some_and(|value| value == "1" || value.as_i64() == Some(1))
        }),
    }))
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::{
        db::handles::{db_migrate, select_configuration},
        utils::config::OutputMode,
    };

    #[tokio::test]
    async fn ndi_output_round_trips_as_a_device() {
        use crate::utils::config::{Output as ConfigOutput, PlayoutConfig};

        let pool = crate::db::pool_options()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();

        db_migrate(&pool).await.unwrap();

        let primary = select_outputs(&pool, 1)
            .await
            .unwrap()
            .into_iter()
            .find(|output| output.active)
            .unwrap();
        let mut config = PlayoutConfig {
            output: ConfigOutput::from_record(primary),
            outputs: vec![ConfigOutput {
                mode: OutputMode::Device,
                device_backend: "ndi".into(),
                device_identifier: "Studio".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut transaction = pool.begin().await.unwrap();

        save_outputs_on(&mut transaction, 1, &mut config)
            .await
            .unwrap();
        transaction.commit().await.unwrap();

        let record = select_outputs(&pool, 1)
            .await
            .unwrap()
            .into_iter()
            .find(|output| output.id == config.outputs[0].id)
            .unwrap();
        let output = ConfigOutput::from_record(record);

        assert_eq!(output.mode, OutputMode::Device);
        assert_eq!(output.device_backend, "ndi");
        assert_eq!(output.device_identifier, "Studio");
        assert!(output.device_options.is_empty());
    }

    #[tokio::test]
    async fn rejects_canonical_upload_directory_collisions_across_channels() {
        use crate::{
            db::{handles::create_channel_records, models::Channel},
            utils::config::{Output as ConfigOutput, PlayoutConfig},
        };

        let pool = crate::db::pool_options()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();

        db_migrate(&pool).await.unwrap();

        let other_channel = create_channel_records(
            &pool,
            Channel {
                name: "Second channel".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let other_id: i32 = sqlx::query_scalar("SELECT id FROM config WHERE channel_id = ?")
            .bind(other_channel.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        let config = |url: &str, name: &str| PlayoutConfig {
            output: ConfigOutput {
                enabled: true,
                mode: OutputMode::HLS,
                hls_playlist_name: name.into(),
                muxer_options: [
                    ("ffplayout_packager".into(), "native".into()),
                    ("hls_http_url".into(), url.into()),
                ]
                .into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut transaction = pool.begin().await.unwrap();

        save_outputs_on(
            &mut transaction,
            1,
            &mut config("https://origin.example/live/", "first"),
        )
        .await
        .unwrap();
        transaction.commit().await.unwrap();

        let mut transaction = pool.begin().await.unwrap();
        let result = save_outputs_on(
            &mut transaction,
            other_id,
            &mut config("https://ORIGIN.example:443/live/", "second"),
        )
        .await;

        assert!(
            matches!(result, Err(ProcessError::Input(error)) if error.contains("another channel"))
        );
        transaction.rollback().await.unwrap();

        let mut transaction = pool.begin().await.unwrap();

        save_outputs_on(
            &mut transaction,
            other_id,
            &mut config("https://origin.example/other/", "second"),
        )
        .await
        .unwrap();
        transaction.commit().await.unwrap();
    }

    #[tokio::test]
    async fn rejects_duplicate_ndi_names_across_channels() {
        use crate::{
            db::{handles::create_channel_records, models::Channel},
            utils::config::{Output as ConfigOutput, PlayoutConfig},
        };

        let pool = crate::db::pool_options()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();

        db_migrate(&pool).await.unwrap();

        let other_channel = create_channel_records(
            &pool,
            Channel {
                name: "Second channel".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut first = PlayoutConfig {
            output: ConfigOutput {
                mode: OutputMode::Device,
                device_backend: "ndi".into(),
                device_identifier: "Studio".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut transaction = pool.begin().await.unwrap();

        save_outputs_on(&mut transaction, 1, &mut first)
            .await
            .unwrap();
        transaction.commit().await.unwrap();

        let mut second = PlayoutConfig {
            output: ConfigOutput {
                id: 0,
                device_identifier: " studio ".into(),
                ..first.output
            },
            ..Default::default()
        };
        let config_id: i32 = sqlx::query_scalar("SELECT id FROM config WHERE channel_id = ?")
            .bind(other_channel.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        let mut transaction = pool.begin().await.unwrap();
        let error = save_outputs_on(&mut transaction, config_id, &mut second)
            .await
            .unwrap_err();

        transaction.rollback().await.unwrap();

        assert!(error.to_string().contains("already in use"));
        assert!(
            select_outputs(&pool, other_channel.id)
                .await
                .unwrap()
                .iter()
                .any(|output| output.active && output.name == "hls")
        );

        second.output.enabled = false;
        let mut transaction = pool.begin().await.unwrap();

        save_outputs_on(&mut transaction, config_id, &mut second)
            .await
            .unwrap();
        transaction.commit().await.unwrap();
    }

    #[tokio::test]
    async fn forwarding_output_keeps_its_listener_and_mode_when_disabled() {
        use crate::utils::config::{Output as ConfigOutput, PlayoutConfig};

        let pool = crate::db::pool_options()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();

        db_migrate(&pool).await.unwrap();

        let listener: i32 =
            sqlx::query_scalar("SELECT id FROM config_live_input WHERE config_id = 1 LIMIT 1")
                .fetch_one(&pool)
                .await
                .unwrap();
        let primary = select_outputs(&pool, 1)
            .await
            .unwrap()
            .into_iter()
            .find(|output| output.active)
            .unwrap();
        let mut destination = ConfigOutput::from_record(Output::new(1, OutputMode::Stream));
        let mut config = PlayoutConfig {
            output: ConfigOutput::from_record(primary),
            ..Default::default()
        };

        destination.forward_listener_id = Some(listener);
        destination.forward_mode = ff_engine::ForwardMode::Copy;
        destination.stream_url = "rtmp://example.invalid/live/forward".into();
        destination.enabled = false;
        config.outputs.push(destination);

        let mut transaction = pool.begin().await.unwrap();

        save_outputs_on(&mut transaction, 1, &mut config)
            .await
            .unwrap();
        transaction.commit().await.unwrap();

        let stored = select_outputs(&pool, 1)
            .await
            .unwrap()
            .into_iter()
            .find(|output| output.id == config.outputs[0].id)
            .map(ConfigOutput::from_record)
            .unwrap();

        assert!(!stored.enabled);
        assert_eq!(stored.forward_listener_id, Some(listener));
        assert_eq!(stored.forward_mode, ff_engine::ForwardMode::Copy);
    }

    #[tokio::test]
    async fn new_hls_outputs_store_native_by_default_and_allow_explicit_ffmpeg() {
        use crate::utils::config::{Output as ConfigOutput, PlayoutConfig};

        let pool = crate::db::pool_options()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();

        db_migrate(&pool).await.unwrap();

        let primary = select_outputs(&pool, 1)
            .await
            .unwrap()
            .into_iter()
            .find(|output| output.active)
            .map(ConfigOutput::from_record)
            .unwrap();
        let mut implicit = ConfigOutput::default();
        implicit.muxer_options.clear();
        let mut explicit = implicit.clone();
        explicit
            .muxer_options
            .insert("ffplayout_packager".into(), "ffmpeg".into());
        let mut config = PlayoutConfig {
            output: primary,
            outputs: vec![implicit, explicit],
            ..Default::default()
        };
        config.output.muxer_options.clear();

        let mut transaction = pool.begin().await.unwrap();

        save_outputs_on(&mut transaction, 1, &mut config)
            .await
            .unwrap();
        transaction.commit().await.unwrap();

        let stored = select_outputs(&pool, 1).await.unwrap();
        let options = |id| {
            let record = stored.iter().find(|output| output.id == id).unwrap();

            serde_json::from_str::<serde_json::Value>(&record.muxer_options).unwrap()
        };

        assert_eq!(options(config.output.id), serde_json::json!({}));
        assert_eq!(
            options(config.outputs[0].id),
            serde_json::json!({"ffplayout_packager": "native", "hls_flags": "program_date_time"})
        );
        assert_eq!(
            options(config.outputs[1].id),
            serde_json::json!({"ffplayout_packager": "ffmpeg"})
        );
    }

    #[tokio::test]
    async fn all_destinations_can_be_disabled_without_losing_configuration() {
        let pool = crate::db::pool_options()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        db_migrate(&pool).await.unwrap();
        let primary = select_outputs(&pool, 1)
            .await
            .unwrap()
            .into_iter()
            .find(|output| output.active)
            .unwrap();
        let id = primary.id;
        let mut config = crate::utils::config::PlayoutConfig {
            output: crate::utils::config::Output::from_record(primary),
            ..Default::default()
        };
        config.output.enabled = false;
        assert!(config.validate_outputs().is_ok());
        let mut transaction = pool.begin().await.unwrap();
        save_outputs_on(&mut transaction, 1, &mut config)
            .await
            .unwrap();
        transaction.commit().await.unwrap();
        assert_eq!(
            crate::db::handles::select_configuration(&pool, 1)
                .await
                .unwrap()
                .output_id,
            id
        );
        let stored = select_outputs(&pool, 1)
            .await
            .unwrap()
            .into_iter()
            .find(|output| output.id == id)
            .unwrap();
        assert!(stored.configured);
        assert!(!crate::utils::config::Output::from_record(stored).enabled);
    }

    #[tokio::test]
    async fn moq_uses_output_rows_and_the_schema_accepts_future_codec_names() {
        let pool = crate::db::pool_options()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        db_migrate(&pool).await.unwrap();
        let side_tables: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('config_preview', 'config_moq')")
            .fetch_one(&pool).await.unwrap();
        assert_eq!(side_tables, 0);
        let mut output = Output::new(1, OutputMode::Moq);
        output.video_codec = Some("future_av1_encoder".into());
        let id = insert_output(&pool, 1, &output, false).await.unwrap();
        let stored = select_outputs(&pool, 1)
            .await
            .unwrap()
            .into_iter()
            .find(|output| output.id == id)
            .unwrap();
        assert_eq!(stored.video_codec.as_deref(), Some("future_av1_encoder"));
    }

    #[tokio::test]
    async fn parallel_instances_round_trip_and_invalid_ids_roll_back_the_selection() {
        let pool = crate::db::pool_options()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        db_migrate(&pool).await.unwrap();
        let records = select_outputs(&pool, 1).await.unwrap();
        let primary = records.iter().find(|output| output.active).unwrap().clone();
        let mut config = crate::utils::config::PlayoutConfig {
            output: crate::utils::config::Output::from_record(primary.clone()),
            ..Default::default()
        };
        let mut stream =
            crate::utils::config::Output::from_record(Output::new(1, OutputMode::Stream));
        stream.stream_url = "rtmp://example.invalid/one".into();
        config.outputs.push(stream.clone());
        stream.stream_url = "rtmp://example.invalid/two".into();
        config.outputs.push(stream);
        let mut transaction = pool.begin().await.unwrap();
        save_outputs_on(&mut transaction, 1, &mut config)
            .await
            .unwrap();
        transaction.commit().await.unwrap();
        assert_ne!(config.outputs[0].id, config.outputs[1].id);
        let selected = select_outputs(&pool, 1).await.unwrap();
        assert_eq!(selected.iter().filter(|output| output.active).count(), 3);
        for output in &config.outputs {
            assert!(
                selected
                    .iter()
                    .any(|record| record.id == output.id && record.stream_url == output.stream_url)
            );
        }
        let selected_id = select_configuration(&pool, 1).await.unwrap().output_id;
        assert_eq!(selected_id, primary.id);
        config.outputs[0].id = i32::MAX;
        let mut transaction = pool.begin().await.unwrap();
        assert!(
            save_outputs_on(&mut transaction, 1, &mut config)
                .await
                .is_err()
        );
        transaction.rollback().await.unwrap();
        assert_eq!(
            select_outputs(&pool, 1)
                .await
                .unwrap()
                .iter()
                .filter(|output| output.active)
                .count(),
            3
        );
    }

    #[tokio::test]
    async fn disabled_instances_names_and_program_survive_save_without_changing_enabled_outputs() {
        let pool = crate::db::pool_options()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        db_migrate(&pool).await.unwrap();
        let primary = select_outputs(&pool, 1)
            .await
            .unwrap()
            .into_iter()
            .find(|output| output.active)
            .unwrap();
        let mut config = crate::utils::config::PlayoutConfig {
            output: crate::utils::config::Output::from_record(primary),
            program: Some(crate::utils::config::ProgramFormat {
                width: 1920,
                height: 1080,
                fps: 25.0,
            }),
            ..Default::default()
        };
        let mut additional =
            crate::utils::config::Output::from_record(Output::new(1, OutputMode::Stream));
        additional.label = "Streamingplattform".into();
        additional.public_moq = true;
        additional.enabled = false;
        additional.inherit_resolution = true;
        additional.share_encoding = false;
        additional.encoding_source_id = Some(config.output.id);
        additional.encoding_variant = "small".into();
        config.outputs.push(additional);
        let mut transaction = pool.begin().await.unwrap();
        save_outputs_on(&mut transaction, 1, &mut config)
            .await
            .unwrap();
        transaction.commit().await.unwrap();
        let records = select_outputs(&pool, 1).await.unwrap();
        let saved = records
            .iter()
            .find(|output| output.id == config.outputs[0].id)
            .unwrap();
        assert!(!saved.active);
        assert!(saved.configured);
        assert!(saved.inherit_resolution);
        assert!(saved.share_encoding);
        assert_eq!(saved.encoding_source_id, Some(config.output.id));
        assert_eq!(saved.encoding_variant, "small");
        assert_eq!(saved.label, "Streamingplattform");
        assert!(saved.public_moq);
        assert!(crate::utils::config::Output::from_record(saved.clone()).public_moq);
        assert_eq!(records.iter().filter(|output| output.active).count(), 1);
        assert_eq!(
            select_program_format(&pool, 1)
                .await
                .unwrap()
                .unwrap()
                .width,
            1920
        );
        let restored = crate::utils::config::Output::from_record(saved.clone());
        assert!(!restored.enabled);
        assert!(restored.inherit_resolution);
        assert_eq!(restored.encoding_source_id, Some(config.output.id));
        assert_eq!(restored.encoding_variant, "small");
        assert_eq!(config.active_outputs().count(), 1);
    }

    #[tokio::test]
    async fn output_insert_select_and_update_are_scoped_to_the_channel() {
        let pool = crate::db::pool_options()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        db_migrate(&pool).await.unwrap();
        let output = Output::new(1, OutputMode::Stream);
        let mut connection = pool.acquire().await.unwrap();
        let id = insert_output(&mut *connection, 1, &output, false)
            .await
            .unwrap();

        let wrong_channel = update_output_on(
            &mut connection,
            id,
            999,
            "",
            "srt://example.invalid:9000",
            Some("srt"),
            None,
            None,
            None,
            None,
            false,
            1920,
            1080,
            50.0,
            Some("libx264"),
            "{}",
            "{}",
            "{}",
            "{}",
            Some("aac"),
            "{}",
            Some(192),
        )
        .await
        .unwrap();
        assert_eq!(wrong_channel.rows_affected(), 0);

        let updated = update_output_on(
            &mut connection,
            id,
            1,
            "",
            "srt://example.invalid:9000",
            Some("srt"),
            None,
            None,
            None,
            None,
            false,
            1920,
            1080,
            50.0,
            Some("libx264"),
            "{}",
            "{\"latency\":\"2000000\"}",
            "{\"flush_packets\":\"1\"}",
            "{\"copyright\":\"Example\"}",
            Some("aac"),
            "{\"aac_coder\":\"fast\"}",
            Some(192),
        )
        .await
        .unwrap();
        assert_eq!(updated.rows_affected(), 1);
        drop(connection);

        let selected = select_outputs(&pool, 1)
            .await
            .unwrap()
            .into_iter()
            .find(|output| output.id == id)
            .unwrap();
        assert_eq!(selected.channel_id, 1);
        assert_eq!(selected.stream_url, "srt://example.invalid:9000");
        assert_eq!((selected.width, selected.height), (1920, 1080));
        assert_eq!(selected.fps, 50.0);
        assert_eq!(selected.protocol_options, "{\"latency\":\"2000000\"}");
        assert_eq!(selected.muxer_options, "{\"flush_packets\":\"1\"}");
        assert_eq!(selected.metadata_options, "{\"copyright\":\"Example\"}");
        assert_eq!(selected.audio_options, "{\"aac_coder\":\"fast\"}");
    }
}
