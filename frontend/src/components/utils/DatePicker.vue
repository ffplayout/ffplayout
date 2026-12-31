<script setup lang="ts">
import { VueDatePicker } from '@vuepic/vue-datepicker'
import '@vuepic/vue-datepicker/dist/main.css'
import { de, enUS, ptBR, ru, zhCN, type Locale } from 'date-fns/locale'
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'

import { useIndex } from '@/stores/index'

const props = withDefaults(
    defineProps<{
        label: string
        format?: string
        inputClass?: string
        clearable?: boolean
        disabled?: boolean
        teleport?: boolean
    }>(),
    { format: 'P', inputClass: '' },
)
const date = defineModel<string | null>({ required: true })
const { locale } = useI18n()
const indexStore = useIndex()
const locales: Record<string, Locale> = { de, en: enUS, 'pt-br': ptBR, ru, zh: zhCN }
const calendarLocale = computed(() => locales[locale.value.toLowerCase()] ?? enUS)

function update(value: unknown) {
    if (typeof value === 'string') date.value = value
    else if (value === null && props.clearable) date.value = null
}
</script>

<template>
    <VueDatePicker
        :model-value="date || null"
        model-type="yyyy-MM-dd"
        :formats="{ day: 'dd', input: format }"
        :time-config="{ enableTimePicker: false }"
        :action-row="{ showCancel: false, showSelect: false, showPreview: false }"
        :input-attrs="{ clearable, required: !clearable }"
        :aria-labels="{ input: label, menu: label }"
        :locale="calendarLocale"
        :dark="indexStore.darkMode"
        :disabled="disabled"
        :teleport="teleport"
        :ui="{ input: `input input-sm! w-full! min-w-0 ${inputClass}` }"
        auto-apply
        @update:model-value="update"
    />
</template>
