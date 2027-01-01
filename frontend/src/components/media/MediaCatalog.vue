<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { RouterLink, useRoute, useRouter } from 'vue-router'

import CatalogThumbnail from '@/components/media/CatalogThumbnail.vue'
import CatalogNumberedNav from '@/components/media/CatalogNumberedNav.vue'
import CatalogEntryPicker from '@/components/media/CatalogEntryPicker.vue'
import CatalogCategoryEditor from '@/components/media/CatalogCategoryEditor.vue'
import CatalogValueInput from '@/components/media/CatalogValueInput.vue'
import { authFetch } from '@/composables/authFetch'
import { stringFormatter } from '@/composables/helper'
import { useAuth } from '@/stores/auth'
import {
    useCatalogPage,
    useMediaCatalog,
    type AttributeField,
    type AttributeType,
    type CatalogFile,
    type CatalogPage,
    type MediaSeries,
    type MediaSource,
    type MediaCategory,
} from '@/composables/useMediaCatalog'

const { t } = useI18n()
const { toMin } = stringFormatter()
const route = useRoute()
const router = useRouter()
const offset = useCatalogPage()
const auth = useAuth()
const { data: series } = useMediaCatalog<MediaSeries[]>(ref('catalog-series'), true)
const { data: categories, reload: reloadCategories } = useMediaCatalog<MediaCategory[]>(ref('catalog-categories'), true)
const { data: definitions } = useMediaCatalog<{ fields: AttributeField[]; types: AttributeType[] }>(
    ref('catalog-attributes'),
)
const filterKeys = [
    'series_id',
    'source_id',
    'category_id',
    'entry_id',
    'attribute_id',
    'attribute_value',
    'min_duration_ms',
    'max_duration_ms',
    'available',
    'validation_status',
    'duplicates',
] as const
const filterQuery = computed(() =>
    Object.fromEntries(
        filterKeys.flatMap((key) => {
            const value = route.query[key]
            return typeof value === 'string' && value !== '' ? [[key, value]] : []
        }),
    ),
)
const archived = computed(() => filterQuery.value.available === 'archived')
const filterDraft = ref({ ...filterQuery.value })
const filtersOpened = ref(false)
const { data: sources } = useMediaCatalog<MediaSource[]>(
    computed(() => (filtersOpened.value || filterQuery.value.source_id ? 'catalog-sources' : '')),
)
const minMinutes = ref<number | ''>('')
const maxMinutes = ref<number | ''>('')
const entryType = ref<number>()
const selectedEntry = ref<number[]>([])
watch(
    filterQuery,
    (query) => {
        filterDraft.value = { available: '', ...query }
        minMinutes.value = query.min_duration_ms ? Number(query.min_duration_ms) / 60000 : ''
        maxMinutes.value = query.max_duration_ms ? Number(query.max_duration_ms) / 60000 : ''
        selectedEntry.value = query.entry_id ? [Number(query.entry_id)] : []
    },
    { immediate: true },
)
function normalizedSearch(value: string) {
    const term = value.trim()
    return [...term].length >= 2 ? term : ''
}

const search = computed(() => normalizedSearch(typeof route.query.search === 'string' ? route.query.search : ''))
const draft = ref(search.value)
const searchInput = ref<HTMLInputElement>()

watch(search, (value) => {
    if (normalizedSearch(draft.value) !== value) draft.value = value
})

watch(draft, (value, _, onCleanup) => {
    if (!normalizedSearch(value)) {
        applySearch()
        return
    }

    const timer = setTimeout(applySearch, 250)
    onCleanup(() => clearTimeout(timer))
})

const resource = computed(() => {
    const params = new URLSearchParams({ ...filterQuery.value, offset: String(offset.value), search: search.value })
    if (archived.value) {
        params.delete('available')
        params.set('archived', 'true')
    }
    return 'catalog?' + params
})
const { channel, data, loading, error, reload } = useMediaCatalog<
    CatalogPage<CatalogFile> & { total: number; page_size: number }
>(resource)
const bulkMode = ref(false)
const chosen = ref<number[]>([])
const bulkFieldId = ref<number>()
const bulkValue = ref<unknown>(null)
const bulkBusy = ref(false)
const bulkError = ref('')
const { data: bulkField } = useMediaCatalog<AttributeField & { options: unknown }>(
    computed(() =>
        bulkMode.value && bulkFieldId.value ? 'catalog-attributes/fields/' + bulkFieldId.value + '?edit=true' : '',
    ),
)
watch([channel, resource], () => (chosen.value = []))
watch(bulkFieldId, () => (bulkValue.value = null))

