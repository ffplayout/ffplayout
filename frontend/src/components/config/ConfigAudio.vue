<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { useEventListener, useEventSource } from '@vueuse/core'
import { useI18n } from 'vue-i18n'

import AudioSlider from '@/components/config/AudioSlider.vue'
import GenericModal from '@/components/utils/GenericModal.vue'
import type { Audio } from '@/types/playout_config'

import { useAuth } from '@/stores/auth'
import { useConfig } from '@/stores/config'
import { useIndex } from '@/stores/index'
import { useMoqAudioMeters } from '@/composables/useMoqAudioMeters'

const { t } = useI18n()
const showHelp = ref(false)
// The advanced fields have no translated labels in the form, so the help uses the same names.
const helpItems = computed(() => [
    ['volume', t('audio.volume')],
    ['normalizeScope', t('audio.normalizeScope')],
    ['targetLufs', t('audio.targetLufs')],
    ['maxGain', t('audio.maxGain')],
    ['maxAttenuation', t('audio.maxAttenuation')],
    ['truePeakCeiling', t('audio.truePeakCeiling')],
    ['compressionRatio', t('audio.compressionRatio')],
    ['pauseThreshold', t('audio.pauseThreshold')],
    ['compressorAttack', t('audio.compressorAttack')],
    ['compressorHold', t('audio.compressorHold')],
    ['compressorRelease', t('audio.compressorRelease')],
    ['releaseAbove', t('audio.releaseAbove')],
    ['compressorKnee', t('audio.compressorKnee')],
    ['pauseReturn', 'Pause gain return delay (ms)'],
    ['maxOutputCorrection', 'Maximum output correction (dB)'],
    ['outputUp', 'Output correction up (dB/s)'],
    ['outputDown', 'Output correction down (dB/s)'],
    ['compressorThreshold', 'Compressor threshold (dBFS)'],
    ['deadBand', 'Dead band (LU)'],
    ['gate', 'Input leveler gate (LUFS)'],
    ['gainUp', 'Gain up (dB/s)'],
    ['gainDown', 'Gain down (dB/s)'],
])
type SliderField = {
    key: Exclude<{ [K in keyof Audio]: Audio[K] extends number ? K : never }[keyof Audio], never>
    label: string
    min: number
    max: number
    step: number
    unit?: string
    def: number
    defText: string
    inputStep?: number
    inputMin?: number | null
    inputMax?: number | null
    tickCount?: number
    tickValues?: readonly number[]
}

const releaseTicks = [10, 2500, 5000, 7500, 10000]

const mainFields = computed<SliderField[]>(() => [
    {
        key: 'loudness_target_lufs',
        label: t('audio.targetLufs'),
        min: -40,
        max: -10,
        step: 0.5,
        inputStep: 0.1,
        unit: 'LUFS',
        def: -23,
        defText: '−23 LUFS',
        inputMin: null,
        inputMax: null,
        tickCount: 7,
    },
    {
        key: 'loudness_max_gain_db',
        label: t('audio.maxGain'),
        min: 0,
        max: 24,
        step: 0.5,
        inputStep: 0.1,
        unit: 'dB',
        def: 8,
        defText: '+8 dB',
        inputMax: null,
        tickCount: 5,
    },
    {
        key: 'loudness_max_attenuation_db',
        label: t('audio.maxAttenuation'),
        min: -24,
        max: 0,
        step: 0.5,
        inputStep: 0.1,
        unit: 'dB',
        def: -12,
        defText: '−12 dB',
        inputMin: null,
        tickCount: 5,
    },
    {
        key: 'loudness_true_peak_ceiling_dbtp',
        label: t('audio.truePeakCeiling'),
        min: -12,
        max: 0,
        step: 0.1,
        unit: 'dBTP',
        def: -1,
        defText: '−1 dBTP',
        inputMin: null,
        tickCount: 5,
    },
    {
        key: 'compressor_ratio',
        label: t('audio.compressionRatio'),
        min: 1,
        max: 10,
        step: 0.5,
        unit: ': 1',
        def: 3,
        defText: '3:1',
        tickCount: 4,
    },
    {
        key: 'pause_threshold_dbfs',
        label: t('audio.pauseThreshold'),
        min: -90,
        max: -20,
        step: 1,
        unit: 'dBFS',
        def: -55,
        defText: '−55 dBFS',
        tickValues: [-90, -70, -50, -20],
    },
])

