//! Translate persisted output instances into independent engine destinations.
use ff_engine::{AsyncPlayout, OutputConfig};

use crate::utils::{
    config::{EncodingSource, MOQ_CANVAS_2D, OutputMode, PlayoutConfig},
    errors::ServiceError,
};

use super::playout::{
    engine_error, hls_playlist_target, open_desktop_playout, output_url, recording_config,
};

pub(super) async fn open_parallel_playout(
    config: &PlayoutConfig,
    program: &mut OutputConfig,
    attachments: &mut Vec<crate::moq::OutputAttachment>,
    moq_demanded: bool,
    audio_level: crate::moq::AudioMeterSource,
) -> Result<AsyncPlayout, ServiceError> {
    configure_destinations(
        config,
        program,
        attachments,
        config.output.id,
        moq_demanded,
        audio_level,
    )?;
    if config
        .active_outputs()
        .any(|output| output.mode == OutputMode::Desktop)
    {
        open_desktop_playout(program.clone(), 10.0).await
    } else {
        AsyncPlayout::open_parallel(program.clone(), 10.0)
            .await
            .map_err(engine_error)
    }
}

pub(super) fn configure_destinations(
    config: &PlayoutConfig,
    program: &mut OutputConfig,
    attachments: &mut Vec<crate::moq::OutputAttachment>,
    recording_owner: i32,
    moq_demanded: bool,
    audio_level: crate::moq::AudioMeterSource,
) -> Result<(), ServiceError> {
    let mut destinations = Vec::new();
    let desktop = config
        .active_outputs()
        .find(|output| output.mode == OutputMode::Desktop);
    if let Some(desktop) = desktop {
        if config.program.is_none() {
            program.width = desktop.width;
            program.height = desktop.height;
        }
        program.desktop_window_size = Some(if desktop.inherit_resolution {
            (program.width, program.height)
        } else {
            (desktop.width, desktop.height)
        });
        program.desktop_fullscreen = desktop.desktop_fullscreen;
    }
    let mut required = std::collections::BTreeSet::new();
    let deliver = |output: &crate::utils::config::Output| {
        output.enabled && (output.mode != OutputMode::Moq || output.public_moq || moq_demanded)
    };
    for output in config.active_outputs().filter(|output| deliver(output)) {
        required.insert(output.id);
        if output.encoding_source_id.is_some() {
            required.insert(
                config
                    .encoding_source(output)
                    .map_err(ServiceError::Conflict)?
                    .0
                    .id,
            );
        }
    }
    if config.recording.enable
        && config.recording.source != EncodingSource::Encode
        && let Some(source) = config.output_source(config.recording.source_output_id)
    {
        required.insert(source.id);
        if source.encoding_source_id.is_some() {
            required.insert(
                config
                    .encoding_source(source)
                    .map_err(ServiceError::Conflict)?
                    .0
                    .id,
            );
        }
    }
    if config.recording.enable
        && config.recording.source == EncodingSource::Encode
        && desktop.is_none()
    {
        let source = config.output_source(Some(recording_owner)).ok_or_else(|| {
            ServiceError::Conflict(
                "recording encoder owner was removed; restart the channel".into(),
            )
        })?;
        required.insert(source.id);
        if source.encoding_source_id.is_some() {
            required.insert(
                config
                    .encoding_source(source)
                    .map_err(ServiceError::Conflict)?
                    .0
                    .id,
            );
        }
    }

    for output in std::iter::once(&config.output)
        .chain(config.outputs.iter())
        .filter(|output| required.contains(&output.id))
    {
        if output.mode == OutputMode::Desktop {
            continue;
        }
        let effective = config
            .effective_output(output)
            .map_err(ServiceError::Conflict)?;
        let output = &effective;
        let mut scoped = config.clone();
        scoped.output = output.clone();
        scoped.outputs.clear();
        let record_here = config.recording.enable
            && match config.recording.source {
                EncodingSource::Encode => desktop.is_none() && output.id == recording_owner,
                _ => config.recording.source_output_id == Some(output.id),
            };
        scoped.recording.enable = record_here;
        let mut settings = program.clone();
        settings = settings
            .with_audio_output_mode(output.program_audio_mode().engine())
            .with_audio_track_settings(output.audio_track("stereo"), output.audio_track("5.1"));
        settings.delivery_enabled = deliver(output);
        settings.forward_listener = output.forward_listener_id;
        settings.forward_mode = output.forward_mode;
        settings.forward_resize =
            output.forward_listener_id.is_some() && !output.inherit_resolution;
        settings.destination_revision = destination_revision(output)?;
        let (owner, _) = config
            .encoding_source(output)
            .map_err(ServiceError::Conflict)?;
        settings.encoding_revision = encoding_revision(owner, config)?;
        settings.destinations.clear();
        settings.encoding_source = if output.encoding_source_id.is_some() {
            let (owner, rendition) = config
                .encoding_source(output)
                .map_err(ServiceError::Conflict)?;
            Some((owner.id, rendition))
        } else {
            None
        };
        if !output.inherit_resolution {
            settings.width = output.width;
            settings.height = output.height;
        }
        settings.video_codec = output.video_codec.clone();
        settings.video_options = output.video_options.clone();
        settings.encode_destination_audio = output.moq_own_audio();
        settings.audio_codec = output.audio_codec.clone();
        settings.audio_options = output.audio_options.clone();
        settings.audio_bitrate = u64::from(output.audio_bitrate) * 1000;
        settings.stream_type = output.stream_type.engine_stream_type();
        settings.stream_format = output.stream_format.clone();
        settings.protocol_options = output.protocol_options.clone();
        settings.muxer_options = output.engine_muxer_options();
        settings.metadata_options = output.metadata_options.clone();
        settings.recording = recording_config(&scoped)?;
        let target = match output.mode {
            OutputMode::HLS => {
                let variants = output.hls_streams().map_err(ServiceError::Conflict)?;
                let subtitle = config
                    .processing
                    .hls_subtitle()
                    .map_err(ServiceError::Conflict)?;
                let variants =
                    if subtitle.is_some() || variants.len() > 1 || output.hls_shared_audio() {
                        variants
                    } else {
                        Vec::new()
                    };

                ff_engine::OutputTarget::Hls {
                    playlist: hls_playlist_target(&scoped, &mut settings)?,
                    variants,
                    subtitle,
                    segment_seconds: output.hls_segment_duration,
                    list_size: output.hls_list_size,
                }
            }
            OutputMode::Stream => ff_engine::OutputTarget::Stream {
                url: output_url(&scoped)?,
            },
            OutputMode::Moq => {
                let attachment = crate::moq::OutputAttachment::new(
                    config.general.channel_id,
                    audio_level.clone(),
                );
                settings.stream_endpoint = Some(attachment.endpoint());
                attachments.push(attachment);
                settings.stream_type = ff_engine::StreamType::Custom;
                settings.stream_format.clear();
                ff_engine::OutputTarget::Stream { url: String::new() }
            }
            OutputMode::Device => ff_engine::OutputTarget::Device {
                backend: output.device_backend().map_err(ServiceError::Conflict)?,
                identifier: output.device_identifier.trim().into(),
            },
            OutputMode::Desktop => unreachable!(),
        };
        destinations.push(ff_engine::OutputDestination {
            id: output.id,
            config: settings,
            target,
        });
    }
    program.destinations = destinations;
    program.recording = if desktop.is_some() && config.recording.source == EncodingSource::Encode {
        recording_config(config)?
    } else {
        None
    };
    Ok(())
}