async function saveBulk() {
    const id = channel.value
    if (
        id == null ||
        !bulkFieldId.value ||
        !chosen.value.length ||
        bulkBusy.value ||
        !window.confirm(t('mediaLibrary.confirmBulk', { count: chosen.value.length }))
    )
        return

    bulkBusy.value = true
    bulkError.value = ''
    try {
        await authFetch('/api/file/' + id + '/catalog/bulk-attribute', {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ files: chosen.value, attribute_id: bulkFieldId.value, value: bulkValue.value }),
        })
        if (channel.value !== id) return
        bulkMode.value = false
        chosen.value = []
        reload()
    } catch (reason) {
        if (channel.value === id) bulkError.value = String(reason)
    } finally {
        bulkBusy.value = false
    }
}

const pagination = ref<{ total: number; pageSize: number }>()
watch([channel, search], () => {
    pagination.value = undefined
})
watch(data, (page) => {
    if (!page) return
    pagination.value = { total: page.total, pageSize: page.page_size }

    const lastOffset = Math.max(0, Math.ceil(page.total / page.page_size) - 1) * page.page_size
    if (offset.value > lastOffset) {
        void router.replace({ query: { ...route.query, channel: channel.value, offset: lastOffset || undefined } })
    }
})

function applySearch(reset = false) {
    const term = normalizedSearch(draft.value)
    if (term === search.value && !(reset && offset.value > 0)) return

    void router.replace({
        name: 'media-catalog',
        query: { ...filterQuery.value, channel: channel.value, search: term || undefined },
    })
}

function applyFilters(reset = false) {
    const query: Record<string, string | number | undefined> = {
        ...filterDraft.value,
        channel: channel.value,
        search: search.value || undefined,
    }
    for (const key of filterKeys) {
        if (reset) delete query[key]
    }
    if (!reset) {
        query.entry_id = selectedEntry.value[0]?.toString() ?? ''
        query.min_duration_ms = minMinutes.value === '' ? '' : String(Math.round(Number(minMinutes.value) * 60000))
        query.max_duration_ms = maxMinutes.value === '' ? '' : String(Math.round(Number(maxMinutes.value) * 60000))
        if (!query.attribute_id) delete query.attribute_value
        if (query.available === 'archived') {
            for (const key of [
                'validation_status',
                'attribute_id',
                'attribute_value',
                'entry_id',
                'duplicates',
                'source_id',
            ])
                delete query[key]
        }
    }
    void router.replace({ name: 'media-catalog', query })
}

function clearSearch() {
    draft.value = ''
    applySearch(true)
    searchInput.value?.focus()
}

function refreshCategories() {
    reloadCategories()
    reload()
}
</script>

