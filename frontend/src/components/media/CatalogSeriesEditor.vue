<script setup lang="ts">
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'

import { authFetch } from '@/composables/authFetch'
import { useMediaDraftGuard, type AttributeField, type MediaSeries } from '@/composables/useMediaCatalog'

const props = defineProps<{ channel: number; series: MediaSeries[]; fields?: AttributeField[] }>()
const emit = defineEmits<{ refresh: [] }>()
const { t } = useI18n()
const selected = ref(0)
const details = ref<HTMLDetailsElement>()
const name = ref('')
const description = ref('')
const busy = ref(false)
const error = ref('')
const mappingField = ref<number>()
const mapping = ref<{ assigned: number; ambiguous: number[] }>()

const dirty = computed(() => {
    const current = props.series.find((item) => item.id === selected.value)
    return name.value !== (current?.name ?? '') || description.value !== (current?.description ?? '')
})
useMediaDraftGuard(dirty)

defineExpose({ choose, busy })

function choose(id: number, select?: HTMLSelectElement) {
    if (busy.value) return
    if (selected.value !== id) {
        if (dirty.value && !window.confirm(t('mediaLibrary.discardChanges'))) {
            if (select) select.value = String(selected.value)
            return
        }
        resetEditor(id)
    }
    if (id && details.value && !select) {
        details.value.open = true
        details.value.scrollIntoView({ block: 'nearest' })
        details.value.querySelector('input')?.focus({ preventScroll: true })
    }
}

function resetEditor(id: number) {
    error.value = ''
    const series = props.series.find((item) => item.id === id)
    selected.value = id
    name.value = series?.name ?? ''
    description.value = series?.description ?? ''
}

async function mapSeries() {
    if (!mappingField.value || busy.value || !window.confirm(t('mediaLibrary.mapSeriesConfirm'))) return

    busy.value = true
    error.value = ''
    mapping.value = undefined
    try {
        mapping.value = await authFetch('/api/file/' + props.channel + '/catalog-series/map', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ attribute_id: mappingField.value }),
        })
        emit('refresh')
    } catch (reason) {
        error.value = String(reason)
    } finally {
        busy.value = false
    }
}
async function save(remove = false) {
    if (busy.value) return

    const channel = props.channel
    const id = selected.value
    busy.value = true
    error.value = ''
    try {
        if (remove) {
            const templates = await authFetch<
                { name: string; slots: { title: string; selector: { kind: string; id?: number } }[] }[]
            >(`/api/schedule/${channel}/templates`)
            if (channel !== props.channel) return
            const affected = templates.flatMap((template) =>
                template.slots
                    .filter((slot) => slot.selector.kind === 'series' && slot.selector.id === id)
                    .map((slot) => `${template.name} · ${slot.title}`),
            )
            const message =
                t('mediaLibrary.deleteSeriesConfirm') +
                (affected.length ? '\n\n' + t('schedule.weekly.affected', { slots: affected.join('\n') }) : '')
            if (!window.confirm(message)) return
        }
        await authFetch('/api/file/' + channel + '/catalog-series' + (id ? '/' + id : ''), {
            method: remove ? 'DELETE' : id ? 'PUT' : 'POST',
            ...(remove
                ? {}
                : {
                      headers: { 'Content-Type': 'application/json' },
                      body: JSON.stringify({ name: name.value, description: description.value }),
                  }),
        })
        if (props.channel === channel) {
            resetEditor(0)
            emit('refresh')
        }
    } catch (reason) {
        error.value = String(reason)
    } finally {
        busy.value = false
    }
}
</script>

<template>
    <details ref="details" class="media-panel mb-4 p-3">
        <summary class="cursor-pointer font-medium">{{ t('mediaLibrary.series') }}</summary>
        <form class="mt-3" @submit.prevent="save()">
            <fieldset :disabled="busy" class="grid gap-2 sm:grid-cols-2">
                <select
                    class="select select-sm w-full"
                    :aria-label="t('mediaLibrary.series')"
                    :value="selected"
                    @change="
                        choose(Number(($event.target as HTMLSelectElement).value), $event.target as HTMLSelectElement)
                    "
                >
                    <option :value="0">{{ t('mediaLibrary.addEntry') }}</option>
                    <option v-for="item in series" :key="item.id" :value="item.id">{{ item.name }}</option>
                </select>
                <input
                    v-model="name"
                    class="input input-sm w-full"
                    :aria-label="t('mediaLibrary.name')"
                    :placeholder="t('mediaLibrary.name')"
                    required
                    maxlength="512"
                />
                <textarea
                    v-model="description"
                    class="textarea textarea-sm w-full sm:col-span-2"
                    :aria-label="t('mediaLibrary.description')"
                    :placeholder="t('mediaLibrary.description')"
                    maxlength="16384"
                />
                <div class="flex gap-2">
                    <button class="btn btn-sm btn-primary" type="submit">{{ t('config.save') }}</button>
                    <button v-if="selected" class="btn btn-sm btn-error btn-outline" type="button" @click="save(true)">
                        {{ t('media.delete') }}
                    </button>
                </div>
            </fieldset>
        </form>
        <form v-if="fields?.length" class="mt-4 flex flex-wrap items-end gap-2" @submit.prevent="mapSeries">
            <label class="fieldset">
                <span class="label">{{ t('mediaLibrary.mapSeries') }}</span>
                <select v-model="mappingField" class="select select-sm">
                    <option :value="undefined">—</option>
                    <option
                        v-for="field in fields.filter((field) =>
                            ['text', 'textarea', 'select', 'radio', 'multiselect'].includes(field.input_type),
                        )"
                        :key="field.id"
                        :value="field.id"
                    >
                        {{ field.name }}
                    </option>
                </select>
            </label>
            <button type="submit" class="btn btn-sm" :disabled="busy || !mappingField">{{ t('config.save') }}</button>
        </form>
        <div v-if="mapping" class="mt-2 text-sm" role="status">
            <p>{{ t('mediaLibrary.mappedSeries', { count: mapping.assigned }) }}</p>
            <p v-if="mapping.ambiguous.length">
                {{ t('mediaLibrary.ambiguousSeries') }}
                <RouterLink
                    v-for="id in mapping.ambiguous"
                    :key="id"
                    class="link me-2"
                    :to="{ name: 'media-file', params: { file: id }, query: { channel } }"
                    >#{{ id }}</RouterLink
                >
            </p>
        </div>
        <p v-if="error" class="text-error" role="alert">{{ error }}</p>
    </details>
</template>
