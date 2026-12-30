<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { useHead } from '@unhead/vue'
import { RouterView, useRoute } from 'vue-router'
import WorkspaceTabs from '@/components/utils/WorkspaceTabs.vue'

const { t } = useI18n()
const route = useRoute()
const tabs = [
    { name: 'graphics-live', icon: 'bi-layers' },
    { name: 'graphics-text', icon: 'bi-type' },
    { name: 'graphics-logo', icon: 'bi-image' },
    { name: 'graphics-settings', icon: 'bi-sliders' },
].map((tab) => ({ ...tab, label: `graphicsPage.tabs.${tab.name}` }))
const activeTab = computed(() => tabs.find((tab) => tab.name === route.name) ?? tabs[0])
const title = computed(() => t(activeTab.value.label))
useHead({
    title: computed(() =>
        activeTab.value.name === 'graphics-live' ? title.value : `${t('graphicsPage.title')} · ${title.value}`,
    ),
})
</script>
<template>
    <div class="media-ui workspace-controls flex h-[calc(100dvh-52px)] flex-col md:flex-row">
        <WorkspaceTabs :label="t('graphicsPage.title')" :tabs="tabs" :active="activeTab.name" :query="route.query" />
        <section
            class="min-h-0 min-w-0 flex-1 overflow-y-auto border-base-content/10 bg-base-100 px-3 py-4 sm:px-6 md:border-s md:py-6 lg:px-8"
        >
            <div class="max-w-5xl">
                <h1 class="media-title mb-4">{{ title }}</h1>
                <RouterView />
            </div>
        </section>
    </div>
</template>
