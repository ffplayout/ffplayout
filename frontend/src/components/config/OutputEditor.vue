<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useOutputLabels } from '@/composables/useOutputLabels'
import { useConfig } from '@/stores/config'
import {
    dedicatedMoqOption,
    encodingOwner,
    moqCanvas2dOption,
    moqOwnAudioEnabled,
    moqOwnAudioOption,
    outputVariantNames,
    updateVideoOption,
    videoChoiceDisabled,
} from '@/composables/outputEncoding'
import GenericModal from '@/components/utils/GenericModal.vue'
import HlsHttpAuthEditor from './HlsHttpAuthEditor.vue'
import { changeHlsHttpUrl, dedicatedHlsOption, readHlsHttpAuth, selectHlsPackager } from '@/composables/outputHls'
import type { HlsHttpAuth } from '@/composables/outputHls'
import { clearCopyEncoderOptions, hasConfiguredCopyLadder, hasCopyEncoderOptions } from '@/composables/streamCopy'
import { probeMoqAacLc } from '@/composables/moqAacPlayback'
import { supportsProgramFrameRate } from '@/composables/programFrameRate'
import type { OutputAudioMode } from '@/types/playout_config'
const props = defineProps<{ item: PlayoutConfigExt['output'] }>()
const editedOutput = computed(() => props.item)
const output = computed(() => props.item.mode)
const decklink = computed(() => output.value === 'device' && editedOutput.value.device_backend === 'decklink')
const manualDecklink = ref(false)
const programFrameRate = computed(() => configStore.playout.program?.fps ?? editedOutput.value.fps)
const decklinkDevices = computed(() =>
    configStore.outputCodecs.decklink_devices.map(([id, name], _, devices) => ({
        id,
        label: devices.some(([otherId, otherName]) => otherId !== id && otherName === name) ? `${name} (${id})` : name,
        incompatible: !supportsProgramFrameRate(
            configStore.outputCodecs.decklink_frame_rates?.[id],
            programFrameRate.value,
        ),
    })),
)
const detectedDecklinkId = computed(() => {
    const identifier = editedOutput.value.device_identifier
    const devices = configStore.outputCodecs.decklink_devices
    if (devices.some(([id]) => id === identifier)) return identifier

    const matches = devices.filter(([, name]) => name === identifier)

    return matches.length === 1 ? matches[0]?.[0] : undefined
})
const decklinkSelection = computed({
    get: () => (manualDecklink.value ? null : (detectedDecklinkId.value ?? editedOutput.value.device_identifier)),
    set(identifier: string | null) {
        manualDecklink.value = identifier === null
        if (identifier !== null) editedOutput.value.device_identifier = identifier
    },
})
watch(
    () => props.item,
    () => {
        manualDecklink.value = false
    },
)

function changeDeviceBackend(event: Event) {
    const backend = (event.target as HTMLSelectElement).value
    manualDecklink.value = false
    editedOutput.value.device_backend = backend
    editedOutput.value.device_identifier = ''
    if (backend === 'decklink') {
        editedOutput.value.inherit_resolution = false
        editedOutput.value.width = 1920
        editedOutput.value.height = 1080
    }
}
const usesEncodingSource = computed(() => props.item.encoding_source_id !== null)
const moqOwnAudio = computed({
    get: () => moqOwnAudioEnabled(props.item),
    set(encode: boolean) {
        if (encode) editedOutput.value.muxer_options[moqOwnAudioOption] = '1'
        else delete editedOutput.value.muxer_options[moqOwnAudioOption]
    },
})
const moqCanvas2d = computed({
    get: () => editedOutput.value.muxer_options[moqCanvas2dOption] === '1',
    set(enabled: boolean) {
        if (enabled) editedOutput.value.muxer_options[moqCanvas2dOption] = '1'
        else delete editedOutput.value.muxer_options[moqCanvas2dOption]
    },
})
const forwardsIngest = computed(() => props.item.forward_listener_id !== null)
const fixedCopyLadder = computed(
    () =>
        configStore.playout.processing.stream_copy &&
        hasConfiguredCopyLadder(editedOutput.value) &&
        editedOutput.value.muxer_options.ffplayout_packager === 'native',
)
const showEncoder = computed(
    () =>
        (!configStore.playout.processing.stream_copy || fixedCopyLadder.value) &&
        !usesEncodingSource.value &&
        (!forwardsIngest.value || props.item.forward_mode !== 'copy'),
)
const showAudioEncoder = computed(() => showEncoder.value || moqOwnAudio.value)
const supportsAudioMode = computed(
    () =>
        ((output.value === 'stream' && editedOutput.value.stream_type === 'srt') ||
            (output.value === 'hls' && editedOutput.value.muxer_options.ffplayout_packager === 'native')) &&
        !usesEncodingSource.value &&
        !forwardsIngest.value,
)
watch([supportsAudioMode, output], ([supported, mode]) => {
    if (
        (!supported || (mode === 'hls' && editedOutput.value.audio_mode === 'surround')) &&
        editedOutput.value.audio_mode
    )
        editedOutput.value.audio_mode = 'stereo'
})
type TrackLayout = 'stereo' | '5.1'
type TrackSettings = NonNullable<NonNullable<PlayoutConfigExt['output']['audio_tracks']>[TrackLayout]>
const trackLayouts = computed<TrackLayout[]>(() => {
    switch (editedOutput.value.audio_mode) {
        case 'surround':
            return ['5.1']
        case 'stereo_and_surround':
            return ['stereo', '5.1']
        default:
            return ['stereo']
    }
})
const emptyTrack: TrackSettings = {
    title: '',
    language: '',
    codec: null,
    bitrate: null,
    encoder_options: null,
    channel_map: {},
}
const stereoSpeakers = ['FL', 'FR']
const surroundSpeakers = [...stereoSpeakers, 'FC', 'LFE', 'BL', 'BR']
const programSpeakers = computed(() => {
    switch (configStore.playout.audio.program_layout) {
        case 'mono':
            return ['FC']
        case '5.1':
            return surroundSpeakers
        default:
            return stereoSpeakers
    }
})
function track(layout: TrackLayout): TrackSettings {
    return editedOutput.value.audio_tracks?.[layout] ?? emptyTrack
}
function updateTrack(layout: TrackLayout, patch: Partial<TrackSettings>) {
    editedOutput.value.audio_mode ??= 'stereo'
    editedOutput.value.audio_tracks ??= {}
    editedOutput.value.audio_tracks[layout] = { ...track(layout), ...patch }
}
function routeSpeaker(layout: TrackLayout, destination: string, source: string) {
    const channel_map = { ...track(layout).channel_map }
    if (source) channel_map[destination] = source
    else delete channel_map[destination]
    updateTrack(layout, { channel_map })
}
const trackOptionDraft = ref<Record<TrackLayout, { name: string; value: string }>>({
    stereo: { name: '', value: '' },
    '5.1': { name: '', value: '' },
})
function addTrackOption(layout: TrackLayout) {
    const draft = trackOptionDraft.value[layout]
    const name = draft.name.trim()
    const value = draft.value.trim()
    if (!name || !value) return
    updateTrack(layout, { encoder_options: { ...track(layout).encoder_options, [name]: value } })
    trackOptionDraft.value[layout] = { name: '', value: '' }
}
function removeTrackOption(layout: TrackLayout, name: string) {
    const options = { ...track(layout).encoder_options }
    delete options[name]
    updateTrack(layout, { encoder_options: Object.keys(options).length ? options : null })
}
const allOutputs = computed(() => [configStore.playout.output, ...configStore.playout.outputs])
const encodingSources = computed(() =>
    allOutputs.value.filter((candidate) => {
        // Borrowed encoding must be selected directly from its owning output.
        if (
            candidate.id <= 0 ||
            candidate.encoding_source_id !== null ||
            candidate.forward_listener_id !== null ||
            candidate.mode === 'device' ||
            (candidate.audio_mode === 'surround' && output.value !== 'moq')
        )
            return false
        const owner = encodingOwner(candidate, allOutputs.value, props.item)
        if (!owner) return false
        return (
            codecOptions.value.video.some((codec) => codec.name === owner.video_codec) &&
            (output.value === 'moq' || codecOptions.value.audio.some((codec) => codec.name === owner.audio_codec))
        )
    }),
)
const selectedSource = computed(() => encodingSources.value.find((item) => item.id === props.item.encoding_source_id))
const sourceVariants = computed(() => (selectedSource.value ? outputVariantNames(selectedSource.value) : []))
function changeMediaSource() {
    if (forwardsIngest.value) {
        editedOutput.value.encoding_source_id = null
        editedOutput.value.inherit_resolution = true
        if (editedOutput.value.stream_type === 'custom') editedOutput.value.stream_type = 'rtmp'
        changeEncodingSource()
    }
}

