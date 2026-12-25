use sqlx::{Any, AnyConnection, AnyPool, Executor, Row, Transaction, any::AnyQueryResult};

use crate::{
    db::models::{Configuration, LiveInputRecord},
    utils::{
        config::{Audio, LiveInput, PlayoutConfig, parse_rtmp_ingest_port},
        errors::ProcessError,
    },
};

/// Check shared listener ports and destination paths within one writer transaction.
pub async fn begin_channel_update(
    pool: &AnyPool,
) -> Result<Transaction<'static, Any>, ProcessError> {
    let connection = pool.acquire().await?;
    let postgres = connection.backend_name() == "PostgreSQL";
    let begin = (!postgres).then(|| sqlx::SqlSafeStr::into_sql_str("BEGIN IMMEDIATE"));
    let mut transaction = Transaction::begin(connection, begin).await?;

    lock_channel_configuration(&mut transaction).await?;

    Ok(transaction)
}

/// Serialize changes that allocate a channel-wide port or an output path.
pub(super) async fn lock_channel_configuration(
    connection: &mut AnyConnection,
) -> Result<(), ProcessError> {
    if connection.backend_name() == "PostgreSQL" {
        sqlx::query("SELECT 1 FROM pg_advisory_xact_lock(7266581261)")
            .execute(connection)
            .await?;
    }

    Ok(())
}

pub async fn select_rtmp_ingest_urls<'e, E>(executor: E) -> Result<Vec<String>, ProcessError>
where
    E: Executor<'e, Database = Any>,
{
    let urls = sqlx::query_scalar(
        "SELECT identifier FROM config_live_input
         WHERE backend = 'rtmp' AND takeover_mode = 'connection'",
    )
    .fetch_all(executor)
    .await?;

    Ok(urls)
}

pub async fn select_live_inputs(
    pool: &AnyPool,
    config_id: i32,
) -> Result<Vec<LiveInput>, ProcessError> {
    let records = sqlx::query_as::<_, LiveInputRecord>(
        "SELECT id, priority, enabled, name, backend, identifier, options, demuxer_options, idle_timeout_ms, auto_takeover FROM config_live_input
         WHERE config_id = $1 AND ((backend IN ('rtmp', 'srt') AND takeover_mode = 'connection') OR (backend IN ('ndi', 'decklink') AND takeover_mode = 'manual'))
         ORDER BY priority DESC, id",
    )
    .bind(config_id)
    .fetch_all(pool)
    .await?;

    records
        .into_iter()
        .map(|record| {
            Ok(LiveInput {
                auto_takeover: record.auto_takeover
                    && !matches!(record.backend.as_str(), "ndi" | "decklink"),
                id: record.id,
                idle_timeout_ms: record.idle_timeout_ms,
                priority: record.priority,
                enabled: record.enabled,
                name: record.name,
                backend: record.backend,
                identifier: record.identifier,
                options: serde_json::from_str(&record.options)?,
                demuxer_options: serde_json::from_str(&record.demuxer_options)?,
            })
        })
        .collect()
}

pub async fn select_configuration(
    pool: &AnyPool,
    channel: i32,
) -> Result<Configuration, ProcessError> {
    const QUERY: &str = "SELECT
        c.id, c.channel_id,
        general.stop_threshold AS general_stop_threshold,
        mail.subject AS mail_subject, mail.recipient AS mail_recipient,
        mail.level AS mail_level, mail.interval AS mail_interval,
        notification.topic AS notification_topic,
        notification.level AS notification_level,
        notification.tags AS notification_tags,
        logging.ffmpeg_level AS logging_ffmpeg_level,
        logging.ingest_level AS logging_ingest_level,
        logging.detect_silence AS logging_detect_silence,
        logging.ignore_lines AS logging_ignore,
        processing.mode AS processing_mode,
        CAST(processing.stream_copy AS BIGINT) AS processing_stream_copy,
        processing.stream_copy_audio_track AS processing_stream_copy_audio_track,
        processing.add_logo AS processing_add_logo,
        processing.logo AS processing_logo,
        processing.logo_scale AS processing_logo_scale,
        processing.logo_opacity AS processing_logo_opacity,
        processing.logo_position AS processing_logo_position,
        processing.logo_high_quality AS processing_logo_high_quality,
        processing.graphics_cache_mib AS processing_graphics_cache_mib,
        audio.volume AS processing_volume,
        audio.program_layout AS processing_program_audio_layout,
        audio.loudness_scope AS processing_loudness_scope,
        audio.compressor_ratio AS processing_compressor_ratio,
        audio.compressor_attack_ms AS processing_compressor_attack_ms,
        audio.compressor_hold_ms AS processing_compressor_hold_ms,
        audio.compressor_release_ms AS processing_compressor_release_ms,
        audio.compressor_strong_release_ms AS processing_compressor_strong_release_ms,
        audio.compressor_knee_db AS processing_compressor_knee_db,
        audio.pause_hold_ms AS processing_pause_hold_ms,
        audio.pause_return_delay_ms AS processing_pause_return_delay_ms,
        audio.loudness_output_max_correction_db AS processing_loudness_output_max_correction_db,
        audio.loudness_output_gain_up_db_per_second AS processing_loudness_output_gain_up_db_per_second,
        audio.loudness_output_gain_down_db_per_second AS processing_loudness_output_gain_down_db_per_second,

        audio.compressor_threshold_dbfs AS processing_compressor_threshold_dbfs,
        audio.pause_threshold_dbfs AS processing_pause_threshold_dbfs,
        (audio.loudness_scope != 'off') AS processing_loudness_enable,
        audio.loudness_target_lufs AS processing_loudness_target_lufs,
        audio.loudness_dead_band_lu AS processing_loudness_dead_band_lu,
        audio.loudness_max_gain_db AS processing_loudness_max_gain_db,
        audio.loudness_max_attenuation_db AS processing_loudness_max_attenuation_db,
        audio.loudness_gain_up_db_per_second AS processing_loudness_gain_up_db_per_second,
        audio.loudness_gain_down_db_per_second AS processing_loudness_gain_down_db_per_second,
        audio.loudness_silence_gate_lufs AS processing_loudness_silence_gate_lufs,
        audio.loudness_true_peak_ceiling_dbtp AS processing_loudness_true_peak_ceiling_dbtp,
        processing.vtt_enable AS processing_vtt_enable,
        processing.vtt_dummy AS processing_vtt_dummy,
        processing.vtt_name AS processing_vtt_name,
        processing.vtt_language AS processing_vtt_language,
        processing.vtt_default AS processing_vtt_default,
        playlist.day_start AS playlist_day_start,
        playlist.length AS playlist_length,
        playlist.infinit AS playlist_infinit,
        storage.filler AS storage_filler,
        storage.extensions AS storage_extensions,
        storage.shuffle AS storage_shuffle,
        text.id AS text_preset_id,
        task.enable AS task_enable, task.path AS task_path,
        output.id AS output_id
    FROM config c
    JOIN config_general general ON general.config_id = c.id
    JOIN config_mail mail ON mail.config_id = c.id
    JOIN config_notification notification ON notification.config_id = c.id
    JOIN config_logging logging ON logging.config_id = c.id
    JOIN config_processing processing ON processing.config_id = c.id
    JOIN config_audio audio ON audio.config_id = c.id
    JOIN config_playlist playlist ON playlist.config_id = c.id
    JOIN config_storage storage ON storage.config_id = c.id
    LEFT JOIN config_text_presets text ON text.config_id = c.id AND text.persistent = 1
    JOIN config_task task ON task.config_id = c.id
    JOIN config_output output ON output.id = (SELECT id FROM config_output WHERE config_id = c.id AND (active = 1 OR configured = 1) ORDER BY active DESC, priority, id LIMIT 1)
    WHERE c.channel_id = $1";

    Ok(sqlx::query_as(QUERY).bind(channel).fetch_one(pool).await?)
}