const advancedFields = computed<SliderField[]>(() => [
    {
        key: 'compressor_attack_ms',
        label: t('audio.compressorAttack'),
        min: 0.1,
        max: 50,
        step: 0.1,
        unit: 'ms',
        def: 5,
        defText: '5 ms',
        tickValues: [0.1, 25, 50],
    },
    {
        key: 'compressor_hold_ms',
        label: t('audio.compressorHold'),
        min: 0,
        max: 2000,
        step: 10,
        inputStep: 0.1,
        unit: 'ms',
        def: 100,
        defText: '100 ms',
        tickCount: 5,
    },
    {
        key: 'compressor_release_ms',
        label: t('audio.compressorRelease'),
        min: 10,
        max: 10000,
        step: 10,
        inputStep: 0.1,
        unit: 'ms',
        def: 1200,
        defText: '1200 ms',
        tickValues: releaseTicks,
    },
    {
        key: 'compressor_strong_release_ms',
        label: t('audio.releaseAbove'),
        min: 10,
        max: 10000,
        step: 10,
        inputStep: 0.1,
        unit: 'ms',
        def: 500,
        defText: '500 ms',
        tickValues: releaseTicks,
    },
    {
        key: 'compressor_knee_db',
        label: t('audio.compressorKnee'),
        min: 0,
        max: 24,
        step: 0.5,
        inputStep: 0.1,
        unit: 'dB',
        def: 6,
        defText: '6 dB',
        tickCount: 5,
    },
    {
        key: 'compressor_threshold_dbfs',
        label: 'Compressor threshold (dBFS)',
        min: -60,
        max: 0,
        step: 1,
        unit: 'dBFS',
        def: -26,
        defText: '−26 dBFS',
        tickCount: 5,
    },
    {
        key: 'pause_hold_ms',
        label: 'Pause detection hold (ms)',
        min: 0,
        max: 5000,
        step: 50,
        inputStep: 0.1,
        unit: 'ms',
        def: 300,
        defText: '300 ms',
        tickCount: 5,
    },
    {
        key: 'pause_return_delay_ms',
        label: 'Pause gain return delay (ms)',
        min: 0,
        max: 30000,
        step: 100,
        inputStep: 0.1,
        unit: 'ms',
        def: 2000,
        defText: '2000 ms',
        tickCount: 4,
    },
    {
        key: 'loudness_output_max_correction_db',
        label: 'Maximum output correction (dB)',
        min: 0,
        max: 12,
        step: 0.5,
        inputStep: 0.1,
        unit: 'dB',
        def: 3,
        defText: '±3 dB',
        tickCount: 5,
    },
    {
        key: 'loudness_output_gain_up_db_per_second',
        label: 'Output correction up (dB/s)',
        min: 0,
        max: 5,
        step: 0.05,
        unit: 'dB/s',
        def: 0.1,
        defText: '0.1 dB/s',
        tickCount: 3,
    },
    {
        key: 'loudness_output_gain_down_db_per_second',
        label: 'Output correction down (dB/s)',
        min: 0,
        max: 5,
        step: 0.05,
        unit: 'dB/s',
        def: 0.25,
        defText: '0.25 dB/s',
        tickCount: 3,
    },
    {
        key: 'loudness_dead_band_lu',
        label: 'Dead band (LU)',
        min: 0,
        max: 6,
        step: 0.1,
        unit: 'LU',
        def: 1,
        defText: '1 LU',
        inputMax: null,
        tickCount: 3,
    },
    {
        key: 'loudness_silence_gate_lufs',
        label: 'Input leveler gate (LUFS)',
        min: -90,
        max: -30,
        step: 1,
        inputStep: 0.1,
        unit: 'LUFS',
        def: -60,
        defText: '−60 LUFS',
        inputMin: null,
        inputMax: null,
        tickCount: 4,
    },
    {
        key: 'loudness_gain_up_db_per_second',
        label: 'Gain up (dB/s)',
        min: 0,
        max: 5,
        step: 0.1,
        unit: 'dB/s',
        def: 0.5,
        defText: '0.5 dB/s',
        inputMax: null,
        tickCount: 3,
    },
    {
        key: 'loudness_gain_down_db_per_second',
        label: 'Gain down (dB/s)',
        min: 0,
        max: 10,
        step: 0.1,
        unit: 'dB/s',
        def: 2,
        defText: '2 dB/s',
        inputMax: null,
        tickCount: 3,
    },
])
const scopes = computed<{ value: Audio['loudness_scope']; label: string }[]>(() => [
    { value: 'off', label: t('audio.scopeOff') },
    { value: 'all', label: t('audio.scopeAll') },
    { value: 'live', label: t('audio.scopeLive') },
])
const authStore = useAuth()
const configStore = useConfig()
const indexStore = useIndex()
const channel = computed(() => configStore.channels[configStore.i]?.id)
const useMoq = computed(() =>
    [configStore.playoutSaved.output, ...(configStore.playoutSaved.outputs ?? [])].some(
        (output) => output?.enabled && output.mode === 'moq',
    ),
)
const { audioLevel: moqAudioLevel, loudness: moqLoudness } = useMoqAudioMeters(channel, useMoq)
const sseAudioLevel = ref<AudioLevel | null>(null)
const sseLoudness = ref<LiveLoudnessMetrics | null>(null)
const audioLevel = computed(() => (useMoq.value ? moqAudioLevel.value : sseAudioLevel.value))
const loudness = computed(() => (useMoq.value ? moqLoudness.value : sseLoudness.value))
const loudnessValue = computed(() => loudness.value?.short_term_lufs ?? loudness.value?.momentary_lufs)
const loudnessLabel = computed(() =>
    loudness.value?.short_term_lufs != null ? t('audio.shortTerm') : t('audio.momentary'),
)
const streamUrl = computed(() =>
    channel.value === undefined
        ? undefined
        : `/data/event/${channel.value}?endpoint=playout&audio_meter=${!useMoq.value}&uuid=${authStore.uuid}`,
)