function changeEncodingSource() {
    editedOutput.value.encoding_variant = sourceVariants.value[0] ?? ''
    editedOutput.value.share_encoding = usesEncodingSource.value
    if (!usesEncodingSource.value) moqOwnAudio.value = false
}
const configStore = useConfig()
const { t } = useI18n()
const { outputModeLabel, encoderSettingLabel, encoderChoiceLabel } = useOutputLabels()
const newProtocolOptionName = ref('')
const newProtocolOptionValue = ref('')
const newMuxerOptionName = ref('')
const newMuxerOptionValue = ref('')
const hlsPackager = computed({
    get: () => editedOutput.value.muxer_options.ffplayout_packager ?? 'ffmpeg',
    set(value: string) {
        editedOutput.value.muxer_options = selectHlsPackager(editedOutput.value.muxer_options, value)
    },
})
const hlsHttpUrl = computed({
    get: () => editedOutput.value.muxer_options.hls_http_url ?? '',
    set(value: string) {
        editedOutput.value.muxer_options = changeHlsHttpUrl(editedOutput.value.muxer_options, value)
    },
})
const hlsHttpAuth = computed({
    get: () => readHlsHttpAuth(editedOutput.value.muxer_options.hls_http_auth),
    set(value: HlsHttpAuth | null) {
        if (value) setMuxerOption('hls_http_auth', JSON.stringify(value))
        else removeMuxerOption('hls_http_auth')
    },
})
const hlsSegmentType = computed({
    get: () => editedOutput.value.muxer_options.hls_segment_type ?? '',
    set(value: string) {
        if (value) setMuxerOption('hls_segment_type', value)
        else removeMuxerOption('hls_segment_type')
    },
})
const hlsSharedAudio = computed({
    get: () =>
        editedOutput.value.audio_mode === 'stereo_and_surround' ||
        editedOutput.value.muxer_options.hls_shared_audio === '1',
    set(enabled: boolean) {
        if (enabled) setMuxerOption('hls_shared_audio', '1')
        else removeMuxerOption('hls_shared_audio')
    },
})
const hlsCopySourceVariants = computed({
    get: () => editedOutput.value.muxer_options.hls_copy_source_variants === '1',
    set(enabled: boolean) {
        if (enabled) setMuxerOption('hls_copy_source_variants', '1')
        else removeMuxerOption('hls_copy_source_variants')
    },
})
const hlsCopyTranscodeFallback = computed(() => editedOutput.value.muxer_options.hls_copy_transcode_fallback === '1')
const fallbackConfirmation = ref<PlayoutConfigExt['output']>()

function disableHlsCopyFallback() {
    removeMuxerOption('hls_copy_transcode_fallback')
    removeMuxerOption('hls_copy_fixed_profile')
}

function changeHlsCopyFallback(event: Event) {
    const input = event.target as HTMLInputElement
    const output = editedOutput.value

    if (input.checked) {
        setMuxerOption('hls_copy_transcode_fallback', '1')
        return
    }

    const options = output.muxer_options
    if (
        fixedCopyLadder.value &&
        (output.hls_variants.length ||
            hasCopyEncoderOptions(output, false) ||
            options.hls_copy_audio_renditions ||
            (hlsCopySourceVariants.value &&
                (hlsSharedAudio.value || configStore.playout.processing.stream_copy_audio_track !== 1)))
    ) {
        input.checked = true
        fallbackConfirmation.value = output
        return
    }

    disableHlsCopyFallback()
}

function confirmDisableHlsCopyFallback(confirmed: boolean) {
    const output = fallbackConfirmation.value
    fallbackConfirmation.value = undefined
    if (!confirmed || !output || output !== editedOutput.value) return

    output.hls_variants = []
    clearCopyEncoderOptions(output, false)
    removeMuxerOption('hls_copy_audio_renditions')
    if (hlsSharedAudio.value || configStore.playout.processing.stream_copy_audio_track !== 1) {
        removeMuxerOption('hls_copy_source_variants')
    }
    disableHlsCopyFallback()
}
const hlsCopyFixedProfile = computed({
    get: () => editedOutput.value.muxer_options.hls_copy_fixed_profile === '1',
    set(enabled: boolean) {
        if (enabled) {
            removeMuxerOption('hls_copy_codec_switch')
            setMuxerOption('hls_copy_fixed_profile', '1')
        } else removeMuxerOption('hls_copy_fixed_profile')
    },
})
const streamCopyTranscodeFallback = computed({
    get: () => editedOutput.value.muxer_options.stream_copy_transcode_fallback === '1',
    set(enabled: boolean) {
        if (enabled) setMuxerOption('stream_copy_transcode_fallback', '1')
        else removeMuxerOption('stream_copy_transcode_fallback')
    },
})
const hlsCopyCodecSwitch = computed({
    get: () => editedOutput.value.muxer_options.hls_copy_codec_switch === '1',
    set(enabled: boolean) {
        if (enabled) setMuxerOption('hls_copy_codec_switch', '1')
        else removeMuxerOption('hls_copy_codec_switch')
    },
})
interface HlsCopyAudioRendition {
    source_track: number
    title: string
    language: string
}

const hlsCopyAudio = computed<HlsCopyAudioRendition[]>({
    get() {
        try {
            return JSON.parse(editedOutput.value.muxer_options.hls_copy_audio_renditions ?? '[]')
        } catch {
            return []
        }
    },
    set(tracks) {
        if (tracks.length) setMuxerOption('hls_copy_audio_renditions', JSON.stringify(tracks))
        else removeMuxerOption('hls_copy_audio_renditions')
    },
})

function addHlsCopyAudio() {
    const used = new Set([
        configStore.playout.processing.stream_copy_audio_track,
        ...hlsCopyAudio.value.map((track) => track.source_track),
    ])
    let source_track = 1
    while (used.has(source_track)) source_track++
    hlsCopyAudio.value = [...hlsCopyAudio.value, { source_track, title: '', language: '' }]
}

function updateHlsCopyAudio(index: number, patch: Partial<HlsCopyAudioRendition>) {
    hlsCopyAudio.value = hlsCopyAudio.value.map((track, i) => (i === index ? { ...track, ...patch } : track))
}

const visibleMuxerOptions = computed(() =>
    Object.entries(editedOutput.value.muxer_options).filter(
        ([key]) =>
            key !== 'ffplayout_packager' &&
            key !== 'hls_copy_codec_switch' &&
            key !== 'hls_copy_transcode_fallback' &&
            key !== 'stream_copy_transcode_fallback' &&
            key !== 'hls_copy_source_variants' &&
            key !== 'hls_copy_fixed_profile' &&
            key !== 'hls_copy_audio_renditions' &&
            !dedicatedMoqOption(key) &&
            !dedicatedHlsOption(key) &&
            !(hlsPackager.value === 'native' && (key === 'hls_segment_type' || key === 'hls_shared_audio')),
    ),
)

const newMetadataKey = ref('')
const newMetadataValue = ref('')
const newAudioOptionName = ref('')
const newAudioOptionValue = ref('')
interface HlsVariantRow {
    name: string
    width: string
    height: string
    videoBitrate: string
    audioBitrate: string
    frameRate: string
    sampleRate: string
    audioLayout: string
}

function parseHlsVariant(spec: string): HlsVariantRow {
    const [
        name = '',
        resolution = '',
        videoBitrate = '',
        audioBitrate = '',
        frameRate = '',
        sampleRate = '',
        audioLayout = '',
    ] = spec.split(':')
    const [width = '', height = ''] = resolution.split('x')

    return { name, width, height, videoBitrate, audioBitrate, frameRate, sampleRate, audioLayout }
}

function serializeHlsVariant(row: HlsVariantRow): string {
    return [
        row.name,
        `${row.width}x${row.height}`,
        row.videoBitrate,
        row.audioBitrate,
        row.frameRate,
        row.sampleRate,
        row.audioLayout,
    ]
        .join(':')
        .replace(/:+$/, '')
}

