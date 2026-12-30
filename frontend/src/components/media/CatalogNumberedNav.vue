<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { RouterLink, useRoute } from 'vue-router'

import { useMediaChannel } from '@/composables/useMediaCatalog'

const props = defineProps<{ offset: number; total: number; pageSize: number }>()
const { t } = useI18n()
const route = useRoute()
const channel = useMediaChannel()
const last = computed(() => Math.max(1, Math.ceil(props.total / props.pageSize)))
const current = computed(() => Math.min(last.value, Math.floor(props.offset / props.pageSize) + 1))
const pages = computed(() => {
    const start = Math.max(1, Math.min(last.value - 2, current.value - 1))
    const end = Math.min(last.value, start + 2)
    const result: (number | 'before' | 'after')[] = []
    if (start > 1) result.push(1)
    if (start > 2) result.push('before')
    for (let page = start; page <= end; page++) result.push(page)
    if (end < last.value - 1) result.push('after')
    if (end < last.value) result.push(last.value)

    return result
})

function toPage(page: number) {
    return { query: { ...route.query, channel: channel.value, offset: (page - 1) * props.pageSize || undefined } }
}
</script>

<template>
    <nav v-if="last > 1" class="join max-w-full overflow-x-auto" :aria-label="t('mediaLibrary.pages')">
        <RouterLink
            v-if="current > 1"
            class="btn btn-sm join-item"
            aria-current="false"
            :to="toPage(current - 1)"
            :title="t('mediaLibrary.previous')"
            :aria-label="t('mediaLibrary.previous')"
        >
            <i class="bi-chevron-left" aria-hidden="true" />
        </RouterLink>
        <button v-else type="button" class="btn btn-sm join-item" disabled :aria-label="t('mediaLibrary.previous')">
            <i class="bi-chevron-left" aria-hidden="true" />
        </button>
        <template v-for="page in pages" :key="page">
            <RouterLink
                v-if="typeof page === 'number'"
                class="btn btn-sm min-w-8 join-item px-1.5 tabular-nums"
                :class="{ 'btn-primary': page === current }"
                :to="toPage(page)"
                :aria-current="page === current ? 'page' : undefined"
                >{{ page }}</RouterLink
            >
            <span v-else class="btn btn-sm btn-disabled join-item px-1.5" aria-hidden="true">…</span>
        </template>
        <RouterLink
            v-if="current < last"
            class="btn btn-sm join-item"
            aria-current="false"
            :to="toPage(current + 1)"
            :title="t('mediaLibrary.next')"
            :aria-label="t('mediaLibrary.next')"
        >
            <i class="bi-chevron-right" aria-hidden="true" />
        </RouterLink>
        <button v-else type="button" class="btn btn-sm join-item" disabled :aria-label="t('mediaLibrary.next')">
            <i class="bi-chevron-right" aria-hidden="true" />
        </button>
    </nav>
</template>
