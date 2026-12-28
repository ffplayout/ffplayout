<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRoute, RouterLink } from 'vue-router'

import { useMediaChannel } from '@/composables/useMediaCatalog'

const props = defineProps<{ previousOffset: number | null; nextOffset: number | null }>()
const { t } = useI18n()
const route = useRoute()
const channel = useMediaChannel()
const links = computed(() => [
    { label: 'mediaLibrary.previous', offset: props.previousOffset },
    { label: 'mediaLibrary.next', offset: props.nextOffset },
])
</script>

<template>
    <nav v-if="previousOffset != null || nextOffset != null" class="join mt-3" :aria-label="t('mediaLibrary.pages')">
        <template v-for="link in links" :key="link.label">
            <RouterLink
                v-if="link.offset != null"
                class="btn btn-sm join-item"
                :to="{ query: { ...route.query, channel, offset: link.offset || undefined } }"
            >
                {{ t(link.label) }}
            </RouterLink>
            <button v-else type="button" class="btn btn-sm join-item" disabled>{{ t(link.label) }}</button>
        </template>
    </nav>
</template>