const hlsVariants = computed<HlsVariantRow[]>({
    get() {
        return editedOutput.value.hls_variants.map(parseHlsVariant)
    },

    set(rows: HlsVariantRow[]) {
        editedOutput.value.hls_variants = rows.map(serializeHlsVariant)
    },
})

const codecOptions = computed<OutputCodecOptions>(() => {
    if (output.value === 'stream') {
        return configStore.outputCodecs[editedOutput.value.stream_type ?? 'rtmp']
    }

    if (output.value === 'moq') return configStore.outputCodecs.moq ?? { video: [], audio: [] }
    if (hlsPackager.value !== 'native') return configStore.outputCodecs.hls

    const native = configStore.outputCodecs.hls_native ?? configStore.outputCodecs.hls
    const hls = fixedCopyLadder.value ? (configStore.outputCodecs.hls_native_copy ?? native) : native
    const transportStream = hlsSegmentType.value === 'mpegts'
    const videoIds = transportStream ? ['h264'] : ['h264', 'hevc', 'av1']
    return {
        video: hls.video.filter((codec) => videoIds.includes(codec.codec_id)),
        audio: hls.audio.filter((codec) => codec.codec_id === 'aac' || (!transportStream && codec.codec_id === 'opus')),
    }
})

const moqAudioCodec = computed(() => {
    if (!usesEncodingSource.value || moqOwnAudio.value) return editedOutput.value.audio_codec

    const source = selectedSource.value
    if (!source || source.audio_mode === 'surround') return undefined

    const hasAudioTracks =
        (source.mode === 'stream' && source.stream_type === 'srt') ||
        (source.mode === 'hls' && source.muxer_options.ffplayout_packager === 'native')

    return (hasAudioTracks ? source.audio_tracks?.stereo?.codec : undefined) ?? source.audio_codec
})
const moqAudioIsAac = computed(
    () =>
        output.value === 'moq' &&
        codecOptions.value.audio.some((codec) => codec.name === moqAudioCodec.value && codec.codec_id === 'aac'),
)
const moqInheritedAudioUnavailable = computed(
    () =>
        output.value === 'moq' &&
        selectedSource.value &&
        !moqOwnAudio.value &&
        codecOptions.value.audio.length > 0 &&
        !codecOptions.value.audio.some((codec) => codec.name === moqAudioCodec.value),
)
const moqAacLcProbeFailed = ref(false)

watch(
    moqAudioIsAac,
    async (aac, _, onCleanup) => {
        moqAacLcProbeFailed.value = false
        if (!aac) return

        let active = true
        onCleanup(() => {
            active = false
        })

        const supported = await probeMoqAacLc()
        if (active) moqAacLcProbeFailed.value = supported === false
    },
    { immediate: true },
)

function codecLabel(codec: CodecOption): string {
    const label = codec.display_name || codec.name
    const details = codec.hardware ? `${codec.codec_id}, hardware` : codec.codec_id

    return `${codec.name} - ${label} (${details})`
}

const videoSettings = computed(
    () => codecOptions.value.video.find((codec) => codec.name === editedOutput.value.video_codec)?.settings ?? [],
)
const audioUsesBitrate = computed(
    () => codecOptions.value.audio.find((codec) => codec.name === editedOutput.value.audio_codec)?.uses_bitrate ?? true,
)

function settingIsVisible(setting: EncoderSetting): boolean {
    const condition = setting.visible_when
    return !condition || editedOutput.value.video_options[condition.key] === condition.value
}

function normalizeVideoOptions() {
    const options: Record<string, string> = {}
    for (const setting of videoSettings.value) {
        options[setting.key] = editedOutput.value.video_options?.[setting.key] ?? setting.default
    }
    editedOutput.value.video_options = options
}

const copyEncoderOptionsPresent = computed(() => hasCopyEncoderOptions(editedOutput.value, fixedCopyLadder.value))

function resetCopyEncoderOptions() {
    clearCopyEncoderOptions(editedOutput.value, fixedCopyLadder.value)
}

function setVideoOption(key: string, value: string | number) {
    editedOutput.value.video_options = updateVideoOption(editedOutput.value.video_options, key, value)
}

function setAudioCodec() {
    editedOutput.value.audio_options = {}
}

function setAudioOption(key: string, value: string | number) {
    editedOutput.value.audio_options = {
        ...editedOutput.value.audio_options,
        [key]: String(value),
    }
}

function addAudioOption() {
    const options = editedOutput.value.audio_options
    const key = newAudioOptionName.value.trim()
    const value = newAudioOptionValue.value.trim()
    if (!key || !value || key in options) return
    editedOutput.value.audio_options = { ...options, [key]: value }
    newAudioOptionName.value = ''
    newAudioOptionValue.value = ''
}

function renameAudioOption(previousKey: string, event: Event) {
    const input = event.target as HTMLInputElement
    const key = input.value.trim()
    const options = { ...editedOutput.value.audio_options }
    if (!key || (key !== previousKey && key in options)) {
        input.value = previousKey
        return
    }
    const value = options[previousKey]
    delete options[previousKey]
    options[key] = value
    editedOutput.value.audio_options = options
}

function removeAudioOption(key: string) {
    const options = { ...editedOutput.value.audio_options }
    delete options[key]
    editedOutput.value.audio_options = options
}

function addMuxerOption() {
    const options = editedOutput.value.muxer_options
    const key = newMuxerOptionName.value.trim()
    const value = newMuxerOptionValue.value.trim()
    if (!key || !value || dedicatedMoqOption(key) || dedicatedHlsOption(key) || key in options) {
        return
    }
    editedOutput.value.muxer_options = { ...options, [key]: value }
    newMuxerOptionName.value = ''
    newMuxerOptionValue.value = ''
}

function addProtocolOption() {
    const options = editedOutput.value.protocol_options
    const key = newProtocolOptionName.value.trim()
    const value = newProtocolOptionValue.value
    if (!key || !value.trim() || key in options) {
        return
    }
    editedOutput.value.protocol_options = { ...options, [key]: value }
    newProtocolOptionName.value = ''
    newProtocolOptionValue.value = ''
}

function renameProtocolOption(previousKey: string, event: Event) {
    const input = event.target as HTMLInputElement
    const key = input.value.trim()
    const options = { ...editedOutput.value.protocol_options }
    if (!key || (key !== previousKey && key in options)) {
        input.value = previousKey
        return
    }
    const value = options[previousKey]
    delete options[previousKey]
    options[key] = value
    editedOutput.value.protocol_options = options
}

function setProtocolOption(key: string, value: string) {
    editedOutput.value.protocol_options = {
        ...editedOutput.value.protocol_options,
        [key]: value,
    }
}

function removeProtocolOption(key: string) {
    const options = { ...editedOutput.value.protocol_options }
    delete options[key]
    editedOutput.value.protocol_options = options
}

function renameMuxerOption(previousKey: string, event: Event) {
    const input = event.target as HTMLInputElement
    const key = input.value.trim()
    const options = { ...editedOutput.value.muxer_options }
    if (!key || dedicatedMoqOption(key) || dedicatedHlsOption(key) || (key !== previousKey && key in options)) {
        input.value = previousKey
        return
    }
    const value = options[previousKey]
    delete options[previousKey]
    options[key] = value
    editedOutput.value.muxer_options = options
}

function setMuxerOption(key: string, value: string) {
    editedOutput.value.muxer_options = {
        ...editedOutput.value.muxer_options,
        [key]: value,
    }
}

function removeMuxerOption(key: string) {
    const options = { ...editedOutput.value.muxer_options }
    delete options[key]
    editedOutput.value.muxer_options = options
}

function addMetadata() {
    const metadata = editedOutput.value.metadata_options
    const key = newMetadataKey.value.trim()
    const value = newMetadataValue.value.trim()
    if (!key || !value || Object.hasOwn(metadata, key)) return
    editedOutput.value.metadata_options = { ...metadata, [key]: value }
    newMetadataKey.value = ''
    newMetadataValue.value = ''
}

function renameMetadata(previousKey: string, event: Event) {
    const input = event.target as HTMLInputElement
    const key = input.value.trim()
    const metadata = { ...editedOutput.value.metadata_options }
    if (!key || (key !== previousKey && Object.hasOwn(metadata, key))) {
        input.value = previousKey
        return
    }
    const value = metadata[previousKey]
    delete metadata[previousKey]
    metadata[key] = value
    editedOutput.value.metadata_options = metadata
}

