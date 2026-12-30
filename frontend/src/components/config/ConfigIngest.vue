<script setup lang="ts">
import { ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { useIndex } from '@/stores/index'
import { useConfig } from '@/stores/config'
import { useAuth } from '@/stores/auth'
import { authFetch } from '@/composables/authFetch'
const { t } = useI18n()
const configStore = useConfig()
const indexStore = useIndex()
const authStore = useAuth()
const captureSources = ref<Record<string, [string, string][]>>({})
const discovering = ref(false)

function deviceBackend(backend: string) {
    return backend === 'ndi' || backend === 'decklink'
}

async function discoverInputs(backend: string) {
    const id = configStore.channels[configStore.i]?.id
    if (id === undefined) return

    discovering.value = true
    try {
        const sources = await authFetch<[string, string][]>(`/api/playout/inputs/${id}/${backend}`, {
            method: 'GET',
            headers: authStore.authHeader,
        })
        if (configStore.channels[configStore.i]?.id === id) captureSources.value[backend] = sources
    } catch (error) {
        indexStore.msgAlert('error', error instanceof Error ? error.message : String(error), 3)
    } finally {
        discovering.value = false
    }
}
function forwardingOutputs(id: number) {
    return [configStore.playout.output, ...configStore.playout.outputs].filter(
        (output) => output.forward_listener_id === id,
    )
}

const logLevels = ['INFO', 'WARNING', 'ERROR']
function eventValue(event: Event): string {
    return (event.target as HTMLInputElement).value
}
const newListenerOptionNames = ref<Record<number, string>>({})
const newListenerOptionValues = ref<Record<number, string>>({})
const newListenerDemuxerNames = ref<Record<number, string>>({})
const newListenerDemuxerValues = ref<Record<number, string>>({})

function addLiveListener() {
    const listeners = configStore.playout.ingest.listeners
    listeners.push({
        id: 0,
        priority: 0,
        idle_timeout_ms: 2000,
        auto_takeover: true,
        enabled: false,
        name: '',
        backend: 'srt',
        identifier: 'srt://127.0.0.1:9000',
        options: {},
        demuxer_options: {},
    })
}

function removeLiveListener(index: number) {
    configStore.playout.ingest.listeners.splice(index, 1)
    newListenerOptionNames.value = {}
    newListenerOptionValues.value = {}
    newListenerDemuxerNames.value = {}
    newListenerDemuxerValues.value = {}
}

function changeLiveBackend(index: number) {
    const listener = configStore.playout.ingest.listeners[index]
    if (!listener) return

    const device = deviceBackend(listener.backend)
    listener.identifier = device
        ? ''
        : listener.backend === 'srt'
          ? 'srt://127.0.0.1:9000'
          : 'rtmp://127.0.0.1:1936/live/stream'
    if (device) listener.auto_takeover = false
    listener.options = {}
    listener.demuxer_options = {}
}

function addListenerOption(index: number) {
    const listener = configStore.playout.ingest.listeners[index]
    if (!listener) return

    const name = (newListenerOptionNames.value[index] ?? '').trim()
    const value = newListenerOptionValues.value[index] ?? ''
    if (!name || !value.trim() || name in listener.options) return

    listener.options = { ...listener.options, [name]: value }
    newListenerOptionNames.value[index] = ''
    newListenerOptionValues.value[index] = ''
}

function renameListenerOption(index: number, previousName: string, event: Event) {
    const listener = configStore.playout.ingest.listeners[index]
    const input = event.target as HTMLInputElement
    if (!listener) return

    const name = input.value.trim()
    if (!name || (name !== previousName && name in listener.options)) {
        input.value = previousName
        return
    }

    const options = { ...listener.options }
    const value = options[previousName]
    delete options[previousName]
    options[name] = value
    listener.options = options
}

function removeListenerOption(index: number, name: string) {
    const listener = configStore.playout.ingest.listeners[index]
    if (!listener) return

    const options = { ...listener.options }
    delete options[name]
    listener.options = options
}

function addListenerDemuxerOption(index: number) {
    const listener = configStore.playout.ingest.listeners[index]
    if (!listener) return

    const name = (newListenerDemuxerNames.value[index] ?? '').trim()
    const value = newListenerDemuxerValues.value[index] ?? ''
    if (!name || !value.trim() || name in listener.demuxer_options) return

    listener.demuxer_options = { ...listener.demuxer_options, [name]: value }
    newListenerDemuxerNames.value[index] = ''
    newListenerDemuxerValues.value[index] = ''
}

function renameListenerDemuxerOption(index: number, previousName: string, event: Event) {
    const listener = configStore.playout.ingest.listeners[index]
    const input = event.target as HTMLInputElement
    if (!listener) return

    const name = input.value.trim()
    if (!name || (name !== previousName && name in listener.demuxer_options)) {
        input.value = previousName
        return
    }

    const options = { ...listener.demuxer_options }
    const value = options[previousName]
    delete options[previousName]
    options[name] = value
    listener.demuxer_options = options
}

function removeListenerDemuxerOption(index: number, name: string) {
    const listener = configStore.playout.ingest.listeners[index]
    if (!listener) return

    const options = { ...listener.demuxer_options }
    delete options[name]
    listener.demuxer_options = options
}

async function onSubmitPlayout() {
    try {
        await configStore.setPlayoutConfig(configStore.playout, 'ingest')
        configStore.onetimeInfo = true

        indexStore.msgAlert('success', t('config.updatePlayoutSuccess'), 2)

        await configStore.getPlayoutConfig()
        await configStore.getPlayoutOutputs()
    } catch (error) {
        indexStore.msgAlert('error', error instanceof Error ? error.message : String(error), 3)
    }
}
</script>
<template>
    <div class="grid min-w-0 gap-4">
        <h1 class="media-title">{{ t('config.ingest') }}</h1>
        <form class="grid min-w-0 gap-4" @submit.prevent="onSubmitPlayout">
            <div class="space-y-4 min-w-0">
                <p class="settings-help">{{ t('config.ingestHelp') }}</p>

                <div
                    v-for="(listener, index) in configStore.playout.ingest.listeners"
                    :key="listener.id || `new-${index}`"
                    class="media-panel settings-panel"
                >
                    <div
                        class="flex flex-wrap items-center justify-between gap-3 mb-3 pb-3 border-b border-(--media-line)"
                    >
                        <label class="fieldset-label text-base-content">
                            <input
                                v-model="listener.enabled"
                                :disabled="configStore.playout.processing.stream_copy && !listener.enabled"
                                type="checkbox"
                                class="checkbox checkbox-sm"
                            />
                            {{ t('config.liveListenerEnabled') }}
                        </label>
                        <button
                            type="button"
                            class="btn btn-ghost btn-sm text-error"
                            @click="removeLiveListener(index)"
                        >
                            {{ t('config.liveListenerRemove') }}
                        </button>
                    </div>
                    <div v-if="forwardingOutputs(listener.id).length" class="flex flex-wrap gap-2 my-2">
                        <span>{{ t('config.forwardDestinations') }}</span>
                        <RouterLink
                            v-for="output in forwardingOutputs(listener.id)"
                            :key="output.id"
                            :to="{
                                name: 'configure-outputs',
                                query: $route.query,
                                hash: output.id > 0 ? `#output-${output.id}` : '',
                            }"
                            class="link text-(--media-blue)"
                        >
                            {{ output.label || t('config.outputs') + ' #' + output.id }}
                        </RouterLink>
                    </div>
                    <label v-if="!deviceBackend(listener.backend)" class="flex items-center gap-3 mb-3">
                        <input v-model="listener.auto_takeover" type="checkbox" class="toggle toggle-primary" />
                        <span>{{ t('config.ingestAutoTakeover') }}</span>
                    </label>
                    <p v-if="!deviceBackend(listener.backend)" class="text-sm mb-4 text-base-content/70">
                        {{ t('config.ingestAutoTakeoverHelp') }}
                    </p>
                    <div class="grid gap-3 md:grid-cols-2">
                        <label class="fieldset">
                            <span class="fieldset-legend">{{ t('config.liveListenerName') }}</span>
                            <input v-model="listener.name" type="text" class="input input-sm w-full" />
                        </label>
                        <label class="fieldset">
                            <span class="fieldset-legend">{{ t('config.liveListenerBackend') }}</span>
                            <select
                                v-model="listener.backend"
                                class="select select-sm w-full"
                                @change="changeLiveBackend(index)"
                            >
                                <option value="rtmp">RTMP</option>
                                <option value="srt">SRT</option>
                                <option
                                    v-if="configStore.outputCodecs.ndi_available || listener.backend === 'ndi'"
                                    value="ndi"
                                >
                                    NDI
                                </option>
                                <option
                                    v-if="
                                        configStore.outputCodecs.decklink_available || listener.backend === 'decklink'
                                    "
                                    value="decklink"
                                >
                                    DeckLink
                                </option>
                            </select>
                        </label>
                        <div v-if="deviceBackend(listener.backend)" class="fieldset">
                            <label class="fieldset-legend" :for="`capture-source-${index}`">{{
                                t('config.captureSource')
                            }}</label>
                            <div class="flex gap-2">
                                <input
                                    :id="`capture-source-${index}`"
                                    v-model="listener.identifier"
                                    :list="`capture-sources-${index}`"
                                    :required="listener.enabled"
                                    type="text"
                                    class="input input-sm grow"
                                />
                                <datalist :id="`capture-sources-${index}`">
                                    <option
                                        v-for="[id, name] in captureSources[listener.backend] ?? []"
                                        :key="id"
                                        :value="id"
                                        :label="name"
                                    />
                                </datalist>
                                <button
                                    type="button"
                                    class="btn btn-sm"
                                    :disabled="discovering"
                                    @click="discoverInputs(listener.backend)"
                                >
                                    {{ t('config.captureDiscover') }}
                                </button>
                            </div>
                        </div>
                        <label v-else class="fieldset">
                            <span class="fieldset-legend">{{ t('config.liveListenerUrl') }}</span>
                            <input v-model="listener.identifier" type="text" class="input input-sm w-full" />
                        </label>
                        <label class="fieldset">
                            <span class="fieldset-legend">{{ t('config.liveListenerPriority') }}</span>
                            <input
                                v-model.number="listener.priority"
                                type="number"
                                min="0"
                                max="100"
                                class="input input-sm w-full"
                            />
                        </label>
                    </div>
                    <div class="collapse collapse-plus bg-base-100/60 border mt-4">
                        <input
                            type="checkbox"
                            :checked="
                                Object.keys(listener.options).length !== 0 ||
                                Object.keys(listener.demuxer_options).length !== 0
                            "
                        />
                        <div class="collapse-title font-semibold">{{ t('player.advanced') }}</div>
                        <div class="collapse-content">
                            <label class="fieldset mt-2">
                                <span class="fieldset-legend">{{ t('config.liveListenerIdleTimeout') }}</span>
                                <input
                                    :value="listener.idle_timeout_ms / 1000"
                                    type="number"
                                    required
                                    min="0.001"
                                    max="4294967.295"
                                    step="0.001"
                                    class="input input-sm w-full"
                                    @input="listener.idle_timeout_ms = Math.round(Number(eventValue($event)) * 1000)"
                                />
                                <span class="fieldset-label">{{ t('config.liveListenerIdleTimeoutHelp') }}</span>
                            </label>
                            <fieldset v-if="!deviceBackend(listener.backend)" class="fieldset mt-2">
                                <legend class="fieldset-legend">{{ t('config.liveListenerOptions') }}</legend>
                                <p class="fieldset-label mb-2">{{ t('config.liveListenerOptionsHelp') }}</p>
                                <div
                                    v-for="[name, value] in Object.entries(listener.options)"
                                    :key="name"
                                    class="flex flex-wrap items-center gap-2 mb-2"
                                >
                                    <input
                                        :value="name"
                                        type="text"
                                        class="input input-sm w-48"
                                        @change="renameListenerOption(index, name, $event)"
                                    />
                                    <input
                                        :value="value"
                                        type="text"
                                        class="input input-sm grow"
                                        @input="listener.options[name] = eventValue($event)"
                                    />
                                    <button
                                        type="button"
                                        class="btn btn-sm btn-ghost"
                                        @click="removeListenerOption(index, name)"
                                    >
                                        {{ t('config.remove') }}
                                    </button>
                                </div>
                                <div class="flex flex-wrap items-center gap-2">
                                    <input
                                        v-model="newListenerOptionNames[index]"
                                        type="text"
                                        class="input input-sm w-48"
                                        :placeholder="t('config.protocolOptionName')"
                                    />
                                    <input
                                        v-model="newListenerOptionValues[index]"
                                        type="text"
                                        class="input input-sm grow"
                                        :placeholder="t('config.protocolOptionValue')"
                                    />
                                    <button type="button" class="btn btn-sm" @click="addListenerOption(index)">
                                        {{ t('config.addProtocolOption') }}
                                    </button>
                                </div>
                            </fieldset>
                            <fieldset v-if="!deviceBackend(listener.backend)" class="fieldset mt-2">
                                <legend class="fieldset-legend">{{ t('config.liveDemuxerOptions') }}</legend>
                                <p class="fieldset-label mb-2">{{ t('config.liveDemuxerOptionsHelp') }}</p>
                                <div
                                    v-for="[name, value] in Object.entries(listener.demuxer_options)"
                                    :key="name"
                                    class="flex flex-wrap items-center gap-2 mb-2"
                                >
                                    <input
                                        :value="name"
                                        type="text"
                                        class="input input-sm w-48"
                                        @change="renameListenerDemuxerOption(index, name, $event)"
                                    />
                                    <input
                                        :value="value"
                                        type="text"
                                        class="input input-sm grow"
                                        @input="listener.demuxer_options[name] = eventValue($event)"
                                    />
                                    <button
                                        type="button"
                                        class="btn btn-sm btn-ghost"
                                        @click="removeListenerDemuxerOption(index, name)"
                                    >
                                        {{ t('config.remove') }}
                                    </button>
                                </div>
                                <div class="flex flex-wrap items-center gap-2">
                                    <input
                                        v-model="newListenerDemuxerNames[index]"
                                        type="text"
                                        class="input input-sm w-48"
                                        :placeholder="t('config.protocolOptionName')"
                                    />
                                    <input
                                        v-model="newListenerDemuxerValues[index]"
                                        type="text"
                                        class="input input-sm grow"
                                        :placeholder="t('config.protocolOptionValue')"
                                    />
                                    <button type="button" class="btn btn-sm" @click="addListenerDemuxerOption(index)">
                                        {{ t('config.addDemuxerOption') }}
                                    </button>
                                </div>
                            </fieldset>
                        </div>
                    </div>
                </div>
                <button type="button" class="btn btn-sm" @click="addLiveListener">
                    <i class="bi-plus-lg" />{{ t('config.liveListenerAdd') }}
                </button>
            </div>

            <fieldset class="fieldset">
                <legend class="fieldset-legend">{{ t('config.ingestLogLevel') }}</legend>
                <select v-model="configStore.playout.logging.ingest_level" class="select select-sm w-full max-w-xs">
                    <option v-for="level in logLevels" :key="level" :value="level">{{ level }}</option>
                </select>
            </fieldset>
            <div class="settings-actions">
                <button class="btn btn-sm btn-primary" type="submit">{{ t('config.save') }}</button>
            </div>
        </form>
    </div>
</template>
