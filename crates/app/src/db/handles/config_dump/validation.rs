use std::collections::{BTreeMap, BTreeSet};

use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::db::storage::{self, Connection, Row};
use crate::{
    db::models::{ConfigDump, GraphicAppointment},
    utils::{config::ProgramFormat, errors::ProcessError},
};

use super::{FORMAT, SQLITE_DUMP_VERSION, VERSION, invalid, tables};

async fn columns(
    connection: &mut Connection,
    table: &str,
) -> Result<BTreeMap<String, (String, bool)>, ProcessError> {
    let records = storage::query(format!("PRAGMA table_info(\"{table}\")"))
        .fetch_all(connection)
        .await?;

    Ok(records
        .into_iter()
        .filter_map(|row| {
            let name: String = row.get("name");

            (!tables::omitted(table, &name)).then(|| {
                let required = row.get::<i64, _>("notnull") != 0 || row.get::<i64, _>("pk") != 0;

                (name, (row.get("type"), required))
            })
        })
        .collect())
}

pub(super) async fn validate(
    connection: &mut Connection,
    dump: &ConfigDump,
) -> Result<(), ProcessError> {
    if dump.format != FORMAT || !matches!(dump.version, SQLITE_DUMP_VERSION | VERSION) {
        return Err(invalid("Unsupported settings dump format or version"));
    }

    let expected: BTreeSet<_> = tables::TABLES
        .iter()
        .map(|table| (*table).to_owned())
        .collect();

    if dump.tables.keys().cloned().collect::<BTreeSet<_>>() != expected {
        return Err(invalid("Settings dump contains missing or unknown tables"));
    }

    for (table, rows) in &dump.tables {
        let columns = columns(connection, table).await?;
        let names: BTreeSet<_> = columns.keys().collect();

        for row in rows {
            if row.keys().collect::<BTreeSet<_>>() != names {
                return Err(invalid(format!("Invalid fields in settings table {table}")));
            }

            for (name, value) in row {
                let (kind, required) = &columns[name];
                let valid = if value.is_null() {
                    !required
                } else {
                    match kind.as_str() {
                        "INTEGER" | "BOOLEAN" => value.as_i64().is_some(),
                        "REAL" => value.as_f64().is_some(),
                        "TEXT" => value.is_string(),
                        _ => false,
                    }
                };

                if !valid {
                    return Err(invalid(format!("Invalid value type in {table}.{name}")));
                }

                if name == "id"
                    && value
                        .as_i64()
                        .is_some_and(|id| !(1..=i64::from(i32::MAX)).contains(&id))
                {
                    return Err(invalid(format!("Invalid settings record ID in {table}")));
                }
            }
        }
    }

    if dump.tables["channels"].is_empty() {
        return Err(invalid("Settings dump contains no channels"));
    }

    validate_media_paths(dump)?;
    validate_structured_settings(dump)?;
    validate_relationships(dump)?;
    validate_encoding_dependencies(dump)?;

    if dump.tables["config_global"].len() != 1 || dump.tables["config_global"][0]["id"] != 1 {
        return Err(invalid(
            "Settings dump must contain exactly one global settings record",
        ));
    }

    Ok(())
}