const {
    data,
    status: sseStatus,
    close,
} = useEventSource(streamUrl, [], {
    autoReconnect: { retries: -1, delay: 1000 },
})

watch(data, () => {
    if (!data.value) return
    if (data.value === 'not running') {
        sseAudioLevel.value = null
        sseLoudness.value = null
        return
    }

    try {
        const status = JSON.parse(data.value) as PlayoutStatus
        if (status.running !== false) syncVolume(status.volume)
        if (!useMoq.value) {
            sseAudioLevel.value = status.audio ?? null
            sseLoudness.value = status.loudness ?? null
        }
    } catch {
        // The connection banner and keep-alive messages are not status JSON.
    }
})

watch(sseStatus, (status) => {
    if (status === 'OPEN') return
    sseAudioLevel.value = null
    sseLoudness.value = null
})

watch([channel, useMoq], () => {
    sseAudioLevel.value = null
    sseLoudness.value = null
})

onBeforeUnmount(close)

function meterPercent(value: number | null | undefined, floor = -60) {
    if (value == null) return 0
    return Math.min(100, Math.max(0, ((value - floor) / -floor) * 100))
}

function meterValue(value: number | null | undefined, unit: string) {
    return value == null ? '—' : `${value.toFixed(1)} ${unit}`
}

type NumericAudioKey = SliderField['key']
type AudioDraft = Pick<Audio, 'loudness_scope'> & Record<NumericAudioKey, number | ''>
type AudioEdit = {
    channel: number
    draft: AudioDraft
    saved: Audio
    timer?: number
    saving: boolean
    failed: boolean
    volumeSyncAfter: number
}

const edit = ref<AudioEdit>()
const restartRequest = ref<Partial<Pick<Audio, 'loudness_scope' | 'program_layout'>>>()

const programLayout = computed({
    get: () => restartRequest.value?.program_layout ?? edit.value?.saved.program_layout ?? 'stereo',

    set: (value: Audio['program_layout']) => {
        restartRequest.value = {
            program_layout: value,
        }
    },
})

const applyingRestart = ref(false)
const numericFields = computed(() => [...mainFields.value, ...advancedFields.value])

function syncVolume(volume: number | undefined) {
    const current = edit.value
    if (
        typeof volume !== 'number' ||
        !Number.isFinite(volume) ||
        !current ||
        current.channel !== channel.value ||
        current.saving ||
        current.draft.volume !== current.saved.volume ||
        performance.now() < current.volumeSyncAfter
    ) {
        return
    }

    // Match the number input's precision and hide float32 conversion artifacts.
    const displayVolume = Math.round(volume * 1000) / 1000
    current.saved.volume = displayVolume
    current.draft.volume = displayVolume
}

