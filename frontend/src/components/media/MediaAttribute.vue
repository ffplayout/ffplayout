<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { RouterLink, useRoute } from 'vue-router'

import AttributeEditor from '@/components/media/AttributeEditor.vue'
import { useAuth } from '@/stores/auth'
import CatalogPageNav from '@/components/media/CatalogPageNav.vue'
import CatalogSharedEntries from '@/components/media/CatalogSharedEntries.vue'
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
    fields: { key: string; name?: string; input_type?: string; options?: unknown }[]
    entries: CatalogPage<CatalogEntry>
}

const { t } = useI18n()
const route = useRoute()
const auth = useAuth()
const editing = computed(() => route.query.edit === '1' && auth.role === 'global_admin')
const offset = useCatalogPage()
const resource = computed(() => {
    const kind = route.params.kind
    if (kind !== 'fields' && kind !== 'types') return ''
    return `catalog-attributes/${kind}/${encodeURIComponent(String(route.params.attribute))}?offset=${offset.value}${editing.value ? '&edit=true' : ''}`
})
const { channel, data, loading, error } = useMediaCatalog<FieldDetail | TypeDetail>(resource)
</script>

<template>
    <div class="mx-auto max-w-4xl">
        <RouterLink class="media-back mb-4" :to="{ name: 'media-attributes', query: { channel } }">
            <i class="bi-chevron-left" /> {{ t('mediaLibrary.attributes') }}
        </RouterLink>
        <p v-if="error" class="alert alert-error">{{ error }}</p>
        <span
            v-else-if="loading"
            class="loading loading-spinner"
            role="status"
            :aria-label="t('mediaLibrary.loading')"
        />
        <AttributeEditor v-else-if="editing && channel && data" :key="resource" :channel="channel" :definition="data" />
        <template v-else-if="data">
            <RouterLink
                v-if="auth.role === 'global_admin'"
                class="btn btn-ghost btn-sm float-end"
                :to="{ query: { ...route.query, channel, edit: '1' } }"
            >
                <i class="bi-pencil-square" /> {{ t('mediaLibrary.editAttribute') }}
            </RouterLink>
            <h1 class="media-title mb-4 break-words">{{ data.name }}</h1>
            <dl
                class="media-panel p-4 grid gap-x-4 gap-y-2 wrap-anywhere sm:grid-cols-[fit-content(40%)_minmax(0,1fr)]"
            >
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
                <h2 class="text-lg font-semibold mt-6 mb-3">{{ t('mediaLibrary.fields') }}</h2>
                <ul v-if="data.fields.length" class="flex flex-wrap gap-2">
                    <li
                        v-for="field in data.fields"
                        :key="field.key"
                        class="badge badge-soft h-auto py-1 wrap-anywhere"
                    >
                        {{ field.name || field.key
                        }}<span v-if="field.input_type" class="ms-1">({{ field.input_type }})</span>
                    </li>
                </ul>
                <p v-else>{{ t('mediaLibrary.noAttributes') }}</p>
                <CatalogSharedEntries v-if="auth.role === 'global_admin'" :key="data.id" :kind="data.id" />
                <template v-else>
                    <h2 class="text-lg font-semibold mt-6 mb-3">{{ t('mediaLibrary.entries') }}</h2>
                    <div v-if="data.entries.items.length" class="media-panel overflow-x-auto">
                        <table class="table table-zebra">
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
            </template>
            <template v-else-if="Object.keys(data.options).length">
                <h2 class="text-lg font-semibold mt-6 mb-3">{{ t('mediaLibrary.options') }}</h2>
                <dl
                    class="media-panel p-4 grid gap-x-4 gap-y-2 wrap-anywhere sm:grid-cols-[fit-content(40%)_minmax(0,1fr)]"
                >
                    <template v-for="(value, key) in data.options" :key="key">
                        <dt class="font-medium">{{ key }}</dt>
                        <dd class="break-words">{{ catalogValue(value) }}</dd>
                    </template>
                </dl>
            </template>
        </template>
    </div>
</template>