fn validate_media_paths(dump: &ConfigDump) -> Result<(), ProcessError> {
    use crate::db::handles::media_catalog::{
        valid_excluded_folder, valid_filename, valid_relative_path,
    };

    if dump.tables["media_sources"].iter().any(|row| {
        !row["path"]
            .as_str()
            .is_some_and(|path| path == "." || valid_relative_path(path))
    }) {
        return Err(invalid("Invalid media source folder"));
    }
    for row in &dump.tables["config_media"] {
        let folders: Vec<String> =
            serde_json::from_str(row["excluded_folders"].as_str().unwrap_or_default())
                .map_err(|_| invalid("Invalid media import exclusions"))?;
        if folders.len() > 100 || folders.iter().any(|folder| !valid_excluded_folder(folder)) {
            return Err(invalid("Invalid media import exclusions"));
        }
    }

    let sources: BTreeMap<_, _> = dump.tables["media_sources"]
        .iter()
        .filter_map(|row| Some((row["id"].as_i64()?, row["channel_id"].as_i64()?)))
        .collect();
    let series: BTreeMap<_, _> = dump.tables["media_series"]
        .iter()
        .filter_map(|row| Some((row["id"].as_i64()?, row["channel_id"].as_i64()?)))
        .collect();

    let categories: BTreeMap<_, _> = dump.tables["media_categories"]
        .iter()
        .filter_map(|row| Some((row["id"].as_i64()?, row["channel_id"].as_i64()?)))
        .collect();

    let files: BTreeMap<_, _> = dump.tables["media_files"]
        .iter()
        .filter_map(|row| {
            Some((
                row["id"].as_i64()?,
                *sources.get(&row["source_id"].as_i64()?)?,
            ))
        })
        .collect();
    use crate::db::handles::playlists::{
        ProgramBlock, Schedule, ScheduledClip, validate_blocks, validate_date,
    };

    for row in &dump.tables["schedule_templates"] {
        let slots =
            serde_json::from_str::<Vec<crate::db::models::schedule_templates::TemplateSlot>>(
                row["slots"].as_str().unwrap_or_default(),
            )
            .map_err(|error| invalid(format!("Invalid weekly template: {error}")))?;
        crate::db::handles::schedule_templates::validate(
            row["name"].as_str().unwrap_or_default(),
            &slots,
        )
        .map_err(|error| invalid(error.to_string()))?;
    }

    let mut archives = BTreeMap::new();
    for row in &dump.tables["media_archive"] {
        if !row["path"]
            .as_str()
            .is_some_and(|path| path == "." || valid_relative_path(path))
            || !row["filename"].as_str().is_some_and(valid_filename)
            || !row["attributes"].as_str().is_some_and(|text| {
                serde_json::from_str::<Value>(text).is_ok_and(|value| value.is_object())
            })
        {
            return Err(invalid("Invalid archived media"));
        }
        if let (Some(id), Some(channel)) = (row["id"].as_i64(), row["channel_id"].as_i64()) {
            archives.insert(id, channel);
        }
    }

    for row in &dump.tables["playout_airings"] {
        if let Some(id) = row["media_archive_id"].as_i64()
            && (!row["media_file_id"].is_null()
                || archives.get(&id).copied() != row["channel_id"].as_i64())
        {
            return Err(invalid("Invalid airing archive reference"));
        }
        if let Some(file) = row["media_file_id"].as_i64()
            && files.get(&file).copied() != row["channel_id"].as_i64()
        {
            return Err(invalid("Airing media must belong to the same channel"));
        }
    }

    let mut schedules = BTreeMap::new();

    for row in &dump.tables["playlists"] {
        let date = row["date"].as_str().unwrap_or_default();
        validate_date(date).map_err(|error| invalid(error.to_string()))?;
        if let (Some(id), Some(channel)) = (row["id"].as_i64(), row["channel_id"].as_i64()) {
            schedules.insert(id, (channel, Schedule::default(), Vec::new()));
        }
    }

    for row in &dump.tables["playlist_blocks"] {
        let Some((_, schedule, _)) = row["playlist_id"]
            .as_i64()
            .and_then(|id| schedules.get_mut(&id))
        else {
            return Err(invalid("Program block is missing its playlist"));
        };
        schedule.blocks.push(ProgramBlock {
            id: row["id"].as_str().unwrap_or_default().into(),
            title: row["title"].as_str().unwrap_or_default().into(),
        });
    }

    for row in &dump.tables["playlist_items"] {
        let Some((channel, _, items)) = row["playlist_id"]
            .as_i64()
            .and_then(|id| schedules.get_mut(&id))
        else {
            return Err(invalid("Playlist item is missing its playlist"));
        };
        let media_file_id = row["media_file_id"].as_i64();
        let audio_file_id = row["audio_file_id"].as_i64();
        let media_archive_id = row["media_archive_id"].as_i64();
        let audio_archive_id = row["audio_archive_id"].as_i64();
        for (file, archive) in [
            (media_file_id, media_archive_id),
            (audio_file_id, audio_archive_id),
        ] {
            if let Some(id) = archive
                && (file.is_some() || archives.get(&id) != Some(channel))
            {
                return Err(invalid("Invalid playlist archive reference"));
            }
        }
        for file in [media_file_id, audio_file_id].into_iter().flatten() {
            if files.get(&file) != Some(channel) {
                return Err(invalid(
                    "Playlist media must belong to the same channel as the playlist",
                ));
            }
        }

        let position = row["position"]
            .as_i64()
            .filter(|position| *position >= 0)
            .ok_or_else(|| invalid("Invalid playlist item position"))?;
        let item_id = row["id"]
            .as_str()
            .filter(|id| uuid::Uuid::parse_str(id).is_ok())
            .ok_or_else(|| invalid("Invalid playlist item ID"))?;
        let clip = serde_json::from_str(row["clip"].as_str().unwrap_or_default())
            .map_err(|error| invalid(format!("Invalid playlist clip: {error}")))?;

        items.push((
            position,
            ScheduledClip {
                item_id: Some(item_id.to_owned()),
                block_id: row["block_id"].as_str().map(str::to_owned),
                media_file_id,
                audio_file_id,
                media_archive_id,
                audio_archive_id,
                media_name: None,
                media_description: None,
                warnings: Vec::new(),
                clip,
            },
        ));
    }

    for (_, mut schedule, mut items) in schedules.into_values() {
        items.sort_unstable_by_key(|(position, _)| *position);
        schedule.program = items.into_iter().map(|(_, item)| item).collect();
        if schedule.program.is_empty() {
            return Err(invalid("Database playlist has no clips"));
        }
        validate_blocks(&schedule).map_err(|error| invalid(error.to_string()))?;
    }

    for file in &dump.tables["media_files"] {
        if let Some(id) = file["category_id"].as_i64()
            && (!categories.contains_key(&id)
                || categories.get(&id)
                    != file["source_id"].as_i64().and_then(|id| sources.get(&id)))
        {
            return Err(invalid(
                "Media category must belong to the same channel as its source",
            ));
        }
        if !file["filename"].as_str().is_some_and(valid_filename) {
            return Err(invalid("Invalid media filename"));
        }
        for field in ["created_at", "modified_at", "updated_at", "missing_since"] {
            if let Some(date) = file[field].as_i64()
                && jiff::Timestamp::from_millisecond(date).is_err()
            {
                return Err(invalid(format!("Invalid media timestamp in {field}")));
            }
        }
        if let Some(id) = file["series_id"].as_i64()
            && (!series.contains_key(&id)
                || series.get(&id) != file["source_id"].as_i64().and_then(|id| sources.get(&id)))
        {
            return Err(invalid(
                "Media series must belong to the same channel as its source",
            ));
        }
        for (field, dir) in [
            ("thumbnail_path", "00-thumbnails/"),
            ("sprite_vtt_path", "00-sprites/"),
        ] {
            if let Some(path) = file[field].as_str()
                && !(path.starts_with(dir) && valid_relative_path(path))
            {
                return Err(invalid(format!("Invalid media preview path in {field}")));
            }
        }
    }

    Ok(())
}