<template>
    <div class="mx-auto max-w-6xl">
        <h1 class="media-title mb-4 flex gap-2.5 items-center">
            {{ t('mediaLibrary.catalog') }}
            <span
                v-if="pagination"
                class="rounded-full bg-(--media-selection) text-(--media-blue) px-2.5 py-0.5 text-sm font-medium tabular-nums"
                >{{ pagination.total }}</span
            >
        </h1>
        <CatalogCategoryEditor
            v-if="channel != null && categories && ['global_admin', 'channel_admin'].includes(auth.role)"
            :key="channel"
            :channel="channel"
            :categories="categories"
            @refresh="refreshCategories"
        />
        <details
            class="media-panel mb-3 p-3"
            :open="Object.keys(filterQuery).length > 0"
            @toggle="filtersOpened ||= ($event.target as HTMLDetailsElement).open"
        >
            <summary class="cursor-pointer font-medium">{{ t('mediaLibrary.filters') }}</summary>
            <form class="mt-3 grid gap-2 sm:grid-cols-2 lg:grid-cols-3" @submit.prevent="applyFilters()">
                <label class="fieldset">
                    <span class="label">{{ t('mediaLibrary.series') }}</span>
                    <select v-model="filterDraft.series_id" class="select select-sm w-full">
                        <option value="">{{ t('mediaLibrary.all') }}</option>
                        <option v-for="item in series" :key="item.id" :value="String(item.id)">{{ item.name }}</option>
                    </select>
                </label>
                <label v-if="filterDraft.available !== 'archived'" class="fieldset">
                    <span class="label">{{ t('mediaLibrary.sources') }}</span>
                    <select v-model="filterDraft.source_id" class="select select-sm w-full">
                        <option value="">{{ t('mediaLibrary.all') }}</option>
                        <option v-for="item in sources" :key="item.id" :value="String(item.id)">{{ item.name }}</option>
                    </select>
                </label>
                <label class="fieldset">
                    <span class="label">{{ t('mediaLibrary.category') }}</span>
                    <select v-model="filterDraft.category_id" class="select select-sm w-full">
                        <option value="">{{ t('mediaLibrary.all') }}</option>
                        <option v-for="item in categories" :key="item.id" :value="String(item.id)">
                            {{ item.name }}
                        </option>
                    </select>
                </label>
                <label v-if="filterDraft.available !== 'archived'" class="fieldset">
                    <span class="label">{{ t('mediaLibrary.validationIssues') }}</span>
                    <select v-model="filterDraft.validation_status" class="select select-sm w-full">
                        <option value="">{{ t('mediaLibrary.all') }}</option>
                        <option value="valid">{{ t('mediaLibrary.valid') }}</option>
                        <option value="issues">{{ t('mediaLibrary.validationIssues') }}</option>
                        <option value="unknown">{{ t('mediaLibrary.unknown') }}</option>
                    </select>
                </label>
                <label class="fieldset">
                    <span class="label">{{ t('mediaLibrary.available') }}</span>
                    <select v-model="filterDraft.available" class="select select-sm w-full">
                        <option value="">{{ t('mediaLibrary.available') }}</option>
                        <option value="false">{{ t('mediaLibrary.missing') }}</option>
                        <option value="archived">{{ t('mediaLibrary.archived') }}</option>
                    </select>
                </label>
                <label class="fieldset">
                    <span class="label">{{ t('mediaLibrary.minMinutes') }}</span>
                    <input v-model.number="minMinutes" class="input input-sm w-full" type="number" step="any" min="0" />
                </label>
                <label class="fieldset">
                    <span class="label">{{ t('mediaLibrary.maxMinutes') }}</span>
                    <input v-model.number="maxMinutes" class="input input-sm w-full" type="number" step="any" min="0" />
                </label>
                <label v-if="filterDraft.available !== 'archived'" class="fieldset">
                    <span class="label">{{ t('mediaLibrary.fields') }}</span>
                    <select v-model="filterDraft.attribute_id" class="select select-sm w-full">
                        <option value="">{{ t('mediaLibrary.all') }}</option>
                        <option
                            v-for="field in definitions?.fields.filter((field) => field.input_type !== 'password')"
                            :key="field.id"
                            :value="String(field.id)"
                        >
                            {{ field.name }}
                        </option>
                    </select>
                    <input
                        v-if="filterDraft.attribute_id"
                        v-model="filterDraft.attribute_value"
                        class="input input-sm w-full"
                        :aria-label="t('mediaLibrary.search')"
                    />
                </label>
                <div v-if="filterDraft.available !== 'archived'" class="grid gap-2">
                    <select v-model="entryType" class="select select-sm w-full" :aria-label="t('mediaLibrary.types')">
                        <option :value="undefined">{{ t('mediaLibrary.types') }}</option>
                        <option v-for="kind in definitions?.types" :key="kind.id" :value="kind.id">
                            {{ kind.name }}
                        </option>
                    </select>
                    <CatalogEntryPicker v-model="selectedEntry" :kind="entryType" />
                </div>
                <div class="flex items-end gap-2">
                    <label v-if="filterDraft.available !== 'archived'" class="flex items-center gap-2 text-sm">
                        <input
                            v-model="filterDraft.duplicates"
                            class="checkbox checkbox-sm"
                            type="checkbox"
                            true-value="true"
                            false-value=""
                        />
                        {{ t('mediaLibrary.duplicates') }}
                    </label>
                    <button class="btn btn-sm btn-primary" type="submit">{{ t('mediaLibrary.filters') }}</button>
                    <button class="btn btn-sm btn-ghost" type="button" @click="applyFilters(true)">
                        {{ t('mediaLibrary.clearSearch') }}
                    </button>
                </div>
            </form>
        </details>
        <div
            class="sticky top-0 z-10 mb-3 flex flex-wrap items-center justify-between gap-2 bg-base-100/95 py-2 backdrop-blur-md"
        >
            <form class="min-w-40 flex-1 max-w-md" role="search" @submit.prevent="applySearch()">
                <div class="input input-sm w-full bg-(--media-surface)">
                    <i class="bi-search text-base-content/60" aria-hidden="true" />
                    <input
                        ref="searchInput"
                        v-model="draft"
                        class="grow min-w-0"
                        type="text"
                        enterkeyhint="search"
                        maxlength="256"
                        :aria-label="t('mediaLibrary.search')"
                        :placeholder="t('mediaLibrary.search')"
                    />
                    <button
                        v-if="draft"
                        class="btn btn-ghost btn-xs btn-square"
                        type="button"
                        :title="t('mediaLibrary.clearSearch')"
                        :aria-label="t('mediaLibrary.clearSearch')"
                        @click="clearSearch"
                    >
                        <i class="bi-x-lg" aria-hidden="true" />
                    </button>
                </div>
            </form>
            <CatalogNumberedNav
                v-if="pagination"
                :offset="offset"
                :total="pagination.total"
                :page-size="pagination.pageSize"
                class="ms-auto"
            />
        </div>

        <section v-if="!archived && ['global_admin', 'channel_admin'].includes(auth.role)" class="mb-3">
            <button type="button" class="btn btn-sm btn-ghost" :aria-expanded="bulkMode" @click="bulkMode = !bulkMode">
                {{ t('mediaLibrary.bulkEdit') }}
            </button>
            <form v-if="bulkMode" class="media-panel mt-2 p-3" @submit.prevent="saveBulk">
                <fieldset class="flex flex-wrap items-end gap-2" :disabled="bulkBusy">
                    <select v-model="bulkFieldId" class="select select-sm" :aria-label="t('mediaLibrary.fields')">
                        <option :value="undefined">{{ t('mediaLibrary.fields') }}</option>
                        <option v-for="field in definitions?.fields" :key="field.id" :value="field.id">
                            {{ field.name }}
                        </option>
                    </select>
                    <CatalogValueInput
                        v-if="bulkField"
                        :key="bulkField.id"
                        v-model="bulkValue"
                        :kind="bulkField.input_type"
                        :label="bulkField.name"
                        :options="bulkField.options"
                    />
                    <button class="btn btn-sm btn-primary" type="submit" :disabled="!bulkField || !chosen.length">
                        {{ t('config.save') }} ({{ chosen.length }})
                    </button>
                </fieldset>
                <p v-if="bulkError" class="text-error" role="alert">{{ bulkError }}</p>
            </form>
        </section>

        <p v-if="error" class="alert alert-error">{{ error }}</p>
        <span
            v-else-if="loading"
            class="loading loading-spinner"
            role="status"
            :aria-label="t('mediaLibrary.loading')"
        />
        <template v-else-if="data">
            <ul v-if="data.items.length" class="grid gap-2.5 xl:grid-cols-2">
                <li v-for="file in data.items" :key="file.id" class="flex items-center gap-2">
                    <input
                        v-if="!archived && bulkMode"
                        v-model="chosen"
                        :value="file.id"
                        :aria-label="file.name"
                        type="checkbox"
                        class="checkbox checkbox-sm"
                    />
                    <article v-if="archived" class="media-panel flex min-w-0 flex-1 items-center gap-3 p-3">
                        <i class="bi-archive text-xl text-base-content/60" aria-hidden="true" />
                        <div class="min-w-0 flex-1">
                            <p class="truncate font-medium">{{ file.name }}</p>
                            <p class="truncate text-sm text-base-content/70">
                                {{ file.folder === '.' ? file.filename : file.folder + '/' + file.filename }}
                            </p>
                        </div>
                        <span class="text-sm tabular-nums">{{
                            file.duration_ms == null ? '—' : toMin(file.duration_ms / 1000)
                        }}</span>
                        <span class="badge badge-sm">{{ t('mediaLibrary.archived') }}</span>
                    </article>
                    <RouterLink
                        v-else
                        class="media-panel group grid h-full min-w-0 flex-1 grid-cols-[5.5rem_minmax(0,1fr)_auto] items-center gap-3 p-2 pe-3 transition-colors hover:border-(--media-blue)! focus-visible:outline-2 focus-visible:outline-(--media-blue) sm:grid-cols-[7rem_minmax(0,1fr)_auto]"
                        :to="{ name: 'media-file', params: { file: file.id }, query: { ...route.query, channel } }"
                    >
                        <div class="relative overflow-hidden rounded-lg">
                            <CatalogThumbnail :channel="channel" :path="file.thumbnail" />
                            <span
                                v-if="file.validation_issues?.length"
                                class="absolute bottom-1 start-1 rounded bg-base-100 px-1 text-error"
                                :aria-label="t('mediaLibrary.validationIssues')"
                                :title="file.validation_issues.join('\n')"
                                role="img"
                                ><i class="bi-exclamation-triangle-fill" aria-hidden="true"
                            /></span>
                        </div>
                        <span class="line-clamp-2 min-w-0 break-words font-medium group-hover:text-(--media-blue)">{{
                            file.name
                        }}</span>
                        <span
                            class="flex items-center gap-2 whitespace-nowrap text-sm tabular-nums text-base-content/75"
                        >
                            {{ file.duration_ms == null ? '—' : toMin(file.duration_ms / 1000) }}
                            <span v-if="file.missing_since" class="badge badge-sm badge-warning">{{
                                t('mediaLibrary.missing')
                            }}</span>
                            <i class="bi-chevron-right hidden sm:inline text-xs opacity-70" aria-hidden="true" />
                        </span>
                    </RouterLink>
                </li>
            </ul>
            <p v-else class="media-panel py-16 text-center text-base-content/75">
                <i class="bi-collection-play block mb-3 text-3xl" aria-hidden="true" />{{
                    t(search || Object.keys(filterQuery).length ? 'mediaLibrary.noMatches' : 'mediaLibrary.noFiles')
                }}
            </p>
        </template>
    </div>
</template>
