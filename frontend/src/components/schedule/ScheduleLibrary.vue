<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { useDebounce, useInfiniteScroll } from '@vueuse/core'
import { useI18n } from 'vue-i18n'

import CatalogThumbnail from '@/components/media/CatalogThumbnail.vue'
import { stringFormatter } from '@/composables/helper'
import { authFetch } from '@/composables/authFetch'
import { emptySelection, selectRow } from '@/composables/playlistSelection'
import { catalogDragType } from '@/composables/scheduleCatalog'
import { useMediaCatalog, type CatalogFile, type CatalogPage, type MediaCategory } from '@/composables/useMediaCatalog'

const props = defineProps<{ editable: boolean; replacement?: string }>()
const emit = defineEmits<{ replace: [file: CatalogFile]; cancelReplace: [] }>()
const { t } = useI18n()
const { secToHMS } = stringFormatter()
const search = ref('')
const term = useDebounce(search, 250)
const category = ref('')
const viewport = ref<HTMLElement>()
const files = ref<CatalogFile[]>([])
const nextOffset = ref<number | null>(null)
const loading = ref(false)
const error = ref('')
const selection = ref(emptySelection())
const { channel, data: categories } = useMediaCatalog<MediaCategory[]>(ref('catalog-categories'))
const keyword = computed(() => ([...term.value.trim()].length >= 2 ? term.value.trim() : ''))
let request = new AbortController()

async function loadMore() {
    const id = channel.value
    const offset = nextOffset.value
    if (!id || offset == null || loading.value || error.value) return
    const { signal } = request
    loading.value = true
    try {
        const query = new URLSearchParams({
            search: keyword.value,
            available: 'true',
            offset: String(offset),
            ...(category.value && { category_id: category.value }),
        })
        const page = await authFetch<CatalogPage<CatalogFile>>(`/api/file/${id}/catalog?${query}`, { signal })
        if (signal.aborted) return
        const seen = new Set(files.value.map((file) => file.id))
        files.value.push(...page.items.filter((file) => !seen.has(file.id)))
        nextOffset.value = page.next_offset != null && page.next_offset > offset ? page.next_offset : null
    } catch (reason) {
        if (!signal.aborted) error.value = String(reason)
    } finally {
        if (!signal.aborted) loading.value = false
    }
}

watch(
    channel,
    () => {
        category.value = ''
    },
    { flush: 'sync' },
)
watch(
    [keyword, category, channel],
    () => {
        request.abort()
        request = new AbortController()
        files.value = []
        nextOffset.value = 0
        loading.value = false
        error.value = ''
        selection.value = emptySelection()
        if (viewport.value) viewport.value.scrollTop = 0
        void loadMore()
    },
    { immediate: true },
)
onBeforeUnmount(() => request.abort())
useInfiniteScroll(viewport, loadMore, {
    distance: 160,
    canLoadMore: () => channel.value != null && nextOffset.value != null && !loading.value && !error.value,
})

function playable(file: CatalogFile) {
    return props.editable && file.missing_since == null && (file.duration_ms ?? 0) > 0
}

const categoryLookup = computed(() => new Map(categories.value?.map((entry) => [entry.id, entry])))

function select(file: CatalogFile, event: MouseEvent | KeyboardEvent) {
    if (props.replacement || !playable(file)) return
    selection.value = selectRow(
        selection.value,
        files.value.filter(playable).map((item) => String(item.id)),
        String(file.id),
        event.shiftKey,
        event.ctrlKey || event.metaKey,
    )
}

function drag(event: DragEvent, file: CatalogFile) {
    if (props.replacement || !playable(file) || !event.dataTransfer) return
    const selected = selection.value.keys
    const items = selected.has(String(file.id))
        ? files.value.filter((item) => playable(item) && selected.has(String(item.id)))
        : [file]
    event.dataTransfer.effectAllowed = 'copy'
    event.dataTransfer.setData(catalogDragType, JSON.stringify({ channel: channel.value, files: items }))
}
function retry() {
    error.value = ''
    void loadMore()
}
</script>

