<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watchPostEffect } from 'vue'
import { useRoute } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { useConfig } from '@/stores/config'
import { useAuth } from '@/stores/auth'
import { useIndex } from '@/stores/index'
import { authFetch } from '@/composables/authFetch'
import { selectHlsPackager } from '@/composables/outputHls'
import { useOutputLabels } from '@/composables/useOutputLabels'
import OutputEditor from './OutputEditor.vue'
import ProgramFrameRateSelect from './ProgramFrameRateSelect.vue'
import GenericModal from '@/components/utils/GenericModal.vue'
const configStore = useConfig()
const authStore = useAuth()
const indexStore = useIndex()
const { t } = useI18n()
const { outputModeLabel, outputStatusLabel } = useOutputLabels()
const instances = computed(() =>
    [configStore.playout.output, ...(configStore.playout.outputs ?? [])].sort(
        (a, b) => Number(b.mode === 'moq') - Number(a.mode === 'moq'),
    ),
)
const route = useRoute()
watchPostEffect(() => {
    const id = route.hash.slice('#output-'.length)
    if (route.hash.startsWith('#output-') && instances.value.some((item) => String(item.id) === id)) {
        document.getElementById(`output-${id}`)?.scrollIntoView({ block: 'nearest' })
    }
})
const deviceAvailable = computed(
    () => configStore.outputCodecs.ndi_available || configStore.outputCodecs.decklink_available,
)
const hasDecklink = computed(() =>
    instances.value.some((item) => item.mode === 'device' && item.device_backend === 'decklink'),
)
const refreshingOutputs = ref(false)

async function refreshOutputs() {
    refreshingOutputs.value = true
    try {
        await Promise.all([configStore.getPlayoutOutputs(), configStore.getPlayoutCodecs()])
    } finally {
        refreshingOutputs.value = false
    }
}