fn validate_relationships(dump: &ConfigDump) -> Result<(), ProcessError> {
    let channel_ids: BTreeSet<_> = dump.tables["channels"]
        .iter()
        .filter_map(|row| row["id"].as_i64())
        .collect();
    let configured: BTreeSet<_> = dump.tables["config"]
        .iter()
        .filter_map(|row| row["channel_id"].as_i64())
        .collect();
    let configs: BTreeSet<_> = dump.tables["config"]
        .iter()
        .filter_map(|row| row["id"].as_i64())
        .collect();

    if channel_ids != configured || dump.tables["config"].len() != channel_ids.len() {
        return Err(invalid("Each channel must have exactly one configuration"));
    }

    for table in [
        "config_general",
        "config_mail",
        "config_notification",
        "config_logging",
        "config_processing",
        "config_audio",
        "config_playlist",
        "config_storage",
        "config_task",
        "config_source",
        "config_recording",
    ] {
        let rows = &dump.tables[table];
        let present: BTreeSet<_> = rows
            .iter()
            .filter_map(|row| row["config_id"].as_i64())
            .collect();

        if rows.len() != configs.len() || present != configs {
            return Err(invalid(format!("Incomplete configuration table {table}")));
        }
    }

    let outputs: BTreeMap<_, _> = dump.tables["config_output"]
        .iter()
        .filter_map(|row| Some((row["id"].as_i64()?, row["config_id"].as_i64()?)))
        .collect();

    if outputs.values().copied().collect::<BTreeSet<_>>() != configs {
        return Err(invalid("Each configuration must have outputs"));
    }

    for output in &dump.tables["config_output"] {
        if let Some(listener) = output["forward_listener_id"].as_i64()
            && !dump.tables["config_live_input"]
                .iter()
                .any(|input| input["id"] == listener && input["config_id"] == output["config_id"])
        {
            return Err(invalid(
                "Live forwarding references must remain within their channel",
            ));
        }
    }

    for table in ["config_output", "config_recording"] {
        for row in &dump.tables[table] {
            let column = if table == "config_output" {
                "encoding_source_id"
            } else {
                "source_output_id"
            };

            if let Some(id) = row[column].as_i64()
                && outputs.get(&id) != row["config_id"].as_i64().as_ref()
            {
                return Err(invalid(
                    "Output references must remain within their channel",
                ));
            }
        }
    }

    Ok(())
}