pub async fn insert_configuration(
    connection: &mut AnyConnection,
    channel_id: i32,
    ingest_url: &str,
) -> Result<i32, ProcessError> {
    let config_id: i32 = sqlx::query("INSERT INTO config (channel_id) VALUES ($1) RETURNING id")
        .bind(channel_id)
        .fetch_one(&mut *connection)
        .await?
        .get("id");

    for query in [
        "INSERT INTO config_general (config_id) VALUES ($1)",
        "INSERT INTO config_mail (config_id) VALUES ($1)",
        "INSERT INTO config_notification (config_id) VALUES ($1)",
        "INSERT INTO config_logging (config_id) VALUES ($1)",
        "INSERT INTO config_processing (config_id) VALUES ($1)",
        "INSERT INTO config_audio (config_id) VALUES ($1)",
        "INSERT INTO config_playlist (config_id) VALUES ($1)",
        "INSERT INTO config_storage (config_id) VALUES ($1)",
        "INSERT INTO config_task (config_id) VALUES ($1)",
    ] {
        sqlx::query(query)
            .bind(config_id)
            .execute(&mut *connection)
            .await?;
    }

    sqlx::query(
        "INSERT INTO config_live_input
         (config_id, backend, identifier, takeover_mode)
         VALUES ($1, 'rtmp', $2, 'connection')",
    )
    .bind(config_id)
    .bind(ingest_url)
    .execute(&mut *connection)
    .await?;

    Ok(config_id)
}

pub async fn ingest_port_in_use(
    pool: &AnyPool,
    channel_id: i32,
    port: u16,
) -> Result<bool, ProcessError> {
    live_listener_port_in_use(pool, channel_id, "rtmp", port).await
}

pub async fn live_listener_port_in_use(
    pool: &AnyPool,
    channel_id: i32,
    backend: &str,
    port: u16,
) -> Result<bool, ProcessError> {
    let urls = sqlx::query_scalar::<_, String>(LIVE_LISTENER_URLS_QUERY)
        .bind(channel_id)
        .bind(backend)
        .fetch_all(pool)
        .await?;

    Ok(live_listener_urls_contain_port(&urls, backend, port))
}

const LIVE_LISTENER_URLS_QUERY: &str = "SELECT ingest.identifier FROM config
    JOIN config_live_input ingest ON ingest.config_id = config.id
    WHERE config.channel_id != $1 AND ingest.backend = $2
        AND ingest.takeover_mode = 'connection' AND ingest.enabled = 1";

pub async fn live_listener_port_in_use_on(
    connection: &mut AnyConnection,
    channel_id: i32,
    backend: &str,
    port: u16,
) -> Result<bool, ProcessError> {
    let urls = sqlx::query_scalar::<_, String>(LIVE_LISTENER_URLS_QUERY)
        .bind(channel_id)
        .bind(backend)
        .fetch_all(&mut *connection)
        .await?;

    Ok(live_listener_urls_contain_port(&urls, backend, port))
}

fn live_listener_urls_contain_port(urls: &[String], backend: &str, port: u16) -> bool {
    urls.iter()
        .filter_map(|url| {
            if backend == "rtmp" {
                parse_rtmp_ingest_port(url).ok()
            } else {
                reqwest::Url::parse(url).ok().and_then(|url| url.port())
            }
        })
        .any(|configured_port| configured_port == port)
}

pub async fn update_configuration(
    pool: &AnyPool,
    id: i32,
    mut config: PlayoutConfig,
) -> Result<AnyQueryResult, ProcessError> {
    let mut transaction = begin_channel_update(pool).await?;
    super::save_outputs_on(&mut transaction, id, &mut config).await?;
    let result = update_configuration_on(&mut transaction, id, config).await?;
    transaction.commit().await?;
    Ok(result)
}

