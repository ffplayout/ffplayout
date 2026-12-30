<script setup lang="ts">
import dayjs from 'dayjs'
import customParseFormat from 'dayjs/plugin/customParseFormat.js'
import LocalizedFormat from 'dayjs/plugin/localizedFormat.js'
import timezone from 'dayjs/plugin/timezone.js'
import utc from 'dayjs/plugin/utc.js'

import { computed, ref, onMounted, onBeforeUnmount, watch, useTemplateRef } from 'vue'
import { useI18n } from 'vue-i18n'
import { throttle } from 'es-toolkit/function'
import { useEventSource, useElementSize } from '@vueuse/core'

import { authFetch } from '@/composables/authFetch'
import { stringFormatter } from '@/composables/helper'
import { hlsPreviewUrl } from '@/composables/hlsPreviewUrl'
import { useLivePlaylistSchedule } from '@/composables/useLivePlaylistSchedule'
import { playoutDisplay } from '@/composables/livePlaylistSchedule'
import { useAuth } from '@/stores/auth'
import { useIndex } from '@/stores/index'
import { useConfig } from '@/stores/config'
import { usePlaylist } from '@/stores/playlist'

import 'dayjs/locale/de'
import 'dayjs/locale/en'
import 'dayjs/locale/es'
import 'dayjs/locale/pt-br'
import 'dayjs/locale/ru'

dayjs.extend(customParseFormat)
dayjs.extend(LocalizedFormat)
dayjs.extend(timezone)
dayjs.extend(utc)

import VideoPlayer from '@/components/utils/VideoPlayer.vue'
import MoqPlayer from '@/components/utils/MoqPlayer.vue'

const { t } = useI18n()
const authStore = useAuth()
const configStore = useConfig()
const indexStore = useIndex()
const playlistStore = usePlaylist()
const { filename, secToHMS } = stringFormatter()

const currentDefault = {
    uid: '',
    title: t('control.noClip'),
    source: t('control.noClip'),
    duration: 0,
    in: 0,
    out: 0,
    ad: false,
} as PlaylistItem

playlistStore.current = currentDefault

const timeStr = ref('00:00:00')
const timer = ref()
const errorCounter = ref(0)
const controlsUnlocked = ref(false)
const lastReportedRunning = ref<boolean | null>(null)
const moqAudioLevel = ref<AudioLevel | null>(null)
const volumeLevel = ref(configStore.playout.audio?.volume ?? 1)
const volumeBeforeMute = new Map<number, number>()
const volumeWrites = new Map<number, Promise<void>>()
const volumeSyncDelay = 500
let volumeSync = { waiting: false, resumeAt: 0 }
const volumeChannel = computed(() => configStore.channels[configStore.i]?.id)
const liveRequestPending = ref(false)
const ingestStatusReceived = ref(false)
const liveInputs = computed(() => {
    const inputs: LiveInputStatus[] = ingestStatusReceived.value
        ? playlistStore.ingestInputs
        : (configStore.playoutSaved.ingest?.listeners ?? [])
              .filter((input) => input.enabled)
              .map((input) => ({ ...input, session: '', ready: false, selected: false }))

    return inputs.map((input) => ({ ...input, name: input.name ?? '', backend: input.backend ?? '', status: input }))
})
const liveSwitching = computed(() =>
    playlistStore.ingestInputs.some((input) => input.selected !== isLiveOnAir(input.id)),
)

function isLiveOnAir(id: number) {
    return playlistStore.ingestRuns && playlistStore.ingestListenerId === id
}