fn destination_revision(output: &crate::utils::config::Output) -> Result<String, ServiceError> {
    let mut value = serde_json::to_value(output)
        .map_err(|error| ServiceError::BadRequest(error.to_string()))?;
    if let Some(value) = value.as_object_mut() {
        for key in ["enabled", "label", "public_moq", "share_encoding"] {
            value.remove(key);
        }
    }

    if let Some(options) = value
        .get_mut("muxer_options")
        .and_then(serde_json::Value::as_object_mut)
    {
        options.remove(MOQ_CANVAS_2D);
    }

    Ok(value.to_string())
}

fn encoding_revision(
    output: &crate::utils::config::Output,
    config: &PlayoutConfig,
) -> Result<String, ServiceError> {
    let hls = if output.mode == OutputMode::HLS {
        let streams = output.hls_streams().map_err(ServiceError::Conflict)?;
        let variants = streams
            .into_iter()
            .skip(1)
            .map(|stream| {
                (
                    stream.name,
                    stream.width,
                    stream.height,
                    stream.video_bitrate,
                    stream.audio_bitrate,
                )
            })
            .collect::<Vec<_>>();

        Some((variants, output.hls_segment_duration))
    } else {
        None
    };
    let value = serde_json::json!({
        "width": output.width, "height": output.height, "inherit_resolution": output.inherit_resolution,
        "fps": output.fps, "video_codec": output.video_codec, "video_options": output.video_options,
        "audio_codec": output.audio_codec, "audio_options": output.audio_options, "audio_bitrate": output.audio_bitrate,
        "audio_mode": output.program_audio_mode(), "audio_tracks": output.audio_tracks,
        "hls": hls,
        "recording": config.recording,
    });

    Ok(value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::config::Output;

    #[test]
    fn moq_canvas_setting_keeps_the_delivery_revision() {
        let mut output = Output {
            mode: OutputMode::Moq,
            ..Default::default()
        };
        let revision = destination_revision(&output).unwrap();

        output
            .muxer_options
            .insert(MOQ_CANVAS_2D.into(), "1".into());

        assert_eq!(destination_revision(&output).unwrap(), revision);
        assert!(!output.engine_muxer_options().contains_key(MOQ_CANVAS_2D));
    }

    #[test]
    fn shared_hls_audio_rebuilds_encoders_when_variant_bitrates_change() {
        let config = PlayoutConfig::default();
        let mut output = config.output.clone();
        output.hls_variants = vec!["small:320x180:600k:64k".into()];

        let separate = encoding_revision(&output, &config).unwrap();
        output
            .muxer_options
            .insert("hls_shared_audio".into(), "1".into());
        let shared = encoding_revision(&output, &config).unwrap();

        assert_ne!(shared, separate);

        output.hls_variants = vec!["small:320x180:600k:96k".into()];

        assert_eq!(encoding_revision(&output, &config).unwrap(), shared);

        let before_rename = destination_revision(&output).unwrap();
        output.hls_playlist_name = "renamed".into();

        assert_eq!(encoding_revision(&output, &config).unwrap(), shared);
        assert_ne!(destination_revision(&output).unwrap(), before_rename);
    }

    #[test]
    fn saved_hls_packager_selection_changes_only_delivery_revision() {
        let directory =
            std::env::temp_dir().join(format!("packager-config-{}", uuid::Uuid::new_v4()));
        let mut config = PlayoutConfig::default();
        config.channel.public = directory.clone();
        config.output.id = 1;
        config.output.enabled = true;
        config.output.mode = OutputMode::HLS;
        config.output.muxer_options.clear();
        let mut program = OutputConfig::new(160, 90, 25, 48_000);
        let mut attachments = Vec::new();

        configure_destinations(
            &config,
            &mut program,
            &mut attachments,
            1,
            false,
            Default::default(),
        )
        .unwrap();

        let previous = program.destinations[0].config.clone();

        config
            .output
            .muxer_options
            .insert("ffplayout_packager".into(), "native".into());
        configure_destinations(
            &config,
            &mut program,
            &mut attachments,
            1,
            false,
            Default::default(),
        )
        .unwrap();

        let updated = &program.destinations[0].config;

        assert_eq!(updated.muxer_options["ffplayout_packager"], "native");
        assert_ne!(previous.destination_revision, updated.destination_revision);
        assert_eq!(previous.encoding_revision, updated.encoding_revision);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn private_moq_sleeps_without_demand_but_public_moq_always_delivers() {
        let moq = Output {
            id: 2,
            mode: OutputMode::Moq,
            enabled: true,
            ..Default::default()
        };
        let mut config = PlayoutConfig {
            output: moq,
            ..Default::default()
        };
        let mut program = OutputConfig::new(160, 90, 25, 48_000);
        let mut attachments = Vec::new();
        configure_destinations(
            &config,
            &mut program,
            &mut attachments,
            2,
            false,
            Default::default(),
        )
        .unwrap();
        assert!(program.destinations.is_empty());
        assert!(attachments.is_empty());
        configure_destinations(
            &config,
            &mut program,
            &mut attachments,
            2,
            true,
            Default::default(),
        )
        .unwrap();
        assert_eq!(program.destinations.len(), 1);
        assert!(program.destinations[0].config.delivery_enabled);
        config.output.public_moq = true;
        configure_destinations(
            &config,
            &mut program,
            &mut attachments,
            2,
            false,
            Default::default(),
        )
        .unwrap();
        assert!(program.destinations[0].config.delivery_enabled);
        config.output.enabled = false;
        configure_destinations(
            &config,
            &mut program,
            &mut attachments,
            2,
            true,
            Default::default(),
        )
        .unwrap();
        assert!(program.destinations.is_empty());
    }

    #[tokio::test]
    async fn sleeping_moq_keeps_encoding_for_recording_and_other_outputs() {
        let directory = std::env::temp_dir().join(format!("demand-plan-{}", uuid::Uuid::new_v4()));
        let moq = Output {
            id: 1,
            mode: OutputMode::Moq,
            enabled: true,
            ..Default::default()
        };
        let stream = Output {
            id: 2,
            mode: OutputMode::Stream,
            enabled: true,
            encoding_source_id: Some(1),
            stream_url: "rtmp://example.invalid/live/test".into(),
            ..Default::default()
        };
        let mut config = PlayoutConfig {
            output: moq,
            outputs: vec![stream],
            ..Default::default()
        };
        let mut program = OutputConfig::new(160, 90, 25, 48_000);
        let mut attachments = Vec::new();
        configure_destinations(
            &config,
            &mut program,
            &mut attachments,
            1,
            false,
            Default::default(),
        )
        .unwrap();
        assert_eq!(program.destinations.len(), 2);
        assert!(!program.destinations[0].config.delivery_enabled);
        assert!(program.destinations[1].config.delivery_enabled);
        assert_eq!(program.destinations[1].config.encoding_source, Some((1, 0)));
        config.outputs.clear();
        config.recording.enable = true;
        config.recording.source = EncodingSource::Stream;
        config.recording.source_output_id = Some(1);
        config.recording.path = directory.to_string_lossy().into_owned();
        config.recording.segment_duration = 60;
        configure_destinations(
            &config,
            &mut program,
            &mut attachments,
            1,
            false,
            Default::default(),
        )
        .unwrap();
        assert_eq!(program.destinations.len(), 1);
        assert!(!program.destinations[0].config.delivery_enabled);
        assert!(program.destinations[0].config.recording.is_some());
        if directory.exists() {
            std::fs::remove_dir_all(directory).unwrap();
        }
    }

    #[tokio::test]
    async fn disabled_hls_owner_supplies_moq_until_its_last_consumer_is_disabled() {
        let hls = Output {
            id: 1,
            mode: OutputMode::HLS,
            enabled: false,
            hls_playlist_name: "base".into(),
            hls_variants: vec!["small:320x180:600k:96k".into()],
            ..Default::default()
        };
        let mut moq = hls.clone();
        moq.id = 2;
        moq.mode = OutputMode::Moq;
        moq.enabled = true;
        moq.encoding_source_id = Some(1);
        moq.encoding_variant = "small".into();
        let mut config = PlayoutConfig {
            output: hls,
            outputs: vec![moq],
            ..Default::default()
        };
        let directory = std::env::temp_dir().join(format!("output-plan-{}", uuid::Uuid::new_v4()));
        config.channel.public = directory.clone();
        let mut program = OutputConfig::new(1280, 720, 25, 48_000);
        let mut attachments = Vec::new();
        configure_destinations(
            &config,
            &mut program,
            &mut attachments,
            1,
            true,
            Default::default(),
        )
        .unwrap();
        assert_eq!(program.destinations.len(), 2);
        assert!(!program.destinations[0].config.delivery_enabled);
        assert!(program.destinations[1].config.delivery_enabled);
        assert_eq!(program.destinations[1].config.encoding_source, Some((1, 1)));
        assert_eq!(
            program.destinations[0].config.encoding_revision,
            program.destinations[1].config.encoding_revision
        );
        let inherited = program.destinations[1].config.clone();

        assert!(!inherited.encode_destination_audio);
        assert_eq!(inherited.audio_bitrate, 96_000);

        config.outputs[0].audio_codec = "libopus".into();
        config.outputs[0].audio_bitrate = 64;
        config.outputs[0]
            .muxer_options
            .insert("moq_own_audio".into(), "1".into());

        configure_destinations(
            &config,
            &mut program,
            &mut attachments,
            1,
            true,
            Default::default(),
        )
        .unwrap();

        let separate = &program.destinations[1].config;

        assert!(separate.encode_destination_audio);
        assert_eq!(separate.audio_codec, "libopus");
        assert_eq!(separate.audio_bitrate, 64_000);
        assert_eq!(separate.encoding_revision, inherited.encoding_revision);
        assert_ne!(
            separate.destination_revision,
            inherited.destination_revision
        );

        config.outputs[0].enabled = false;
        configure_destinations(
            &config,
            &mut program,
            &mut attachments,
            1,
            true,
            Default::default(),
        )
        .unwrap();
        assert!(program.destinations.is_empty());
        std::fs::remove_dir_all(directory).unwrap();
    }
}
