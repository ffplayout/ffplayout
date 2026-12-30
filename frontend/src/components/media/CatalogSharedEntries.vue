<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { refDebounced } from '@vueuse/core'
import { useI18n } from 'vue-i18n'

import CatalogValueInput from '@/components/media/CatalogValueInput.vue'
import { authFetch } from '@/composables/authFetch'
import { catalogValue, useMediaCatalog, type CatalogEntryRecord, type CatalogPage } from '@/composables/useMediaCatalog'

const props = defineProps<{ kind: number; createOnly?: boolean }>()
const emit = defineEmits<{ created: [id: number] }>()
const { t } = useI18n()
const search = ref('')
const query = refDebounced(search, 250)
const offset = ref(0)
watch(query, () => (offset.value = 0), { flush: 'sync' })
const resource = computed(
    () =>
        'catalog-entries/' +
        props.kind +
        '?' +
        new URLSearchParams({ search: query.value, offset: String(offset.value) }),
)
const { channel, data, error, reload } = useMediaCatalog<CatalogPage<CatalogEntryRecord>>(
    computed(() => (props.createOnly ? '' : resource.value)),
)
const { data: definition, error: definitionError } = useMediaCatalog<{
    fields: { key: string; name?: string; input_type?: string; options?: unknown }[]
}>(computed(() => 'catalog-attributes/types/' + props.kind + '?edit=true'))
const current = ref<CatalogEntryRecord>()
const values = ref<Record<string, unknown>>({})
const position = ref<number>(0)
const saving = ref(false)
const saveError = ref('')

watch(channel, () => edit())

function edit(entry?: CatalogEntryRecord) {
    current.value = entry
    values.value = {}
    position.value = entry?.position ?? 0
    saveError.value = ''
}

async function save(remove = false) {
    const channelId = channel.value
    const kind = props.kind
    const id = current.value?.id
    if (channelId == null || saving.value || (remove && (!id || !window.confirm(t('mediaLibrary.deleteEntryConfirm')))))
        return

    saving.value = true
    saveError.value = ''
    try {
        const result = await authFetch<number>(
            '/api/file/' + channelId + '/catalog-entries/' + kind + (id ? '/' + id : ''),
            {
                method: remove ? 'DELETE' : id ? 'PUT' : 'POST',
                ...(remove
                    ? {}
                    : {
                          headers: { 'Content-Type': 'application/json' },
                          body: JSON.stringify({ values: values.value, position: position.value }),
                      }),
            },
        )
        if (channel.value !== channelId || props.kind !== kind) return
        if (!id && result != null) emit('created', result)
        edit()
        reload()
    } catch (reason) {
        saveError.value = String(reason)
    } finally {
        saving.value = false
    }
}
</script>

<template>
    <details class="media-panel my-3 p-3">
        <summary class="cursor-pointer font-medium">
            {{ t(createOnly ? 'mediaLibrary.addEntry' : 'mediaLibrary.entries') }}
        </summary>
        <div v-if="!createOnly" class="my-3 grid gap-2">
            <input
                v-model="search"
                class="input input-sm w-full"
                type="search"
                maxlength="256"
                :placeholder="t('mediaLibrary.searchEntries')"
                :aria-label="t('mediaLibrary.searchEntries')"
            />
            <p v-if="error" class="text-error" role="alert">{{ error }}</p>
            <div class="grid gap-1">
                <button
                    v-for="entry in data?.items"
                    :key="entry.id"
                    class="btn btn-sm justify-start"
                    type="button"
                    @click="edit(entry)"
                >
                    {{ catalogValue(Object.values(entry.values)) }}
                    <span class="text-xs opacity-70">{{
                        t('mediaLibrary.entryUsage', { count: entry.usage_count })
                    }}</span>
                </button>
            </div>
            <div class="flex flex-wrap gap-2">
                <button
                    type="button"
                    class="btn btn-xs"
                    :disabled="data?.previous_offset == null"
                    @click="offset = data?.previous_offset ?? 0"
                >
                    {{ t('mediaLibrary.previous') }}
                </button>
                <button
                    type="button"
                    class="btn btn-xs"
                    :disabled="data?.next_offset == null"
                    @click="offset = data?.next_offset ?? offset"
                >
                    {{ t('mediaLibrary.next') }}
                </button>
                <button type="button" class="btn btn-xs" @click="edit()">{{ t('mediaLibrary.addEntry') }}</button>
            </div>
        </div>
        <fieldset v-if="definition" class="mt-2 grid gap-2" :disabled="saving">
            <CatalogValueInput
                v-for="field in definition.fields"
                :key="field.key"
                :kind="field.input_type ?? 'text'"
                :label="field.name || field.key"
                :options="field.options"
                :model-value="Object.hasOwn(values, field.key) ? values[field.key] : current?.values[field.key]"
                @update:model-value="values[field.key] = $event"
            />
            <label class="fieldset">
                <span class="label">{{ t('mediaLibrary.entryOrder') }}</span>
                <input v-model.number="position" class="input input-sm w-full" type="number" step="1" min="0" />
            </label>
            <div class="flex gap-2">
                <button
                    class="btn btn-sm btn-primary"
                    type="button"
                    :disabled="!Number.isSafeInteger(position) || position < 0"
                    @click="save()"
                >
                    {{ t('config.save') }}
                </button>
                <button v-if="current" class="btn btn-sm btn-error btn-outline" type="button" @click="save(true)">
                    {{ t('media.delete') }}
                </button>
            </div>
        </fieldset>
        <p v-if="saveError || definitionError" class="text-error" role="alert">{{ saveError || definitionError }}</p>
    </details>
</template>
