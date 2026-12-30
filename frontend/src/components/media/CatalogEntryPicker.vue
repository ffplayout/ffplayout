<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { refDebounced } from '@vueuse/core'
import { useI18n } from 'vue-i18n'

import { catalogValue, useMediaCatalog, type CatalogEntryRecord, type CatalogPage } from '@/composables/useMediaCatalog'

const props = defineProps<{ kind?: number; multiple?: boolean }>()
const selected = defineModel<number[]>({ required: true })
const { t } = useI18n()
const search = ref('')
const query = refDebounced(search, 250)
const offset = ref(0)
watch([query, () => props.kind], () => (offset.value = 0), { flush: 'sync' })
const resource = computed(() =>
    props.kind
        ? 'catalog-entries/' +
          props.kind +
          '?' +
          new URLSearchParams({ search: query.value, offset: String(offset.value) })
        : '',
)
const { data, error, loading } = useMediaCatalog<CatalogPage<CatalogEntryRecord>>(resource)

function choose(id: number) {
    if (selected.value.includes(id)) {
        selected.value = selected.value.filter((value) => value !== id)
    } else {
        selected.value = props.multiple ? [...selected.value, id] : [id]
    }
}
</script>

<template>
    <div v-if="kind" class="grid gap-2">
        <input
            v-model="search"
            class="input input-sm w-full"
            type="search"
            maxlength="256"
            :placeholder="t('mediaLibrary.searchEntries')"
            :aria-label="t('mediaLibrary.searchEntries')"
        />
        <p v-if="error" class="text-error" role="alert">{{ error }}</p>
        <p v-else-if="loading" role="status">{{ t('mediaLibrary.loading') }}</p>
        <div v-else-if="data" class="max-h-40 overflow-auto">
            <label v-for="entry in data.items" :key="entry.id" class="flex items-center gap-2 py-1 text-sm">
                <input
                    type="checkbox"
                    class="checkbox checkbox-xs"
                    :checked="selected.includes(entry.id)"
                    @change="choose(entry.id)"
                />
                <span>{{ catalogValue(Object.values(entry.values)) }}</span>
            </label>
            <p v-if="!data.items.length" class="text-sm">{{ t('mediaLibrary.noEntries') }}</p>
        </div>
        <div v-if="data && (data.previous_offset != null || data.next_offset != null)" class="flex gap-2">
            <button
                type="button"
                class="btn btn-xs"
                :disabled="data.previous_offset == null"
                @click="offset = data.previous_offset ?? 0"
            >
                {{ t('mediaLibrary.previous') }}
            </button>
            <button
                type="button"
                class="btn btn-xs"
                :disabled="data.next_offset == null"
                @click="offset = data.next_offset ?? offset"
            >
                {{ t('mediaLibrary.next') }}
            </button>
        </div>
    </div>
</template>
