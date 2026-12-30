<script setup lang="ts">
import { ref } from 'vue'
import { useI18n } from 'vue-i18n'

import { authFetch } from '@/composables/authFetch'
import type { MediaCategory } from '@/composables/useMediaCatalog'

const props = defineProps<{ channel: number; categories: MediaCategory[] }>()
const emit = defineEmits<{ refresh: [] }>()
const { t } = useI18n()
const selected = ref(0)
const name = ref('')
const color = ref('#64748b')
const busy = ref(false)
const error = ref('')

function choose(id: number) {
    const category = props.categories.find((entry) => entry.id === id)
    selected.value = category?.id ?? 0
    name.value = category?.name ?? ''
    color.value = category?.ui_color ?? '#64748b'
}

async function save(remove = false) {
    if (busy.value || (remove && !window.confirm(t('mediaLibrary.deleteCategoryConfirm')))) return
    const id = selected.value
    busy.value = true
    error.value = ''
    try {
        await authFetch('/api/file/' + props.channel + '/catalog-categories' + (id ? '/' + id : ''), {
            method: remove ? 'DELETE' : id ? 'PUT' : 'POST',
            ...(remove
                ? {}
                : {
                      headers: { 'Content-Type': 'application/json' },
                      body: JSON.stringify({ name: name.value.trim(), ui_color: color.value }),
                  }),
        })
        choose(0)
        emit('refresh')
    } catch (reason) {
        error.value = String(reason)
    } finally {
        busy.value = false
    }
}
</script>

<template>
    <details class="media-panel mb-3 p-3">
        <summary class="cursor-pointer font-medium">{{ t('mediaLibrary.categories') }}</summary>
        <form class="mt-3" @submit.prevent="save()">
            <fieldset :disabled="busy" class="flex flex-wrap items-end gap-2">
                <label class="fieldset">
                    <span class="label">{{ t('mediaLibrary.category') }}</span>
                    <select
                        class="select select-sm"
                        :value="selected"
                        @change="choose(Number(($event.target as HTMLSelectElement).value))"
                    >
                        <option :value="0">{{ t('mediaLibrary.newCategory') }}</option>
                        <option v-for="category in categories" :key="category.id" :value="category.id">
                            {{ category.name }}
                        </option>
                    </select>
                </label>
                <label class="fieldset">
                    <span class="label">{{ t('mediaLibrary.name') }}</span>
                    <input v-model="name" class="input input-sm" maxlength="150" required />
                </label>
                <label class="fieldset">
                    <span class="label">{{ t('mediaLibrary.categoryColor') }}</span>
                    <input v-model="color" type="color" class="input input-sm w-14 px-1" />
                </label>
                <button class="btn btn-sm btn-primary" :disabled="!name.trim()">{{ t('config.save') }}</button>
                <button v-if="selected" class="btn btn-sm btn-error btn-outline" type="button" @click="save(true)">
                    {{ t('media.delete') }}
                </button>
            </fieldset>
        </form>
        <p v-if="error" class="mt-2 text-error" role="alert">{{ error }}</p>
    </details>
</template>