fn parse_field<T: DeserializeOwned>(
    table: &str,
    column: &str,
    text: &str,
) -> Result<T, ProcessError> {
    serde_json::from_str(text)
        .map_err(|error| invalid(format!("Invalid settings in {table}.{column}: {error}")))
}

/// Check serialized settings without probing codecs or requiring source files on this host.
/// Column presence, nullability and scalar types have already been validated.
fn validate_structured_settings(dump: &ConfigDump) -> Result<(), ProcessError> {
    for (table, columns) in [
        (
            "config_output",
            &[
                "video_options",
                "audio_options",
                "muxer_options",
                "protocol_options",
                "metadata_options",
                "device_options",
            ][..],
        ),
        ("config_recording", &["video_options", "audio_options"][..]),
        ("config_live_input", &["options", "demuxer_options"][..]),
        ("config_output_audio", &["encoder_options"][..]),
    ] {
        for row in &dump.tables[table] {
            for &column in columns {
                let text = row[column].as_str().unwrap();

                // Older seed records use an empty string for default encoder options.
                if !text.is_empty() {
                    parse_field::<BTreeMap<String, String>>(table, column, text)?;
                }
            }
        }
    }

    for row in &dump.tables["config_source"] {
        let options = ff_engine::SourceInputOptions {
            protocol_options: source_options(row, "protocol_options")?,
            demuxer_options: source_options(row, "demuxer_options")?,
        };
        options
            .validate_defaults()
            .map_err(|error| invalid(format!("Invalid settings in config_source: {error}")))?;
    }

    for row in &dump.tables["config"] {
        if let Some(text) = row["program_format"].as_str() {
            let program = parse_field::<ProgramFormat>("config", "program_format", text)?;

            program.validate().map_err(|error| {
                invalid(format!(
                    "Invalid settings in config.program_format: {error}"
                ))
            })?;
        }
    }

    for row in &dump.tables["config_graphics"] {
        parse_field::<BTreeMap<String, Value>>(
            "config_graphics",
            "settings",
            row["settings"].as_str().unwrap(),
        )?;
    }

    let mut ndi_names = BTreeSet::new();
    for row in &dump.tables["config_output"] {
        if row["active"].as_i64() == Some(1)
            && row["name"].as_str() == Some("device")
            && row["device_backend"].as_str() == Some("ndi")
        {
            let name = row["device_identifier"].as_str().unwrap().trim();

            if !ndi_names.insert(name.to_ascii_lowercase()) {
                return Err(invalid(format!("Duplicate NDI source name {name:?}")));
            }
        }
    }

    for row in &dump.tables["config_output_audio"] {
        parse_field::<BTreeMap<String, String>>(
            "config_output_audio",
            "channel_map",
            row["channel_map"].as_str().unwrap(),
        )?;
    }

    for row in &dump.tables["config_graphics_schedule"] {
        let appointment = parse_field::<GraphicAppointment>(
            "config_graphics_schedule",
            "appointment",
            row["appointment"].as_str().unwrap(),
        )?;

        if !appointment.is_valid() {
            return Err(invalid("Invalid graphic appointment in settings dump"));
        }
    }

    Ok(())
}

fn source_options(
    row: &BTreeMap<String, Value>,
    column: &str,
) -> Result<BTreeMap<String, String>, ProcessError> {
    crate::db::handles::source::parse_source_options(row[column].as_str().unwrap()).map_err(
        |error| {
            invalid(format!(
                "Invalid settings in config_source.{column}: {error}"
            ))
        },
    )
}

fn validate_encoding_dependencies(dump: &ConfigDump) -> Result<(), ProcessError> {
    let outputs: BTreeMap<_, _> = dump.tables["config_output"]
        .iter()
        .map(|row| (row["id"].as_i64().unwrap(), row))
        .collect();
    let mut checked = BTreeSet::new();

    for &start in outputs.keys() {
        let mut path = BTreeSet::new();
        let mut current = start;

        while !checked.contains(&current) {
            if !path.insert(current) {
                return Err(invalid("Output encoding sources must not contain a cycle"));
            }

            let row = outputs[&current];

            if row["share_encoding"].as_i64() != Some(1) {
                break;
            }

            let Some(source) = row["encoding_source_id"].as_i64() else {
                break;
            };

            if !outputs.contains_key(&source) {
                return Err(invalid(
                    "Shared encoding requires an existing source output",
                ));
            }

            current = source;
        }

        checked.extend(path);
    }

    Ok(())
}
