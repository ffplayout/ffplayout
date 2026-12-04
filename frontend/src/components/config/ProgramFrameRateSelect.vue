<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'

import { programFrameRateOptions } from '@/composables/programFrameRate'
import { useConfig } from '@/stores/config'

const { t, locale } = useI18n()
const configStore = useConfig()
const frameRates = computed(() => {
    const { output, outputs, program } = configStore.playout

    return programFrameRateOptions(
        configStore.playoutSaved.program?.fps,
        program?.fps,
        output ? [output, ...(outputs ?? [])] : [],
        configStore.outputCodecs,
    )
})
const formatter = computed(() => new Intl.NumberFormat(locale.value, { maximumFractionDigits: 20 }))
const incompatibleRate = computed(() =>
    frameRates.value.some(({ rate, disabled }) => rate === configStore.playout.program?.fps && disabled),
)
</script>

<template>
    <label v-if="configStore.playout.program" class="fieldset">
        <span class="fieldset-legend">{{ t('config.frameRate') }}</span>
        <select v-model="configStore.playout.program.fps" required class="select select-sm w-full">
            <option v-for="{ rate, disabled } in frameRates" :key="rate" :value="rate" :disabled="disabled">
                {{ formatter.format(rate) }}
            </option>
        </select>
        <span v-if="incompatibleRate" class="text-sm text-warning" role="status">
            {{ t('config.decklinkFrameRateMismatch') }}
        </span>
    </label>
</template>
