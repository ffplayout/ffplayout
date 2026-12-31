<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'

import DatePicker from '@/components/utils/DatePicker.vue'

const props = defineProps<{ kind: string; label: string; options?: unknown }>()
const value = defineModel<unknown>()
const { t } = useI18n()
const options = computed(
    () =>
        (props.options ?? {}) as {
            choices?: { value: string; label: string }[]
            min?: number
            max?: number
            step?: number
        },
)
const numeric = computed(() => props.kind === 'number' || props.kind === 'range')
const type = computed(() =>
    numeric.value
        ? 'number'
        : ['datetime-local', 'time', 'month', 'week', 'email', 'tel', 'url', 'password'].includes(props.kind)
          ? props.kind
          : 'text',
)

function change(event: Event) {
    const input = event.target as HTMLInputElement
    value.value = input.value === '' ? null : numeric.value ? input.valueAsNumber : input.value
}
</script>

<template>
    <div v-if="kind === 'date'" class="fieldset min-w-0">
        <span class="label">{{ label }}</span>
        <DatePicker
            :model-value="typeof value === 'string' ? value : null"
            :label="label"
            clearable
            @update:model-value="value = $event"
        />
    </div>
    <label v-else class="fieldset min-w-0">
        <span class="label">{{ label }}</span>
        <select
            v-if="kind === 'multiselect'"
            class="select select-sm w-full h-auto"
            multiple
            :value="Array.isArray(value) ? value : []"
            @change="value = Array.from(($event.target as HTMLSelectElement).selectedOptions, (option) => option.value)"
        >
            <option v-for="choice in options.choices" :key="choice.value" :value="choice.value">
                {{ choice.label }}
            </option>
        </select>
        <select
            v-else-if="['select', 'radio', 'checkbox'].includes(kind)"
            class="select select-sm w-full"
            :value="value == null ? '' : String(value)"
            @change="
                value =
                    ($event.target as HTMLSelectElement).value === ''
                        ? null
                        : kind === 'checkbox'
                          ? ($event.target as HTMLSelectElement).value === 'true'
                          : ($event.target as HTMLSelectElement).value
            "
        >
            <option value="">—</option>
            <template v-if="kind === 'checkbox'">
                <option value="true">{{ t('mediaLibrary.yes') }}</option>
                <option value="false">{{ t('mediaLibrary.no') }}</option>
            </template>
            <option v-for="choice in options.choices" :key="choice.value" :value="choice.value">
                {{ choice.label }}
            </option>
        </select>
        <textarea
            v-else-if="kind === 'textarea'"
            class="textarea textarea-sm w-full"
            :value="String(value ?? '')"
            @input="change"
        />
        <input
            v-else
            class="input input-sm w-full"
            :type="type"
            :value="value ?? ''"
            :min="numeric ? options.min : undefined"
            :max="numeric ? options.max : undefined"
            :step="numeric ? (options.step ?? 'any') : undefined"
            @input="change"
        />
    </label>
</template>
