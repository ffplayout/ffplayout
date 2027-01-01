<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useClipboard } from '@vueuse/core'

import SourceOptionsEditor from '@/components/config/SourceOptionsEditor.vue'
import GenericModal from '@/components/utils/GenericModal.vue'
import FileBrowserModal from '@/components/utils/FileBrowserModal.vue'
import { browseChannelPaths, type SelectionMode } from '@/composables/fileBrowser'
import ProgramFrameRateSelect from '@/components/config/ProgramFrameRateSelect.vue'

import { authFetch } from '@/composables/authFetch'
import { useAuth } from '@/stores/auth'
import { useIndex } from '@/stores/index'
import { useConfig } from '@/stores/config'
import { hasConfiguredCopyLadder, hasCopyDestination, streamCopyChanges } from '@/composables/streamCopy'

const { t } = useI18n()
const authStore = useAuth()
const configStore = useConfig()
const indexStore = useIndex()

const configuredCopyLadder = computed(() =>
    [configStore.playout.output, ...(configStore.playout.outputs ?? [])].some(
        (output) =>
            output.enabled &&
            output.mode === 'hls' &&
            output.muxer_options.ffplayout_packager === 'native' &&
            hasConfiguredCopyLadder(output),
    ),
)
const logLevels = ['INFO', 'WARNING', 'ERROR']
const notificationLevels = ['INFO', 'WARNING', 'ERROR', 'FATAL']
const processingMode = ['folder', 'playlist']
const sourceOptionsValid = ref(true)
const epgUrl = computed(() => {
    const id = configStore.channels[configStore.i]?.id
    return id ? `${window.location.origin}/public/${id}/epg.xml` : ''
})
const { copy: copyEpgUrl, copied: epgUrlCopied } = useClipboard({ source: epgUrl, legacy: true })

const copyConfirmation = ref<PlayoutConfigExt>()
const copyConflicts = computed(() => {
    const config = copyConfirmation.value
    return config ? [...new Set(streamCopyChanges(config).map(({ reason }) => reason))] : []
})

function changeStreamCopy(event: Event) {
    const input = event.target as HTMLInputElement
    const config = configStore.playout

    if (!input.checked) {
        config.processing.stream_copy = false
        return
    }

    if (hasCopyDestination(config) && !streamCopyChanges(config).length) {
        config.processing.stream_copy = true
        return
    }

    input.checked = false
    copyConfirmation.value = config
}

function confirmStreamCopy(confirmed: boolean) {
    const config = copyConfirmation.value
    copyConfirmation.value = undefined

    if (!confirmed || !config || config !== configStore.playout || !hasCopyDestination(config)) return

    for (const { apply } of streamCopyChanges(config)) apply()
    config.processing.stream_copy = true
}

type PathField = 'vtt_dummy' | 'filler' | 'task'
const pathField = ref<PathField>()
const browserPath = computed(() => {
    switch (pathField.value) {
        case 'vtt_dummy':
            return configStore.playout.processing.vtt_dummy ?? ''
        case 'filler':
            return configStore.playout.storage.filler
        case 'task':
            return configStore.playout.task.path ?? ''
        default:
            return ''
    }
})
const browserMode = computed<SelectionMode>(() => (pathField.value === 'filler' ? 'both' : 'file'))
const browserExtensions = computed(() => {
    switch (pathField.value) {
        case 'vtt_dummy':
            return ['vtt']
        case 'filler':
            return configStore.playout.storage.extensions
        default:
            return undefined
    }
})
function loadPaths(path: string, initial: boolean, signal: AbortSignal) {
    const channel = configStore.channels[configStore.i]?.id
    if (!channel) throw new Error(t('error.notFound'))
    return browseChannelPaths(channel, path, initial, signal)
}