pub async fn update_configuration_on(
    connection: &mut AnyConnection,
    id: i32,
    config: PlayoutConfig,
) -> Result<AnyQueryResult, ProcessError> {
    super::source::update_source(connection, id, &config.source).await?;

    sqlx::query("UPDATE config_general SET stop_threshold = $2 WHERE config_id = $1")
        .bind(id)
        .bind(config.general.stop_threshold)
        .execute(&mut *connection)
        .await?;
    sqlx::query("UPDATE config_mail SET subject = $2, recipient = $3, level = $4, interval = $5 WHERE config_id = $1")
        .bind(id).bind(config.mail.subject).bind(config.mail.recipient)
        .bind(config.mail.mail_level.as_str()).bind(config.mail.interval)
        .execute(&mut *connection).await?;
    sqlx::query(
        "UPDATE config_notification SET topic = $2, level = $3, tags = $4 WHERE config_id = $1",
    )
    .bind(id)
    .bind(config.notification.topic)
    .bind(config.notification.level.to_string())
    .bind(config.notification.tags)
    .execute(&mut *connection)
    .await?;
    sqlx::query("UPDATE config_logging SET ffmpeg_level = $2, ingest_level = $3, detect_silence = $4, ignore_lines = $5 WHERE config_id = $1")
        .bind(id).bind(config.logging.ffmpeg_level).bind(config.logging.ingest_level)
        .bind(i64::from(config.logging.detect_silence)).bind(config.logging.ignore_lines.join(";"))
        .execute(&mut *connection).await?;
    sqlx::query("UPDATE config_processing SET mode = $2, add_logo = $3, logo = $4, logo_scale = $5, logo_opacity = $6, logo_position = $7, vtt_enable = $8, vtt_dummy = $9, vtt_name = $10, vtt_language = $11, vtt_default = $12, logo_high_quality = $13, graphics_cache_mib = $14, stream_copy = $15, stream_copy_audio_track = $16 WHERE config_id = $1")
        .bind(id).bind(config.processing.mode.to_string()).bind(i64::from(config.processing.add_logo))
        .bind(config.processing.logo).bind(config.processing.logo_scale)
        .bind(config.processing.logo_opacity).bind(config.processing.logo_position)
        .bind(i64::from(config.processing.vtt_enable)).bind(config.processing.vtt_dummy)
        .bind(config.processing.vtt_name).bind(config.processing.vtt_language)
        .bind(i64::from(config.processing.vtt_default))
        .bind(i64::from(config.processing.logo_high_quality)).bind(i64::from(config.processing.graphics_cache_mib)).bind(i64::from(config.processing.stream_copy)).bind(i64::from(config.processing.stream_copy_audio_track)).execute(&mut *connection).await?;
    update_configuration_audio(&mut *connection, id, &config.audio).await?;
    {
        let listeners = &config.ingest.listeners;
        let existing: Vec<i32> = sqlx::query_scalar(
            "SELECT id FROM config_live_input WHERE config_id = $1
             AND ((backend IN ('rtmp', 'srt') AND takeover_mode = 'connection') OR (backend IN ('ndi', 'decklink') AND takeover_mode = 'manual'))",
        )
        .bind(id)
        .fetch_all(&mut *connection)
        .await?;
        let mut retained = Vec::new();

        for listener in listeners {
            let device = matches!(listener.backend.as_str(), "ndi" | "decklink");
            let mode = if device { "manual" } else { "connection" };
            let listener_id = if listener.id > 0 {
                let result = sqlx::query(
                    "UPDATE config_live_input SET priority = $3, enabled = $4, name = $5,
                     backend = $6, identifier = $7, options = $8, demuxer_options = $9, idle_timeout_ms = $10, auto_takeover = $11, takeover_mode = $12
                     WHERE id = $1 AND config_id = $2
                     AND ((backend IN ('rtmp', 'srt') AND takeover_mode = 'connection') OR (backend IN ('ndi', 'decklink') AND takeover_mode = 'manual'))",
                )
                .bind(listener.id)
                .bind(id)
                .bind(listener.priority)
                .bind(i64::from(listener.enabled))
                .bind(&listener.name)
                .bind(&listener.backend)
                .bind(&listener.identifier)
                .bind(serde_json::to_string(&listener.options)?)
                .bind(serde_json::to_string(&listener.demuxer_options)?)
                .bind(i64::from(listener.idle_timeout_ms))
                .bind(i64::from(listener.auto_takeover && !device))
                .bind(mode)
                .execute(&mut *connection)
                .await?;

                if result.rows_affected() != 1 {
                    return Err(ProcessError::Custom("unknown live listener".to_string()));
                }
                listener.id
            } else {
                sqlx::query_scalar(
                    "INSERT INTO config_live_input
                     (config_id, priority, enabled, name, backend, identifier, options, demuxer_options, idle_timeout_ms, auto_takeover, takeover_mode)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) RETURNING id",
                )
                .bind(id)
                .bind(listener.priority)
                .bind(i64::from(listener.enabled))
                .bind(&listener.name)
                .bind(&listener.backend)
                .bind(&listener.identifier)
                .bind(serde_json::to_string(&listener.options)?)
                .bind(serde_json::to_string(&listener.demuxer_options)?)
                .bind(i64::from(listener.idle_timeout_ms))
                .bind(i64::from(listener.auto_takeover && !device))
                .bind(mode)
                .fetch_one(&mut *connection)
                .await?
            };
            retained.push(listener_id);
        }

        for old_id in existing {
            if !retained.contains(&old_id) {
                sqlx::query("DELETE FROM config_live_input WHERE id = $1 AND config_id = $2")
                    .bind(old_id)
                    .bind(id)
                    .execute(&mut *connection)
                    .await?;
            }
        }
    }

    sqlx::query(
        "UPDATE config_playlist SET day_start = $2, length = $3, infinit = $4 WHERE config_id = $1",
    )
    .bind(id)
    .bind(config.playlist.day_start)
    .bind(config.playlist.length)
    .bind(i64::from(config.playlist.infinit))
    .execute(&mut *connection)
    .await?;
    sqlx::query(
        "UPDATE config_storage SET filler = $2, extensions = $3, shuffle = $4 WHERE config_id = $1",
    )
    .bind(id)
    .bind(config.storage.filler)
    .bind(config.storage.extensions.join(";"))
    .bind(i64::from(config.storage.shuffle))
    .execute(&mut *connection)
    .await?;
    activate_text_preset(connection, id, config.text.preset_id).await?;
    sqlx::query("UPDATE config_task SET enable = $2, path = $3 WHERE config_id = $1")
        .bind(id)
        .bind(i64::from(config.task.enable))
        .bind(config.task.path.to_string_lossy().to_string())
        .execute(&mut *connection)
        .await?;

    activate_output(connection, id, config.output.id).await
}

