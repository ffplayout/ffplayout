<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { useHead } from '@unhead/vue'
import { RouterLink, RouterView, useRoute } from 'vue-router'

import { useMediaChannel } from '@/composables/useMediaCatalog'

const { t } = useI18n()
const route = useRoute()
const channel = useMediaChannel()
const tabs = [
    { name: 'media', label: 'mediaLibrary.browser', detail: null },
    { name: 'media-catalog', label: 'mediaLibrary.catalog', detail: 'media-file' },
    { name: 'media-attributes', label: 'mediaLibrary.attributes', detail: 'media-attribute' },
] as const
const activeTab = computed(() => tabs.find((tab) => tab.name === route.name || tab.detail === route.name)?.name)

useHead({ title: computed(() => t('button.media')) })
</script>

<template>
    <div class="flex flex-wrap xs:flex-nowrap w-full xs:h-[calc(100vh-60px)] xs:max-h-[calc(100vh-60px)] ps-1">
        <nav
            class="xs:flex-none w-full xs:w-36 join join-horizontal xs:join-vertical me-1 pt-7"
            :aria-label="t('button.media')"
        >
            <RouterLink
                v-for="(tab, index) in tabs"
                :key="tab.name"
                :to="{ name: tab.name, query: { channel } }"
                class="join-item btn btn-sm btn-primary duration-500"
                :class="{ 'bg-base-100/40': activeTab === tab.name, 'mt-1': index > 0 }"
                :aria-current="activeTab === tab.name ? 'page' : undefined"
            >
                {{ t(tab.label) }}
            </RouterLink>
        </nav>

        <section class="grow min-w-0 mt-6 px-3 xs:px-6 overflow-auto">
            <RouterView />
        </section>
    </div>
</template>
