<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { RouterLink, useRoute } from 'vue-router'

import { createFilePreviewUrl } from '@/composables/fileAccess'
import { stringFormatter } from '@/composables/helper'
import { catalogValue, useMediaCatalog, type CatalogFileDetail } from '@/composables/useMediaCatalog'
import VideoPlayer from '@/components/utils/VideoPlayer.vue'

const { t, n } = useI18n()
const { toMin, mediaType } = stringFormatter()
const route = useRoute()
const resource = computed(() => `catalog/${encodeURIComponent(String(route.params.file))}`)
const { channel, data, loading, error } = useMediaCatalog<CatalogFileDetail>(resource)
const thumbnail = ref('')
const preview = ref('')
const previewError = ref('')
const previewLoading = ref(false)
const source = computed(() => {
    const file = data.value
    if (!file) return ''
    return file.folder === '.' ? file.filename : `${file.folder}/${file.filename}`
})
const previewType = computed(() => {
    const type = mediaType(source.value)
    const extension = source.value.split('.').at(-1)?.toLowerCase()
    if (type === 'live') return 'application/x-mpegURL'
    if (type === 'audio' || type === 'video') return `${type}/${extension}`
    return ''
})
const facts = computed(() => {
    const file = data.value
    if (!file) return []
    return [
        [t('mediaLibrary.file'), source.value],
        [t('mediaInfo.duration'), file.duration_ms == null ? '—' : toMin(file.duration_ms / 1000)],
        [t('mediaInfo.resolution'), file.width && file.height ? `${file.width} × ${file.height}` : '—'],
        [t('mediaInfo.size'), file.size_bytes == null ? '—' : n(file.size_bytes) + ' B'],
        [t('mediaLibrary.hash'), file.file_hash],
    ]
})

let previewRequest: AbortController | undefined
watch(
    [channel, data],
    async ([id, file], _, onCleanup) => {
        thumbnail.value = ''
        preview.value = ''
        previewError.value = ''
        previewLoading.value = false
        const controller = new AbortController()
        onCleanup(() => {
            controller.abort()
            previewRequest?.abort()
        })
        if (!file?.thumbnail) return

        try {
            const url = await createFilePreviewUrl(id, file.thumbnail, controller.signal, true)
            if (!controller.signal.aborted) thumbnail.value = url
        } catch {
            // A catalog entry can outlive its generated image.
        }
    },
    { immediate: true },
)

async function openPreview() {
    previewRequest?.abort()
    previewRequest = new AbortController()
    const { signal } = previewRequest
    previewLoading.value = true
    previewError.value = ''
    try {
        const url = await createFilePreviewUrl(channel.value, source.value, signal, true)
        if (!signal.aborted) preview.value = url
    } catch (reason) {
        if (!signal.aborted) previewError.value = String(reason)
    } finally {
        if (!signal.aborted) previewLoading.value = false
    }
}
</script>

<template>
    <div class="mx-auto max-w-6xl pb-6">
        <RouterLink
            class="btn btn-ghost btn-sm mb-3"
            :to="{ name: 'media-catalog', query: { ...route.query, channel } }"
        >
            <i class="bi-arrow-left" /> {{ t('mediaLibrary.catalog') }}
        </RouterLink>
        <p v-if="error" class="alert alert-error">{{ error }}</p>
        <span
            v-else-if="loading"
            class="loading loading-spinner"
            role="status"
            :aria-label="t('mediaLibrary.loading')"
        />
        <template v-else-if="data">
            <h1 class="text-2xl mb-3 break-words">{{ data.name }}</h1>
            <p v-if="data.description" class="whitespace-pre-wrap mb-4">{{ data.description }}</p>
            <div class="grid gap-4 md:grid-cols-[minmax(0,1fr)_minmax(0,2fr)]">
                <div v-if="previewType || thumbnail" class="max-w-md">
                    <VideoPlayer v-if="preview" :src="preview" :type="previewType" />
                    <img
                        v-else-if="thumbnail"
                        class="w-full aspect-video rounded-sm object-contain bg-base-200"
                        :src="thumbnail"
                        :alt="data.name"
                    />
                    <button
                        v-if="previewType && !preview"
                        class="btn btn-sm mt-2"
                        :disabled="previewLoading"
                        @click="openPreview"
                    >
                        <i class="bi-play-fill" /> {{ t('media.preview') }}
                    </button>
                    <p v-if="previewError" class="text-error mt-2">{{ previewError }}</p>
                </div>
                <dl
                    class="grid gap-x-4 gap-y-2 sm:grid-cols-[max-content_minmax(0,1fr)]"
                    :class="{ 'md:col-span-2': !previewType && !thumbnail }"
                >
                    <template v-for="[label, value] in facts" :key="label">
                        <dt class="font-medium">{{ label }}</dt>
                        <dd class="break-all">{{ value }}</dd>
                    </template>
                </dl>
            </div>

            <section v-if="data.attributes.length || data.entries.length" class="mt-6">
                <h2 class="text-lg mb-2">{{ t('mediaLibrary.attributes') }}</h2>
                <dl class="grid gap-x-4 gap-y-2 sm:grid-cols-[max-content_minmax(0,1fr)]">
                    <template v-for="attribute in data.attributes" :key="`field-${attribute.id}`">
                        <dt>
                            <RouterLink
                                class="link link-hover"
                                :to="{
                                    name: 'media-attribute',
                                    params: { kind: 'fields', attribute: attribute.id },
                                    query: { channel },
                                }"
                            >
                                {{ attribute.name }}
                            </RouterLink>
                        </dt>
                        <dd>{{ catalogValue(attribute.value) }}</dd>
                    </template>
                    <template v-for="entry in data.entries" :key="`entry-${entry.id}`">
                        <dt>
                            <RouterLink
                                class="link link-hover"
                                :to="{
                                    name: 'media-attribute',
                                    params: { kind: 'types', attribute: entry.definition.id },
                                    query: { channel },
                                }"
                            >
                                {{ entry.definition.name }}
                            </RouterLink>
                        </dt>
                        <dd>{{ catalogValue(Object.values(entry.values)) }}</dd>
                    </template>
                </dl>
            </section>
            <details v-if="Object.keys(data.metadata).length" class="mt-6">
                <summary class="cursor-pointer font-medium">{{ t('mediaLibrary.metadata') }}</summary>
                <pre class="mt-2 overflow-auto text-sm">{{ JSON.stringify(data.metadata, null, 2) }}</pre>
            </details>
        </template>
    </div>
</template>
