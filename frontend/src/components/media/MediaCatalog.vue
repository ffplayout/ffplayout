<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { RouterLink, useRoute, useRouter } from 'vue-router'

import CatalogPageNav from '@/components/media/CatalogPageNav.vue'
import { stringFormatter } from '@/composables/helper'
import { useCatalogPage, useMediaCatalog, type CatalogFile, type CatalogPage } from '@/composables/useMediaCatalog'

const { t } = useI18n()
const { toMin } = stringFormatter()
const route = useRoute()
const router = useRouter()
const offset = useCatalogPage()
const search = computed(() => (typeof route.query.search === 'string' ? route.query.search : ''))
const draft = ref(search.value)

watch(search, (value) => {
    draft.value = value
})

const resource = computed(
    () => 'catalog?' + new URLSearchParams({ offset: String(offset.value), search: search.value }),
)
const { channel, data, loading, error } = useMediaCatalog<CatalogPage<CatalogFile>>(resource)

function applySearch() {
    void router.push({
        name: 'media-catalog',
        query: { channel: channel.value, search: draft.value.trim() || undefined },
    })
}
</script>

<template>
    <div class="mx-auto max-w-6xl pb-6">
        <h1 class="text-2xl mb-4">{{ t('mediaLibrary.catalog') }}</h1>
        <form class="join mb-4 w-full max-w-md" @submit.prevent="applySearch">
            <input
                v-model="draft"
                class="input input-sm join-item w-full"
                type="search"
                maxlength="256"
                :aria-label="t('mediaLibrary.search')"
                :placeholder="t('mediaLibrary.search')"
                @search="applySearch"
            />
            <button
                class="btn btn-sm join-item"
                type="submit"
                :title="t('mediaLibrary.search')"
                :aria-label="t('mediaLibrary.search')"
            >
                <i class="bi-search" />
            </button>
        </form>

        <p v-if="error" class="alert alert-error">{{ error }}</p>
        <span
            v-else-if="loading"
            class="loading loading-spinner"
            role="status"
            :aria-label="t('mediaLibrary.loading')"
        />
        <template v-else-if="data">
            <div v-if="data.items.length" class="overflow-x-auto">
                <table class="table table-sm">
                    <thead>
                        <tr>
                            <th>{{ t('mediaLibrary.name') }}</th>
                            <th>{{ t('mediaLibrary.file') }}</th>
                            <th>{{ t('mediaInfo.duration') }}</th>
                        </tr>
                    </thead>
                    <tbody>
                        <tr v-for="file in data.items" :key="file.id">
                            <td>
                                <RouterLink
                                    class="link link-hover font-medium"
                                    :to="{
                                        name: 'media-file',
                                        params: { file: file.id },
                                        query: { ...route.query, channel },
                                    }"
                                >
                                    {{ file.name }}
                                </RouterLink>
                            </td>
                            <td class="break-all">
                                {{ file.folder === '.' ? file.filename : `${file.folder}/${file.filename}` }}
                            </td>
                            <td class="whitespace-nowrap">
                                {{ file.duration_ms == null ? '—' : toMin(file.duration_ms / 1000) }}
                            </td>
                        </tr>
                    </tbody>
                </table>
            </div>
            <p v-else>{{ t(search ? 'mediaLibrary.noMatches' : 'mediaLibrary.noFiles') }}</p>
            <CatalogPageNav :previous-offset="data.previous_offset" :next-offset="data.next_offset" />
        </template>
    </div>
</template>