async fn activate_output(
    connection: &mut AnyConnection,
    config_id: i32,
    output_id: i32,
) -> Result<AnyQueryResult, ProcessError> {
    // Additional selection is persisted in the same transaction by the caller.
    sqlx::query("UPDATE config_output SET priority = 1 WHERE config_id = $1")
        .bind(config_id)
        .execute(&mut *connection)
        .await?;
    let result = sqlx::query(
        "UPDATE config_output SET active = 1, priority = 0 WHERE config_id = $1 AND id = $2",
    )
    .bind(config_id)
    .bind(output_id)
    .execute(&mut *connection)
    .await?;

    if result.rows_affected() != 1 {
        return Err(ProcessError::Custom(format!(
            "Output {output_id} does not belong to config {config_id}"
        )));
    }

    Ok(result)
}

async fn activate_text_preset(
    connection: &mut AnyConnection,
    config_id: i32,
    preset_id: Option<i32>,
) -> Result<(), ProcessError> {
    sqlx::query("UPDATE config_text_presets SET persistent = 0 WHERE config_id = $1")
        .bind(config_id)
        .execute(&mut *connection)
        .await?;

    if let Some(preset_id) = preset_id {
        let result = sqlx::query(
            "UPDATE config_text_presets SET persistent = 1 WHERE config_id = $1 AND id = $2",
        )
        .bind(config_id)
        .bind(preset_id)
        .execute(&mut *connection)
        .await?;
        if result.rows_affected() != 1 {
            return Err(ProcessError::Custom(format!(
                "Text preset {preset_id} does not belong to config {config_id}"
            )));
        }
    }

    Ok(())
}

pub async fn update_configuration_audio<'e, E>(
    executor: E,
    id: i32,
    audio: &Audio,
) -> Result<AnyQueryResult, ProcessError>
where
    E: Executor<'e, Database = Any>,
{
    Ok(sqlx::query("UPDATE config_audio SET volume = $2, loudness_enable = $3, loudness_target_lufs = $4, loudness_dead_band_lu = $5, loudness_max_gain_db = $6, loudness_max_attenuation_db = $7, loudness_gain_up_db_per_second = $8, loudness_gain_down_db_per_second = $9, loudness_silence_gate_lufs = $10, loudness_true_peak_ceiling_dbtp = $11, loudness_scope = $12, compressor_ratio = $13, compressor_threshold_dbfs = $14, pause_threshold_dbfs = $15, compressor_attack_ms = $16, compressor_hold_ms = $17, compressor_release_ms = $18, compressor_strong_release_ms = $19, compressor_knee_db = $20, pause_hold_ms = $21, pause_return_delay_ms = $22, loudness_output_max_correction_db = $23, loudness_output_gain_up_db_per_second = $24, loudness_output_gain_down_db_per_second = $25, program_layout = COALESCE($26, program_layout) WHERE config_id = $1")
        .bind(id).bind(audio.volume).bind(i64::from(audio.loudness_scope != "off"))
        .bind(audio.loudness_target_lufs).bind(audio.loudness_dead_band_lu)
        .bind(audio.loudness_max_gain_db).bind(audio.loudness_max_attenuation_db)
        .bind(audio.loudness_gain_up_db_per_second).bind(audio.loudness_gain_down_db_per_second)
        .bind(audio.loudness_silence_gate_lufs).bind(audio.loudness_true_peak_ceiling_dbtp)
        .bind(&audio.loudness_scope)
        .bind(audio.compressor_ratio)
        .bind(audio.compressor_threshold_dbfs)
        .bind(audio.pause_threshold_dbfs)
        .bind(audio.compressor_attack_ms)
        .bind(audio.compressor_hold_ms)
        .bind(audio.compressor_release_ms)
        .bind(audio.compressor_strong_release_ms)
        .bind(audio.compressor_knee_db)
        .bind(audio.pause_hold_ms)
        .bind(audio.pause_return_delay_ms)
        .bind(audio.loudness_output_max_correction_db)
        .bind(audio.loudness_output_gain_up_db_per_second)
        .bind(audio.loudness_output_gain_down_db_per_second)
        .bind(audio.program_layout.as_deref())
        .execute(executor).await?)
}

