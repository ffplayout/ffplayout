<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { RouterLink, useRoute, useRouter } from 'vue-router'

import { authFetch } from '@/composables/authFetch'
import { useAuth } from '@/stores/auth'
import { createFilePreviewAccess, createFilePreviewUrl } from '@/composables/fileAccess'
import { stringFormatter } from '@/composables/helper'
import {
    catalogValue,
    useMediaCatalog,
    useMediaDraftGuard,
    type CatalogFileDetail,
} from '@/composables/useMediaCatalog'
import VideoPlayer from '@/components/utils/VideoPlayer.vue'

const { t, n, locale } = useI18n()
const { toMin, mediaType } = stringFormatter()
const route = useRoute()
const resource = computed(() => `catalog/${encodeURIComponent(String(route.params.file))}`)
const { channel, data, loading, error } = useMediaCatalog<CatalogFileDetail>(resource)
const router = useRouter()
const auth = useAuth()
const canEdit = computed(() => auth.role === 'global_admin' || auth.role === 'channel_admin')
const saved = ref(false)
const saving = ref(false)
const editError = ref('')
const draft = ref({ name: '', description: '' })

const dirty = computed(
    () =>
        !!data.value &&
        canEdit.value &&
        (draft.value.name !== data.value.name || draft.value.description !== data.value.description),
)
useMediaDraftGuard(dirty)

function resetDraft() {
    draft.value = { name: data.value?.name ?? '', description: data.value?.description ?? '' }
    editError.value = ''
    saved.value = false
}

watch(data, resetDraft, { flush: 'sync' })

async function changeFile(method: 'PUT' | 'DELETE') {
    const id = channel.value
    const path = resource.value
    const file = data.value
    if (id == null || !file || !canEdit.value || saving.value) return
    if (method === 'PUT' && (!dirty.value || !draft.value.name.trim())) return
    if (method === 'DELETE' && !window.confirm(t('mediaLibrary.deleteFileConfirm'))) return

    saving.value = true
    saved.value = false
    editError.value = ''
    const values = { name: draft.value.name.trim(), description: draft.value.description }
    try {
        await authFetch(`/api/file/${id}/${path}`, {
            method,
            ...(method === 'PUT' && {
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify(values),
            }),
        })
        if (channel.value !== id || resource.value !== path || router.currentRoute.value.name !== 'media-file') return
        if (method === 'DELETE') {
            resetDraft()
            await router.replace({ name: 'media-catalog', query: { ...route.query, channel: id } })
        } else {
            data.value = { ...file, ...values }
            saved.value = true
        }
    } catch (reason) {
        if (channel.value === id && resource.value === path) editError.value = String(reason)
    } finally {
        saving.value = false
    }
}

const thumbnail = ref('')
const player = ref<InstanceType<typeof VideoPlayer>>()
const preview = ref('')
const previewError = ref('')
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
        [
            t('mediaInfo.size'),
            file.size_bytes == null ? '—' : n(file.size_bytes / 1024 ** 2, { maximumFractionDigits: 2 }) + ' MiB',
        ],
        [
            t('mediaLibrary.fileDate'),
            file.created_at == null
                ? '—'
                : new Intl.DateTimeFormat(locale.value, { dateStyle: 'medium', timeStyle: 'short' }).format(
                      file.created_at,
                  ),
        ],
        [t('mediaLibrary.hash'), file.file_hash],
    ]
})

watch(
    [channel, source, () => data.value?.thumbnail],
    async ([id, path, poster], _, onCleanup) => {
        thumbnail.value = ''
        preview.value = ''
        previewError.value = ''
        if (!id || !path) return

        const controller = new AbortController()
        const { signal } = controller
        let renewal: ReturnType<typeof setTimeout> | undefined
        onCleanup(() => {
            controller.abort()
            clearTimeout(renewal)
        })
        const loadPoster = async () => {
            if (!poster) return

            try {
                const url = await createFilePreviewUrl(id, poster, signal, true)
                if (!signal.aborted) thumbnail.value = url
            } catch {
                // A catalog entry can outlive its generated image.
            }
        }
        const loadPlayer = async () => {
            if (!previewType.value) return

            try {
                const { url, expiresAt } = await createFilePreviewAccess(id, path, signal, true)
                if (signal.aborted || started()) return
                preview.value = url
                const remaining = expiresAt - Date.now()
                if (remaining > 0) {
                    renewal = setTimeout(renew, remaining - Math.min(30_000, remaining / 10))
                }
            } catch (reason) {
                if (!signal.aborted) previewError.value = String(reason)
            }
        }

        // With preload disabled the first request can come long after the page was opened.
        // Never replace a source that is playing or already has a playback position.
        function started() {
            const media = player.value?.media
            return media && (!media.paused || media.readyState > 0 || media.currentTime > 0)
        }
        function renew() {
            if (signal.aborted || started()) return
            if (document.hidden) {
                document.addEventListener('visibilitychange', renew, { once: true, signal })
                return
            }
            void loadPlayer()
        }

        await Promise.all([loadPoster(), loadPlayer()])
    },
    { immediate: true },
)
</script>