<template>
    <aside class="media-panel flex min-h-0 min-w-0 flex-col overflow-hidden">
        <div class="space-y-2 border-b border-(--media-line) p-2 lg:p-3">
            <h2 class="font-semibold max-lg:sr-only">{{ t('mediaLibrary.catalog') }}</h2>
            <div class="grid gap-2">
                <input
                    v-model="search"
                    type="search"
                    maxlength="256"
                    class="input input-sm w-full"
                    :placeholder="t('schedule.search')"
                    :aria-label="t('schedule.search')"
                />
                <select v-model="category" class="select select-sm w-full" :aria-label="t('mediaLibrary.category')">
                    <option value="">{{ t('mediaLibrary.categories') }}</option>
                    <option v-for="item in categories" :key="item.id" :value="String(item.id)">{{ item.name }}</option>
                </select>
            </div>
            <div v-if="replacement" class="flex items-center justify-between gap-2 text-sm" role="status">
                <span class="min-w-0 truncate" :title="replacement">{{
                    t('schedule.replacingSource', { name: replacement })
                }}</span>
                <button type="button" class="btn btn-sm" @click="emit('cancelReplace')">
                    {{ t('cancel') }}
                </button>
            </div>
        </div>
        <div ref="viewport" class="min-h-0 flex-1 overflow-y-auto p-2" :aria-busy="loading">
            <p v-if="error" class="p-2 text-error" role="alert">{{ error }}</p>
            <p v-if="!error && !loading && !files.length" class="p-2 text-sm text-base-content/70">
                {{ t('schedule.noMedia') }}
            </p>
            <ul v-if="files.length" class="space-y-1">
                <li
                    v-for="file in files"
                    :key="file.id"
                    class="flex items-center gap-2 rounded-lg border border-(--media-line) bg-base-100/70 p-2 hover:bg-base-100"
                    :draggable="!replacement && playable(file)"
                    :class="{
                        'cursor-grab select-none active:cursor-grabbing': !replacement && playable(file),
                        'bg-(--media-selection)! border-(--media-blue)!':
                            !replacement && selection.keys.has(String(file.id)),
                    }"
                    :tabindex="!replacement && playable(file) ? 0 : undefined"
                    @click="select(file, $event)"
                    @keydown.space.prevent="select(file, $event)"
                    @dragstart="drag($event, file)"
                >
                    <i
                        v-if="!replacement && playable(file)"
                        class="bi-grip-vertical text-base-content/50"
                        aria-hidden="true"
                    />
                    <div class="w-16 shrink-0 overflow-hidden rounded-md">
                        <CatalogThumbnail :channel="channel" :path="file.thumbnail" />
                    </div>
                    <div class="min-w-0 flex-1">
                        <span class="block truncate text-sm font-medium" :title="file.name">{{ file.name }}</span>
                        <span class="flex flex-wrap items-center gap-2 text-xs text-base-content/70">
                            {{ secToHMS(file.duration_ms == null ? null : file.duration_ms / 1000) }}
                            <span
                                v-if="file.category_id != null && categoryLookup.has(file.category_id)"
                                class="inline-flex items-center gap-1"
                            >
                                <span
                                    class="size-2 rounded-full border border-base-content/30"
                                    :style="{ backgroundColor: categoryLookup.get(file.category_id)?.ui_color }"
                                />
                                {{ categoryLookup.get(file.category_id)?.name }}
                            </span>
                            <i
                                v-if="file.validation_status === 'issues'"
                                class="bi-exclamation-triangle"
                                :title="t('mediaLibrary.validationIssues')"
                            />
                        </span>
                    </div>
                    <button
                        class="btn btn-sm btn-ghost btn-square"
                        type="button"
                        :disabled="!playable(file)"
                        v-if="replacement"
                        :title="t('schedule.replaceSource')"
                        :aria-label="t('schedule.replaceSource')"
                        @click="emit('replace', file)"
                    >
                        <i class="bi-arrow-left-right" />
                    </button>
                </li>
            </ul>
            <p v-if="loading" class="p-2 text-center" role="status" :aria-label="t('mediaLibrary.loading')">
                <span class="loading loading-spinner loading-sm" />
            </p>
            <button v-if="error" type="button" class="btn btn-sm btn-ghost" @click="retry">
                {{ t('player.reset') }}
            </button>
        </div>
    </aside>
</template>