function liveButtonLabel(input: (typeof liveInputs.value)[number]) {
    const name = input.name.trim() || `${input.backend.toUpperCase()} #${input.id}`
    if (!ingestStatusReceived.value) return `${name} · ${t('control.liveStatusUnknown')}`

    const active = isLiveOnAir(input.id)
    let key = 'control.liveNoSignal'
    if (input.selected !== active) {
        key = 'control.liveSwitching'
    } else if (active) {
        key = input.auto_takeover ? 'control.liveOnAir' : 'control.liveEnd'
    } else if (input.ready) {
        key = input.auto_takeover ? 'control.liveReady' : 'control.liveTake'
    } else if (input.listener_phase) {
        key = `control.liveListenerPhase.${input.listener_phase}`
    }

    return `${name} · ${t(key)}`
}

async function selectLiveInput(input: (typeof liveInputs.value)[number]) {
    const session = input.status?.session
    if (!session || !controlsUnlocked.value || liveRequestPending.value || liveSwitching.value) return

    liveRequestPending.value = true
    const channelId = configStore.channels[configStore.i]?.id
    try {
        await authFetch(`/api/control/${channelId}/ingest`, {
            method: 'PUT',
            headers: { ...configStore.contentType, ...authStore.authHeader },
            body: JSON.stringify({ listener_id: input.id, session, active: !input.status?.selected }),
        })
    } catch (error) {
        indexStore.msgAlert('error', error instanceof Error ? error.message : String(error), 3)
    } finally {
        liveRequestPending.value = false
    }
}
const useMoqPreview = computed(() =>
    [configStore.playoutSaved.output, ...(configStore.playoutSaved.outputs ?? [])].some(
        (output) => output?.enabled && output.mode === 'moq',
    ),
)
const streamCopy = computed(() => configStore.playoutSaved.processing?.stream_copy)
const previewUrl = computed(() => {
    const channel = configStore.channels[configStore.i]
    if (!channel) return ''

    const saved = configStore.playoutSaved
    const output =
        configStore.playoutConfigChannel === channel.id
            ? [saved.output, ...(saved.outputs ?? [])].find((item) => item?.enabled && item.mode === 'hls')
            : undefined

    return hlsPreviewUrl(
        channel.id,
        channel.preview_url,
        window.location.origin,
        output,
        saved.processing?.vtt_enable,
        saved.processing?.stream_copy,
    )
})
const timeDiv = useTemplateRef('timeDiv')
const { width } = useElementSize(timeDiv)

const streamUrl = ref(`/data/event/${configStore.channels[configStore.i]?.id}?endpoint=playout&uuid=${authStore.uuid}`)

const activeIngestLabel = computed(() => {
    const id = playlistStore.ingestListenerId

    if (id === null) return t('control.ingest')

    const backend = playlistStore.ingestListenerBackend?.toUpperCase()
    const name = playlistStore.ingestListenerName?.trim()
    const details = name && backend ? `${name} (${backend} #${id})` : backend ? `${backend} #${id}` : `#${id}`

    return `${t('control.ingest')}: ${details}`
})

type PlayerControlButton = {
    label: string
    icon: string
    class: string
    command: string
    target: 'process' | 'playout'
    showRunning?: boolean
}

const playerControlColumns: PlayerControlButton[][] = [
    [
        {
            label: 'control.start',
            icon: 'bi-play',
            class: 'text-7xl text-lime-600',
            command: 'start',
            target: 'process',
            showRunning: true,
        },
        {
            label: 'control.last',
            icon: 'bi-skip-start',
            class: 'text-7xl text-cyan-600',
            command: 'back',
            target: 'playout',
        },
    ],
    [
        {
            label: 'control.stop',
            icon: 'bi-stop',
            class: 'text-7xl text-red-600',
            command: 'stop',
            target: 'process',
        },
        {
            label: 'control.reset',
            icon: 'bi-arrow-repeat',
            class: 'text-6xl text-cyan-600',
            command: 'reset',
            target: 'playout',
        },
    ],
    [
        {
            label: 'control.restart',
            icon: 'bi-arrow-clockwise',
            class: 'text-6xl text-yellow-500',
            command: 'restart',
            target: 'process',
        },
        {
            label: 'control.next',
            icon: 'bi-skip-end',
            class: 'text-7xl text-cyan-600',
            command: 'next',
            target: 'playout',
        },
    ],
]