const streamCopy = computed(() => configStore.playout.processing.stream_copy)
const newMode = ref<'hls' | 'stream' | 'desktop' | 'moq' | 'device'>('stream')
const keys = new WeakMap<object, number>()
let nextKey = 0
function instanceKey(item: object) {
    if (!keys.has(item)) keys.set(item, ++nextKey)
    return keys.get(item)!
}
function runtime(output: PlayoutConfigExt['output']) {
    return configStore.outputs.find((item) => item.id === output.id && item.name === output.mode)
}
function addOutput() {
    if (streamCopy.value && newMode.value !== 'stream' && newMode.value !== 'hls') return
    if (
        instances.value.length >= 8 ||
        (newMode.value === 'desktop' && !configStore.outputCodecs.desktop_available) ||
        (newMode.value === 'device' && !deviceAvailable.value)
    )
        return
    const item = JSON.parse(JSON.stringify(configStore.playout.output)) as PlayoutConfigExt['output']
    const decklink = newMode.value === 'device' && !configStore.outputCodecs.ndi_available
    Object.assign(item, {
        id: 0,
        label: '',
        enabled: true,
        inherit_resolution: true,
        share_encoding: true,
        encoding_source_id: null,
        forward_listener_id: null,
        forward_mode: 'auto',
        encoding_variant: '',
        public_moq: false,
        mode: newMode.value,
        device_backend: newMode.value === 'device' ? (decklink ? 'decklink' : 'ndi') : '',
        device_identifier: '',
        device_options: {},
        ...(newMode.value === 'device' ? { audio_mode: 'stereo', audio_tracks: null } : {}),
        ...(decklink ? { inherit_resolution: false, width: 1920, height: 1080 } : {}),
        protocol_options: {},
        muxer_options: newMode.value === 'hls' ? selectHlsPackager({}, 'native') : {},
        metadata_options: {},
        audio_options: {},
        hls_variants: [],
    })
    item.hls_playlist_name = `stream_${Date.now()}`
    if (item.mode === 'stream') {
        item.stream_type = 'rtmp'
        item.stream_url = 'rtmp://127.0.0.1/live/stream'
    }
    if (item.mode === 'moq') {
        item.video_codec = 'libx264'
        item.audio_codec = 'aac'
        item.video_options = {
            preset: 'veryfast',
            tune: 'zerolatency',
            rate_control: 'crf',
            quality: '23',
            maxrate: '2400',
        }
    }
    configStore.playout.outputs.push(item)
}
function removeOutput(item: PlayoutConfigExt['output']) {
    const index = [configStore.playout.output, ...configStore.playout.outputs].indexOf(item)
    if (instances.value.length < 2) return
    if (index === 0) configStore.playout.output = configStore.playout.outputs.shift()!
    else configStore.playout.outputs.splice(index - 1, 1)
}
async function onSubmitPlayout() {
    try {
        const update = await configStore.setPlayoutConfig(configStore.playout)
        configStore.onetimeInfo = true
        const { requires_restart: requiresRestart } = update

        indexStore.msgAlert('success', t('config.updatePlayoutSuccess'), 2)

        const id = configStore.channels[configStore.i]?.id
        const response = await authFetch<string>(`/api/control/${id}/process`, {
            method: 'POST',
            headers: { ...configStore.contentType, ...authStore.authHeader },
            body: JSON.stringify({ command: 'status' }),
        })
        if (response === 'active' && requiresRestart) {
            configStore.showRestartModal = true
        }

        await configStore.getPlayoutConfig()
        await configStore.getPlayoutOutputs()
    } catch (error) {
        indexStore.msgAlert('error', error instanceof Error ? error.message : String(error), 3)
    }
}
let statusTimer: ReturnType<typeof setTimeout> | undefined
let disposed = false
const retrying = ref(new Set<number>())
async function retryOutput(item: PlayoutConfigExt['output']) {
    if (retrying.value.has(item.id)) return
    retrying.value.add(item.id)
    try {
        const channel = configStore.channels[configStore.i]?.id
        await authFetch(`/api/playout/outputs/${channel}/${item.id}/retry`, { method: 'POST' })
        await configStore.getPlayoutOutputs()
    } catch (error) {
        indexStore.msgAlert('error', error instanceof Error ? error.message : String(error), 3)
    } finally {
        retrying.value.delete(item.id)
    }
}
async function refreshStatus() {
    try {
        await configStore.getPlayoutOutputs()
    } catch {
        // A temporary API failure must not turn the last known state into "stopped".
    } finally {
        if (!disposed) statusTimer = setTimeout(refreshStatus, 5000)
    }
}
onMounted(refreshStatus)
onUnmounted(() => {
    disposed = true
    clearTimeout(statusTimer)
})
</script>
<template>
    <div class="grid min-w-0 gap-4">
        <div class="flex flex-wrap items-center gap-3">
            <h1 class="media-title grow">{{ t('config.outputs') }}</h1>
            <button
                class="btn btn-sm"
                :title="t('config.outputRefresh')"
                :aria-label="t('config.outputRefresh')"
                type="button"
                :disabled="refreshingOutputs"
                @click="refreshOutputs"
            >
                <i :class="refreshingOutputs ? 'loading loading-spinner loading-xs' : 'bi-arrow-clockwise'" /><span
                    class="hidden sm:inline"
                    >{{ t('config.outputRefresh') }}</span
                >
            </button>
        </div>
        <div class="space-y-1 text-sm leading-relaxed text-base-content/75">
            <p>{{ t('config.outputHelp') }}</p>
            <p>{{ t('config.outputSharingHelp') }}</p>
        </div>
        <form class="grid min-w-0 gap-4" @submit.prevent="onSubmitPlayout">
            <fieldset v-if="hasDecklink" class="fieldset mb-4 max-w-xs">
                <legend class="fieldset-legend">{{ t('config.programFormat') }}</legend>
                <ProgramFrameRateSelect />
            </fieldset>
            <div class="space-y-4">
                <section
                    v-for="item in instances"
                    :key="instanceKey(item)"
                    :id="item.id > 0 ? `output-${item.id}` : undefined"
                    :class="route.hash === `#output-${item.id}` && 'ring-2 ring-(--media-blue)'"
                    class="media-panel settings-panel scroll-mt-4"
                >
                    <div class="flex flex-wrap items-center gap-3 mb-3 pb-3 border-b border-(--media-line)">
                        <strong class="flex items-center gap-2"
                            ><i class="bi-box-arrow-up-right text-(--media-blue)" />{{
                                item.mode === 'device'
                                    ? item.device_backend === 'decklink'
                                        ? 'DeckLink SDI'
                                        : 'NDI'
                                    : outputModeLabel(item.mode)
                            }}</strong
                        >
                        <input
                            v-model.trim="item.label"
                            :placeholder="t('config.outputName')"
                            :aria-label="t('config.outputName')"
                            maxlength="128"
                            class="input input-sm min-w-0 flex-auto sm:flex-1"
                        />
                        <label class="fieldset-label text-base-content"
                            ><input v-model="item.enabled" type="checkbox" class="checkbox checkbox-sm" />{{
                                t('config.enable')
                            }}</label
                        >
                        <button
                            type="button"
                            class="btn btn-sm btn-ghost enabled:text-error ms-auto"
                            :disabled="instances.length < 2"
                            @click="removeOutput(item)"
                        >
                            {{ t('config.outputRemove') }}
                        </button>
                    </div>
                    <p class="text-sm mb-3 wrap-anywhere text-base-content/75" role="status">
                        {{ t('config.outputRuntime') }}: {{ outputStatusLabel(runtime(item)?.runtime_status) }}
                        <span
                            v-if="runtime(item)?.runtime_error"
                            :class="{ 'text-error': runtime(item)?.runtime_status !== 'transcoding' }"
                        >
                            — {{ runtime(item)?.runtime_error }}</span
                        >
                    </p>
                    <p v-if="runtime(item)?.runtime_stream_copy" class="text-sm mb-3">
                        {{ t('config.streamCopy') }}
                        <span v-if="runtime(item)?.runtime_copy_tracks">
                            · {{ runtime(item)?.runtime_copy_tracks?.video_codec }} #{{
                                runtime(item)?.runtime_copy_tracks?.video_stream_index
                            }}
                            · {{ t('config.streamCopyAudioTrack') }}
                            {{ runtime(item)?.runtime_copy_tracks?.audio_track }} ({{
                                runtime(item)?.runtime_copy_tracks?.audio_codec
                            }})
                        </span>
                    </p>
                    <button
                        v-if="authStore.role !== 'user' && item.id > 0 && item.mode !== 'desktop'"
                        type="button"
                        class="btn btn-sm mb-3"
                        :disabled="
                            retrying.has(item.id) ||
                            !runtime(item)?.runtime_retryable ||
                            runtime(item)?.runtime_status !== 'failed'
                        "
                        @click="retryOutput(item)"
                    >
                        {{ t('config.outputRetry') }}
                    </button>
                    <p v-if="item.mode === 'moq'" class="text-sm mb-3">{{ t('config.moqPlayerPreviewHelp') }}</p>
                    <label v-if="item.mode === 'moq'" class="flex items-center gap-2 my-3">
                        <input v-model="item.public_moq" type="checkbox" class="checkbox checkbox-sm" />
                        {{ t('config.moqPublicPlayer') }}
                    </label>
                    <p v-if="item.mode === 'moq'" class="text-sm mb-3">{{ t('config.moqPublicPlayerHelp') }}</p>
                    <a
                        v-if="item.mode === 'moq' && item.public_moq"
                        :href="`/moq/player?channel=${configStore.channels[configStore.i]?.id}`"
                        target="_blank"
                        rel="noopener"
                        class="link inline-block mb-3"
                        >{{ t('config.previewOpen') }}</a
                    >
                    <OutputEditor :item="item" />
                </section>
            </div>
            <div class="flex flex-wrap gap-2">
                <select v-model="newMode" :aria-label="t('config.outputNewType')" class="select select-sm">
                    <option value="hls">{{ t('config.outputModes.hls') }}</option>
                    <option value="stream">{{ t('config.outputModes.stream') }}</option>
                    <option
                        v-if="!streamCopy && configStore.outputCodecs.desktop_available"
                        value="desktop"
                        :disabled="instances.some((item) => item.mode === 'desktop')"
                    >
                        {{ t('config.outputModes.desktop') }}
                    </option>
                    <option v-if="!streamCopy && deviceAvailable" value="device">
                        {{ t('config.outputModes.device') }}
                    </option>
                    <option v-if="!streamCopy" value="moq" :disabled="instances.some((item) => item.mode === 'moq')">
                        {{ t('config.outputModes.moq') }}
                    </option>
                </select>
                <button
                    type="button"
                    class="btn btn-sm"
                    :disabled="
                        instances.length >= 8 ||
                        (['desktop', 'moq'].includes(newMode) && instances.some((item) => item.mode === newMode))
                    "
                    @click="addOutput"
                >
                    <i class="bi-plus-lg" />{{ t('config.outputAdd') }}
                </button>
            </div>
            <p class="text-sm text-base-content/75">{{ t('config.outputRestartHelp') }}</p>
            <div class="settings-actions">
                <button class="btn btn-sm btn-primary" type="submit">{{ t('config.save') }}</button>
            </div>
        </form>
    </div>
    <GenericModal
        :title="t('config.restartTile')"
        :text="t('config.restartText')"
        :show="configStore.showRestartModal"
        :modal-action="configStore.restart"
    />
</template>