function setMetadata(key: string, value: string) {
    editedOutput.value.metadata_options = {
        ...editedOutput.value.metadata_options,
        [key]: value,
    }
}

function removeMetadata(key: string) {
    const metadata = { ...editedOutput.value.metadata_options }
    delete metadata[key]
    editedOutput.value.metadata_options = metadata
}

function eventValue(event: Event): string {
    return (event.target as HTMLInputElement).value
}

watch(output, (mode) => {
    if (mode !== 'hls') editedOutput.value.muxer_options = selectHlsPackager(editedOutput.value.muxer_options)
    if (mode !== 'moq') {
        moqOwnAudio.value = false
        moqCanvas2d.value = false
    }
})

watch(
    () => [
        output.value,
        editedOutput.value.stream_type,
        editedOutput.value.video_codec,
        codecOptions.value,
        usesEncodingSource.value,
        moqOwnAudio.value,
        configStore.playout.processing.stream_copy,
        fixedCopyLadder.value,
    ],
    () => {
        if (
            (usesEncodingSource.value && !moqOwnAudio.value) ||
            (configStore.playout.processing.stream_copy && !fixedCopyLadder.value)
        )
            return

        const video = codecOptions.value.video
        const audio = codecOptions.value.audio

        if (
            !usesEncodingSource.value &&
            video.length > 0 &&
            !video.some((codec) => codec.name === editedOutput.value.video_codec)
        ) {
            editedOutput.value.video_codec = video[0].name
        }
        if (audio.length > 0 && !audio.some((codec) => codec.name === editedOutput.value.audio_codec)) {
            editedOutput.value.audio_codec = audio[0].name
            setAudioCodec()
        }
        if (!usesEncodingSource.value) normalizeVideoOptions()
    },
    { immediate: true },
)

function addHlsVariant() {
    hlsVariants.value = [
        ...hlsVariants.value,
        {
            name: '',
            width: '1280',
            height: '720',
            videoBitrate: '2500k',
            audioBitrate: '128k',
            frameRate: '',
            sampleRate: '',
            audioLayout: '',
        },
    ]
}

function removeHlsVariant(index: number) {
    const rows = [...hlsVariants.value]
    rows.splice(index, 1)
    hlsVariants.value = rows
}

