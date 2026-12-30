<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import GenericModal from '@/components/utils/GenericModal.vue'
import { authFetch } from '@/composables/authFetch'
import { useConfig } from '@/stores/config'

interface VideoTrack {
    codec: string | null
    encoder: string | null
    width: number | null
    height: number | null
    frame_rate: string
    duration: number | null
    frames: number | null
    bit_rate: number | null
}

interface MediaInfo {
    path: string
    container: string
    source_duration: number | null
    video_tracks: VideoTrack[]
    audio_tracks: {
        codec: string | null
        encoder: string | null
        channels: number | null
        sample_rate: number | null
        bit_rate: number | null
        duration: number | null
    }[]
    size: number | null
    bit_rate: number | null
}

defineOptions({ inheritAttrs: false })

const props = defineProps<{ source: string; inputOptions?: PlaylistItem['input_options']; previewPath?: boolean }>()
const { t, n } = useI18n()
const config = useConfig()
const channel = computed(() => config.channels[config.i]?.id)
const open = ref(false)
const info = ref<MediaInfo>()
const error = ref('')
let request: AbortController | undefined

function formatDuration(seconds: number | null) {
    if (seconds == null) return '–'

    const milliseconds = Math.round(seconds * 1000)
    const hours = Math.floor(milliseconds / 3_600_000)
    const minutes = Math.floor(milliseconds / 60_000) % 60
    const wholeSeconds = Math.floor(milliseconds / 1000) % 60
    const fraction = milliseconds % 1000
    const clock = [hours, minutes, wholeSeconds].map((value) => String(value).padStart(2, '0')).join(':')

    return fraction ? `${clock}.${String(fraction).padStart(3, '0')}` : clock
}

function formatFps(rate: string) {
    const [numerator = 0, denominator = 1] = rate.split('/').map(Number)
    const fps = numerator / denominator

    return Number.isFinite(fps) && fps > 0 ? `${n(fps, { maximumFractionDigits: 3 })} fps` : '–'
}

function formatBitRate(value: number | null) {
    return value == null ? '–' : `${n(value / 1000, { maximumFractionDigits: 1 })} kbit/s`
}

const fields = computed(() => {
    const data = info.value
    if (!data) return []

    return [
        { key: 'container', value: data.container?.replace(/,\s*/g, ', ') || '–' },
        { key: 'duration', value: formatDuration(data.source_duration) },
        {
            key: 'size',
            value:
                data.size == null
                    ? '–'
                    : `${n(data.size / 1024 ** 2, { maximumFractionDigits: 2 })} MiB (${n(data.size)} B)`,
        },
        { key: 'bitRate', value: formatBitRate(data.bit_rate) },
    ]
})

const tracks = computed(() => {
    const data = info.value
    if (!data) return []

    return [
        ...data.video_tracks.map((track, index) => ({
            icon: 'bi-film',
            title: t('mediaInfo.videoTrack', { number: index + 1 }),
            fields: [
                { key: 'codec', value: track.codec },
                ...(track.encoder ? [{ key: 'encoder', value: track.encoder }] : []),
                { key: 'resolution', value: track.width && track.height ? `${track.width} × ${track.height}` : null },
                { key: 'frameRate', value: formatFps(track.frame_rate) },
                { key: 'duration', value: formatDuration(track.duration) },
                { key: 'frames', value: track.frames == null ? null : n(track.frames) },
                { key: 'bitRate', value: formatBitRate(track.bit_rate) },
            ],
        })),
        ...data.audio_tracks.map((track, index) => ({
            icon: 'bi-soundwave',
            title: t('mediaInfo.audioTrack', { number: index + 1 }),
            fields: [
                { key: 'codec', value: track.codec },
                ...(track.encoder ? [{ key: 'encoder', value: track.encoder }] : []),
                { key: 'channelCount', value: track.channels },
                { key: 'sampleRate', value: track.sample_rate == null ? null : `${n(track.sample_rate)} Hz` },
                { key: 'duration', value: formatDuration(track.duration) },
                { key: 'bitRate', value: formatBitRate(track.bit_rate) },
            ],
        })),
    ]
})

