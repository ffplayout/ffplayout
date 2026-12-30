type Output = PlayoutConfigExt['output']

export function hasConfiguredCopyLadder(output: Output) {
    return (
        output.mode === 'hls' &&
        (output.muxer_options.hls_copy_source_variants === '1' ||
            output.muxer_options.hls_copy_fixed_profile === '1') &&
        output.muxer_options.hls_copy_transcode_fallback === '1'
    )
}

export function hasCopyEncoderOptions(item: Output, keepEncoderOptions: boolean) {
    return (
        (!keepEncoderOptions &&
            (Object.keys(item.video_options).length > 0 || Object.keys(item.audio_options).length > 0)) ||
        (item.audio_mode ?? 'stereo') !== 'stereo' ||
        Object.entries(item.audio_tracks ?? {}).some(
            ([layout, settings]) =>
                layout !== 'stereo' ||
                settings.title ||
                settings.language ||
                settings.codec !== null ||
                settings.bitrate !== null ||
                settings.encoder_options !== null ||
                Object.keys(settings.channel_map).length > 0,
        )
    )
}

export function clearCopyEncoderOptions(output: Output, keepEncoderOptions: boolean) {
    if (!keepEncoderOptions) {
        output.video_options = {}
        output.audio_options = {}
    }

    output.audio_mode = 'stereo'
    output.audio_tracks = {
        stereo: { title: '', language: '', codec: null, bitrate: null, encoder_options: null, channel_map: {} },
    }
}

function isCopyDestination(output: Output) {
    return output.mode === 'hls' || (output.mode === 'stream' && Boolean(output.stream_url.trim()))
}

export function hasCopyDestination(config: PlayoutConfigExt) {
    return [config.output, ...config.outputs].some((output) => output.enabled && isCopyDestination(output))
}

export function streamCopyChanges(config: PlayoutConfigExt) {
    const { processing, text, audio, recording, ingest } = config
    const outputs = [config.output, ...config.outputs]
    const active = outputs.filter((output) => output.enabled && isCopyDestination(output))
    const changes: { reason: string; apply: () => void }[] = []
    function addChange(reason: string, apply: () => void) {
        changes.push({ reason, apply })
    }

    if (processing.add_logo || processing.vtt_enable || text.preset_id != null) {
        addChange('overlays', () => {
            processing.add_logo = false
            processing.vtt_enable = false
            text.preset_id = null
        })
    }

    if (audio.volume !== 1 || audio.loudness_scope !== 'off' || (audio.program_layout ?? 'stereo') !== 'stereo') {
        addChange('programAudio', () =>
            Object.assign(audio, {
                volume: 1,
                loudness_scope: 'off',
                program_layout: 'stereo',
                loudness_enable: false,
            }),
        )
    }

    if (processing.stream_copy_audio_track < 1 || processing.stream_copy_audio_track > 64) {
        addChange('audioTrack', () => {
            processing.stream_copy_audio_track = 1
        })
    }

    if (recording.enable)
        addChange('recording', () => {
            recording.enable = false
        })
    for (const listener of ingest.listeners.filter((listener) => listener.enabled)) {
        addChange('ingest', () => {
            listener.enabled = false
        })
    }

    for (const output of outputs) {
        const configuredLadder = hasConfiguredCopyLadder(output)
        const keepEncoderOptions = configuredLadder && (!output.enabled || active.length === 1)
        if (output.mode === 'hls' && output.hls_variants.length && !keepEncoderOptions) {
            addChange('variants', () => {
                output.hls_variants = []
            })
        }

        if (!output.enabled) continue
        if (!isCopyDestination(output)) {
            addChange('destination', () => {
                output.enabled = false
            })
            continue
        }

        if (output.encoding_source_id != null || output.forward_listener_id != null) {
            addChange('source', () =>
                Object.assign(output, {
                    encoding_source_id: null,
                    encoding_variant: '',
                    forward_listener_id: null,
                    forward_mode: 'auto',
                }),
            )
        }
        if (hasCopyEncoderOptions(output, keepEncoderOptions)) {
            addChange('encoder', () => clearCopyEncoderOptions(output, keepEncoderOptions))
        }

        if (output.mode === 'hls') {
            const options = output.muxer_options
            if (options.ffplayout_packager !== 'native' || Object.keys(output.metadata_options).length) {
                addChange('packager', () => {
                    options.ffplayout_packager = 'native'
                    output.metadata_options = {}
                })
            }
            if (
                options.hls_copy_source_variants &&
                (active.length !== 1 ||
                    (!keepEncoderOptions && processing.stream_copy_audio_track !== 1) ||
                    (!keepEncoderOptions && options.hls_copy_codec_switch) ||
                    (!keepEncoderOptions && options.hls_shared_audio === '1'))
            ) {
                addChange('sourceVariants', () => {
                    delete options.hls_copy_source_variants
                })
            }
            if (!keepEncoderOptions && options.hls_copy_fixed_profile) {
                addChange('fallback', () => {
                    delete options.hls_copy_fixed_profile
                })
            }
            if (keepEncoderOptions && options.hls_copy_codec_switch) {
                addChange('codecSwitch', () => {
                    delete options.hls_copy_codec_switch
                })
            }
            if (!keepEncoderOptions && options.hls_copy_audio_renditions) {
                addChange('extraAudio', () => {
                    delete options.hls_copy_audio_renditions
                })
            }
            if (active.length !== 1 && options.hls_copy_transcode_fallback) {
                addChange('fallback', () => {
                    delete options.hls_copy_transcode_fallback
                })
            }
        } else if (active.length !== 1 && output.muxer_options.stream_copy_transcode_fallback) {
            addChange('fallback', () => {
                delete output.muxer_options.stream_copy_transcode_fallback
            })
        }
    }

    return changes
}
