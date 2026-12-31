<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { RouterLink, useRoute, useRouter } from 'vue-router'

import { authFetch } from '@/composables/authFetch'
import { useAuth } from '@/stores/auth'
import { useConfig } from '@/stores/config'
import { useCatalogImport } from '@/composables/useCatalogImport'
import { createFilePreviewAccess, fetchStorageImage, fetchStorageStoryboard } from '@/composables/fileAccess'
import { resolveStoryboardImages } from '@/composables/catalogStoryboard'
import { stringFormatter } from '@/composables/helper'
import {
    catalogValue,
    useMediaCatalog,
    useMediaDraftGuard,
    type AttributeField,
    type AttributeType,
    type CatalogFileDetail,
    type MediaSeries,
    type MediaCategory,
} from '@/composables/useMediaCatalog'
import VideoPlayer from '@/components/utils/VideoPlayer.vue'
import CatalogValueInput from '@/components/media/CatalogValueInput.vue'
import CatalogEntryPicker from '@/components/media/CatalogEntryPicker.vue'
import CatalogSharedEntries from '@/components/media/CatalogSharedEntries.vue'

const { t, n, locale } = useI18n()
const { secToHMS, toMin, mediaType } = stringFormatter()
const route = useRoute()
const resource = computed(() => `catalog/${encodeURIComponent(String(route.params.file))}`)
const { channel, data, loading, error, reload } = useMediaCatalog<CatalogFileDetail>(resource)
const router = useRouter()
interface CatalogUsage {
    checked: boolean
    playlists: string[]
    in_history: boolean
    scheduled?: { date: string; offset: number; as_audio: boolean }[]
}

const showUsage = ref(false)
const {
    data: usage,
    loading: usageLoading,
    error: usageError,
} = useMediaCatalog<CatalogUsage>(computed(() => (showUsage.value ? resource.value + '/usage' : '')))

const auth = useAuth()
const config = useConfig()
const importResult = ref('')
const previewJob = useCatalogImport((event) => {
    importResult.value = event.detail ?? t('media.catalogStatus.' + event.status)
})
const { active: previewJobActive, finished: previewJobFinished, error: previewJobError } = previewJob
watch(previewJobFinished, (finished) => {
    if (finished && !dirty.value) reload()
})
const canEdit = computed(() => auth.role === 'global_admin' || auth.role === 'channel_admin')
const saved = ref(false)
const saving = ref(false)
const editError = ref('')
type FilenameChange = { field: string; before: unknown; after: unknown }
const rulePreview = ref<FilenameChange[]>()
const applyingRules = ref(false)
const ruleError = ref('')
const draft = ref({ name: '', description: '' })
const category = ref<number | null>(null)
const { data: categories } = useMediaCatalog<MediaCategory[]>(ref('catalog-categories'))
const episode = ref({ series_id: null as number | null, season: null as number | null, episode: null as number | null })
const attributes = ref<Record<number, unknown>>({})
const assignments = ref<Record<number, number[]>>({})
const fieldId = ref<number>()
const typeId = ref<number>()
const { data: series } = useMediaCatalog<MediaSeries[]>(computed(() => (canEdit.value ? 'catalog-series' : '')))
const { data: definitions } = useMediaCatalog<{ fields: AttributeField[]; types: AttributeType[] }>(
    computed(() => (canEdit.value ? 'catalog-attributes' : '')),
)
const { data: selectedField } = useMediaCatalog<AttributeField & { options: unknown }>(
    computed(() => (fieldId.value ? 'catalog-attributes/fields/' + fieldId.value + '?edit=true' : '')),
)
const assignedIds = computed(() =>
    typeId.value == null
        ? []
        : (assignments.value[typeId.value] ??
          data.value?.entries.filter((entry) => entry.definition.id === typeId.value).map((entry) => entry.id) ??
          []),
)
const changedEpisode = computed(
    () =>
        episode.value.series_id !== (data.value?.series_id ?? null) ||
        episode.value.season !== (data.value?.season ?? null) ||
        episode.value.episode !== (data.value?.episode ?? null),
)

const dirty = computed(
    () =>
        !!data.value &&
        canEdit.value &&
        (draft.value.name !== data.value.name ||
            draft.value.description !== data.value.description ||
            changedEpisode.value ||
            category.value !== (data.value.category_id ?? null) ||
            Object.keys(attributes.value).length > 0 ||
            Object.keys(assignments.value).length > 0),
)
useMediaDraftGuard(dirty)