// 'http://127.0.0.1:8787/data/event/1?endpoint=playout&uuid=f2f8c29b-712a-48c5-8919-b535d3a05a3a'
const { status, data, error, close } = useEventSource(streamUrl, [], {
    autoReconnect: {
        retries: -1,
        delay: 1000,
        onFailed() {
            indexStore.sseConnected = false
        },
    },
})

onMounted(() => {
    clock()
})

onBeforeUnmount(() => {
    applyVolumeControl.cancel()
    volumeSync = { waiting: false, resumeAt: 0 }
    indexStore.sseConnected = false
    close()
    playlistStore.liveScheduledClip = undefined

    if (timer.value) {
        clearTimeout(timer.value)
    }
})

watch([status, error], async () => {
    if (status.value === 'OPEN') {
        indexStore.sseConnected = true
        errorCounter.value = 0
    } else {
        indexStore.sseConnected = false
        resetIngestStatus()
        errorCounter.value += 1

        if (errorCounter.value > 11) {
            await authStore.obtainUuid()
            streamUrl.value = `/data/event/${configStore.channels[configStore.i]?.id}?endpoint=playout&uuid=${
                authStore.uuid
            }`
            errorCounter.value = 0
        }
    }
})

watch([data], () => {
    if (status.value === 'OPEN' && data.value && data.value !== 'connected') {
        try {
            const playout_status = JSON.parse(data.value) as PlayoutStatus
            if (playout_status.running === false) {
                playlistStore.playoutIsRunning = false
                resetStatus()
                playlistStore.ingestInputs = playout_status.ingest_inputs ?? []
                updateControlsForStatus(false)
            } else {
                playlistStore.setStatus(playout_status)
                if (
                    typeof playout_status.volume === 'number' &&
                    Number.isFinite(playout_status.volume) &&
                    !volumeSync.waiting &&
                    (volumeChannel.value === undefined || !volumeWrites.has(volumeChannel.value)) &&
                    performance.now() >= volumeSync.resumeAt
                ) {
                    volumeLevel.value = playout_status.volume
                }
                updateControlsForStatus(true)
            }
            ingestStatusReceived.value = true
        } catch {
            indexStore.sseConnected = true
            playlistStore.playoutIsRunning = false
            resetStatus()
            updateControlsForStatus(false)
        }
    }
})

watch(volumeChannel, () => {
    controlsUnlocked.value = false
    applyVolumeControl.cancel()
    volumeSync = { waiting: false, resumeAt: 0 }
    lastReportedRunning.value = null
    playlistStore.playoutIsRunning = false
    playlistStore.activePlaylistDate = ''
    resetStatus()
    volumeLevel.value = configStore.playout.audio?.volume ?? 1

    streamUrl.value = `/data/event/${configStore.channels[configStore.i]?.id}?endpoint=playout&uuid=${authStore.uuid}`
})

const scheduled = useLivePlaylistSchedule(() => ({
    active:
        playlistStore.ingestRuns &&
        playlistStore.playoutIsRunning &&
        configStore.playoutSaved.processing.mode === 'playlist',
    channel: configStore.channels[configStore.i]?.id,
    timezone: configStore.timezone,
    start: configStore.playoutSaved.playlist.startInSec,
    length: configStore.playoutSaved.playlist.lengthInSec,
    infinite: configStore.playoutSaved.playlist.infinit,
    shift: playlistStore.shift,
}))
watch(
    scheduled,
    (position) => {
        playlistStore.liveScheduledClip = position
    },
    { immediate: true, flush: 'sync' },
)

const display = computed(() =>
    playoutDisplay(
        configStore.playoutSaved.processing.mode,
        playlistStore.ingestRuns,
        playlistStore.current,
        playlistStore.elapsedSec,
        playlistStore.progressValue,
        scheduled.value,
    ),
)

