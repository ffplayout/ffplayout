<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { RouterLink } from 'vue-router'

import CatalogSeriesEditor from '@/components/media/CatalogSeriesEditor.vue'
import { authFetch } from '@/composables/authFetch'
import {
    useMediaCatalog,
    useMediaDraftGuard,
    type AttributeField,
    type MediaSeries,
    type MediaSource,
} from '@/composables/useMediaCatalog'
import { useAuth } from '@/stores/auth'

const props = defineProps<{ kind: 'series' | 'sources' }>()
const { t } = useI18n()
const auth = useAuth()
const seriesMode = computed(() => props.kind === 'series')
const canEdit = computed(() => ['global_admin', 'channel_admin'].includes(auth.role))
const { channel, data, loading, error, reload } = useMediaCatalog<(MediaSeries | MediaSource)[]>(
    computed(() => 'catalog-' + props.kind),
    true,
)
const { data: attributes } = useMediaCatalog<{ fields: AttributeField[] }>(
    computed(() => (seriesMode.value && canEdit.value ? 'catalog-attributes' : '')),
)
const series = computed(() => (seriesMode.value ? (data.value as MediaSeries[] | undefined) : undefined))
const editor = ref<InstanceType<typeof CatalogSeriesEditor>>()
const search = ref('')
const selected = ref<MediaSource>()
const name = ref('')
const busy = ref(false)
const saveError = ref('')
const limit = ref(50)
const dirty = computed(() => !!selected.value && name.value !== selected.value.name)
useMediaDraftGuard(dirty)
const filtered = computed(() => {
    const query = search.value.trim().toLocaleLowerCase()
    if (!query) return data.value ?? []
    return (data.value ?? []).filter((item) =>
        [item.name, 'path' in item ? item.path : item.description].some((text) =>
            text.toLocaleLowerCase().includes(query),
        ),
    )
})
watch(search, () => (limit.value = 50))
watch([channel, () => props.kind], () => {
    selected.value = undefined
    saveError.value = ''
    search.value = ''
    limit.value = 50
})

function edit(item: MediaSeries | MediaSource) {
    if ('path' in item) {
        if (busy.value || selected.value?.id === item.id) return
        if (dirty.value && !window.confirm(t('mediaLibrary.discardChanges'))) return
        selected.value = item
        name.value = item.name
        saveError.value = ''
    } else {
        editor.value?.choose(item.id)
    }
}

async function save() {
    const item = selected.value
    const id = channel.value
    if (!item || id == null || busy.value || !name.value.trim()) return

    busy.value = true
    saveError.value = ''
    try {
        await authFetch(`/api/file/${id}/catalog-sources/${item.id}`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ name: name.value.trim() }),
        })
        if (channel.value === id && selected.value === item) {
            selected.value = undefined
            reload()
        }
    } catch (reason) {
        if (channel.value === id && selected.value === item) saveError.value = String(reason)
    } finally {
        busy.value = false
    }
}
</script>

<template>
    <div class="mx-auto max-w-5xl">
        <h1 class="media-title mb-4">{{ t(seriesMode ? 'mediaLibrary.series' : 'mediaLibrary.sources') }}</h1>
        <CatalogSeriesEditor
            v-if="channel != null && series && canEdit"
            :key="channel"
            ref="editor"
            :channel="channel"
            :series="series"
            :fields="attributes?.fields"
            @refresh="reload"
        />
        <input
            v-model="search"
            type="search"
            class="input input-sm mb-4 w-full sm:max-w-sm"
            :aria-label="t('mediaLibrary.search')"
            :placeholder="t('mediaLibrary.search')"
        />
        <p v-if="error" role="alert" class="text-error">{{ error }}</p>
        <p v-else-if="loading" role="status">{{ t('mediaLibrary.loading') }}</p>
        <p v-else-if="!filtered.length" class="text-base-content/70">{{ t('mediaLibrary.noEntries') }}</p>
        <ul class="grid gap-2">
            <li v-for="item in filtered.slice(0, limit)" :key="item.id" class="media-panel p-3">
                <div class="flex items-center justify-between gap-3">
                    <div class="min-w-0">
                        <RouterLink
                            class="media-back break-all"
                            :to="{
                                name: 'media-catalog',
                                query: {
                                    channel,
                                    ...('path' in item ? { source_id: item.id } : { series_id: item.id }),
                                },
                            }"
                            >{{ item.name }}</RouterLink
                        >
                        <p v-if="'path' in item" class="break-all text-sm text-base-content/70">
                            {{ item.path }} · {{ item.file_count }}
                        </p>
                        <p v-else-if="item.description" class="line-clamp-2 text-sm text-base-content/70">
                            {{ item.description }}
                        </p>
                    </div>
                    <button
                        v-if="canEdit"
                        type="button"
                        class="btn btn-ghost btn-sm btn-square"
                        :disabled="busy || editor?.busy || loading"
                        :aria-label="t('player.edit')"
                        :title="t('player.edit')"
                        @click="edit(item)"
                    >
                        <i class="bi-pencil-square" aria-hidden="true" />
                    </button>
                </div>
                <form
                    v-if="canEdit && selected?.id === item.id"
                    class="mt-3 flex flex-wrap items-end gap-2"
                    @submit.prevent="save"
                >
                    <label class="fieldset flex-1">
                        <span>{{ t('mediaLibrary.name') }}</span>
                        <input v-model="name" class="input input-sm w-full" required maxlength="512" :disabled="busy" />
                    </label>
                    <button class="btn btn-primary btn-sm" :disabled="busy || !name.trim()">
                        {{ t('config.save') }}
                    </button>
                    <button type="button" class="btn btn-ghost btn-sm" :disabled="busy" @click="selected = undefined">
                        {{ t('cancel') }}
                    </button>
                    <p v-if="saveError" class="w-full text-error" role="alert">{{ saveError }}</p>
                </form>
            </li>
        </ul>
        <button v-if="limit < filtered.length" class="btn btn-sm mt-4" @click="limit += 50">
            {{ t('mediaLibrary.showMore') }}
        </button>
    </div>
</template>
