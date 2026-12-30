<script setup lang="ts">
import { ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { RouterLink } from 'vue-router'

import AttributeEditor from '@/components/media/AttributeEditor.vue'
import { useAuth } from '@/stores/auth'
import { useMediaCatalog, type AttributeField, type AttributeType } from '@/composables/useMediaCatalog'

const { t } = useI18n()
const auth = useAuth()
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
        <h1 class="media-title mb-5">{{ t('mediaLibrary.attributes') }}</h1>
        <AttributeEditor v-if="auth.role === 'global_admin' && channel" :key="channel" :channel="channel" />
        <p v-if="error" class="alert alert-error">{{ error }}</p>
        <span
            v-else-if="loading"
            class="loading loading-spinner"
            role="status"
            :aria-label="t('mediaLibrary.loading')"
        />
        <div v-else-if="data" class="grid gap-7">
            <section v-for="group in groups" :key="group.key">
                <h2 class="text-lg font-semibold mb-3">
                    {{ t(group.title) }}
                    <span class="ms-1 text-sm font-normal text-base-content/70">{{ data[group.key].length }}</span>
                </h2>
                <ul v-if="data[group.key].length" class="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
                    <li
                        v-for="item in data[group.key]"
                        :key="item.id"
                        class="media-panel relative flex items-center gap-3 p-4 hover:border-(--media-blue)!"
                    >
                        <i
                            class="grid size-10 shrink-0 place-items-center rounded-xl bg-(--media-selection) text-lg text-(--media-blue)"
                            :class="group.key === 'fields' ? 'bi-input-cursor-text' : 'bi-collection'"
                            aria-hidden="true"
                        />
                        <div class="min-w-0 flex-1">
                            <RouterLink
                                class="block font-semibold wrap-anywhere after:absolute after:inset-0"
                                :to="{
                                    name: 'media-attribute',
                                    params: { kind: group.key, attribute: item.id },
                                    query: { channel },
                                }"
                                >{{ item.name }}</RouterLink
                            >
                            <code class="text-xs break-all text-base-content/75">{{ item.key }}</code>

                            <span v-if="'input_type' in item" class="ms-2 text-xs text-base-content/75">{{
                                item.input_type
                            }}</span>
                        </div>
                        <RouterLink
                            v-if="auth.role === 'global_admin'"
                            class="btn btn-ghost btn-sm btn-square relative"
                            :title="t('mediaLibrary.editAttribute')"
                            :aria-label="t('mediaLibrary.editAttribute') + ' ' + item.name"
                            :to="{
                                name: 'media-attribute',
                                params: { kind: group.key, attribute: item.id },
                                query: { channel, edit: '1' },
                            }"
                        >
                            <i class="bi-pencil-square" aria-hidden="true" />
                        </RouterLink>
                    </li>
                </ul>
                <p v-else class="media-panel p-5 text-base-content/70">{{ t('mediaLibrary.noAttributes') }}</p>
            </section>
        </div>
    </div>
</template>