function audioMeterValue() {
    const peak = (useMoqPreview.value ? moqAudioLevel.value : playlistStore.audioLevel)?.peak_db ?? -100

    return Math.min(100, Math.max(0, ((peak + 60) / 60) * 100))
}

function volumeIcon() {
    if (volumeLevel.value <= 0) {
        return 'bi-volume-mute'
    }

    if (volumeLevel.value < 1.01) {
        return 'bi-volume-down'
    }

    if (volumeLevel.value < 2) {
        return 'bi-volume-up'
    }

    return 'bi-volume-up'
}

const applyVolumeControl = throttle(async () => {
    const channel = volumeChannel.value
    const sync = volumeSync
    if (!controlsUnlocked.value || channel === undefined || sync.waiting) return

    const pending = volumeWrites.get(channel)
    if (pending) {
        // Coalesce inputs while the previous write finishes.
        sync.waiting = true
        await pending
        if (sync === volumeSync) {
            sync.waiting = false
            queueVolumeControl()
        }
        return
    }

    const volume = Math.min(1.5, Math.max(0, Number(volumeLevel.value) || 0))
    volumeLevel.value = volume
    configStore.playout.audio.volume = volume
    const request = configStore.applyAudioEffects(volume).catch((error) => {
        indexStore.msgAlert('error', error instanceof Error ? error.message : String(error), 3)
    })
    volumeWrites.set(channel, request)
    await request
    volumeWrites.delete(channel)
    if (channel === volumeChannel.value) volumeSync.resumeAt = performance.now() + volumeSyncDelay
}, 250)

function queueVolumeControl() {
    if (!controlsUnlocked.value) return

    // Keep local input visible while throttled writes and status updates cross in flight.
    volumeSync.resumeAt = performance.now() + volumeSyncDelay
    applyVolumeControl()
}

function muteAudio() {
    const channel = volumeChannel.value
    if (!controlsUnlocked.value || channel === undefined) return

    if (volumeLevel.value === 0) {
        volumeLevel.value = volumeBeforeMute.get(channel) ?? 1
    } else {
        volumeBeforeMute.set(channel, volumeLevel.value)
        volumeLevel.value = 0
    }
    queueVolumeControl()
}

function clock() {
    timeStr.value = dayjs().tz(configStore.timezone).format('HH:mm:ss')
    timer.value = setTimeout(clock, 1000)
}

function resetIngestStatus() {
    ingestStatusReceived.value = false
    playlistStore.ingestInputs = []
    playlistStore.ingestRuns = false
    playlistStore.ingestListenerId = null
    playlistStore.ingestListenerName = null
    playlistStore.ingestListenerBackend = null
}

function resetStatus() {
    resetIngestStatus()
    playlistStore.elapsedSec = 0
    playlistStore.shift = 0
    playlistStore.audioLevel = null
    moqAudioLevel.value = null
    playlistStore.current = currentDefault
}

function updateControlsForStatus(running: boolean) {
    if (lastReportedRunning.value !== running) {
        controlsUnlocked.value = !running
    }

    lastReportedRunning.value = running
}

const controlProcess = throttle(async (state: string) => {
    if (!controlsUnlocked.value) return

    /*
        Control playout (start, stop, restart)
    */
    const id = configStore.channels[configStore.i]?.id
    await authFetch(`/api/control/${id}/process`, {
        method: 'POST',
        headers: { ...configStore.contentType, ...authStore.authHeader },
        body: JSON.stringify({ command: state }),
    })
        .then(() => {
            if (state === 'start') {
                playlistStore.scrollToItem = true
            }
        })
        .catch((e) => {
            indexStore.msgAlert('error', e.data, 3)
        })
}, 2000)