function resetDraft() {
    draft.value = { name: data.value?.name ?? '', description: data.value?.description ?? '' }
    category.value = data.value?.category_id ?? null
    episode.value = {
        series_id: data.value?.series_id ?? null,
        season: data.value?.season ?? null,
        episode: data.value?.episode ?? null,
    }
    attributes.value = {}
    assignments.value = {}
    editError.value = ''
    saved.value = false
}

watch(data, resetDraft, { flush: 'sync' })
watch([channel, resource], () => {
    rulePreview.value = undefined
    ruleError.value = ''
})

async function applyRules(confirm = false) {
    const id = channel.value
    const path = resource.value
    if (id == null || dirty.value || applyingRules.value || (confirm && !rulePreview.value?.length)) return

    applyingRules.value = true
    ruleError.value = ''
    try {
        const changes = await authFetch<FilenameChange[]>(`/api/file/${id}/${path}/filename-rules`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(confirm ? { confirmed: rulePreview.value } : {}),
        })
        if (channel.value !== id || resource.value !== path) return
        rulePreview.value = confirm ? undefined : changes
        if (confirm) reload()
    } catch (reason) {
        if (channel.value === id && resource.value === path) ruleError.value = String(reason)
    } finally {
        applyingRules.value = false
    }
}

async function changeFile(method: 'PUT' | 'DELETE') {
    const id = channel.value
    const path = resource.value
    const file = data.value
    if (id == null || !file || !canEdit.value || saving.value) return
    if (method === 'PUT' && (!dirty.value || !draft.value.name.trim())) return

    saving.value = true
    saved.value = false
    editError.value = ''
    const values = { name: draft.value.name.trim(), description: draft.value.description }
    try {
        if (method === 'DELETE') {
            const usage = await authFetch<CatalogUsage>(`/api/file/${id}/${path}/usage`)
            if (channel.value !== id || resource.value !== path) return
            if (!usage.checked || usage.playlists.length) {
                editError.value = usage.checked
                    ? t('mediaLibrary.inUse', { playlists: usage.playlists.join(', ') })
                    : t('mediaLibrary.usageUnknown')
                return
            }
            if (usage.in_history) {
                editError.value = t('mediaLibrary.inHistory')
                return
            }
            if (!window.confirm(t('mediaLibrary.deleteFileConfirm'))) return
        }
        await authFetch(`/api/file/${id}/${path}`, {
            method,
            ...(method === 'PUT' && {
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({
                    ...values,
                    attributes: attributes.value,
                    entries: assignments.value,
                    ...(category.value !== (data.value?.category_id ?? null) && {
                        category_assignment: { category_id: category.value },
                    }),
                    ...(changedEpisode.value && { episode_assignment: episode.value }),
                }),
            }),
        })
        if (channel.value !== id || resource.value !== path || router.currentRoute.value.name !== 'media-file') return
        if (method === 'DELETE') {
            resetDraft()
            await router.replace({ name: 'media-catalog', query: { ...route.query, channel: id } })
        } else {
            const updated = await authFetch<CatalogFileDetail>(`/api/file/${id}/${path}`)
            if (channel.value !== id || resource.value !== path || router.currentRoute.value.name !== 'media-file')
                return
            data.value = updated
            saved.value = true
        }
    } catch (reason) {
        if (channel.value === id && resource.value === path) editError.value = String(reason)
    } finally {
        saving.value = false
    }
}

const thumbnail = ref('')
const storyboard = ref('')
const storyboardRequested = ref(false)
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

