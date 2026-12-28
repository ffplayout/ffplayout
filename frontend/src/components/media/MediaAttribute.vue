<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { RouterLink, useRoute } from 'vue-router'

import CatalogPageNav from '@/components/media/CatalogPageNav.vue'
import {
    catalogValue,
    useCatalogPage,
    useMediaCatalog,
    type AttributeField,
    type AttributeType,
    type CatalogEntry,
    type CatalogPage,
} from '@/composables/useMediaCatalog'

type FieldDetail = AttributeField & { options: Record<string, unknown> }
type TypeDetail = AttributeType & {
    fields: { key: string; name?: string; input_type?: string }[]
    entries: CatalogPage<CatalogEntry>
}

const { t } = useI18n()
const route = useRoute()
const offset = useCatalogPage()
const resource = computed(() => {
    const kind = route.params.kind
    if (kind !== 'fields' && kind !== 'types') return ''
    return `catalog-attributes/${kind}/${encodeURIComponent(String(route.params.attribute))}?offset=${offset.value}`
})
const { channel, data, loading, error } = useMediaCatalog<FieldDetail | TypeDetail>(resource)
</script>

<template>
    <div class="mx-auto max-w-6xl pb-6">
        <RouterLink class="btn btn-ghost btn-sm mb-3" :to="{ name: 'media-attributes', query: { channel } }">
            <i class="bi-arrow-left" /> {{ t('mediaLibrary.attributes') }}
        </RouterLink>
        <p v-if="error" class="alert alert-error">{{ error }}</p>
        <span
            v-else-if="loading"
            class="loading loading-spinner"
            role="status"
            :aria-label="t('mediaLibrary.loading')"
        />
        <template v-else-if="data">
            <h1 class="text-2xl mb-3 break-words">{{ data.name }}</h1>
            <dl class="grid gap-x-4 gap-y-2 grid-cols-[max-content_minmax(0,1fr)]">
                <dt class="font-medium">{{ t('mediaLibrary.key') }}</dt>
                <dd>
                    <code>{{ data.key }}</code>
                </dd>
                <template v-if="'input_type' in data">
                    <dt class="font-medium">{{ t('mediaLibrary.inputType') }}</dt>
                    <dd>{{ data.input_type }}</dd>
                </template>
            </dl>
            <template v-if="'fields' in data">
                <h2 class="text-lg mt-6 mb-2">{{ t('mediaLibrary.fields') }}</h2>
                <ul v-if="data.fields.length" class="flex flex-wrap gap-2">
                    <li v-for="field in data.fields" :key="field.key" class="badge badge-outline">
                        {{ field.name || field.key
                        }}<span v-if="field.input_type" class="ms-1">({{ field.input_type }})</span>
                    </li>
                </ul>
                <p v-else>{{ t('mediaLibrary.noAttributes') }}</p>
                <h2 class="text-lg mt-6 mb-2">{{ t('mediaLibrary.entries') }}</h2>
                <div v-if="data.entries.items.length" class="overflow-x-auto">
                    <table class="table table-sm">
                        <thead>
                            <tr>
                                <th v-for="field in data.fields" :key="field.key">{{ field.name || field.key }}</th>
                            </tr>
                        </thead>
                        <tbody>
                            <tr v-for="entry in data.entries.items" :key="entry.id">
                                <td v-for="field in data.fields" :key="field.key">
                                    {{ catalogValue(entry.values[field.key]) }}
                                </td>
                            </tr>
                        </tbody>
                    </table>
                </div>
                <p v-else>{{ t('mediaLibrary.noEntries') }}</p>
                <CatalogPageNav
                    :previous-offset="data.entries.previous_offset"
                    :next-offset="data.entries.next_offset"
                />
            </template>
            <template v-else-if="Object.keys(data.options).length">
                <h2 class="text-lg mt-6 mb-2">{{ t('mediaLibrary.options') }}</h2>
                <dl class="grid gap-x-4 gap-y-2 grid-cols-[max-content_minmax(0,1fr)]">
                    <template v-for="(value, key) in data.options" :key="key">
                        <dt class="font-medium">{{ key }}</dt>
                        <dd class="break-words">{{ catalogValue(value) }}</dd>
                    </template>
                </dl>
            </template>
        </template>
    </div>
</template>
