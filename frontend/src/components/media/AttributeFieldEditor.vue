<script setup lang="ts">
import { useI18n } from 'vue-i18n'

const field = defineModel<{
    key: string
    name: string
    input_type: string
    options: string
    choices: string
    existing: boolean
    previousKey?: string
}>({
    required: true,
})
const { t } = useI18n()
const types = [
    'text',
    'textarea',
    'number',
    'date',
    'datetime-local',
    'time',
    'month',
    'week',
    'select',
    'multiselect',
    'checkbox',
    'radio',
    'range',
    'color',
    'email',
    'tel',
    'url',
    'search',
    'file',
    'hidden',
    'password',
]
</script>

<template>
    <div class="grid gap-2 sm:grid-cols-3">
        <label class="fieldset">
            <span class="label">{{ t('mediaLibrary.name') }}</span>
            <input v-model="field.name" class="input input-sm w-full" required maxlength="128" />
        </label>
        <label class="fieldset">
            <span class="label">{{ t('mediaLibrary.key') }}</span>
            <input
                v-model="field.key"
                class="input input-sm w-full"
                required
                maxlength="64"
                pattern="[A-Za-z0-9_\-]+"
            />
        </label>
        <label class="fieldset">
            <span class="label">{{ t('mediaLibrary.inputType') }}</span>
            <select v-model="field.input_type" class="select select-sm w-full">
                <option v-for="type in types" :key="type">{{ type }}</option>
            </select>
        </label>
        <label
            v-if="!field.existing && ['select', 'multiselect', 'radio'].includes(field.input_type)"
            class="fieldset sm:col-span-3"
        >
            <span class="label">{{ t('mediaLibrary.choices') }}</span>
            <textarea v-model="field.choices" class="textarea textarea-sm w-full" rows="3" required />
        </label>
        <label v-else class="fieldset sm:col-span-3">
            <span class="label">{{ t('mediaLibrary.options') }} (JSON)</span>
            <textarea v-model="field.options" class="textarea textarea-sm w-full font-mono" rows="2" placeholder="{}" />
        </label>
    </div>
</template>
