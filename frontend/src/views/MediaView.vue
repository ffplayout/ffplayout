<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { useHead } from '@unhead/vue'
import { RouterView, useRoute } from 'vue-router'

import WorkspaceTabs from '@/components/utils/WorkspaceTabs.vue'
import { useMediaChannel } from '@/composables/useMediaCatalog'

const { t } = useI18n()
const route = useRoute()
const channel = useMediaChannel()
const tabs = [
    { name: 'media', icon: 'bi-folder2-open', label: 'mediaLibrary.browser', detail: 'media-filename-rules' },
    { name: 'media-catalog', icon: 'bi-collection-play', label: 'mediaLibrary.catalog', detail: 'media-file' },
    { name: 'media-series', icon: 'bi-collection', label: 'mediaLibrary.series' },
    { name: 'media-sources', icon: 'bi-folder', label: 'mediaLibrary.sources' },
    { name: 'media-attributes', icon: 'bi-tags', label: 'mediaLibrary.attributes', detail: 'media-attribute' },
] as const
const activeTab = computed(
    () => tabs.find((tab) => tab.name === route.name || ('detail' in tab && tab.detail === route.name))?.name,
)

useHead({ title: computed(() => t('button.media')) })
</script>

<template>
    <div class="media-ui workspace-controls media-workspace flex h-[calc(100dvh-52px)] flex-col md:flex-row">
        <WorkspaceTabs :label="t('button.media')" :tabs="tabs" :active="activeTab" :query="{ channel }" />
        <section
            class="min-h-0 min-w-0 flex-1 overflow-y-auto border-base-content/10 bg-base-100 px-3 sm:px-6 md:border-s lg:px-8"
        >
            <div class="py-4 md:py-6" :class="{ 'h-full': route.name === 'media' }">
                <RouterView />
            </div>
        </section>
    </div>
</template>

<style>
.media-workspace {
    & .media-back {
        display: inline-flex;
        align-items: center;
        gap: 0.375rem;
        color: var(--media-blue);
        font-weight: 500;
        &:hover {
            text-decoration: underline;
        }
    }
}
</style>