function selectPath(path: string) {
    switch (pathField.value) {
        case 'vtt_dummy':
            configStore.playout.processing.vtt_dummy = path
            break
        case 'filler':
            configStore.playout.storage.filler = path
            break
        case 'task':
            configStore.playout.task.path = path
            break
    }
}
watch(
    () => configStore.channels[configStore.i]?.id,
    () => {
        pathField.value = undefined
        copyConfirmation.value = undefined
    },
)

const extensions = computed({
    get() {
        return configStore.playout.storage.extensions.join(',')
    },

    set(value: string) {
        configStore.playout.storage.extensions = value.replace(' ', '').split(/,|;/)
    },
})

const formatIgnoreLines = computed({
    get() {
        return configStore.playout.logging.ignore_lines.join(';')
    },

    set(value) {
        configStore.playout.logging.ignore_lines = value.split(';')
    },
})

async function onSubmitPlayout() {
    if (!sourceOptionsValid.value) return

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
</script>
<template>
    <div class="grid min-w-0 gap-4">
        <h1 class="media-title">{{ t('config.generalSettings') }}</h1>
        <form v-if="configStore.playout" class="grid min-w-0 gap-4" @submit.prevent="onSubmitPlayout">
            <section class="media-panel settings-panel">
                <h2 class="settings-heading"><i class="bi-sliders" aria-hidden="true" />{{ t('config.general') }}</h2>
                <p class="settings-help">{{ t('config.generalHelp') }}</p>
                <fieldset class="fieldset">
                    <legend class="fieldset-legend">{{ t('config.stopThresholdLabel') }}</legend>
                    <input
                        v-model="configStore.playout.general.stop_threshold"
                        type="number"
                        min="3"
                        class="input input-sm w-full max-w-36"
                    />
                    <p class="fieldset-label items-baseline">
                        {{ t('config.stopThreshold') }}
                    </p>
                </fieldset>
            </section>

            <section v-if="configStore.playout.mail.show" class="media-panel settings-panel">
                <h2 class="settings-heading"><i class="bi-envelope" aria-hidden="true" />{{ t('config.mail') }}</h2>
                <p class="settings-help">{{ t('config.mailHelp') }}</p>
                <div class="grid gap-x-4 sm:grid-cols-2">
                    <fieldset class="fieldset">
                        <legend class="fieldset-legend">{{ t('config.mailSubject') }}</legend>
                        <input
                            v-model="configStore.playout.mail.subject"
                            type="text"
                            name="subject"
                            class="input input-sm w-full max-w-lg"
                        />
                    </fieldset>
                    <fieldset class="fieldset">
                        <legend class="fieldset-legend">{{ t('config.mailRecipient') }}</legend>
                        <input
                            v-model="configStore.playout.mail.recipient"
                            type="text"
                            name="recipient"
                            class="input input-sm w-full max-w-lg"
                        />
                    </fieldset>
                    <fieldset class="fieldset">
                        <legend class="fieldset-legend">{{ t('config.mailLevel') }}</legend>
                        <select v-model="configStore.playout.mail.mail_level" class="select select-sm w-full">
                            <option v-for="level in logLevels" :key="level" :value="level">{{ level }}</option>
                        </select>
                    </fieldset>
                    <fieldset class="fieldset">
                        <legend class="fieldset-legend">{{ t('config.mailIntervalLabel') }}</legend>
                        <input
                            v-model="configStore.playout.mail.interval"
                            type="number"
                            min="30"
                            step="10"
                            class="input input-sm w-full"
                        />
                        <p class="fieldset-label items-baseline">{{ t('config.mailInterval') }}</p>
                    </fieldset>
                </div>
            </section>

            <section v-if="configStore.playout.notification.show" class="media-panel settings-panel">
                <h2 class="settings-heading"><i class="bi-bell" aria-hidden="true" />{{ t('config.notification') }}</h2>
                <p class="settings-help">{{ t('config.notificationHelp') }}</p>
                <fieldset class="fieldset">
                    <legend class="fieldset-legend">{{ t('config.notificationTopic') }}</legend>
                    <input
                        v-model="configStore.playout.notification.topic"
                        type="text"
                        class="input input-sm w-full max-w-lg"
                    />
                </fieldset>
                <fieldset class="fieldset">
                    <legend class="fieldset-legend">{{ t('config.notificationLevel') }}</legend>
                    <select v-model="configStore.playout.notification.level" class="select select-sm w-full max-w-xs">
                        <option v-for="level in notificationLevels" :key="level" :value="level">{{ level }}</option>
                    </select>
                </fieldset>
                <fieldset class="fieldset">
                    <legend class="fieldset-legend">{{ t('config.notificationTags') }}</legend>
                    <input
                        v-model="configStore.playout.notification.tags"
                        type="text"
                        class="input input-sm w-full max-w-lg"
                    />
                </fieldset>
            </section>

            <section class="media-panel settings-panel">
                <h2 class="settings-heading">
                    <i class="bi-journal-text" aria-hidden="true" />{{ t('config.logging') }}
                </h2>
                <p class="settings-help">{{ t('config.logHelp') }}</p>
                <fieldset class="fieldset">
                    <legend class="fieldset-legend">{{ t('config.ffmpegLevel') }}</legend>
                    <select v-model="configStore.playout.logging.ffmpeg_level" class="select select-sm w-full max-w-xs">
                        <option v-for="level in logLevels" :key="level" :value="level">{{ level }}</option>
                    </select>
                </fieldset>

                <fieldset class="fieldset mt-2 rounded-box w-full">
                    <label class="fieldset-label text-base-content">
                        <input
                            v-model="configStore.playout.logging.detect_silence"
                            type="checkbox"
                            class="checkbox checkbox-sm"
                        />
                        {{ t('config.detectSilence') }}
                    </label>
                    <p class="fieldset-label items-baseline">{{ t('config.logDetect') }}</p>
                </fieldset>
                <fieldset class="fieldset">
                    <legend class="fieldset-legend">{{ t('config.ignoreLines') }}</legend>
                    <input v-model="formatIgnoreLines" type="text" class="input input-sm w-full max-w-full truncate" />
                    <p class="fieldset-label items-baseline">{{ t('config.logIgnore') }}</p>
                </fieldset>
            </section>

            <section class="media-panel settings-panel">
                <h2 class="settings-heading">
                    <i class="bi-box-arrow-in-down" aria-hidden="true" />{{ t('config.input') }}
                </h2>
                <SourceOptionsEditor
                    :key="configStore.channels[configStore.i]?.id"
                    v-model="configStore.playout.source"
                    @validity="sourceOptionsValid = $event"
                />
            </section>

            <section class="media-panel settings-panel">
                <h2 class="settings-heading"><i class="bi-cpu" aria-hidden="true" />{{ t('config.processing') }}</h2>
                <p class="settings-help">{{ t('config.processingHelp') }}</p>
                <fieldset
                    v-if="
                        configStore.playout.program &&
                        (!configStore.playout.processing.stream_copy || configuredCopyLadder)
                    "
                    class="fieldset grid gap-3 sm:grid-cols-3"
                >
                    <legend class="fieldset-legend">{{ t('config.programFormat') }}</legend>
                    <label v-for="field in ['width', 'height'] as const" :key="field" class="fieldset">
                        <span class="fieldset-legend">{{ t(`config.${field}`) }}</span>
                        <input
                            v-model.number="configStore.playout.program[field]"
                            type="number"
                            min="1"
                            step="1"
                            required
                            class="input input-sm w-full"
                        />
                    </label>
                    <ProgramFrameRateSelect />
                    <p class="sm:col-span-3 text-sm">{{ t('config.programFormatHelp') }}</p>
                </fieldset>
                <fieldset class="fieldset">
                    <legend class="fieldset-legend">{{ t('config.mode') }}</legend>
                    <select v-model="configStore.playout.processing.mode" class="select select-sm w-full max-w-xs">
                        <option v-for="mode in processingMode" :key="mode" :value="mode">
                            {{ t(`config.processingModes.${mode}`) }}
                        </option>
                    </select>
                </fieldset>

                <fieldset class="fieldset mt-2 rounded-box w-full">
                    <label class="fieldset-label text-base-content">
                        <input
                            v-model="configStore.playout.processing.vtt_enable"
                            :disabled="
                                configStore.playout.processing.stream_copy && !configStore.playout.processing.vtt_enable
                            "
                            type="checkbox"
                            class="checkbox checkbox-sm"
                        />
                        {{ t('config.enableVtt') }}
                    </label>
                    <p class="fieldset-label items-baseline">{{ t('config.processingVTTEnable') }}</p>
                </fieldset>

                <fieldset class="fieldset">
                    <legend class="fieldset-legend">{{ t('config.vttDummy') }}</legend>
                    <div class="join w-full max-w-lg">
                        <input
                            v-model="configStore.playout.processing.vtt_dummy"
                            type="text"
                            name="vtt_dummy"
                            class="input input-sm join-item w-full min-w-0"
                        />
                        <button
                            type="button"
                            class="btn btn-sm join-item"
                            :title="t('fileBrowser.title')"
                            :aria-label="t('fileBrowser.title')"
                            @click="pathField = 'vtt_dummy'"
                        >
                            <i class="bi-folder2-open" />
                        </button>
                    </div>
                    <p class="fieldset-label items-baseline">{{ t('config.processingVTTDummy') }}</p>
                </fieldset>

                <label class="fieldset">
                    <span class="flex items-center gap-2">
                        <input
                            :checked="configStore.playout.processing.stream_copy"
                            type="checkbox"
                            class="toggle"
                            @change="changeStreamCopy"
                        />
                        {{ t('config.streamCopy') }}
                    </span>
                    <span class="fieldset-label">{{ t('config.streamCopyHelp') }}</span>
                </label>

                <button
                    v-if="
                        configStore.playout.processing.stream_copy &&
                        (configStore.playout.audio.program_layout ?? 'stereo') !== 'stereo'
                    "
                    type="button"
                    class="btn btn-sm btn-outline"
                    @click="configStore.playout.audio.program_layout = 'stereo'"
                >
                    {{ t('audio.programLayout') }} – {{ t('audio.resetDefault', { value: 'Stereo' }) }}
                </button>
                <label v-if="configStore.playout.processing.stream_copy" class="fieldset">
                    <span class="fieldset-legend">{{ t('config.streamCopyAudioTrack') }}</span>
                    <input
                        v-model.number="configStore.playout.processing.stream_copy_audio_track"
                        type="number"
                        min="1"
                        max="64"
                        step="1"
                        class="input input-sm w-24"
                    />
                </label>

                <div v-if="configStore.playout.processing.vtt_enable" class="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
                    <label class="fieldset">
                        <span class="fieldset-legend">{{ t('config.hlsSubtitleName') }}</span>
                        <input
                            v-model.trim="configStore.playout.processing.vtt_name"
                            type="text"
                            class="input input-sm w-full"
                        />
                    </label>
                    <label class="fieldset">
                        <span class="fieldset-legend">{{ t('config.hlsSubtitleLanguage') }}</span>
                        <input
                            v-model.trim="configStore.playout.processing.vtt_language"
                            type="text"
                            class="input input-sm w-full"
                        />
                    </label>
                    <label class="fieldset">
                        <span class="fieldset-legend">{{ t('config.hlsSubtitleDefault') }}</span>
                        <input v-model="configStore.playout.processing.vtt_default" type="checkbox" class="toggle" />
                    </label>
                </div>
            </section>

            <section class="media-panel settings-panel">
                <h2 class="settings-heading"><i class="bi-list-ul" aria-hidden="true" />{{ t('config.playlist') }}</h2>
                <p class="settings-help">{{ t('config.playlistHelp') }}</p>
                <div class="grid gap-x-4 sm:grid-cols-2">
                    <fieldset class="fieldset">
                        <legend class="fieldset-legend">{{ t('config.dayStart') }}</legend>
                        <input
                            v-model="configStore.playout.playlist.day_start"
                            type="text"
                            name="day_start"
                            class="input input-sm w-full"
                            pattern="(([01]?[0-9]|2[0-4]):[0-5][0-9]:[0-5][0-9]|now|none)"
                        />
                        <p class="fieldset-label items-baseline">{{ t('config.playlistDayStart') }}</p>
                    </fieldset>
                    <fieldset class="fieldset">
                        <legend class="fieldset-legend">{{ t('config.playlistLengthLabel') }}</legend>
                        <input
                            v-model="configStore.playout.playlist.length"
                            type="text"
                            name="length"
                            class="input input-sm w-full"
                            pattern="([01]?[0-9]|2[0-4]):[0-5][0-9]:[0-5][0-9]"
                        />
                        <p class="fieldset-label items-baseline">{{ t('config.playlistLength') }}</p>
                    </fieldset>
                </div>
                <label class="fieldset mt-2">
                    <span class="fieldset-legend">{{ t('schedule.storage') }}</span>
                    <select v-model="configStore.playout.playlist.database" class="select select-sm">
                        <option :value="false">{{ t('schedule.jsonStorage') }}</option>
                        <option :value="true">{{ t('schedule.databaseStorage') }}</option>
                    </select>
                    <span class="fieldset-label whitespace-normal">{{ t('schedule.storageHelp') }}</span>
                </label>
                <fieldset
                    v-if="configStore.playout.processing.mode === 'playlist' && configStore.playout.playlist.database"
                    class="fieldset mt-2 min-w-0"
                >
                    <label class="fieldset-label text-base-content">
                        <input
                            v-model="configStore.playout.playlist.public_epg"
                            type="checkbox"
                            class="toggle toggle-sm"
                        />
                        {{ t('config.publicEpg') }}
                    </label>
                    <p class="fieldset-label whitespace-normal">{{ t('config.publicEpgHelp') }}</p>
                    <div v-if="configStore.playout.playlist.public_epg && epgUrl" class="join w-full max-w-lg">
                        <input
                            :value="epgUrl"
                            :aria-label="t('config.epgUrl')"
                            class="input input-sm join-item min-w-0 w-full"
                            readonly
                            @focus="($event.target as HTMLInputElement).select()"
                        />
                        <button
                            type="button"
                            class="btn btn-sm join-item"
                            :title="t('config.copyEpgUrl')"
                            :aria-label="t('config.copyEpgUrl')"
                            @click="copyEpgUrl()"
                        >
                            <i :class="epgUrlCopied ? 'bi-check-lg text-success' : 'bi-copy'" aria-hidden="true" />
                        </button>
                    </div>
                </fieldset>
                <fieldset class="fieldset mt-2 rounded-box w-full">
                    <label class="fieldset-label text-base-content">
                        <input
                            v-model="configStore.playout.playlist.infinit"
                            type="checkbox"
                            class="checkbox checkbox-sm"
                        />
                        {{ t('config.loopPlaylist') }}
                    </label>
                    <p class="fieldset-label items-baseline">{{ t('config.playlistInfinit') }}</p>
                </fieldset>
            </section>

            <section class="media-panel settings-panel">
                <h2 class="settings-heading"><i class="bi-folder2" aria-hidden="true" />{{ t('config.storage') }}</h2>
                <p class="settings-help">{{ t('config.storageHelp') }}</p>
                <fieldset class="fieldset">
                    <legend class="fieldset-legend">{{ t('config.filler') }}</legend>
                    <div class="join w-full max-w-lg">
                        <input
                            v-model="configStore.playout.storage.filler"
                            type="text"
                            name="filler"
                            class="input input-sm join-item w-full min-w-0"
                        />
                        <button
                            type="button"
                            class="btn btn-sm join-item"
                            :title="t('fileBrowser.title')"
                            :aria-label="t('fileBrowser.title')"
                            @click="pathField = 'filler'"
                        >
                            <i class="bi-folder2-open" />
                        </button>
                    </div>
                    <p class="fieldset-label items-baseline">{{ t('config.storageFiller') }}</p>
                </fieldset>
                <fieldset class="fieldset">
                    <legend class="fieldset-legend">{{ t('config.extensionsLabel') }}</legend>
                    <input v-model="extensions" type="text" name="extensions" class="input input-sm w-full max-w-lg" />
                    <p class="fieldset-label items-baseline">{{ t('config.storageExtension') }}</p>
                </fieldset>
                <fieldset class="fieldset mt-2 rounded-box w-full">
                    <label class="fieldset-label text-base-content">
                        <input
                            v-model="configStore.playout.storage.shuffle"
                            type="checkbox"
                            class="checkbox checkbox-sm"
                        />
                        {{ t('player.shuffle') }}
                    </label>
                    <p class="fieldset-label items-baseline">{{ t('config.storageShuffle') }}</p>
                </fieldset>
            </section>

            <section class="media-panel settings-panel">
                <h2 class="settings-heading"><i class="bi-terminal" aria-hidden="true" />{{ t('config.task') }}</h2>
                <p class="settings-help">{{ t('config.taskHelp') }}</p>

                <fieldset class="fieldset mt-2 rounded-box w-full">
                    <label class="fieldset-label text-base-content">
                        <input v-model="configStore.playout.task.enable" type="checkbox" class="checkbox checkbox-sm" />
                        {{ t('config.enable') }}
                    </label>
                </fieldset>

                <fieldset class="fieldset">
                    <legend class="fieldset-legend">{{ t('config.taskPathLabel') }}</legend>
                    <div class="join w-full max-w-lg">
                        <input
                            v-model="configStore.playout.task.path"
                            type="text"
                            name="task_path"
                            class="input input-sm join-item w-full min-w-0"
                        />
                        <button
                            type="button"
                            class="btn btn-sm join-item"
                            :title="t('fileBrowser.title')"
                            :aria-label="t('fileBrowser.title')"
                            @click="pathField = 'task'"
                        >
                            <i class="bi-folder2-open" />
                        </button>
                    </div>
                    <p class="fieldset-label items-baseline">{{ t('config.taskPath') }}</p>
                </fieldset>
            </section>

            <div class="settings-actions">
                <button class="btn btn-sm btn-primary" type="submit" :disabled="!sourceOptionsValid">
                    {{ t('config.save') }}
                </button>
            </div>
        </form>
    </div>

    <FileBrowserModal
        :show="Boolean(pathField)"
        :initial-path="browserPath"
        :mode="browserMode"
        :path-format="pathField === 'task' ? 'absolute' : 'relative'"
        :extensions="browserExtensions"
        :load="loadPaths"
        @select="selectPath"
        @close="pathField = undefined"
    />

    <GenericModal
        scrollable
        v-if="copyConfirmation"
        :title="t('config.streamCopy')"
        max-width="800px"
        :confirm-disabled="!hasCopyDestination(copyConfirmation)"
        :show="true"
        :modal-action="confirmStreamCopy"
    >
        <p>
            {{ t(hasCopyDestination(copyConfirmation) ? 'config.streamCopyConfirm' : 'config.streamCopyNeedsOutput') }}
        </p>
        <ul v-if="copyConflicts.length" class="mt-3 list-disc ps-5">
            <li v-for="reason in copyConflicts" :key="reason">{{ t(`config.streamCopyConflicts.${reason}`) }}</li>
        </ul>
    </GenericModal>
    <GenericModal
        :title="t('config.restartTile')"
        :text="t('config.restartText')"
        :show="configStore.showRestartModal"
        :modal-action="configStore.restart"
    />
</template>