function close() {
    request?.abort()
    open.value = false
}

async function inspect() {
    const id = channel.value
    if (id == null) return

    request?.abort()
    const controller = new AbortController()
    request = controller
    info.value = undefined
    error.value = ''
    open.value = true

    if (/^[a-z][a-z0-9+.-]*:\/\//i.test(props.source)) {
        error.value = t('mediaInfo.remoteUnavailable')
        return
    }

    try {
        const data = await authFetch<MediaInfo>(`/api/file/${id}/media-info`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                source: props.source,
                input_options: props.inputOptions ?? {},
                preview_path: props.previewPath,
            }),
            signal: controller.signal,
        })
        if (!controller.signal.aborted) info.value = data
    } catch (reason) {
        if (!controller.signal.aborted) error.value = reason instanceof Error ? reason.message : String(reason)
    }
}

watch([channel, () => props.source], close)
onBeforeUnmount(close)
</script>

<template>
    <button
        v-bind="$attrs"
        type="button"
        class="cursor-pointer hover:text-base-content/70"
        :title="t('mediaInfo.title')"
        :aria-label="t('mediaInfo.title')"
        :disabled="!channel || !source"
        @click.stop="inspect"
    >
        <i class="bi-info-circle" aria-hidden="true" />
    </button>
    <Teleport v-if="open" to="body">
        <GenericModal
            :title="t('mediaInfo.title')"
            :show="true"
            hide-buttons
            class="media-ui backdrop-blur-xs [&>div]:rounded-2xl"
            role="dialog"
            aria-modal="true"
            :aria-label="t('mediaInfo.title')"
            max-width="46rem"
            panel-width="100%"
            :modal-action="close"
        >
            <div class="max-h-[calc(100dvh-9rem)] overflow-y-auto overscroll-contain space-y-4">
                <p class="flex items-start gap-2 text-sm text-base-content/75">
                    <i class="bi-folder2-open text-(--media-blue)" aria-hidden="true" />
                    <span class="wrap-anywhere">{{ info?.path || source }}</span>
                </p>
                <p v-if="error" role="alert" class="text-error wrap-anywhere">{{ error }}</p>
                <p v-else-if="!info" role="status" class="flex items-center gap-2 py-4">
                    <span class="loading loading-spinner loading-sm text-(--media-blue)" />
                    {{ t('mediaInfo.loading') }}
                </p>
                <template v-else>
                    <dl
                        class="grid grid-cols-2 gap-3 border-y border-(--media-line) py-4 md:grid-cols-[1fr_1fr_1.7fr_1fr]"
                    >
                        <div v-for="field in fields" :key="field.key" class="min-w-0">
                            <dt class="text-sm text-base-content/70">{{ t(`mediaInfo.${field.key}`) }}</dt>
                            <dd class="mt-0.5 text-sm font-medium tabular-nums wrap-anywhere">{{ field.value }}</dd>
                        </div>
                    </dl>
                    <div
                        v-if="tracks.length"
                        class="grid items-start gap-3"
                        :class="{ 'md:grid-cols-2': tracks.length > 1 }"
                    >
                        <section v-for="track in tracks" :key="track.title" class="media-panel min-w-0 px-4 py-3">
                            <h3 class="mb-2 flex items-center gap-2 font-semibold">
                                <i :class="track.icon" class="text-(--media-blue) text-lg" aria-hidden="true" />
                                {{ track.title }}
                            </h3>
                            <dl class="divide-y divide-(--media-line) text-sm">
                                <div
                                    v-for="field in track.fields"
                                    :key="field.key"
                                    class="flex justify-between gap-3 py-1.5 wrap-anywhere"
                                >
                                    <dt class="text-base-content/75">{{ t(`mediaInfo.${field.key}`) }}</dt>
                                    <dd class="text-end font-medium tabular-nums">{{ field.value ?? '–' }}</dd>
                                </div>
                            </dl>
                        </section>
                    </div>
                </template>
            </div>
        </GenericModal>
    </Teleport>
</template>