function updateHlsVariant(index: number, field: keyof HlsVariantRow, value: string) {
    const rows = [...hlsVariants.value]
    rows[index] = { ...rows[index], [field]: value }
    hlsVariants.value = rows
}
</script>
<template>
    <fieldset
        v-if="output === 'stream' && (!configStore.playout.processing.stream_copy || forwardsIngest)"
        class="fieldset"
    >
        <label class="fieldset">
            <span class="fieldset-legend">{{ t('config.outputMediaSource') }}</span>
            <select
                v-model="editedOutput.forward_listener_id"
                class="select select-sm w-full"
                @change="changeMediaSource"
            >
                <option :value="null">{{ t('config.outputProgramMedia') }}</option>
                <option
                    v-for="listener in configStore.playout.ingest.listeners.filter(
                        (item) => item.id > 0 && (item.backend === 'rtmp' || item.backend === 'srt'),
                    )"
                    :key="listener.id"
                    :value="listener.id"
                    :disabled="configStore.playout.processing.stream_copy"
                >
                    {{ listener.name || listener.backend.toUpperCase() + ' #' + listener.id }}
                </option>
            </select>
        </label>
        <label v-if="forwardsIngest" class="fieldset">
            <span class="fieldset-legend">{{ t('config.forwardProcessing') }}</span>
            <select
                v-model="editedOutput.forward_mode"
                class="select select-sm w-full"
                @change="
                    editedOutput.inherit_resolution =
                        editedOutput.forward_mode === 'copy' || editedOutput.inherit_resolution
                "
            >
                <option value="auto">{{ t('config.encoderChoices.automatic') }}</option>
                <option value="copy">{{ t('config.forwardCopy') }}</option>
                <option value="transcode">{{ t('config.forwardTranscode') }}</option>
            </select>
        </label>
    </fieldset>
    <div>
        <div v-if="editedOutput.mode === 'stream'" class="grid gap-3 sm:grid-cols-2">
            <fieldset class="fieldset">
                <legend class="fieldset-legend">{{ t('config.streamType') }}</legend>
                <select v-model="editedOutput.stream_type" class="select select-sm w-full">
                    <option value="rtmp">RTMP</option>
                    <option value="srt">SRT</option>
                    <option value="udp">UDP</option>
                    <option v-if="!forwardsIngest" value="custom">{{ t('config.custom') }}</option>
                </select>
            </fieldset>
            <fieldset v-if="editedOutput.stream_type === 'custom'" class="fieldset">
                <legend class="fieldset-legend">{{ t('config.streamFormat') }}</legend>
                <input
                    v-model="editedOutput.stream_format"
                    type="text"
                    class="input input-sm w-full"
                    placeholder="decklink"
                />
            </fieldset>
            <fieldset class="fieldset">
                <legend class="fieldset-legend">
                    {{ editedOutput.stream_type === 'custom' ? t('config.streamTarget') : t('config.streamUrl') }}
                </legend>
                <input
                    v-model="editedOutput.stream_url"
                    :type="editedOutput.stream_type === 'custom' ? 'text' : 'url'"
                    name="stream_url"
                    class="input input-sm w-full"
                />
            </fieldset>
        </div>
        <label
            v-if="
                output === 'stream' &&
                configStore.playout.processing.stream_copy &&
                !forwardsIngest &&
                (editedOutput.stream_type !== 'custom' || streamCopyTranscodeFallback)
            "
            class="fieldset"
        >
            <span class="flex items-center gap-2">
                <input v-model="streamCopyTranscodeFallback" type="checkbox" class="toggle toggle-sm" />
                {{ t('config.hlsCopyTranscodeFallback') }}
            </span>
            <span class="fieldset-label">{{ t('config.streamCopyTranscodeFallbackHelp') }}</span>
        </label>
        <fieldset v-if="editedOutput.mode === 'desktop'" class="fieldset mt-2 rounded-box w-full">
            <label class="fieldset-label text-base-content">
                <input v-model="editedOutput.desktop_fullscreen" type="checkbox" class="checkbox" />
                {{ t('config.fullscreen') }}
            </label>
        </fieldset>

        <div v-if="output === 'device'" class="grid gap-3 sm:grid-cols-2">
            <label class="fieldset">
                <span class="fieldset-legend">{{ t('config.deviceBackend') }}</span>
                <select
                    :value="editedOutput.device_backend"
                    class="select select-sm w-full"
                    @change="changeDeviceBackend"
                >
                    <option v-if="configStore.outputCodecs.ndi_available || !decklink" value="ndi">NDI</option>
                    <option v-if="configStore.outputCodecs.decklink_available || decklink" value="decklink">
                        DeckLink SDI
                    </option>
                </select>
            </label>
            <div class="fieldset">
                <label v-if="decklink && decklinkDevices.length" class="fieldset">
                    <span class="fieldset-legend">{{ t('config.decklinkDevice') }}</span>
                    <select
                        v-model="decklinkSelection"
                        class="select select-sm w-full"
                        :required="editedOutput.enabled && !manualDecklink"
                    >
                        <option value="" disabled>{{ t('config.selectDecklinkDevice') }}</option>
                        <option
                            v-if="!detectedDecklinkId && editedOutput.device_identifier"
                            :value="editedOutput.device_identifier"
                        >
                            {{ editedOutput.device_identifier }}
                        </option>
                        <option v-for="{ id, label, incompatible } in decklinkDevices" :key="id" :value="id">
                            {{ incompatible ? t('config.decklinkIncompatibleDevice', { name: label }) : label }}
                        </option>
                        <option :value="null">{{ t('config.decklinkManualEntry') }}</option>
                    </select>
                </label>
                <label v-if="!decklink || !decklinkDevices.length || manualDecklink" class="fieldset">
                    <span class="fieldset-legend">{{
                        t(decklink ? 'config.decklinkDeviceIdentifier' : 'config.ndiSourceName')
                    }}</span>
                    <input
                        v-model.trim="editedOutput.device_identifier"
                        type="text"
                        class="input input-sm w-full"
                        :required="editedOutput.enabled"
                    />
                </label>
                <span v-if="decklink" class="label">1080p{{ programFrameRate }} · UYVY · PCM 48 kHz</span>
            </div>
        </div>
        <fieldset
            v-if="
                output !== 'desktop' &&
                output !== 'device' &&
                !forwardsIngest &&
                (!configStore.playout.processing.stream_copy || usesEncodingSource)
            "
            class="fieldset"
        >
            <label class="fieldset">
                <span class="fieldset-legend">{{ t('config.encodingSource') }}</span>
                <select
                    v-model="editedOutput.encoding_source_id"
                    class="select select-sm w-full"
                    @change="changeEncodingSource"
                >
                    <option :value="null">{{ t('config.encodingOwn') }}</option>
                    <option
                        v-if="usesEncodingSource && !selectedSource"
                        :value="editedOutput.encoding_source_id"
                        disabled
                    >
                        {{ t('config.encodingSourceUnavailable') }}
                    </option>
                    <option
                        v-for="source in encodingSources"
                        :key="source.id"
                        :value="source.id"
                        :disabled="configStore.playout.processing.stream_copy"
                    >
                        {{ source.label || `${outputModeLabel(source.mode)} #${source.id}` }}
                    </option>
                </select>
            </label>
            <label v-if="sourceVariants.length" class="fieldset">
                <span class="fieldset-legend">{{ t('config.hlsVariants') }}</span>
                <select v-model="editedOutput.encoding_variant" class="select select-sm w-full">
                    <option v-for="name in sourceVariants" :key="name" :value="name">{{ name }}</option>
                </select>
            </label>
            <p class="text-sm">{{ t('config.encodingSourceHelp') }}</p>
            <label v-if="output === 'moq' && usesEncodingSource" class="fieldset">
                <span class="fieldset-legend">{{ t('config.moqAudioSource') }}</span>
                <select v-model="moqOwnAudio" class="select select-sm w-full">
                    <option :value="false">{{ t('config.moqInheritAudio') }}</option>
                    <option :value="true">{{ t('config.moqEncodeAudio') }}</option>
                </select>
            </label>
            <p v-if="moqInheritedAudioUnavailable" role="status" class="text-sm text-error">
                {{ t('config.moqIncompatibleSourceAudio') }}
            </p>
        </fieldset>
        <button
            v-if="configStore.playout.processing.stream_copy && copyEncoderOptionsPresent"
            type="button"
            class="btn btn-sm btn-outline"
            @click="resetCopyEncoderOptions"
        >
            {{ t(fixedCopyLadder ? 'config.streamCopyClearAudioTracks' : 'config.streamCopyClearOptions') }}
        </button>

        <fieldset v-if="showEncoder && !decklink" class="fieldset">
            <legend class="fieldset-legend">{{ t('config.outputFormat') }}</legend>
            <label class="fieldset-label text-base-content">
                <input v-model="editedOutput.inherit_resolution" type="checkbox" class="checkbox checkbox-sm" />
                {{ t('config.outputInheritResolution') }}</label
            >
            <div v-if="!editedOutput.inherit_resolution" class="grid gap-3 sm:grid-cols-2">
                <label class="fieldset">
                    <span class="fieldset-legend">{{ t('config.width') }}</span>
                    <input
                        v-model.number="editedOutput.width"
                        type="number"
                        min="1"
                        step="1"
                        class="input input-sm w-full"
                    />
                </label>
                <label class="fieldset">
                    <span class="fieldset-legend">{{ t('config.height') }}</span>
                    <input
                        v-model.number="editedOutput.height"
                        type="number"
                        min="1"
                        step="1"
                        class="input input-sm w-full"
                    />
                </label>
            </div>
        </fieldset>

        <fieldset
            v-if="showAudioEncoder && (output === 'hls' || output === 'stream' || output === 'moq')"
            class="fieldset"
        >
            <legend class="fieldset-legend">{{ t('config.encodingSettings') }}</legend>
            <div class="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
                <label v-if="showEncoder" class="fieldset">
                    <span class="fieldset-legend">{{ t('config.videoCodec') }}</span>
                    <select v-model="editedOutput.video_codec" class="select select-sm w-full">
                        <option v-for="codec in codecOptions.video" :key="codec.name" :value="codec.name">
                            {{ codecLabel(codec) }}
                        </option>
                    </select>
                </label>
                <label class="fieldset">
                    <span class="fieldset-legend">{{ t('config.audioCodec') }}</span>
                    <select v-model="editedOutput.audio_codec" class="select select-sm w-full" @change="setAudioCodec">
                        <option v-for="codec in codecOptions.audio" :key="codec.name" :value="codec.name">
                            {{ codecLabel(codec) }}
                        </option>
                    </select>
                </label>
                <label v-if="supportsAudioMode && !fixedCopyLadder" class="fieldset">
                    <span class="fieldset-legend">{{ t('config.audioMode') }}</span>
                    <select
                        :value="editedOutput.audio_mode ?? 'stereo'"
                        class="select select-sm w-full"
                        @change="editedOutput.audio_mode = eventValue($event) as OutputAudioMode"
                    >
                        <option value="stereo">Stereo</option>
                        <option
                            v-if="output === 'stream'"
                            value="surround"
                            :disabled="configStore.playout.audio.program_layout !== '5.1'"
                        >
                            5.1
                        </option>
                        <option
                            value="stereo_and_surround"
                            :disabled="configStore.playout.audio.program_layout !== '5.1'"
                        >
                            Stereo + 5.1
                        </option>
                    </select>
                </label>
                <template v-for="setting in videoSettings" :key="setting.key">
                    <label v-if="showEncoder && settingIsVisible(setting)" class="fieldset">
                        <span class="fieldset-legend">{{ encoderSettingLabel(setting) }}</span>
                        <select
                            v-if="setting.kind === 'select'"
                            :value="editedOutput.video_options[setting.key]"
                            class="select select-sm w-full"
                            @change="setVideoOption(setting.key, eventValue($event))"
                        >
                            <option
                                v-for="choice in setting.choices"
                                :key="choice.value"
                                :value="choice.value"
                                :disabled="videoChoiceDisabled(setting.key, choice.value, editedOutput.video_options)"
                            >
                                {{ encoderChoiceLabel(choice) }}
                            </option>
                        </select>
                        <input
                            v-else
                            :value="editedOutput.video_options[setting.key]"
                            type="number"
                            :min="setting.minimum ?? undefined"
                            :max="setting.maximum ?? undefined"
                            step="1"
                            class="input input-sm w-full"
                            @input="setVideoOption(setting.key, eventValue($event))"
                        />
                    </label>
                </template>
                <label v-if="audioUsesBitrate" class="fieldset">
                    <span class="fieldset-legend">{{ t('config.audioBitrate') }}</span>
                    <input
                        v-model.number="editedOutput.audio_bitrate"
                        type="number"
                        min="1"
                        class="input input-sm w-full"
                    />
                </label>
            </div>
            <div v-if="supportsAudioMode && !fixedCopyLadder" class="mt-2 grid gap-2">
                <details
                    v-for="layout in trackLayouts"
                    :key="layout"
                    class="collapse collapse-plus bg-base-100/40 border-2 border-base-100"
                >
                    <summary class="collapse-title font-semibold">
                        {{ layout === 'stereo' ? 'Stereo' : '5.1' }}
                    </summary>
                    <div class="collapse-content">
                        <div class="grid gap-x-3 sm:grid-cols-2">
                            <label v-if="output === 'hls'" class="fieldset">
                                <span class="fieldset-label">{{ t('config.audioTrackTitle') }}</span>
                                <input
                                    :value="track(layout).title"
                                    class="input input-sm w-full"
                                    maxlength="128"
                                    @change="updateTrack(layout, { title: eventValue($event) })"
                                />
                            </label>
                            <label class="fieldset">
                                <span class="fieldset-label">{{ t('config.audioTrackLanguage') }}</span>
                                <input
                                    :value="track(layout).language"
                                    class="input input-sm w-full"
                                    :placeholder="output === 'hls' ? 'de-DE' : 'deu'"
                                    @change="updateTrack(layout, { language: eventValue($event) })"
                                />
                            </label>
                            <label class="fieldset">
                                <span class="fieldset-label">{{ t('config.audioCodec') }}</span>
                                <select
                                    :value="track(layout).codec ?? ''"
                                    class="select select-sm w-full"
                                    @change="
                                        updateTrack(layout, {
                                            codec: eventValue($event) || null,
                                            encoder_options: null,
                                        })
                                    "
                                >
                                    <option value="">{{ editedOutput.audio_codec }}</option>
                                    <option v-for="codec in codecOptions.audio" :key="codec.name" :value="codec.name">
                                        {{ codecLabel(codec) }}
                                    </option>
                                </select>
                            </label>
                            <label class="fieldset">
                                <span class="fieldset-label">{{ t('config.audioBitrate') }}</span>
                                <input
                                    :value="track(layout).bitrate === null ? '' : track(layout).bitrate! / 1000"
                                    type="number"
                                    min="1"
                                    :placeholder="String(editedOutput.audio_bitrate)"
                                    class="input input-sm w-full"
                                    @change="
                                        updateTrack(layout, { bitrate: Number(eventValue($event)) * 1000 || null })
                                    "
                                />
                            </label>
                        </div>
                        <div class="mt-2 grid gap-2">
                            <details class="collapse collapse-arrow border border-base-100">
                                <summary class="collapse-title py-2 text-sm font-medium">
                                    {{ t('config.audioChannelMap') }}
                                </summary>
                                <div class="collapse-content">
                                    <p class="fieldset-label mb-2 whitespace-normal">
                                        {{ t('config.audioChannelMapHelp') }}
                                    </p>
                                    <div class="grid gap-2 sm:grid-cols-2">
                                        <label
                                            v-for="speaker in layout === 'stereo' ? stereoSpeakers : surroundSpeakers"
                                            :key="speaker"
                                            class="flex items-center gap-2"
                                        >
                                            <span class="w-8 shrink-0">{{ speaker }}</span>
                                            <select
                                                :value="track(layout).channel_map?.[speaker] ?? ''"
                                                class="select select-sm min-w-0 flex-1"
                                                @change="routeSpeaker(layout, speaker, eventValue($event))"
                                            >
                                                <option value="">{{ t('config.audioChannelUnmapped') }}</option>
                                                <option v-for="source in programSpeakers" :key="source" :value="source">
                                                    {{ source }}
                                                </option>
                                            </select>
                                        </label>
                                    </div>
                                    <button
                                        v-if="Object.keys(track(layout).channel_map ?? {}).length"
                                        type="button"
                                        class="btn btn-ghost btn-sm mt-2"
                                        @click="updateTrack(layout, { channel_map: {} })"
                                    >
                                        {{ t('config.audioChannelMapReset') }}
                                    </button>
                                </div>
                            </details>
                            <details class="collapse collapse-arrow border border-base-100">
                                <summary class="collapse-title py-2 text-sm font-medium">
                                    {{ t('config.audioEncoderOptions') }}
                                </summary>
                                <div class="collapse-content">
                                    <div
                                        v-for="(value, name) in track(layout).encoder_options"
                                        :key="name"
                                        class="flex items-center gap-2"
                                    >
                                        <code class="min-w-0 wrap-anywhere">{{ name }}={{ value }}</code>
                                        <button
                                            type="button"
                                            class="btn btn-ghost btn-xs"
                                            :aria-label="String(name)"
                                            @click="removeTrackOption(layout, String(name))"
                                        >
                                            <i class="bi bi-x-lg" aria-hidden="true" />
                                        </button>
                                    </div>
                                    <div class="mt-2 flex gap-1">
                                        <input
                                            v-model="trackOptionDraft[layout].name"
                                            class="input input-sm min-w-0 flex-1"
                                            :aria-label="t('config.audioOptionName')"
                                            :placeholder="t('config.audioOptionName')"
                                        />
                                        <input
                                            v-model="trackOptionDraft[layout].value"
                                            class="input input-sm min-w-0 flex-1"
                                            :aria-label="t('config.audioOptionValue')"
                                            :placeholder="t('config.audioOptionValue')"
                                        />
                                        <button
                                            type="button"
                                            class="btn btn-sm"
                                            aria-label="+"
                                            @click="addTrackOption(layout)"
                                        >
                                            +
                                        </button>
                                    </div>
                                </div>
                            </details>
                        </div>
                    </div>
                </details>
            </div>
        </fieldset>

        <fieldset v-if="output === 'moq'" class="fieldset">
            <label class="fieldset-label text-base-content">
                <input v-model="moqCanvas2d" type="checkbox" class="toggle toggle-sm" />
                {{ t('config.moqCanvas2d') }}
            </label>
            <p class="text-sm">{{ t('config.moqCanvas2dHelp') }}</p>
        </fieldset>

        <p v-if="moqAacLcProbeFailed" role="status" class="text-sm text-error">
            {{ t('config.moqAacLcProbeFailed') }}
        </p>

        <div
            v-if="output === 'hls' || output === 'stream' || output === 'moq'"
            class="collapse collapse-plus bg-base-100/40 border-2 border-base-100 my-4"
        >
            <input
                type="checkbox"
                :checked="
                    (showAudioEncoder && Object.keys(editedOutput.audio_options).length !== 0) ||
                    Object.keys(editedOutput.muxer_options).some((key) => !dedicatedMoqOption(key)) ||
                    Object.keys(editedOutput.metadata_options).length !== 0 ||
                    Object.keys(editedOutput.protocol_options).length !== 0
                "
                :aria-label="t('player.advanced')"
            />
            <div class="collapse-title font-semibold">{{ t('player.advanced') }}</div>
            <div class="collapse-content">
                <fieldset
                    v-if="showAudioEncoder && (output === 'hls' || output === 'stream' || output === 'moq')"
                    class="fieldset"
                >
                    <legend class="fieldset-legend">{{ t('config.audioEncoderOptions') }}</legend>
                    <p class="fieldset-label items-baseline mb-2">{{ t('config.audioEncoderOptionsHelp') }}</p>
                    <div
                        v-for="[key, value] in Object.entries(editedOutput.audio_options)"
                        :key="key"
                        class="flex flex-wrap items-center gap-2 mb-2"
                    >
                        <input
                            :value="key"
                            type="text"
                            class="input input-sm w-48"
                            @change="renameAudioOption(key, $event)"
                        />
                        <input
                            :value="value"
                            type="text"
                            class="input input-sm grow"
                            @input="setAudioOption(key, eventValue($event))"
                        />
                        <button class="btn btn-sm btn-ghost" type="button" @click="removeAudioOption(key)">
                            {{ t('config.remove') }}
                        </button>
                    </div>
                    <div class="flex flex-wrap items-center gap-2">
                        <input
                            v-model="newAudioOptionName"
                            type="text"
                            class="input input-sm w-48"
                            :placeholder="t('config.audioOptionName')"
                        />
                        <input
                            v-model="newAudioOptionValue"
                            type="text"
                            class="input input-sm grow"
                            :placeholder="t('config.audioOptionValue')"
                        />
                        <button
                            class="btn btn-sm"
                            type="button"
                            :disabled="
                                !newAudioOptionName.trim() ||
                                !newAudioOptionValue.trim() ||
                                newAudioOptionName.trim() in editedOutput.audio_options
                            "
                            @click="addAudioOption"
                        >
                            {{ t('config.addAudioOption') }}
                        </button>
                    </div>
                </fieldset>

                <fieldset v-if="output === 'hls' || output === 'stream' || output === 'moq'" class="fieldset">
                    <legend class="fieldset-legend">{{ t('config.muxerOptions') }}</legend>
                    <p class="fieldset-label items-baseline mb-2">{{ t('config.muxerOptionsHelp') }}</p>
                    <div
                        v-for="[key, value] in visibleMuxerOptions"
                        :key="key"
                        class="flex flex-wrap items-center gap-2 mb-2"
                    >
                        <input
                            :value="key"
                            type="text"
                            name="muxer_option_key"
                            class="input input-sm w-48"
                            @change="renameMuxerOption(key, $event)"
                        />
                        <input
                            :value="value"
                            type="text"
                            name="muxer_option_value"
                            class="input input-sm grow"
                            @input="setMuxerOption(key, eventValue($event))"
                        />
                        <button class="btn btn-sm btn-ghost" type="button" @click="removeMuxerOption(key)">
                            {{ t('config.remove') }}
                        </button>
                    </div>
                    <div class="flex flex-wrap items-center gap-2">
                        <input
                            v-model="newMuxerOptionName"
                            type="text"
                            class="input input-sm w-48"
                            :placeholder="t('config.muxerOptionName')"
                        />
                        <input
                            v-model="newMuxerOptionValue"
                            type="text"
                            class="input input-sm grow"
                            :placeholder="t('config.muxerOptionValue')"
                        />
                        <button
                            class="btn btn-sm"
                            type="button"
                            :disabled="
                                !newMuxerOptionName.trim() ||
                                !newMuxerOptionValue.trim() ||
                                dedicatedMoqOption(newMuxerOptionName.trim()) ||
                                dedicatedHlsOption(newMuxerOptionName.trim()) ||
                                newMuxerOptionName.trim() in editedOutput.muxer_options
                            "
                            @click="addMuxerOption"
                        >
                            {{ t('config.addMuxerOption') }}
                        </button>
                    </div>
                </fieldset>

                <fieldset v-if="output === 'hls' || output === 'stream' || output === 'moq'" class="fieldset">
                    <legend class="fieldset-legend">{{ t('config.outputMetadata') }}</legend>
                    <p class="fieldset-label items-baseline mb-2">{{ t('config.outputMetadataHelp') }}</p>
                    <div
                        v-for="[key, value] in Object.entries(editedOutput.metadata_options)"
                        :key="key"
                        class="flex flex-wrap items-center gap-2 mb-2"
                    >
                        <input
                            :value="key"
                            type="text"
                            class="input input-sm w-48"
                            @change="renameMetadata(key, $event)"
                        />
                        <input
                            :value="value"
                            type="text"
                            class="input input-sm grow"
                            @input="setMetadata(key, eventValue($event))"
                        />
                        <button class="btn btn-sm btn-ghost" type="button" @click="removeMetadata(key)">
                            {{ t('config.remove') }}
                        </button>
                    </div>
                    <div class="flex flex-wrap items-center gap-2">
                        <input
                            v-model="newMetadataKey"
                            type="text"
                            class="input input-sm w-48"
                            :placeholder="t('config.metadataKey')"
                        />
                        <input
                            v-model="newMetadataValue"
                            type="text"
                            class="input input-sm grow"
                            :placeholder="t('config.metadataValue')"
                        />
                        <button
                            class="btn btn-sm"
                            type="button"
                            :disabled="
                                !newMetadataKey.trim() ||
                                !newMetadataValue.trim() ||
                                Object.hasOwn(editedOutput.metadata_options, newMetadataKey.trim())
                            "
                            @click="addMetadata"
                        >
                            {{ t('config.addMetadata') }}
                        </button>
                    </div>
                </fieldset>

                <fieldset v-if="output === 'stream'" class="fieldset">
                    <legend class="fieldset-legend">{{ t('config.protocolOptions') }}</legend>
                    <p class="fieldset-label items-baseline mb-2">{{ t('config.protocolOptionsHelp') }}</p>
                    <div
                        v-for="[key, value] in Object.entries(editedOutput.protocol_options)"
                        :key="key"
                        class="flex flex-wrap items-center gap-2 mb-2"
                    >
                        <input
                            :value="key"
                            type="text"
                            name="protocol_option_key"
                            class="input input-sm w-48"
                            @change="renameProtocolOption(key, $event)"
                        />
                        <input
                            :value="value"
                            type="text"
                            name="protocol_option_value"
                            class="input input-sm grow"
                            @input="setProtocolOption(key, eventValue($event))"
                        />
                        <button class="btn btn-sm btn-ghost" type="button" @click="removeProtocolOption(key)">
                            {{ t('config.remove') }}
                        </button>
                    </div>
                    <div class="flex flex-wrap items-center gap-2">
                        <input
                            v-model="newProtocolOptionName"
                            type="text"
                            class="input input-sm w-48"
                            :placeholder="t('config.protocolOptionName')"
                        />
                        <input
                            v-model="newProtocolOptionValue"
                            type="text"
                            class="input input-sm grow"
                            :placeholder="t('config.protocolOptionValue')"
                        />
                        <button
                            class="btn btn-sm"
                            type="button"
                            :disabled="
                                !newProtocolOptionName.trim() ||
                                !newProtocolOptionValue.trim() ||
                                newProtocolOptionName.trim() in editedOutput.protocol_options
                            "
                            @click="addProtocolOption"
                        >
                            {{ t('config.addProtocolOption') }}
                        </button>
                    </div>
                </fieldset>
            </div>
        </div>

        <fieldset v-if="output === 'hls'" class="fieldset">
            <legend class="fieldset-legend">{{ t('config.hlsSettings') }}</legend>
            <label class="fieldset">
                <span class="fieldset-legend">{{ t('config.hlsPackager') }}</span>
                <select v-model="hlsPackager" class="select select-sm w-full">
                    <option value="ffmpeg" :disabled="configStore.playout.processing.stream_copy">
                        {{ t('config.hlsPackagerLegacy') }}
                    </option>
                    <option value="native">{{ t('config.hlsPackagerNative') }}</option>
                </select>
                <span v-if="hlsPackager === 'native'" class="fieldset-label">{{ t('config.hlsPackagerHelp') }}</span>
            </label>
            <label v-if="hlsPackager === 'native'" class="fieldset">
                <span class="fieldset-legend">{{ t('config.hlsSegmentType') }}</span>
                <select v-model="hlsSegmentType" class="select select-sm w-full">
                    <option value="">{{ t('config.hlsSegmentTypeAuto') }}</option>
                    <option value="mpegts">MPEG-TS (H.264)</option>
                    <option value="fmp4">fMP4 (H.264, HEVC, AV1)</option>
                </select>
            </label>
            <label
                v-if="hlsPackager === 'native' && editedOutput.audio_mode !== 'stereo_and_surround'"
                class="fieldset"
            >
                <span class="flex items-center gap-2">
                    <input
                        v-model="hlsSharedAudio"
                        :disabled="
                            hlsCopySourceVariants && configStore.playout.processing.stream_copy && !fixedCopyLadder
                        "
                        type="checkbox"
                        class="toggle toggle-primary toggle-sm"
                    />
                    <span>{{ t('config.hlsSharedAudio') }}</span>
                </span>
                <span class="fieldset-label">{{ t('config.hlsSharedAudioHelp') }}</span>
            </label>
            <label v-if="configStore.playout.processing.stream_copy && hlsPackager === 'native'" class="fieldset">
                <span class="flex items-center gap-2">
                    <input
                        v-model="hlsCopyCodecSwitch"
                        :disabled="
                            !hlsCopyCodecSwitch &&
                            (hlsSegmentType !== 'fmp4' ||
                                hlsSharedAudio ||
                                hlsCopySourceVariants ||
                                hlsCopyFixedProfile)
                        "
                        type="checkbox"
                        class="toggle toggle-sm"
                    />
                    {{ t('config.hlsCopyCodecSwitch') }}
                </span>
                <span class="fieldset-label">{{ t('config.hlsCopyCodecSwitchHelp') }}</span>
            </label>
            <label v-if="configStore.playout.processing.stream_copy && hlsPackager === 'native'" class="fieldset">
                <span class="flex items-center gap-2">
                    <input
                        :checked="hlsCopyTranscodeFallback"
                        type="checkbox"
                        class="toggle toggle-sm"
                        @change="changeHlsCopyFallback"
                    />
                    {{ t('config.hlsCopyTranscodeFallback') }}
                </span>
                <span class="fieldset-label">{{ t('config.hlsCopyTranscodeFallbackHelp') }}</span>
            </label>
            <label v-if="configStore.playout.processing.stream_copy && hlsPackager === 'native'" class="fieldset">
                <span class="flex items-center gap-2">
                    <input
                        v-model="hlsCopySourceVariants"
                        :disabled="
                            !hlsCopySourceVariants &&
                            ((hlsSharedAudio && !hlsCopyTranscodeFallback) || hlsCopyCodecSwitch)
                        "
                        type="checkbox"
                        class="toggle toggle-sm"
                    />
                    {{ t('config.hlsCopySourceVariants') }}
                </span>
                <span class="fieldset-label">{{
                    t(fixedCopyLadder ? 'config.hlsConfiguredCopyLadderHelp' : 'config.hlsCopySourceVariantsHelp')
                }}</span>
            </label>
            <label
                v-if="
                    configStore.playout.processing.stream_copy && hlsPackager === 'native' && hlsCopyTranscodeFallback
                "
                class="fieldset"
            >
                <span class="flex items-center gap-2">
                    <input v-model="hlsCopyFixedProfile" type="checkbox" class="toggle toggle-sm" />
                    {{ t('config.hlsCopyFixedProfile') }}
                </span>
                <span class="fieldset-label">{{ t('config.hlsCopyFixedProfileHelp') }}</span>
            </label>
            <details
                v-if="(fixedCopyLadder && hlsSharedAudio) || hlsCopyAudio.length"
                class="collapse collapse-plus bg-base-100/40 border-2 border-base-100"
            >
                <summary class="collapse-title font-semibold">{{ t('config.hlsCopyAudioRenditions') }}</summary>
                <div class="collapse-content">
                    <p class="fieldset-label mb-2">{{ t('config.hlsCopyAudioRenditionsHelp') }}</p>
                    <div v-for="(track, index) in hlsCopyAudio" :key="index" class="mb-2 flex flex-wrap gap-2">
                        <input
                            :value="track.source_track"
                            :aria-label="t('config.hlsCopyAudioSourceTrack')"
                            type="number"
                            min="1"
                            max="64"
                            required
                            class="input input-sm w-20"
                            @change="
                                updateHlsCopyAudio(index, {
                                    source_track: Number(($event.target as HTMLInputElement).value),
                                })
                            "
                        />
                        <input
                            :value="track.title"
                            :aria-label="t('config.audioTrackTitle')"
                            :placeholder="t('config.audioTrackTitle')"
                            maxlength="128"
                            required
                            class="input input-sm w-40"
                            @change="
                                updateHlsCopyAudio(index, { title: ($event.target as HTMLInputElement).value.trim() })
                            "
                        />
                        <input
                            :value="track.language"
                            :aria-label="t('config.audioTrackLanguage')"
                            placeholder="de-DE"
                            maxlength="35"
                            class="input input-sm w-24"
                            @change="
                                updateHlsCopyAudio(index, {
                                    language: ($event.target as HTMLInputElement).value.trim(),
                                })
                            "
                        />
                        <button
                            class="btn btn-sm btn-outline btn-error"
                            type="button"
                            @click="hlsCopyAudio = hlsCopyAudio.filter((_, i) => i !== index)"
                        >
                            {{ t('config.remove') }}
                        </button>
                    </div>
                    <button
                        v-if="fixedCopyLadder && hlsSharedAudio"
                        :disabled="hlsCopyAudio.length >= 7"
                        class="btn btn-sm btn-outline"
                        type="button"
                        @click="addHlsCopyAudio"
                    >
                        {{ t('config.hlsCopyAddAudioRendition') }}
                    </button>
                </div>
            </details>
            <details
                v-if="hlsPackager === 'native'"
                class="collapse collapse-plus bg-base-100/40 border-2 border-base-100"
            >
                <summary class="collapse-title font-semibold">{{ t('config.hlsHttpUpload') }}</summary>
                <div class="collapse-content">
                    <label class="fieldset">
                        <span class="fieldset-legend">{{ t('config.hlsHttpUrl') }}</span>
                        <input
                            v-model.lazy.trim="hlsHttpUrl"
                            type="url"
                            class="input input-sm w-full"
                            placeholder="https://origin.example/live/"
                        />
                        <span class="fieldset-label">{{ t('config.hlsHttpUrlHelp') }}</span>
                    </label>
                    <HlsHttpAuthEditor
                        :key="hlsHttpUrl"
                        v-model="hlsHttpAuth"
                        :channel-id="configStore.channels[configStore.i]?.id"
                    />
                </div>
            </details>
            <div class="grid gap-3 sm:grid-cols-3">
                <label class="fieldset">
                    <span class="fieldset-legend">{{ t('config.hlsPlaylistName') }}</span>
                    <input v-model.trim="editedOutput.hls_playlist_name" type="text" class="input input-sm w-full" />
                </label>
                <label class="fieldset">
                    <span class="fieldset-legend">{{ t('config.hlsSegmentDuration') }}</span>
                    <input
                        v-model.number="editedOutput.hls_segment_duration"
                        type="number"
                        min="1"
                        class="input input-sm w-full"
                    />
                </label>
                <label class="fieldset">
                    <span class="fieldset-legend">{{ t('config.hlsListSize') }}</span>
                    <input
                        v-model.number="editedOutput.hls_list_size"
                        type="number"
                        min="0"
                        class="input input-sm w-full"
                    />
                </label>
            </div>
            <p class="fieldset-label items-baseline">{{ t('config.outputParam') }}</p>
        </fieldset>

        <fieldset v-if="output === 'hls' && !usesEncodingSource" class="fieldset">
            <legend class="fieldset-legend">{{ t('config.hlsVariants') }}</legend>
            <p class="fieldset-label items-baseline mb-2">{{ t('config.hlsVariantsHelp') }}</p>

            <div v-for="(variant, index) in hlsVariants" :key="index" class="flex flex-wrap items-center gap-2 mb-2">
                <input
                    :value="variant.name"
                    @input="updateHlsVariant(index, 'name', ($event.target as HTMLInputElement).value)"
                    type="text"
                    placeholder="name"
                    class="input input-sm w-24"
                />
                <input
                    :value="variant.width"
                    @input="updateHlsVariant(index, 'width', ($event.target as HTMLInputElement).value)"
                    type="number"
                    placeholder="width"
                    class="input input-sm w-20"
                />
                <span>x</span>
                <input
                    :value="variant.height"
                    @input="updateHlsVariant(index, 'height', ($event.target as HTMLInputElement).value)"
                    type="number"
                    placeholder="height"
                    class="input input-sm w-20"
                />
                <input
                    :value="variant.videoBitrate"
                    @input="updateHlsVariant(index, 'videoBitrate', ($event.target as HTMLInputElement).value)"
                    type="text"
                    placeholder="video bitrate, e.g. 5000k"
                    class="input input-sm w-32"
                />
                <input
                    v-if="!hlsSharedAudio"
                    :value="variant.audioBitrate"
                    @input="updateHlsVariant(index, 'audioBitrate', ($event.target as HTMLInputElement).value)"
                    type="text"
                    placeholder="audio bitrate, e.g. 128k"
                    class="input input-sm w-32"
                />
                <input
                    v-if="fixedCopyLadder || variant.frameRate"
                    :value="variant.frameRate"
                    :aria-label="t('config.frameRate')"
                    :placeholder="t('config.frameRate')"
                    @input="updateHlsVariant(index, 'frameRate', ($event.target as HTMLInputElement).value)"
                    type="number"
                    min="10"
                    max="60"
                    step="any"
                    class="input input-sm w-32"
                />
                <select
                    v-if="(fixedCopyLadder && !hlsSharedAudio) || variant.sampleRate"
                    :value="variant.sampleRate"
                    :aria-label="t('config.hlsVariantSampleRate')"
                    @change="updateHlsVariant(index, 'sampleRate', ($event.target as HTMLSelectElement).value)"
                    class="select select-sm w-32"
                >
                    <option value="">{{ t('config.hlsVariantSampleRate') }}</option>
                    <option value="32000">32 kHz</option>
                    <option value="44100">44.1 kHz</option>
                    <option value="48000">48 kHz</option>
                </select>
                <select
                    v-if="(fixedCopyLadder && !hlsSharedAudio) || variant.audioLayout"
                    :value="variant.audioLayout"
                    :aria-label="t('config.hlsVariantAudioLayout')"
                    @change="updateHlsVariant(index, 'audioLayout', ($event.target as HTMLSelectElement).value)"
                    class="select select-sm w-32"
                >
                    <option value="">{{ t('config.hlsVariantAudioLayout') }}</option>
                    <option value="mono">Mono</option>
                    <option value="stereo">Stereo</option>
                    <option value="5.1">5.1</option>
                </select>
                <button type="button" class="btn btn-sm btn-error btn-outline" @click="removeHlsVariant(index)">
                    {{ t('config.remove') }}
                </button>
            </div>

            <button
                type="button"
                class="btn btn-sm btn-outline mt-1"
                :disabled="configStore.playout.processing.stream_copy && !fixedCopyLadder"
                @click="addHlsVariant"
            >
                {{ t('config.addHlsVariant') }}
            </button>
        </fieldset>
    </div>
    <GenericModal
        v-if="fallbackConfirmation === editedOutput"
        :show="true"
        :title="t('config.hlsCopyTranscodeFallback')"
        :text="t('config.hlsCopyDisableFallbackConfirm')"
        :modal-action="confirmDisableHlsCopyFallback"
        max-width="800px"
    />
</template>
