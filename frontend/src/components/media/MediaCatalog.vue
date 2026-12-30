<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { RouterLink, useRoute, useRouter } from 'vue-router'

import CatalogThumbnail from '@/components/media/CatalogThumbnail.vue'
import CatalogNumberedNav from '@/components/media/CatalogNumberedNav.vue'
import { stringFormatter } from '@/composables/helper'
import { useCatalogPage, useMediaCatalog, type CatalogFile, type CatalogPage } from '@/composables/useMediaCatalog'

const { t } = useI18n()
const { toMin } = stringFormatter()
const route = useRoute()
const router = useRouter()
const offset = useCatalogPage()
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

const resource = computed(
    () => 'catalog?' + new URLSearchParams({ offset: String(offset.value), search: search.value }),
)
const { channel, data, loading, error } = useMediaCatalog<
    CatalogPage<CatalogFile> & { total: number; page_size: number }
>(resource)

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
        query: { channel: channel.value, search: term || undefined },
    })
}

function clearSearch() {
    draft.value = ''
    applySearch(true)
    searchInput.value?.focus()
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

        <p v-if="error" class="alert alert-error">{{ error }}</p>
        <span
            v-else-if="loading"
            class="loading loading-spinner"
            role="status"
            :aria-label="t('mediaLibrary.loading')"
        />
        <template v-else-if="data">
            <ul v-if="data.items.length" class="grid gap-2.5 xl:grid-cols-2">
                <li v-for="file in data.items" :key="file.id">
                    <RouterLink
                        class="media-panel group grid h-full grid-cols-[5.5rem_minmax(0,1fr)_auto] items-center gap-3 p-2 pe-3 transition-colors hover:border-(--media-blue)! focus-visible:outline-2 focus-visible:outline-(--media-blue) sm:grid-cols-[7rem_minmax(0,1fr)_auto]"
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
                            <i class="bi-chevron-right hidden sm:inline text-xs opacity-70" aria-hidden="true" />
                        </span>
                    </RouterLink>
                </li>
            </ul>
            <p v-else class="media-panel py-16 text-center text-base-content/75">
                <i class="bi-collection-play block mb-3 text-3xl" aria-hidden="true" />{{
                    t(search ? 'mediaLibrary.noMatches' : 'mediaLibrary.noFiles')
                }}
            </p>
        </template>
    </div>
</template>
