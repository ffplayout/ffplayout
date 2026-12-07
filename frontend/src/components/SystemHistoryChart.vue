<script setup lang="ts">
import { computed } from 'vue'

import { systemHistoryPath, type SystemHistoryMetric, type SystemSample } from '@/composables/systemHistory'

const props = defineProps<{
    history: SystemSample[]
    series: SystemHistoryMetric[]
    maximum: number
    label: string
}>()

const paths = computed(() =>
    props.series.map((metric) => ({ metric, path: systemHistoryPath(props.history, metric, props.maximum) })),
)
</script>

<template>
    <div class="mt-2 mx-auto w-[90%]">
        <svg
            viewBox="0 0 300 60"
            preserveAspectRatio="none"
            class="w-full h-16 overflow-visible"
            role="img"
            :aria-label="label"
        >
            <path
                d="M0,0 H300 M0,30 H300 M0,60 H300"
                fill="none"
                stroke="currentColor"
                class="text-base-content/20"
                vector-effect="non-scaling-stroke"
            />
            <path
                v-for="{ metric, path } in paths"
                :key="metric"
                :d="path"
                fill="none"
                :stroke="`var(--system-chart-${metric})`"
                stroke-width="2.5"
                stroke-linejoin="round"
                stroke-linecap="round"
                vector-effect="non-scaling-stroke"
            />
        </svg>
        <div class="flex justify-between text-xs text-base-content/70" aria-hidden="true">
            <span>−5 min</span>
            <span>0</span>
        </div>
    </div>
</template>