function numericPatch(draft: AudioDraft, saved: AudioDraft) {
    const patch: Partial<Pick<Audio, NumericAudioKey>> = {}

    for (const key of ['volume' as const, ...numericFields.value.map(({ key }) => key)]) {
        const value = draft[key]
        if (typeof value === 'number' && value !== saved[key]) patch[key] = value
    }

    return patch
}

function hasNumericChanges(current: AudioEdit) {
    return Object.keys(numericPatch(current.draft, current.saved)).length > 0
}

function validDraft({ draft, saved }: AudioEdit) {
    if (typeof draft.volume !== 'number' || !Number.isFinite(draft.volume) || draft.volume < 0 || draft.volume > 1.5) {
        return false
    }
    if (Number(draft.pause_return_delay_ms) < Number(draft.pause_hold_ms)) return false

    return numericFields.value.every(({ key, min, max, inputMin = min, inputMax = max }) => {
        const value = draft[key]
        return (
            value === saved[key] ||
            (typeof value === 'number' &&
                Number.isFinite(value) &&
                (inputMin === null || value >= inputMin) &&
                (inputMax === null || value <= inputMax))
        )
    })
}

const saveStatus = computed(() => {
    const current = edit.value
    if (!current) return ''
    if (!validDraft(current)) return t('audio.invalidSettings')
    if (current.failed) return t('audio.autosaveFailed')
    if (current.saving || hasNumericChanges(current)) return t('audio.saving')
    return t('audio.autosaved')
})

const unloadTarget = computed(() => {
    const current = edit.value
    if (current && (applyingRestart.value || current.saving || !validDraft(current) || hasNumericChanges(current))) {
        return window
    }
    return undefined
})

useEventListener(unloadTarget, 'beforeunload', (event) => event.preventDefault(), { passive: false })

function scheduleSave(current: AudioEdit) {
    window.clearTimeout(current.timer)
    current.timer = window.setTimeout(() => {
        current.timer = undefined
        if (!current.saving) void flushAudio(current)
    }, 600)
}

async function flushAudio(current: AudioEdit, departing = false) {
    window.clearTimeout(current.timer)
    current.timer = undefined
    if (!validDraft(current) || (!current.saving && !hasNumericChanges(current))) return

    const snapshot = { ...current.draft }
    current.saving = true
    current.failed = false
    try {
        await configStore.patchAudioConfig(current.channel, () => numericPatch(snapshot, current.saved), {
            onSaved(patch) {
                Object.assign(current.saved, patch)
                // Status messages already in flight may still contain the old volume.
                if (patch.volume !== undefined) current.volumeSyncAfter = performance.now() + 500
            },
        })
        current.failed = false
    } catch (error) {
        current.failed = true
        indexStore.msgAlert('error', error instanceof Error ? error.message : String(error), 3)
    } finally {
        current.saving = false
        if (!departing && edit.value === current && current.timer === undefined && validDraft(current)) {
            const editedWhileSaving = Object.keys(numericPatch(current.draft, snapshot)).length > 0
            if (editedWhileSaving) scheduleSave(current)
        }
    }
}

function editNumber(key: NumericAudioKey, value: number | '') {
    const current = edit.value
    if (!current) return

    current.draft[key] = value
    current.failed = false
    scheduleSave(current)
}

watch(
    [channel, () => configStore.playoutConfigChannel, () => configStore.playoutSaved.audio],
    ([id, loaded, audio]) => {
        const current = edit.value
        if (
            current &&
            current.channel === id &&
            (applyingRestart.value || current.saving || !validDraft(current) || hasNumericChanges(current))
        ) {
            return
        }
        if (current && current.channel !== id) {
            void flushAudio(current, true)
            restartRequest.value = undefined
        }
        edit.value =
            id !== undefined && loaded === id && audio
                ? {
                      channel: id,
                      draft: { ...audio },
                      saved: { ...audio },
                      saving: false,
                      failed: false,
                      volumeSyncAfter: 0,
                  }
                : undefined
    },
    { immediate: true, flush: 'sync' },
)

