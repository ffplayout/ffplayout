<script setup lang="ts">
import { useI18n } from 'vue-i18n'
import type { LocationQueryRaw } from 'vue-router'

defineProps<{
    label: string
    tabs: readonly { name: string; icon: string; label: string }[]
    active?: string
    query: LocationQueryRaw
}>()
const { t } = useI18n()
</script>
<template>
    <nav class="flex shrink-0 gap-1 overflow-x-auto p-2 md:w-48 md:flex-col md:px-3 md:py-6" :aria-label="label">
        <RouterLink
            v-for="tab in tabs"
            :key="tab.name"
            :to="{ name: tab.name, query }"
            class="workspace-tab flex flex-auto items-center justify-center gap-2 rounded-lg px-2.5 py-2 text-sm font-medium md:flex-none md:justify-start md:text-base"
            :aria-current="active === tab.name ? 'page' : undefined"
        >
            <i :class="tab.icon" class="text-base" aria-hidden="true" />
            <span>{{ t(tab.label) }}</span>
        </RouterLink>
    </nav>
</template>
<style scoped>
.workspace-tab {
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

@media (width < 30rem) {
    .workspace-tab {
        flex-direction: column;
        font-size: 0.75rem;
        gap: 0.25rem;
        padding: 0.375rem 0.25rem;
        text-wrap: balance;
    }
}
</style>