<template>
    <div class="mx-auto max-w-5xl">
        <header class="mb-5 flex flex-wrap items-center justify-between gap-2">
            <RouterLink class="media-back" :to="{ name: 'media-catalog', query: { ...route.query, channel } }">
                <i class="bi-chevron-left" aria-hidden="true" /> {{ t('mediaLibrary.catalog') }}
            </RouterLink>
            <button
                v-if="canEdit && data"
                type="button"
                class="btn btn-ghost btn-sm text-error"
                :disabled="saving"
                @click="changeFile('DELETE')"
            >
                <i class="bi-trash" aria-hidden="true" /> {{ t('media.delete') }}
            </button>
        </header>
        <p v-if="error" class="alert alert-error">{{ error }}</p>
        <span
            v-else-if="loading"
            class="loading loading-spinner"
            role="status"
            :aria-label="t('mediaLibrary.loading')"
        />
        <template v-else-if="data">
            <div v-if="data.validation_issues?.length" class="alert alert-error mb-4">
                <i class="bi-exclamation-triangle-fill" aria-hidden="true" />
                <div>
                    <h2 class="font-semibold">{{ t('mediaLibrary.validationIssues') }}</h2>
                    <ul class="list-disc ps-4">
                        <li v-for="(issue, index) in data.validation_issues" :key="index">{{ issue }}</li>
                    </ul>
                </div>
            </div>

            <div class="grid items-start gap-5 lg:grid-cols-2 lg:gap-7">
                <div v-if="previewType || thumbnail" class="min-w-0 overflow-hidden rounded-xl">
                    <VideoPlayer
                        v-if="preview"
                        ref="player"
                        :src="preview"
                        :type="previewType"
                        :audio="previewType.startsWith('audio/')"
                        :poster="thumbnail || undefined"
                        preload="none"
                    />
                    <img
                        v-else-if="thumbnail"
                        class="w-full aspect-video object-contain bg-base-200"
                        :src="thumbnail"
                        :alt="data.name"
                    />
                    <p v-if="previewError" class="text-error mt-2">{{ previewError }}</p>
                </div>

                <div class="min-w-0" :class="{ 'lg:col-span-2': !previewType && !thumbnail }">
                    <form
                        v-if="canEdit"
                        :aria-label="t('mediaLibrary.editFile')"
                        @submit.prevent="changeFile('PUT')"
                        @input="saved = false"
                    >
                        <h1 class="sr-only">{{ data.name }}</h1>
                        <fieldset :disabled="saving" class="grid gap-3 min-w-0">
                            <label class="grid gap-1.5">
                                <span class="text-sm font-medium">{{ t('mediaLibrary.name') }}</span>
                                <input v-model="draft.name" class="input w-full font-medium" required maxlength="512" />
                            </label>
                            <label class="grid gap-1.5">
                                <span class="text-sm font-medium">{{ t('mediaLibrary.description') }}</span>
                                <textarea
                                    v-model="draft.description"
                                    class="textarea w-full resize-y text-base"
                                    maxlength="16384"
                                    rows="5"
                                />
                            </label>
                            <div v-if="dirty" class="flex justify-end gap-2">
                                <button type="button" class="btn btn-sm btn-ghost" @click="resetDraft">
                                    {{ t('cancel') }}
                                </button>
                                <button type="submit" class="btn btn-sm btn-primary" :disabled="!draft.name.trim()">
                                    <i v-if="saving" class="loading loading-spinner loading-xs" aria-hidden="true" />
                                    {{ t('config.save') }}
                                </button>
                            </div>
                            <span v-else-if="saved" class="text-sm text-end" role="status">
                                <i class="bi-check-circle text-success" aria-hidden="true" />
                                {{ t('mediaLibrary.saved') }}
                            </span>
                        </fieldset>
                        <p v-if="editError" class="alert alert-error mt-3" role="alert">{{ editError }}</p>
                    </form>
                    <template v-else>
                        <h1 class="media-title break-words">{{ data.name }}</h1>
                        <p class="mt-3 whitespace-pre-wrap break-words">{{ data.description }}</p>
                    </template>
                </div>
            </div>

            <dl class="media-panel mt-6 grid gap-x-6 gap-y-4 p-4 sm:grid-cols-2 lg:grid-cols-4">
                <div
                    v-for="([label, value], index) in facts"
                    :key="label"
                    class="min-w-0"
                    :class="{ 'col-span-full': index === 0 || index === facts.length - 1 }"
                >
                    <dt class="text-sm text-base-content/70">{{ label }}</dt>
                    <dd
                        class="mt-0.5 wrap-anywhere tabular-nums"
                        :class="{ 'font-mono text-sm': index === facts.length - 1 }"
                    >
                        {{ value }}
                    </dd>
                </div>
            </dl>
            <section v-if="data.attributes.length || data.entries.length" class="mt-6">
                <h2 class="text-lg font-semibold mb-3">{{ t('mediaLibrary.attributes') }}</h2>
                <dl
                    class="media-panel p-4 grid gap-x-4 gap-y-2 wrap-anywhere sm:grid-cols-[fit-content(40%)_minmax(0,1fr)]"
                >
                    <template v-for="attribute in data.attributes" :key="`field-${attribute.id}`">
                        <dt>
                            <RouterLink
                                class="link link-hover text-(--media-blue)"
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
                                class="link link-hover text-(--media-blue)"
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
            <details v-if="Object.keys(data.metadata).length" class="media-panel mt-5 p-4">
                <summary class="cursor-pointer font-medium">{{ t('mediaLibrary.metadata') }}</summary>
                <pre class="mt-2 overflow-auto text-sm">{{ JSON.stringify(data.metadata, null, 2) }}</pre>
            </details>
        </template>
    </div>
</template>
