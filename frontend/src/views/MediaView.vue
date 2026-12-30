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
    { name: 'media', icon: 'bi-folder2-open', label: 'mediaLibrary.browser', detail: 'media-filename-rules' },
    { name: 'media-catalog', icon: 'bi-collection-play', label: 'mediaLibrary.catalog', detail: 'media-file' },
    { name: 'media-attributes', icon: 'bi-tags', label: 'mediaLibrary.attributes', detail: 'media-attribute' },
] as const
const activeTab = computed(() => tabs.find((tab) => tab.name === route.name || tab.detail === route.name)?.name)

useHead({ title: computed(() => t('button.media')) })
</script>

<template>
    <div class="media-ui media-workspace flex h-[calc(100dvh-52px)] flex-col md:flex-row">
        <nav
            class="flex shrink-0 gap-1 overflow-x-auto p-2 md:w-48 md:flex-col md:px-3 md:py-6"
            :aria-label="t('button.media')"
        >
            <RouterLink
                v-for="tab in tabs"
                :key="tab.name"
                :to="{ name: tab.name, query: { channel } }"
                class="media-tab flex flex-1 items-center justify-center gap-2 rounded-lg px-2.5 py-2 text-sm font-medium md:flex-none md:justify-start md:text-base"
                :aria-current="activeTab === tab.name ? 'page' : undefined"
            >
                <i :class="tab.icon" class="text-base" aria-hidden="true" />
                <span>{{ t(tab.label) }}</span>
            </RouterLink>
        </nav>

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
    & .media-tab {
        transition: background-color 120ms;
        text-align: center;
        &:hover {
            background: var(--media-line);
        }
        & i,
        &[aria-current='page'] {
            color: var(--media-blue);
        }
        &[aria-current='page'] {
            background: var(--media-selection);
            font-weight: 600;
        }
    }

    & .media-title {
        font-size: 1.5rem;
        font-weight: 600;
        line-height: 1.3;
        letter-spacing: -0.025em;
    }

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

    & .btn {
        border-color: var(--media-line);
        box-shadow: none;
    }
    & .btn-ghost {
        border-color: transparent;
    }
    & .btn-primary:enabled,
    & a.btn-primary {
        background: #0965ca;
        color: white;
        text-shadow: none;
        &:hover {
            background: #0756ac;
        }
    }

    & :is(.input, .textarea, .select) {
        border-radius: 0.5rem;
        box-shadow: none;
        &:focus-within {
            outline-color: var(--media-blue);
        }
    }
    & .label {
        color: color-mix(in srgb, var(--color-base-content) 80%, transparent);
        white-space: normal;
    }
}
@media (width < 30rem) {
    .media-workspace .media-tab {
        flex-direction: column;
        font-size: 0.75rem;
        gap: 0.25rem;
        padding: 0.375rem 0.25rem;
        overflow-wrap: anywhere;
    }
}
</style>