const controlPlayout = throttle(async (state: string) => {
    if (!controlsUnlocked.value) return

    /*
        Control playout:
        - jump to next clip
        - jump to last clip
        - reset playout state
    */
    if (playlistStore.ingestRuns) return
    const id = configStore.channels[configStore.i]?.id

    await authFetch<{ operation?: string; reason?: string }>(`/api/control/${id}/playout`, {
        method: 'POST',
        headers: { ...configStore.contentType, ...authStore.authHeader },
        body: JSON.stringify({ control: state }),
    })
        .then((result) => {
            if (result.reason === 'live_ingest_active') {
                indexStore.msgAlert('warning', t('control.navigationDisabledLive'), 3)
            }
        })
        .catch((e) => {
            indexStore.msgAlert('error', e.data, 3)
        })
}, 1000)

function runControl(button: PlayerControlButton) {
    if (!controlsUnlocked.value) return

    if (button.target === 'process') {
        controlProcess(button.command)
    } else {
        controlPlayout(button.command)
    }
}
</script>
<template>
    <div class="w-full">
        <div
            class="grid"
            :class="
                streamCopy
                    ? 'grid-cols-1 md:grid-cols-[auto_360px] lg:grid-cols-[auto_510px] xl:grid-cols-[512px_auto_450px]'
                    : 'grid-cols-[80px_auto] md:grid-cols-[auto_80px_360px] lg:grid-cols-[auto_80px_510px] xl:grid-cols-[512px_auto_80px_450px]'
            "
        >
            <div class="order-1 col-span-full md:col-span-1 p-1">
                <div class="bg-base-100 w-full h-full rounded-sm shadow-sm flex items-center p-2">
                    <div class="w-full aspect-video">
                        <MoqPlayer
                            v-if="useMoqPreview"
                            :audio-meter="!streamCopy"
                            @audio-level="moqAudioLevel = $event"
                            :key="configStore.channels[configStore.i]?.id"
                            :channel="configStore.channels[configStore.i]?.id"
                        />
                        <VideoPlayer
                            v-else-if="configStore.showPlayer && previewUrl"
                            :key="volumeChannel"
                            class="live-player"
                            live
                            :src="previewUrl"
                            type="application/x-mpegURL"
                        />
                    </div>
                </div>
            </div>

            <div
                class="order-2 md:order-4 xl:order-2 col-span-full xl:col-span-1 bg-base-200 h-full grid grid-cols-1 xs:grid-cols-2"
            >
                <div class="col-span-1 p-1">
                    <div
                        ref="timeDiv"
                        class="w-full h-full bg-base-100 rounded-sm font-['DigitalNumbers'] p-6 tracking-tighter flex justify-center items-center shadow"
                        :style="{ 'font-size': `${width / 6}px` }"
                    >
                        {{ timeStr }}
                    </div>
                    <p class="text-sm text-base-content/70 text-center mt-1">{{ configStore.timezone }}</p>
                </div>

                <div class="col-span-1 p-1 min-h-[50%]">
                    <div
                        class="w-full h-full bg-base-100 rounded-sm font-['DigitalNumbers'] p-6 text-3xl md:text-2xl 2xl:text-5xl 3xl:text-7xl tracking-tighter flex justify-center items-center shadow"
                        :style="{ 'font-size': `${width / 6}px` }"
                    >
                        {{ display.remaining == null ? '—' : secToHMS(display.remaining) }}
                    </div>
                </div>

                <div class="col-span-1 xs:col-span-2 p-1">
                    <div class="w-full h-full bg-base-100 rounded-sm flex items-center px-3 py-2 xl:py-1 shadow">
                        <div class="w-full h-full flex flex-col content-center">
                            <div
                                v-if="playlistStore.ingestRuns"
                                class="flex-1 font-bold truncate content-center leading-5"
                                :title="activeIngestLabel"
                            >
                                {{ activeIngestLabel }}
                            </div>
                            <div
                                v-else
                                class="flex-1 font-bold text truncate content-center leading-5"
                                :class="{
                                    'text-base-content/60': playlistStore.current.ad,
                                }"
                                :title="playlistStore.current.title || filename(playlistStore.current.source)"
                            >
                                {{
                                    playlistStore.current.title ||
                                    filename(playlistStore.current.source) ||
                                    t('control.noClip')
                                }}
                            </div>
                            <div class="flex-1 content-center leading-5 text-sm md:text-base">
                                <strong> {{ t('player.duration') }}: </strong>
                                {{ display.clip ? secToHMS(display.clip.duration) : '—' }} |
                                <strong> {{ t('player.in') }}: </strong>
                                {{ display.clip ? secToHMS(display.clip.in) : '—' }} |
                                <strong> {{ t('player.out') }}: </strong>
                                {{ display.clip ? secToHMS(display.clip.out) : '—' }}

                                <template v-if="playlistStore.shift !== 0">
                                    | <strong>{{ t('player.shift') }}:</strong>
                                    {{ secToHMS(playlistStore.shift) }}
                                </template>
                            </div>
                            <div class="flex-1 content-center leading-5 text-sm md:text-base">
                                <strong> {{ t('player.total') }}: </strong>
                                {{
                                    secToHMS(
                                        playlistStore.playlist.reduce(
                                            (total, { in: seek, out }) => total + (out - seek),
                                            0,
                                        ),
                                    )
                                }}
                            </div>
                            <div class="flex-1 content-center">
                                <progress
                                    class="progress progress-accent w-full"
                                    :value="display.progress && display.progress <= 100 ? display.progress : 0"
                                    max="100"
                                />
                            </div>
                        </div>
                    </div>
                </div>
            </div>

            <div v-if="!streamCopy" class="order-3 md:order-2 xl:order-3 p-1">
                <div class="bg-base-100 h-full min-h-24 rounded-sm shadow flex flex-col items-center p-2 gap-2">
                    <div class="flex flex-1 min-h-20 items-stretch justify-center gap-3 w-full">
                        <div
                            class="relative min-h-20 w-3.5 shrink-0 border border-base-content/30 rounded-full overflow-hidden"
                        >
                            <div
                                class="h-full w-full bg-linear-to-t from-success from-70% via-warning via-80% to-error to-100%"
                            >
                                <div
                                    class="absolute top-0 left-0 w-full bg-base-300"
                                    :class="useMoqPreview ? '' : 'transition-[height] duration-200'"
                                    :style="{ height: `${100 - audioMeterValue()}%` }"
                                />
                            </div>
                        </div>
                        <input
                            v-model.number="volumeLevel"
                            type="range"
                            min="0"
                            max="1.5"
                            step="0.01"
                            :aria-label="t('control.volume')"
                            aria-orientation="vertical"
                            class="range range-vertical range-primary disabled:opacity-100 border border-base-content/30 bg-base-300 self-stretch min-h-20 shrink-0"
                            style="height: auto; --range-thumb-size: 0.875rem; --range-p: 0.125rem"
                            :disabled="!controlsUnlocked"
                            @input="queueVolumeControl"
                        />
                    </div>
                    <div class="flex items-center justify-center">
                        <button
                            type="button"
                            class="btn btn-ghost btn-xs shrink-0 flex items-center justify-center px-0.5 text-base"
                            :disabled="!controlsUnlocked"
                            :aria-label="t('control.mute')"
                            @click="muteAudio"
                        >
                            <i class="block text-[1.25rem] leading-none before:align-baseline" :class="volumeIcon()" />
                        </button>
                        <span class="w-7 text-center text-xs tabular-nums">{{ volumeLevel.toFixed(2) }}</span>
                    </div>
                </div>
            </div>

            <div class="order-3 xl:order-4 p-1">
                <div class="bg-base-100 h-full flex flex-col justify-center rounded-sm shadow">
                    <div class="w-full flex-1 min-h-0 grid grid-cols-3">
                        <div
                            v-for="(column, columnIndex) in playerControlColumns"
                            :key="columnIndex"
                            class="text-center h-full"
                        >
                            <div
                                v-for="button in column"
                                :key="button.command"
                                class="w-full h-1/2 p-2"
                                :title="
                                    !controlsUnlocked
                                        ? t('control.controlsLocked')
                                        : button.target === 'playout' && playlistStore.ingestRuns
                                          ? t('control.navigationDisabledLive')
                                          : t(button.label)
                                "
                            >
                                <button
                                    :aria-label="t(button.label)"
                                    :disabled="
                                        !controlsUnlocked || (button.target === 'playout' && playlistStore.ingestRuns)
                                    "
                                    class="btn btn-primary h-full w-full"
                                    :class="[
                                        button.class,
                                        button.showRunning &&
                                            playlistStore.playoutIsRunning &&
                                            'shadow-glow shadow-lime-600',
                                    ]"
                                    @click="runControl(button)"
                                >
                                    <i
                                        :class="[
                                            button.icon,
                                            (!controlsUnlocked ||
                                                (button.target === 'playout' && playlistStore.ingestRuns)) &&
                                                'opacity-40',
                                        ]"
                                    />
                                </button>
                            </div>
                        </div>
                    </div>
                    <div class="w-full px-2 pb-2" :title="!controlsUnlocked ? t('control.controlsLocked') : undefined">
                        <div class="flex items-center gap-2">
                            <button
                                type="button"
                                class="btn btn-ghost btn-xs shrink-0 flex items-center justify-center px-1 text-base"
                                :class="controlsUnlocked && 'text-warning'"
                                :title="t(controlsUnlocked ? 'control.lockControls' : 'control.unlockControls')"
                                :aria-label="t(controlsUnlocked ? 'control.lockControls' : 'control.unlockControls')"
                                :aria-pressed="controlsUnlocked"
                                @click="controlsUnlocked = !controlsUnlocked"
                            >
                                <i
                                    class="block leading-none before:align-baseline"
                                    :class="controlsUnlocked ? 'bi-unlock' : 'bi-lock'"
                                    aria-hidden="true"
                                />
                            </button>
                            <div v-if="liveInputs.length" class="flex flex-wrap gap-2 min-w-0">
                                <div v-for="input in liveInputs" :key="input.id" class="min-w-0">
                                    <span
                                        v-if="input.auto_takeover"
                                        class="badge badge-sm badge-outline h-auto min-h-7"
                                    >
                                        <span
                                            v-if="ingestStatusReceived"
                                            class="size-1.5 shrink-0 rounded-full"
                                            :class="input.ready || isLiveOnAir(input.id) ? 'bg-success' : 'bg-error'"
                                            aria-hidden="true"
                                        />
                                        {{ liveButtonLabel(input) }}
                                    </span>
                                    <button
                                        v-else
                                        type="button"
                                        class="btn btn-xs h-auto min-h-7 py-1"
                                        :class="input.status?.selected ? 'btn-success' : 'btn-outline'"
                                        :disabled="
                                            !controlsUnlocked ||
                                            !playlistStore.playoutIsRunning ||
                                            liveRequestPending ||
                                            liveSwitching ||
                                            (!input.status?.ready && !input.status?.selected)
                                        "
                                        :aria-pressed="!!input.status?.selected"
                                        @click="selectLiveInput(input)"
                                    >
                                        <span
                                            v-if="ingestStatusReceived && !input.status?.selected"
                                            class="size-1.5 shrink-0 rounded-full"
                                            :class="input.status?.ready ? 'bg-success' : 'bg-error'"
                                            aria-hidden="true"
                                        />
                                        {{ liveButtonLabel(input) }}
                                    </button>
                                    <p v-if="input.last_error" class="mt-1 text-xs text-error">
                                        {{ t(`control.liveListenerError.${input.last_error}`) }}
                                    </p>
                                </div>
                            </div>
                        </div>
                    </div>
                </div>
            </div>
        </div>
    </div>
</template>
