<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'

const props = withDefaults(
    defineProps<{
        label: string
        min: number
        max: number
        step: number
        unit?: string
        defaultValue: number
        defaultText: string
        inputStep?: number
        // Null removes the corresponding slider bound from the number input.
        inputMin?: number | null
        inputMax?: number | null
        tickCount?: number
        tickValues?: readonly number[]
    }>(),
    { unit: '', tickCount: 5 },
)

const model = defineModel<number | ''>({ required: true })
const { t } = useI18n()

const ticks = computed(() => {
    const span = props.max - props.min
    const values =
        props.tickValues ??
        Array.from({ length: props.tickCount }, (_, i) => props.min + (span * i) / (props.tickCount - 1))

    return values.map((value) => ({
        label: Number(value.toFixed(2)).toString(),
        position: ((value - props.min) / span) * 100,
    }))
})
const changed = computed(() => model.value !== props.defaultValue)
</script>

<template>
    <div class="fieldset min-w-0">
        <div class="flex items-center justify-between gap-2">
            <span class="fieldset-legend p-0">{{ label }}</span>
            <button
                type="button"
                class="btn btn-ghost btn-circle size-5 min-h-0 shrink-0 p-0 text-xs"
                :class="{ invisible: !changed }"
                :disabled="!changed"
                :title="t('audio.resetDefault', { value: defaultText })"
                :aria-label="t('audio.resetDefault', { value: defaultText })"
                @click="model = defaultValue"
            >
                <i
                    class="bi-arrow-counterclockwise flex items-center leading-none before:!align-[0]"
                    aria-hidden="true"
                />
            </button>
        </div>
        <div class="flex items-start gap-2">
            <div class="min-w-0 flex-1">
                <input
                    v-model.number="model"
                    type="range"
                    :min="min"
                    :max="max"
                    :step="step"
                    :aria-label="label"
                    class="range range-xs text-(--media-blue) w-full"
                />
                <div class="relative mx-1 mt-1 h-4 text-[10px] text-base-content/75" aria-hidden="true">
                    <span
                        v-for="(tick, i) in ticks"
                        :key="tick.label"
                        class="absolute"
                        :class="i === 0 ? '' : i === ticks.length - 1 ? '-translate-x-full' : '-translate-x-1/2'"
                        :style="{ left: `${tick.position}%` }"
                        >{{ tick.label }}</span
                    >
                </div>
            </div>
            <input
                v-model.number="model"
                type="number"
                :min="inputMin === null ? undefined : (inputMin ?? min)"
                :max="inputMax === null ? undefined : (inputMax ?? max)"
                :step="inputStep ?? step"
                :aria-label="label"
                class="input input-xs w-20 shrink-0 text-right font-mono"
            />
            <span v-if="unit" class="w-9 shrink-0 pt-0.5 text-xs text-base-content/60">{{ unit }}</span>
        </div>
        <span class="fieldset-label">{{ t('config.audioDefaultValue', { value: defaultText }) }}</span>
    </div>
</template>