watch([channel, resource], () => {
    storyboardRequested.value = false
})
watch(
    [channel, () => data.value?.sprite_vtt, storyboardRequested, previewType],
    async ([id, path, requested, type], _, onCleanup) => {
        storyboard.value = ''
        if (!requested || !id || !path || !type.startsWith('video/')) return

        const controller = new AbortController()
        const { signal } = controller
        const urls: string[] = []
        function release() {
            controller.abort()
            urls.forEach((url) => URL.revokeObjectURL(url))
            urls.length = 0
        }
        onCleanup(release)

        function objectUrl(blob: Blob) {
            signal.throwIfAborted()
            const url = URL.createObjectURL(blob)
            urls.push(url)
            return url
        }

        try {
            const vtt = await fetchStorageStoryboard(id, path, signal)
            const resolved = await resolveStoryboardImages(vtt, path, async (image) =>
                objectUrl(await fetchStorageImage(id, image, signal)),
            )
            storyboard.value = objectUrl(new Blob([resolved], { type: 'text/vtt' }))
        } catch {
            // Missing previews should not interrupt playback.
            release()
        }
    },
)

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
        let posterUrl: string | undefined
        onCleanup(() => {
            controller.abort()
            clearTimeout(renewal)
            if (posterUrl) URL.revokeObjectURL(posterUrl)
        })
        const loadPoster = async () => {
            if (!poster) return

            try {
                const image = await fetchStorageImage(id, poster, signal)
                if (!signal.aborted) {
                    posterUrl = URL.createObjectURL(image)
                    thumbnail.value = posterUrl
                }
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
            <p
                v-if="Array.isArray(data.metadata.affected_playlists) && data.metadata.affected_playlists.length"
                class="alert alert-warning mb-3"
            >
                {{ t('mediaLibrary.revalidatePlaylists', { playlists: data.metadata.affected_playlists.join(', ') }) }}
            </p>
            <p v-if="data.missing_since" class="alert alert-warning mb-3">{{ t('mediaLibrary.missing') }}</p>
            <details class="media-panel mb-4 p-3" @toggle="showUsage = ($event.target as HTMLDetailsElement).open">
                <summary class="cursor-pointer font-semibold">{{ t('schedule.usage') }}</summary>
                <div class="mt-2 text-sm" :aria-busy="usageLoading">
                    <p v-if="usageError" class="text-error" role="alert">{{ usageError }}</p>
                    <template v-else-if="usage">
                        <ol v-if="usage.scheduled?.length" class="space-y-1">
                            <li v-for="(entry, index) in usage.scheduled" :key="index" class="flex flex-wrap gap-2">
                                <RouterLink
                                    v-if="config.playoutConfigChannel === channel && config.playout.playlist?.database"
                                    :to="{ name: 'schedule', query: { channel, date: entry.date } }"
                                    class="link"
                                    >{{ entry.date }}</RouterLink
                                >
                                <span v-else>{{ entry.date }}</span>
                                <span class="tabular-nums">+{{ secToHMS(entry.offset) }}</span>
                                <span v-if="entry.as_audio">{{ t('player.audio') }}</span>
                            </li>
                        </ol>
                        <p v-if="!usage.checked">{{ t('mediaLibrary.usageUnknown') }}</p>
                        <p v-if="usage.in_history">{{ t('mediaLibrary.inHistory') }}</p>
                        <p v-else-if="usage.checked && !usage.playlists.length">{{ t('schedule.noUsage') }}</p>
                    </template>
                </div>
            </details>

            <section v-if="canEdit" class="mb-4 grid gap-2">
                <button
                    type="button"
                    class="btn btn-sm btn-ghost justify-self-start"
                    :disabled="dirty || applyingRules"
                    @click="applyRules()"
                >
                    {{ t('mediaLibrary.reapplyRules') }}
                </button>
                <p v-if="ruleError" class="alert alert-error" role="alert">{{ ruleError }}</p>
                <div v-if="rulePreview" class="media-panel overflow-x-auto p-3">
                    <p v-if="!rulePreview.length">{{ t('mediaLibrary.noChanges') }}</p>
                    <template v-else>
                        <table class="table table-sm">
                            <thead>
                                <tr>
                                    <th>{{ t('mediaLibrary.fields') }}</th>
                                    <th>{{ t('mediaLibrary.before') }}</th>
                                    <th>{{ t('mediaLibrary.after') }}</th>
                                </tr>
                            </thead>
                            <tbody>
                                <tr v-for="change in rulePreview" :key="change.field">
                                    <th>{{ change.field }}</th>
                                    <td>{{ catalogValue(change.before) }}</td>
                                    <td>{{ catalogValue(change.after) }}</td>
                                </tr>
                            </tbody>
                        </table>
                        <button
                            type="button"
                            class="btn btn-sm btn-primary"
                            :disabled="dirty || applyingRules"
                            @click="applyRules(true)"
                        >
                            {{ t('config.save') }}
                        </button>
                    </template>
                </div>
            </section>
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
                <div v-if="previewType || thumbnail" class="min-w-0">
                    <div
                        v-if="preview || thumbnail"
                        class="overflow-hidden rounded-xl"
                        @pointerenter="storyboardRequested = true"
                        @focusin="storyboardRequested = true"
                    >
                        <VideoPlayer
                            v-if="preview"
                            ref="player"
                            :src="preview"
                            :type="previewType"
                            :audio="previewType.startsWith('audio/')"
                            :poster="thumbnail || undefined"
                            :storyboard="storyboard || undefined"
                            preload="none"
                        />
                        <img
                            v-else
                            class="block w-full aspect-video object-contain bg-base-200"
                            :src="thumbnail"
                            :alt="data.name"
                        />
                    </div>
                    <p v-if="previewError" class="text-error mt-2">{{ previewError }}</p>
                    <button
                        v-if="
                            canEdit && config.permissions?.media.create_directory && data.width && !data.missing_since
                        "
                        type="button"
                        class="btn btn-sm btn-ghost my-2"
                        :disabled="previewJobActive || dirty"
                        @click="channel != null && previewJob.start(channel, source, false, false, true)"
                    >
                        {{ t('mediaLibrary.regeneratePreviews') }}
                    </button>
                    <p v-if="previewJobError || importResult" class="text-sm" role="status">
                        {{ previewJobError || importResult }}
                    </p>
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
                            <div class="grid gap-2 sm:grid-cols-2">
                                <label class="fieldset">
                                    <span class="label">{{ t('mediaLibrary.series') }}</span>
                                    <select v-model="episode.series_id" class="select select-sm w-full">
                                        <option :value="null">—</option>
                                        <option v-for="item in series" :key="item.id" :value="item.id">
                                            {{ item.name }}
                                        </option>
                                    </select>
                                </label>
                                <label class="fieldset">
                                    <span class="label">{{ t('mediaLibrary.category') }}</span>
                                    <select v-model="category" class="select select-sm w-full">
                                        <option :value="null">—</option>
                                        <option v-for="item in categories" :key="item.id" :value="item.id">
                                            {{ item.name }}
                                        </option>
                                    </select>
                                </label>
                                <label v-for="key in ['season', 'episode'] as const" :key="key" class="fieldset">
                                    <span class="label">{{ t('mediaLibrary.' + key) }}</span>
                                    <input
                                        class="input input-sm w-full"
                                        type="number"
                                        min="0"
                                        max="4294967295"
                                        step="1"
                                        :value="episode[key] ?? ''"
                                        @input="
                                            episode[key] =
                                                ($event.target as HTMLInputElement).value === ''
                                                    ? null
                                                    : ($event.target as HTMLInputElement).valueAsNumber
                                        "
                                    />
                                </label>
                            </div>
                            <details v-if="definitions" class="media-panel p-3">
                                <summary class="cursor-pointer font-medium">{{ t('mediaLibrary.attributes') }}</summary>
                                <div class="mt-2 grid gap-2">
                                    <select
                                        v-model="fieldId"
                                        class="select select-sm w-full"
                                        :aria-label="t('mediaLibrary.fields')"
                                    >
                                        <option :value="undefined">{{ t('mediaLibrary.fields') }}</option>
                                        <option v-for="field in definitions.fields" :key="field.id" :value="field.id">
                                            {{ field.name }}
                                        </option>
                                    </select>
                                    <CatalogValueInput
                                        v-if="selectedField"
                                        :key="selectedField.id"
                                        :kind="selectedField.input_type"
                                        :label="selectedField.name"
                                        :options="selectedField.options"
                                        :model-value="
                                            Object.hasOwn(attributes, selectedField.id)
                                                ? attributes[selectedField.id]
                                                : data.attributes.find((field) => field.id === selectedField?.id)?.value
                                        "
                                        @update:model-value="attributes[selectedField.id] = $event"
                                    />
                                    <select
                                        v-model="typeId"
                                        class="select select-sm w-full"
                                        :aria-label="t('mediaLibrary.types')"
                                    >
                                        <option :value="undefined">{{ t('mediaLibrary.types') }}</option>
                                        <option v-for="kind in definitions.types" :key="kind.id" :value="kind.id">
                                            {{ kind.name }}
                                        </option>
                                    </select>
                                    <div v-if="typeId != null" class="flex flex-wrap gap-1">
                                        <button
                                            v-for="id in assignedIds"
                                            :key="id"
                                            class="btn btn-xs"
                                            type="button"
                                            @click="assignments[typeId] = assignedIds.filter((entry) => entry !== id)"
                                        >
                                            {{
                                                data.entries.find((entry) => entry.id === id)
                                                    ? catalogValue(
                                                          Object.values(
                                                              data.entries.find((entry) => entry.id === id)!.values,
                                                          ),
                                                      )
                                                    : '#' + id
                                            }}
                                            ×
                                        </button>
                                    </div>
                                    <CatalogEntryPicker
                                        :kind="typeId"
                                        :model-value="assignedIds"
                                        multiple
                                        @update:model-value="typeId != null && (assignments[typeId] = $event)"
                                    />
                                    <CatalogSharedEntries
                                        v-if="typeId != null && auth.role === 'global_admin'"
                                        :key="typeId"
                                        :kind="typeId"
                                        create-only
                                        @created="typeId != null && (assignments[typeId] = [...assignedIds, $event])"
                                    />
                                </div>
                            </details>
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