onBeforeUnmount(() => {
    if (edit.value) void flushAudio(edit.value, true)
})

async function confirmRestart(confirmed: boolean) {
    const current = edit.value
    const request = restartRequest.value

    if (applyingRestart.value) return
    if (!confirmed) {
        restartRequest.value = undefined
        return
    }
    if (!current || !request || !validDraft(current)) return

    applyingRestart.value = true
    try {
        await flushAudio(current)
        if (current.failed) return

        const result = await configStore.patchAudioConfig(current.channel, () => request, {
            restartIfRunning: true,
        })

        if (result) {
            if (result.audio.loudness_scope !== undefined) {
                current.draft.loudness_scope = result.audio.loudness_scope
                current.saved.loudness_scope = result.audio.loudness_scope
            }

            if (result.audio.program_layout !== undefined) {
                current.saved.program_layout = result.audio.program_layout
            }

            if (edit.value === current) {
                restartRequest.value = undefined
            }
        }
    } catch (error) {
        indexStore.msgAlert('error', error instanceof Error ? error.message : String(error), 3)
    } finally {
        applyingRestart.value = false
    }
}
</script>

<template>
    <div class="grid min-w-0 gap-4 pb-4">
        <div class="flex items-center justify-between gap-3">
            <h1 class="media-title">{{ t('audio.title') }}</h1>
            <button
                type="button"
                class="btn btn-sm btn-circle btn-ghost text-xl leading-none"
                :title="t('audio.help.button')"
                :aria-label="t('audio.help.button')"
                @click="showHelp = true"
            >
                <i class="bi-question-circle flex items-center leading-none before:align-[0]!" aria-hidden="true" />
            </button>
        </div>
        <form v-if="edit" class="grid min-w-0 gap-4" @submit.prevent>
            <section class="grid gap-4 sm:grid-cols-2" :aria-label="t('audio.metersLabel')">
                <div class="media-panel settings-panel">
                    <div class="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
                        <h3 class="font-semibold">{{ t('audio.volumeMeter') }}</h3>
                        <span class="font-mono text-sm">{{ meterValue(audioLevel?.peak_db, 'dBFS') }}</span>
                    </div>
                    <div class="mt-3 h-3 overflow-hidden rounded-full bg-base-300">
                        <div
                            class="h-full bg-success transition-[width] duration-200"
                            :style="{ width: `${meterPercent(audioLevel?.peak_db)}%` }"
                        />
                    </div>
                    <p class="mt-2 text-sm text-base-content/70">RMS: {{ meterValue(audioLevel?.rms_db, 'dBFS') }}</p>
                </div>
                <div class="media-panel settings-panel">
                    <div class="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
                        <h3 class="font-semibold">{{ t('audio.loudnessMeter') }}</h3>
                        <span class="font-mono text-sm"
                            >{{ loudnessLabel }}: {{ meterValue(loudnessValue, 'LUFS') }}</span
                        >
                    </div>
                    <div class="mt-3 h-3 overflow-hidden rounded-full bg-base-300">
                        <div
                            class="h-full bg-success transition-[width] duration-200"
                            :style="{ width: `${meterPercent(loudnessValue)}%` }"
                        />
                    </div>
                    <p class="mt-2 text-sm text-base-content/70">
                        {{ t('audio.integrated') }}: {{ meterValue(loudness?.integrated_lufs, 'LUFS') }} ·
                        {{ t('audio.truePeak') }}:
                        {{ meterValue(loudness?.true_peak_dbtp, 'dBTP') }}
                    </p>
                </div>
            </section>
            <div class="media-panel settings-panel grid items-start gap-4 sm:grid-cols-[1fr_auto]">
                <AudioSlider
                    v-if="!configStore.playout.processing.stream_copy || edit.draft.volume !== 1"
                    :model-value="edit.draft.volume"
                    @update:model-value="editNumber('volume', $event)"
                    :label="t('audio.volume')"
                    :min="0"
                    :max="1.5"
                    :step="0.01"
                    :input-step="0.001"
                    :default-value="1"
                    default-text="1"
                    :tick-count="4"
                />
                <label class="fieldset sm:w-44">
                    <span class="fieldset-legend p-0">{{ t('audio.programLayout') }}</span>
                    <select class="select select-sm" v-model="programLayout" :disabled="applyingRestart">
                        <option value="mono" :disabled="configStore.playout.processing.stream_copy">Mono</option>
                        <option value="stereo">Stereo</option>
                        <option value="5.1" :disabled="configStore.playout.processing.stream_copy">5.1</option>
                    </select>
                </label>
            </div>
            <div class="media-panel settings-panel grid gap-4">
                <fieldset class="fieldset">
                    <span class="fieldset-legend">{{ t('audio.normalizeScope') }}</span>
                    <div class="join max-w-full flex-wrap" role="radiogroup" :aria-label="t('audio.normalizeScope')">
                        <input
                            v-for="scope in scopes"
                            :key="scope.value"
                            :checked="scope.value === (restartRequest?.loudness_scope ?? edit.draft.loudness_scope)"
                            @change="restartRequest = { loudness_scope: scope.value }"
                            type="radio"
                            name="loudness-scope"
                            class="join-item btn btn-sm checked:bg-[#0965ca]! checked:text-white! checked:text-shadow-none"
                            :value="scope.value"
                            :disabled="configStore.playout.processing.stream_copy && scope.value !== 'off'"
                            :aria-label="scope.label"
                        />
                    </div>
                    <p class="fieldset-label items-baseline">
                        {{ t('audio.scopeHelp') }}
                    </p>
                </fieldset>
                <div v-if="edit.draft.loudness_scope !== 'off'" class="grid gap-x-6 gap-y-3 2md:grid-cols-2">
                    <AudioSlider
                        v-for="f in mainFields"
                        :key="f.key"
                        :model-value="edit.draft[f.key]"
                        @update:model-value="editNumber(f.key, $event)"
                        :label="f.label"
                        :min="f.min"
                        :max="f.max"
                        :step="f.step"
                        :input-step="f.inputStep"
                        :unit="f.unit"
                        :default-value="f.def"
                        :default-text="f.defText"
                        :input-min="f.inputMin"
                        :input-max="f.inputMax"
                        :tick-count="f.tickCount"
                        :tick-values="f.tickValues"
                    />
                </div>
            </div>
            <details v-if="edit.draft.loudness_scope !== 'off'" class="collapse collapse-plus media-panel">
                <summary class="collapse-title font-semibold">{{ t('player.advanced') }}</summary>
                <div class="collapse-content">
                    <div class="grid gap-x-6 gap-y-3 2md:grid-cols-2">
                        <AudioSlider
                            v-for="f in advancedFields"
                            :key="f.key"
                            :model-value="edit.draft[f.key]"
                            @update:model-value="editNumber(f.key, $event)"
                            :label="f.label"
                            :min="f.min"
                            :max="f.max"
                            :step="f.step"
                            :input-step="f.inputStep"
                            :unit="f.unit"
                            :default-value="f.def"
                            :default-text="f.defText"
                            :input-min="f.inputMin"
                            :input-max="f.inputMax"
                            :tick-count="f.tickCount"
                            :tick-values="f.tickValues"
                        />
                    </div>
                </div>
            </details>
            <div class="flex items-center gap-2 text-sm text-base-content/75">
                <span role="status">{{ saveStatus }}</span>
                <button v-if="edit.failed" class="btn btn-xs" type="button" @click="flushAudio(edit)">
                    {{ t('audio.retryAutosave') }}
                </button>
            </div>
        </form>
    </div>
    <GenericModal
        scrollable
        max-width="46rem"
        :title="t('audio.help.title')"
        :show="showHelp"
        hide-buttons
        :modal-action="() => (showHelp = false)"
    >
        <div class="space-y-4 text-sm">
            <p>{{ t('audio.help.intro') }}</p>
            <dl class="space-y-3">
                <div v-for="[key, name] in helpItems" :key="key">
                    <dt class="font-semibold">{{ name }}</dt>
                    <dd class="text-base-content/80">{{ t(`audio.help.${key}`) }}</dd>
                </div>
            </dl>
        </div>
    </GenericModal>
    <GenericModal
        :title="t('config.restartTile')"
        :text="t(restartRequest?.program_layout ? 'audio.programLayoutConfirm' : 'audio.scopeConfirm')"
        :show="restartRequest !== undefined"
        :confirm-disabled="applyingRestart || !edit || !validDraft(edit)"
        :modal-action="confirmRestart"
    />
</template>
