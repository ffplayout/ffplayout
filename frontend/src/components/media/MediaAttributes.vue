<script setup lang="ts">
import { ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { RouterLink } from 'vue-router'

import { useMediaCatalog, type AttributeField, type AttributeType } from '@/composables/useMediaCatalog'

const { t } = useI18n()
const { channel, data, loading, error } = useMediaCatalog<{ fields: AttributeField[]; types: AttributeType[] }>(
    ref('catalog-attributes'),
)
const groups = [
    { key: 'fields', title: 'mediaLibrary.fields' },
    { key: 'types', title: 'mediaLibrary.types' },
] as const
</script>

<template>
    <div class="mx-auto max-w-6xl pb-6">
        <h1 class="text-2xl mb-4">{{ t('mediaLibrary.attributes') }}</h1>
        <p v-if="error" class="alert alert-error">{{ error }}</p>
        <span
            v-else-if="loading"
            class="loading loading-spinner"
            role="status"
            :aria-label="t('mediaLibrary.loading')"
        />
        <div v-else-if="data" class="grid gap-6 md:grid-cols-2">
            <section v-for="group in groups" :key="group.key">
                <h2 class="text-lg mb-2">{{ t(group.title) }}</h2>
                <ul v-if="data[group.key].length" class="divide-y divide-base-300">
                    <li v-for="item in data[group.key]" :key="item.id">
                        <RouterLink
                            class="flex flex-wrap justify-between gap-x-3 py-2 link link-hover"
                            :to="{
                                name: 'media-attribute',
                                params: { kind: group.key, attribute: item.id },
                                query: { channel },
                            }"
                        >
                            <span>{{ item.name }}</span>
                            <code class="text-sm">{{ item.key }}</code>
                        </RouterLink>
                    </li>
                </ul>
                <p v-else>{{ t('mediaLibrary.noAttributes') }}</p>
            </section>
        </div>
    </div>
</template>