pub async fn update_configuration_volume(
    pool: &AnyPool,
    id: i32,
    volume: f64,
) -> Result<AnyQueryResult, ProcessError> {
    Ok(
        sqlx::query("UPDATE config_audio SET volume = $2 WHERE config_id = $1")
            .bind(id)
            .bind(volume)
            .execute(pool)
            .await?,
    )
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::db::handles::{db_migrate, save_outputs_on, select_outputs, select_recording};

    async fn pool() -> AnyPool {
        let pool = crate::db::pool_options()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        db_migrate(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn program_layout_and_srt_audio_modes_round_trip_without_replacing_retained_tracks() {
        use crate::utils::config::{OutputAudioMode, OutputMode, StreamType};

        let pool = pool().await;
        sqlx::raw_sql(
            "UPDATE config_global SET logs = 'assets', playlists = 'assets', public = 'assets', storage = 'assets';
             UPDATE channels SET public = 'assets', playlists = 'assets', storage = 'assets';",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut config = PlayoutConfig::new(&pool, 1, None).await.unwrap();

        config.audio.program_layout = Some("5.1".into());
        config.output.mode = OutputMode::Stream;
        config.output.stream_type = StreamType::Srt;
        config.output.audio_mode = None;
        config.output.audio_tracks = Some(
            [(
                "stereo".into(),
                ff_engine::AudioTrackSettings {
                    language: "deu".into(),
                    ..Default::default()
                },
            )]
            .into(),
        );
        let mut transaction = pool.begin().await.unwrap();

        save_outputs_on(&mut transaction, config.general.id, &mut config)
            .await
            .unwrap();
        transaction.commit().await.unwrap();

        let stored = PlayoutConfig::new(&pool, 1, None).await.unwrap();

        assert_eq!(stored.output.audio_track("stereo").language, "deu");

        config.output.audio_mode = Some(OutputAudioMode::Surround);

        let mut transaction = pool.begin().await.unwrap();

        save_outputs_on(&mut transaction, config.general.id, &mut config)
            .await
            .unwrap();
        update_configuration_audio(&mut *transaction, config.general.id, &config.audio)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE config_output_audio SET title = 'Surround master' WHERE output_id = $1",
        )
        .bind(config.output.id)
        .execute(&mut *transaction)
        .await
        .unwrap();
        transaction.commit().await.unwrap();

        let mut restored = PlayoutConfig::new(&pool, 1, None).await.unwrap();

        assert_eq!(restored.audio.program_layout.as_deref(), Some("5.1"));
        assert_eq!(restored.output.audio_mode, Some(OutputAudioMode::Surround));

        restored.output.audio_mode = Some(OutputAudioMode::StereoAndSurround);
        restored
            .output
            .audio_tracks
            .get_or_insert_with(Default::default)
            .insert(
                "stereo".into(),
                ff_engine::AudioTrackSettings {
                    language: "deu".into(),
                    codec: Some("aac".into()),
                    bitrate: Some(160_000),
                    encoder_options: Some([("aac_coder".into(), "fast".into())].into()),
                    channel_map: [("FL".into(), "FC".into())].into(),
                    ..Default::default()
                },
            );
        let mut transaction = pool.begin().await.unwrap();

        save_outputs_on(&mut transaction, restored.general.id, &mut restored)
            .await
            .unwrap();
        transaction.commit().await.unwrap();

        let restored = PlayoutConfig::new(&pool, 1, None).await.unwrap();
        let tracks: Vec<(String, i64, String)> = sqlx::query_as(
            "SELECT channel_layout, default_track, title FROM config_output_audio
             WHERE output_id = $1 ORDER BY position",
        )
        .bind(restored.output.id)
        .fetch_all(&pool)
        .await
        .unwrap();

        assert_eq!(
            restored.output.audio_mode,
            Some(OutputAudioMode::StereoAndSurround)
        );
        let stereo = restored.output.audio_track("stereo");
        assert_eq!(stereo.language, "deu");
        assert_eq!(stereo.bitrate, Some(160_000));
        assert_eq!(stereo.encoder_options.unwrap()["aac_coder"], "fast");
        assert_eq!(stereo.channel_map["FL"], "FC");
        assert_eq!(
            tracks,
            [
                ("stereo".into(), 1, "".into()),
                ("5.1".into(), 0, "Surround master".into()),
            ]
        );
    }

    #[tokio::test]
    async fn save_outputs_rejects_a_missing_program_audio_track() {
        use crate::utils::config::{Output, OutputAudioMode};

        let pool = pool().await;
        let output = select_outputs(&pool, 1)
            .await
            .unwrap()
            .into_iter()
            .find(|output| output.active)
            .map(Output::from_record)
            .unwrap();
        let mut config = PlayoutConfig {
            output,
            ..Default::default()
        };

        sqlx::query(
            "INSERT INTO config_output_audio (output_id, position, source)
             VALUES ($1, 0, 'external')",
        )
        .bind(config.output.id)
        .execute(&pool)
        .await
        .unwrap();

        config.output.audio_mode = Some(OutputAudioMode::Stereo);
        config.output.audio_tracks = Some(
            [(
                "stereo".into(),
                ff_engine::AudioTrackSettings {
                    title: "Main audio".into(),
                    ..Default::default()
                },
            )]
            .into(),
        );
        let mut transaction = pool.begin().await.unwrap();
        let error = save_outputs_on(&mut transaction, 1, &mut config)
            .await
            .unwrap_err();

        assert!(error.to_string().contains("Could not update audio track"));
    }

    #[tokio::test]
    async fn graphics_processing_migration_defaults_and_configuration_round_trip() {
        let pool = pool().await;
        let initial = select_configuration(&pool, 1).await.unwrap();
        assert!(initial.processing_logo_high_quality);
        assert_eq!(initial.processing_graphics_cache_mib, 128);
        sqlx::raw_sql("UPDATE config_global SET logs = 'assets', playlists = 'assets', public = 'assets', storage = 'assets';
            UPDATE channels SET public = 'assets', playlists = 'assets', storage = 'assets';")
            .execute(&pool).await.unwrap();
        let mut config = PlayoutConfig::new(&pool, 1, None).await.unwrap();
        config.processing.logo_high_quality = false;
        config.processing.graphics_cache_mib = 1024;
        update_configuration(&pool, 1, config).await.unwrap();
        let restored = PlayoutConfig::new(&pool, 1, None).await.unwrap();
        assert!(!restored.processing.logo_high_quality);
        assert_eq!(restored.processing.graphics_cache_mib, 1024);
    }

    #[tokio::test]
    async fn idle_timeout_migration_preserves_listeners_and_defaults_to_two_seconds() {
        let pool = crate::db::pool_options()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../../migrations/sqlite")
            .run_to(5, &pool)
            .await
            .unwrap();
        let before: Vec<(i32, String, String)> =
            sqlx::query_as("SELECT id, identifier, options FROM config_live_input ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert!(!before.is_empty());
        db_migrate(&pool).await.unwrap();
        let after: Vec<(i32, String, String)> =
            sqlx::query_as("SELECT id, identifier, options FROM config_live_input ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(before, after);
        let timeouts: Vec<i64> =
            sqlx::query_scalar("SELECT idle_timeout_ms FROM config_live_input")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert!(timeouts.iter().all(|timeout| *timeout == 2000));
        assert!(
            sqlx::query("UPDATE config_live_input SET idle_timeout_ms = 0")
                .execute(&pool)
                .await
                .is_err()
        );
        assert!(
            sqlx::query("UPDATE config_live_input SET idle_timeout_ms = 4294967296")
                .execute(&pool)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn loudness_migration_preserves_existing_scope_and_defaults_new_rows_to_all() {
        let pool = crate::db::pool_options()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../../migrations/sqlite")
            .run_to(4, &pool)
            .await
            .unwrap();
        sqlx::query("UPDATE config_audio SET live_loudness_enable = 1 WHERE config_id = 1")
            .execute(&pool)
            .await
            .unwrap();
        db_migrate(&pool).await.unwrap();
        let scopes: Vec<(i32, String)> =
            sqlx::query_as("SELECT config_id, loudness_scope FROM config_audio ORDER BY config_id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(scopes[0].1, "live");
        assert!(scopes.iter().skip(1).all(|(_, scope)| scope == "off"));
        // Reinsert an existing row using only its key, as channel creation does.
        sqlx::query("DELETE FROM config_audio WHERE config_id = 1")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO config_audio (config_id) VALUES (1)")
            .execute(&pool)
            .await
            .unwrap();
        let config = select_configuration(&pool, 1).await.unwrap();
        assert_eq!(config.processing_loudness_scope, "all");
        assert_eq!(config.processing_compressor_ratio, 3.0);
        assert_eq!(config.processing_compressor_attack_ms, 5.0);
        assert_eq!(config.processing_compressor_hold_ms, 100.0);
        assert_eq!(config.processing_compressor_release_ms, 1200.0);
        assert_eq!(config.processing_compressor_strong_release_ms, 500.0);
        assert_eq!(config.processing_compressor_knee_db, 6.0);
        assert_eq!(config.processing_pause_hold_ms, 300.0);
        assert_eq!(config.processing_pause_return_delay_ms, 2000.0);
        assert_eq!(config.processing_loudness_output_max_correction_db, 3.0);
        assert_eq!(config.processing_loudness_output_gain_up_db_per_second, 0.1);
        assert_eq!(
            config.processing_loudness_output_gain_down_db_per_second,
            0.25
        );

        assert_eq!(config.processing_compressor_threshold_dbfs, -26.0);
        assert_eq!(config.processing_pause_threshold_dbfs, -55.0);
    }

    #[tokio::test]
    async fn migration_preserves_non_default_configuration_data() {
        let pool = crate::db::pool_options()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        // Seed the last schema before configuration splitting, then let the
        // regular migrator apply every later migration.
        sqlx::migrate!("../../migrations/sqlite")
            .run_to(2, &pool)
            .await
            .unwrap();
        sqlx::raw_sql(
            "UPDATE configurations SET general_stop_threshold = 17.5,
                mail_subject = 'Migrated subject', logging_ignore = 'custom warning',
                processing_logo = 'custom/logo.png', ingest_enable = 1,
                ingest_url = 'rtmp://127.0.0.1:1940/live/test',
                playlist_length = '12:00:00', storage_filler = 'custom/filler.mp4',
                text_preset_id = 4, task_enable = 1, task_path = '/opt/task', output_id = 2;
             UPDATE audio_config SET volume = 0.42, live_loudness_enable = 1,
                live_loudness_target_lufs = -19.0, live_loudness_dead_band_lu = 0.75,
                live_loudness_max_gain_db = 5.0, live_loudness_max_attenuation_db = -9.0,
                live_loudness_gain_up_db_per_second = 0.2, live_loudness_gain_down_db_per_second = 1.5,
                live_loudness_silence_gate_lufs = -58.0, live_loudness_true_peak_ceiling_dbtp = -2.0;
             UPDATE outputs SET width = 1920, height = 1080 WHERE id = 2;
             UPDATE recordings SET enabled = 1, source = 'encode', width = 640, height = 360;",
        )
        .execute(&pool)
        .await
        .unwrap();
        db_migrate(&pool).await.unwrap();
        let config = select_configuration(&pool, 1).await.unwrap();
        assert_eq!(config.general_stop_threshold, 17.5);
        assert_eq!(config.mail_subject, "Migrated subject");
        assert_eq!(config.notification_level, "FATAL");
        assert_eq!(config.logging_ignore, "custom warning");
        assert_eq!(config.processing_logo, "custom/logo.png");
        assert_eq!(config.processing_volume, 0.42);
        assert!(config.processing_loudness_enable);
        assert_eq!(config.processing_loudness_scope, "live");
        assert_eq!(config.processing_loudness_target_lufs, -19.0);
        assert_eq!(config.processing_loudness_dead_band_lu, 0.75);
        assert_eq!(config.processing_loudness_max_gain_db, 5.0);
        assert_eq!(config.processing_loudness_max_attenuation_db, -9.0);
        assert_eq!(config.processing_loudness_gain_up_db_per_second, 0.2);
        assert_eq!(config.processing_loudness_gain_down_db_per_second, 1.5);
        assert_eq!(config.processing_loudness_silence_gate_lufs, -58.0);
        assert_eq!(config.processing_loudness_true_peak_ceiling_dbtp, -2.0);
        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('config_audio')")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert!(
            !columns
                .iter()
                .any(|name| name.starts_with("live_loudness_"))
        );

        let migrated_listener: (i64, String, i32) = sqlx::query_as(
            "SELECT enabled, identifier, priority FROM config_live_input
             WHERE config_id = $1 AND backend = 'rtmp' AND takeover_mode = 'connection'",
        )
        .bind(config.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(migrated_listener.0, 1);
        assert_eq!(migrated_listener.1, "rtmp://127.0.0.1:1940/live/test");
        assert_eq!(migrated_listener.2, 100);
        assert_eq!(config.playlist_length, "12:00:00");
        assert_eq!(config.storage_filler, "custom/filler.mp4");
        assert_eq!(config.text_preset_id, Some(4));
        assert!(config.task_enable);
        assert_eq!(config.task_path, "/opt/task");
        assert_eq!(config.output_id, 2);

        let output = select_outputs(&pool, 1)
            .await
            .unwrap()
            .into_iter()
            .find(|output| output.id == 2)
            .unwrap();
        assert_eq!((output.width, output.height), (1920, 1080));
        let recording = select_recording(&pool, 1).await.unwrap();
        assert!(recording.enabled);
        assert_eq!(recording.source, "encode");
        assert_eq!((recording.width, recording.height), (640, 360));

        let old_tables: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN
             ('global', 'roles', 'user', 'user_channels', 'refresh_tokens',
              'outputs', 'configurations', 'audio_config', 'recordings', 'text_presets',
              'config_ingest')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(old_tables, 0);
    }

    #[tokio::test]
    async fn migration_preserves_selection_and_allows_parallel_outputs() {
        let pool = pool().await;
        let active: Vec<i32> =
            sqlx::query_scalar("SELECT id FROM config_output WHERE config_id = 1 AND active = 1")
                .fetch_all(&pool)
                .await
                .unwrap();

        assert_eq!(active, [1]);
        sqlx::query("UPDATE config_output SET active = 1 WHERE id = 2")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(select_configuration(&pool, 1).await.unwrap().output_id, 1);
    }

    #[tokio::test]
    async fn future_pipeline_configuration_has_safe_defaults_and_audio_tracks_are_ordered() {
        let pool = pool().await;
        let output_id: i32 =
            sqlx::query_scalar("SELECT id FROM config_output WHERE config_id = 1 AND active = 1")
                .fetch_one(&pool)
                .await
                .unwrap();

        let output_options: (String, String, String, String, String) = sqlx::query_as(
            "SELECT audio_options, protocol_options, device_backend, device_identifier, device_options
             FROM config_output WHERE id = $1",
        )
        .bind(output_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            output_options,
            (
                "{}".to_string(),
                "{}".to_string(),
                String::new(),
                String::new(),
                "{}".to_string(),
            )
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT program_layout FROM config_audio WHERE config_id = 1",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "stereo"
        );
        assert_eq!(
            sqlx::query_as::<_, (String, String)>(
                "SELECT demuxer_options, protocol_options FROM config_source WHERE config_id = 1",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            ("{}".to_string(), "{}".to_string())
        );

        let rtmp_input: (i64, String, String, String) = sqlx::query_as(
            "SELECT enabled, backend, identifier, takeover_mode
             FROM config_live_input
             WHERE config_id = 1 AND backend = 'rtmp' AND takeover_mode = 'connection'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            rtmp_input,
            (
                0,
                "rtmp".to_string(),
                "rtmp://127.0.0.1:1936/live/stream".to_string(),
                "connection".to_string(),
            )
        );

        let live_input: (i64, String, f64, f64) = sqlx::query_as(
            "INSERT INTO config_live_input (config_id, priority, backend)
             VALUES (1, 50, 'ndi')
             RETURNING enabled, takeover_mode, signal_loss_grace_seconds, max_duration_seconds",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(live_input, (0, "manual".to_string(), 5.0, 0.0));
        let ndi_id: i32 = sqlx::query_scalar(
            "SELECT id FROM config_live_input WHERE config_id = 1 AND backend = 'ndi'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(
            sqlx::query(
                "INSERT INTO config_live_input (config_id, priority, backend) VALUES (1, 101, 'ndi')"
            )
            .execute(&pool)
            .await
            .is_err()
        );
        assert!(
            sqlx::query("UPDATE config_live_input SET priority = 101 WHERE id = $1")
                .bind(ndi_id)
                .execute(&pool)
                .await
                .is_err()
        );
        sqlx::query("UPDATE config_live_input SET priority = 100 WHERE id = $1")
            .bind(ndi_id)
            .execute(&pool)
            .await
            .unwrap();

        sqlx::query(
            "INSERT INTO config_live_input (config_id, backend, takeover_mode)
             VALUES (1, 'rtmp', 'connection')",
        )
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO config_output_audio (output_id, position, language, channel_layout)
             VALUES ($1, 0, 'deu', '5.1')",
        )
        .bind(output_id)
        .execute(&pool)
        .await
        .unwrap();
        assert!(
            sqlx::query("INSERT INTO config_output_audio (output_id, position) VALUES ($1, 0)")
                .bind(output_id)
                .execute(&pool)
                .await
                .is_err()
        );
        sqlx::query(
            "INSERT INTO config_output_audio (output_id, position, default_track)
             VALUES ($1, 1, 1)",
        )
        .bind(output_id)
        .execute(&pool)
        .await
        .unwrap();
        assert!(
            sqlx::query(
                "INSERT INTO config_output_audio (output_id, position, default_track)
                 VALUES ($1, 2, 1)",
            )
            .bind(output_id)
            .execute(&pool)
            .await
            .is_err()
        );
        sqlx::query("INSERT INTO config_output_audio (output_id, position) VALUES ($1, 2)")
            .bind(output_id)
            .execute(&pool)
            .await
            .unwrap();

        let transient_output_id: i32 = sqlx::query_scalar(
            "INSERT INTO config_output (config_id, name) VALUES (1, 'test') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO config_output_audio (output_id, position, default_track)
             VALUES ($1, 0, 1)",
        )
        .bind(transient_output_id)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("DELETE FROM config_output WHERE id = $1")
            .bind(transient_output_id)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM config_output_audio WHERE output_id = $1",
            )
            .bind(transient_output_id)
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn output_selection_is_switched_atomically() {
        let pool = pool().await;
        let mut transaction = pool.begin().await.unwrap();
        activate_output(&mut transaction, 1, 2).await.unwrap();
        transaction.commit().await.unwrap();
        assert_eq!(select_configuration(&pool, 1).await.unwrap().output_id, 2);

        let mut transaction = pool.begin().await.unwrap();
        assert!(
            activate_output(&mut transaction, 1, i32::MAX)
                .await
                .is_err()
        );
        transaction.rollback().await.unwrap();
        assert_eq!(select_configuration(&pool, 1).await.unwrap().output_id, 2);
    }

    #[tokio::test]
    async fn text_preset_selection_is_unique_and_can_be_cleared() {
        let pool = pool().await;
        assert_eq!(
            select_configuration(&pool, 1).await.unwrap().text_preset_id,
            None
        );

        let mut transaction = pool.begin().await.unwrap();
        activate_text_preset(&mut transaction, 1, Some(1))
            .await
            .unwrap();
        transaction.commit().await.unwrap();
        assert_eq!(
            select_configuration(&pool, 1).await.unwrap().text_preset_id,
            Some(1)
        );
        assert!(
            sqlx::query("UPDATE config_text_presets SET persistent = 1 WHERE id = 2")
                .execute(&pool)
                .await
                .is_err()
        );

        let mut transaction = pool.begin().await.unwrap();
        activate_text_preset(&mut transaction, 1, None)
            .await
            .unwrap();
        transaction.commit().await.unwrap();
        assert_eq!(
            select_configuration(&pool, 1).await.unwrap().text_preset_id,
            None
        );
    }

    #[tokio::test]
    async fn complete_configuration_update_rolls_back_all_topics_on_error() {
        let pool = pool().await;
        sqlx::raw_sql(
            "UPDATE config_global SET logs = 'assets', playlists = 'assets',
                public = 'assets', storage = 'assets';
             UPDATE channels SET public = 'assets', playlists = 'assets', storage = 'assets';",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut config = PlayoutConfig::new(&pool, 1, None).await.unwrap();
        let original = select_configuration(&pool, 1).await.unwrap();
        config.general.stop_threshold = 23.5;
        config.mail.subject = "Should roll back".to_string();
        config.notification.topic = "should-roll-back".to_string();
        config.audio.volume = 0.25;
        config.output.id = i32::MAX;

        assert!(update_configuration(&pool, 1, config).await.is_err());
        let unchanged = select_configuration(&pool, 1).await.unwrap();
        assert_eq!(
            unchanged.general_stop_threshold,
            original.general_stop_threshold
        );
        assert_eq!(unchanged.mail_subject, original.mail_subject);
        assert_eq!(unchanged.notification_topic, original.notification_topic);
        assert_eq!(unchanged.processing_volume, original.processing_volume);
        assert_eq!(unchanged.output_id, original.output_id);
    }

    #[tokio::test]
    async fn live_listener_configuration_recreates_a_missing_listener_row() {
        let pool = pool().await;
        sqlx::raw_sql(
            "UPDATE config_global SET logs = 'assets', playlists = 'assets',
                public = 'assets', storage = 'assets';
             UPDATE channels SET public = 'assets', playlists = 'assets', storage = 'assets';",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut config = PlayoutConfig::new(&pool, 1, None).await.unwrap();

        sqlx::query(
            "DELETE FROM config_live_input
             WHERE config_id = 1 AND backend = 'rtmp' AND takeover_mode = 'connection'",
        )
        .execute(&pool)
        .await
        .unwrap();
        config.ingest.listeners = vec![crate::utils::config::LiveInput {
            enabled: true,
            backend: "rtmp".to_string(),
            identifier: "rtmp://127.0.0.1:1940/live/recreated".to_string(),
            ..Default::default()
        }];
        update_configuration(&pool, 1, config).await.unwrap();

        let restored = PlayoutConfig::new(&pool, 1, None).await.unwrap();
        assert!(restored.ingest.listeners[0].enabled);
        assert_eq!(
            restored.ingest.listeners[0].identifier,
            "rtmp://127.0.0.1:1940/live/recreated"
        );
    }

    #[tokio::test]
    async fn multiple_live_listeners_roundtrip_without_changing_the_rtmp_id() {
        let pool = pool().await;
        sqlx::raw_sql(
            "UPDATE config_global SET logs = 'assets', playlists = 'assets',
                public = 'assets', storage = 'assets';
             UPDATE channels SET public = 'assets', playlists = 'assets', storage = 'assets';",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO config_live_input (config_id, backend, takeover_mode)
             VALUES (1, 'ndi', 'manual')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut config = PlayoutConfig::new(&pool, 1, None).await.unwrap();
        let listeners = &mut config.ingest.listeners;
        let rtmp_id = listeners[0].id;
        listeners[0].enabled = true;
        listeners[0].priority = 10;
        listeners[0].idle_timeout_ms = 2500;
        listeners[0].auto_takeover = false;
        listeners[0]
            .demuxer_options
            .insert("format".to_string(), "live_flv".to_string());
        listeners.push(crate::utils::config::LiveInput {
            enabled: true,
            backend: "srt".to_string(),
            identifier: "srt://127.0.0.1:9000".to_string(),
            priority: 20,
            idle_timeout_ms: 5000,
            options: std::collections::BTreeMap::from([
                ("passphrase".to_string(), "secret-passphrase".to_string()),
                ("pbkeylen".to_string(), "16".to_string()),
            ]),
            demuxer_options: std::collections::BTreeMap::from([
                ("format".to_string(), "mpegts".to_string()),
                ("scan_all_pmts".to_string(), "1".to_string()),
            ]),
            ..Default::default()
        });
        update_configuration(&pool, 1, config).await.unwrap();

        let mut restored = PlayoutConfig::new(&pool, 1, None).await.unwrap();
        let listeners = &restored.ingest.listeners;
        assert_eq!(listeners.len(), 3);
        assert_eq!(listeners[2].backend, "ndi");
        assert!(!listeners[2].auto_takeover);
        assert_eq!(listeners[0].backend, "srt");
        assert!(listeners[0].auto_takeover);
        assert!(!listeners[1].auto_takeover);
        assert_eq!(listeners[0].idle_timeout_ms, 5000);
        assert_eq!(listeners[1].idle_timeout_ms, 2500);
        assert_eq!(listeners[0].options["passphrase"], "secret-passphrase");
        assert_eq!(listeners[0].demuxer_options["format"], "mpegts");
        assert_eq!(listeners[0].demuxer_options["scan_all_pmts"], "1");
        assert_eq!(listeners[1].id, rtmp_id);
        assert_eq!(listeners[1].priority, 10);
        assert_eq!(listeners[1].demuxer_options["format"], "live_flv");

        restored
            .ingest
            .listeners
            .retain(|listener| listener.backend == "rtmp");
        update_configuration(&pool, 1, restored).await.unwrap();
        let final_config = PlayoutConfig::new(&pool, 1, None).await.unwrap();
        assert_eq!(final_config.ingest.listeners[0].id, rtmp_id);
        let ndi_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM config_live_input WHERE config_id = 1 AND backend = 'ndi'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(ndi_count, 0);
    }

    #[tokio::test]
    async fn listener_port_check_uses_the_saving_transaction() {
        let pool = pool().await;
        sqlx::query("INSERT INTO channels (id, name, preview_url) VALUES (2, 'Other', '')")
            .execute(&pool)
            .await
            .unwrap();
        let other_config_id: i32 =
            sqlx::query_scalar("INSERT INTO config (channel_id) VALUES (2) RETURNING id")
                .fetch_one(&pool)
                .await
                .unwrap();
        sqlx::query(
            "INSERT INTO config_live_input (config_id, enabled, backend, identifier, takeover_mode)
             VALUES ($1, 1, 'srt', 'srt://127.0.0.1:9000', 'connection')",
        )
        .bind(other_config_id)
        .execute(&pool)
        .await
        .unwrap();
        let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();

        assert!(
            live_listener_port_in_use_on(&mut transaction, 1, "srt", 9000)
                .await
                .unwrap()
        );
        assert!(
            !live_listener_port_in_use_on(&mut transaction, 2, "srt", 9000)
                .await
                .unwrap()
        );
        transaction.rollback().await.unwrap();
    }
}
