<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useEventListener } from '@vueuse/core'
import { useI18n } from 'vue-i18n'

import VideoPlayer from '@/components/utils/VideoPlayer.vue'
import { createFilePreviewUrl, storagePreviewPath } from '@/composables/fileAccess'
import { stringFormatter } from '@/composables/helper'

const props = defineProps<{
    channel?: number
    storage: string
    source: string
}>()
const inPoint = defineModel<number>('inPoint', { required: true })
const outPoint = defineModel<number>('outPoint', { required: true })
const { t } = useI18n()
const { mediaType } = stringFormatter()

const source = computed(() => props.source.trim())
const localFile = computed(() => !/^[a-z][a-z0-9+.-]*:\/\//i.test(source.value))
const kind = computed(() => mediaType(localFile.value ? source.value : source.value.split(/[?#]/)[0]))
const available = computed(
    () =>
        (kind.value === 'video' || kind.value === 'audio') &&
        (localFile.value ? props.channel !== undefined : /^https?:\/\//i.test(source.value)),
)

const url = ref('')
const player = ref<InstanceType<typeof VideoPlayer>>()
const previewMedia = computed(() => player.value?.media)
const loading = ref(false)
const failed = ref(false)
const duration = ref(0)
const position = ref(0)
const mark = computed(() => Math.min(duration.value, Math.round(position.value * 1000) / 1000))
const ready = computed(() => duration.value > 0 && !failed.value)
const end = computed(() => Math.min(outPoint.value, duration.value))
const validRange = computed(() => ready.value && inPoint.value >= 0 && end.value > inPoint.value)
let request: AbortController | undefined
let stopAt: number | undefined
let frame: number | undefined

function stopRange() {
    stopAt = undefined
    if (frame !== undefined) cancelAnimationFrame(frame)
    frame = undefined
}

function resetPreview() {
    request?.abort()
    request = undefined
    stopRange()
    previewMedia.value?.pause()
    url.value = ''
    duration.value = 0
    position.value = 0
    loading.value = false
    failed.value = false
}

onMounted(openPreview)
watch([source, () => props.channel, () => props.storage], (_, __, onCleanup) => {
    resetPreview()
    if (!available.value) return

    // Let users finish typing a path before requesting another preview URL.
    const timer = setTimeout(openPreview, 250)
    onCleanup(() => clearTimeout(timer))
})
onBeforeUnmount(resetPreview)

async function openPreview() {
    if (!available.value) return
    resetPreview()
    const controller = new AbortController()
    request = controller
    loading.value = true
    try {
        const preview = localFile.value
            ? await createFilePreviewUrl(
                  props.channel,
                  storagePreviewPath(source.value, props.storage),
                  controller.signal,
              )
            : source.value
        if (!controller.signal.aborted) url.value = preview
    } catch {
        if (!controller.signal.aborted) onError()
    }
}

function onMetadata() {
    const media = previewMedia.value
    if (!media) return
    if (!Number.isFinite(media.duration) || media.duration <= 0) {
        onError()
        return
    }
    duration.value = media.duration
    if (inPoint.value > 0 && inPoint.value < media.duration) media.currentTime = inPoint.value
    position.value = media.currentTime
    loading.value = false
}

function onError() {
    stopRange()
    previewMedia.value?.pause()
    loading.value = false
    failed.value = true
}

function updatePosition() {
    const media = previewMedia.value
    if (!media) return
    position.value = media.currentTime
    if (stopAt !== undefined && !media.seeking && media.currentTime >= stopAt) {
        const boundary = stopAt
        stopRange()
        media.pause()
        media.currentTime = boundary
        position.value = boundary
    }
}

function monitorRange() {
    frame = undefined
    updatePosition()
    if (stopAt !== undefined) frame = requestAnimationFrame(monitorRange)
}

async function playRange() {
    const media = previewMedia.value
    if (!media || !validRange.value) return
    stopRange()
    media.currentTime = inPoint.value
    stopAt = end.value
    frame = requestAnimationFrame(monitorRange)
    try {
        await media.play()
    } catch (error) {
        if (previewMedia.value !== media) return
        stopRange()
        if (!(error instanceof DOMException && error.name === 'AbortError')) onError()
    }
}

function setIn() {
    updatePosition()
    if (outPoint.value <= 0 || mark.value < outPoint.value) inPoint.value = mark.value
}

function setOut() {
    updatePosition()
    if (mark.value > inPoint.value) outPoint.value = mark.value
}

watch([inPoint, outPoint], () => {
    if (stopAt !== undefined) {
        stopRange()
        previewMedia.value?.pause()
    }
})

useEventListener(previewMedia, 'loadedmetadata', onMetadata)
useEventListener(previewMedia, ['timeupdate', 'seeked'], updatePosition)
useEventListener(previewMedia, ['pause', 'ended'], stopRange)
useEventListener(previewMedia, 'error', onError)

watch(
    previewMedia,
    (media) => {
        if (media?.error) onError()
        else if (media && media.readyState >= 1) onMetadata()
    },
    { flush: 'post' },
)
</script>

<template>
    <fieldset v-if="available" class="fieldset min-w-0">
        <legend class="sr-only">{{ t('player.trimPreview') }}</legend>
        <div v-if="failed" class="flex flex-wrap items-center gap-2">
            <button type="button" class="btn btn-sm" @click="openPreview">
                {{ t('player.loadTrimPreview') }}
            </button>
            <span role="alert" class="text-sm text-error">{{ t('player.trimPreviewError') }}</span>
        </div>
        <span
            v-if="loading"
            class="loading loading-spinner loading-sm"
            role="status"
            :aria-label="t('fileBrowser.loading')"
        />
        <VideoPlayer
            v-if="url && !failed"
            ref="player"
            :src="url"
            :audio="kind === 'audio'"
            preload="metadata"
            style="--media-controls-before-start: visible"
            :class="{ 'mx-auto max-w-md overflow-hidden rounded-lg bg-black': kind === 'video' }"
        />
        <div v-if="ready" class="mt-1 flex items-center justify-center gap-2">
            <button
                type="button"
                class="btn btn-sm btn-square text-(--media-blue)"
                :title="t('player.setInAtPlayhead')"
                :aria-label="t('player.setInAtPlayhead')"
                :disabled="mark >= outPoint && outPoint > 0"
                @click="setIn"
            >
                <i class="bi-arrow-bar-right" aria-hidden="true" />
            </button>
            <button
                type="button"
                class="btn btn-sm btn-square text-(--media-blue)"
                :title="t('player.setOutAtPlayhead')"
                :aria-label="t('player.setOutAtPlayhead')"
                :disabled="mark <= inPoint"
                @click="setOut"
            >
                <i class="bi-arrow-bar-left" aria-hidden="true" />
            </button>
            <button
                type="button"
                class="btn btn-sm btn-square text-(--media-blue)"
                :title="t('player.playTrimRange')"
                :aria-label="t('player.playTrimRange')"
                :disabled="!validRange"
                @click="playRange"
            >
                <i class="bi-play-fill" aria-hidden="true" />
            </button>
        </div>
    </fieldset>
</template>
