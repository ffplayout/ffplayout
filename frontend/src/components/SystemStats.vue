<script setup lang="ts">
import { computed, ref, onBeforeUnmount, shallowRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useEventSource, useTimeoutFn } from '@vueuse/core'

import { stringFormatter } from '@/composables/helper'
import { appendSystemSample, type SystemSample } from '@/composables/systemHistory'
import SystemHistoryChart from '@/components/SystemHistoryChart.vue'
import { useAuth } from '@/stores/auth'
import { useIndex } from '@/stores/index'
import { useConfig } from '@/stores/config'

const { fileSize } = stringFormatter()
const { n, t } = useI18n()
const measurementFormat = { minimumFractionDigits: 2, maximumFractionDigits: 2 }
const authStore = useAuth()
const configStore = useConfig()
const indexStore = useIndex()

const channelId = computed(() => configStore.channels[configStore.i]?.id)
const streamUrl = computed(() =>
    channelId.value === undefined || !authStore.uuid
        ? undefined
        : `/data/event/${channelId.value}?endpoint=system&uuid=${authStore.uuid}`,
)

const { status, data, error, open, close } = useEventSource(streamUrl, [], {
    serializer: {
        read(value) {
            if (!value || value === 'connected') return null

            try {
                return JSON.parse(value) as SystemStatistics
            } catch {
                return null
            }
        },
    },
    autoReconnect: {
        retries: -1,
        delay: 1000,
        onFailed() {
            indexStore.sseConnected = false
        },
    },
})

const errorCounter = ref(0)
let disposed = false
const defaultStat = {
    cpu: { cores: 1, usage: 0.0 },
    load: { one: 0.0, five: 0.0, fifteen: 0.0 },
    memory: { total: 0.0, used: 0.0, process: 0.0 },
    network: { name: '...', current_in: 0.0, current_out: 0.0, total_in: 0.0, total_out: 0.0 },
    storage: { path: '', total: 0.0, free: 0.0 },
    swap: { total: 0.0, used: 0.0, free: 0.0 },
    system: { name: '...', kernel: '...', version: '...', ffp_version: '...' },
} as SystemStatistics

const sysStat = ref(defaultStat)
const history = shallowRef<SystemSample[]>([])
const latest = computed(() => history.value.at(-1))
const sampleExpired = ref(false)
const { start: restartSampleTimeout } = useTimeoutFn(() => (sampleExpired.value = true), 4000, { immediate: false })
const stale = computed(() => latest.value !== undefined && sampleExpired.value)
function formatSize(bytes: number | undefined) {
    if (bytes === undefined) return '—'
    return Math.abs(bytes) < 1024 ? `${n(bytes, measurementFormat)} B` : fileSize(bytes)
}

const loadMaximum = computed(() =>
    history.value.reduce(
        (maximum, sample) => Math.max(maximum, sample['load-1'], sample['load-5'], sample['load-15']),
        1,
    ),
)
const networkMaximum = computed(() =>
    history.value.reduce((maximum, sample) => Math.max(maximum, sample.received ?? 0, sample.sent ?? 0), 1),
)

watch(channelId, () => {
    sysStat.value = { ...sysStat.value, storage: undefined }
})

onBeforeUnmount(() => {
    disposed = true
    close()
    indexStore.sseConnected = false
})

watch(status, (value) => {
    indexStore.sseConnected = value === 'OPEN'
    if (value === 'OPEN') errorCounter.value = 0
})

watch(error, async (value) => {
    if (!value || ++errorCounter.value <= 15) return

    errorCounter.value = 0
    const previousUrl = streamUrl.value
    await authStore.obtainUuid()
    if (!disposed && previousUrl === streamUrl.value && streamUrl.value && status.value !== 'OPEN') {
        open()
    }
})

watch(data, (sample) => {
    if (!sample) return

    history.value = appendSystemSample(history.value, sample)
    sysStat.value = sample
    sampleExpired.value = false
    restartSampleTimeout()
})
</script>
<template>
    <div
        class="grid grid-cols-1 xs:grid-cols-2 border-4 rounded-md border-primary text-left shadow-sm w-full max-w-3xl max-h-[80dvh] overflow-y-auto wrap-anywhere"
    >
        <p v-if="stale" class="xs:col-span-2 bg-warning px-4 py-2 text-sm text-warning-content" role="status">
            {{ t('system.stale') }}
        </p>
        <div class="px-4 py-2 bg-base-100">
            <span class="text-2xl">{{ sysStat.system.name }} {{ sysStat.system.version }}</span>
            <span v-if="sysStat.system.kernel">
                <br />
                {{ sysStat.system.kernel }}
            </span>
        </div>
        <div class="px-4 py-2 bg-base-100 flex items-center">
            <span v-if="sysStat.system.ffp_version">
                <strong>ffplayout:</strong>
                v{{ sysStat.system.ffp_version }}
            </span>
        </div>
        <div class="px-4 py-2 border border-primary">
            <div class="text-xl">{{ t('system.cpu') }}</div>
            <div class="grid grid-cols-2 gap-2">
                <div>
                    <strong>{{ t('system.cores') }}:</strong> {{ sysStat.cpu.cores }}
                </div>
                <div>
                    <strong>{{ t('system.usage') }}:</strong> {{ n(sysStat.cpu.usage, measurementFormat) }}%
                </div>
            </div>
            <SystemHistoryChart :history="history" :series="['cpu']" :maximum="100" :label="t('system.cpu')" />
        </div>
        <div class="px-4 py-2 border border-primary">
            <div class="text-xl">{{ t('system.load') }}</div>
            <div class="grid grid-cols-3 gap-2">
                <div>
                    <strong style="color: var(--system-chart-load-1)">1 min:</strong>
                    {{ n(sysStat.load.one, measurementFormat) }}
                </div>
                <div>
                    <strong style="color: var(--system-chart-load-5)">5 min:</strong>
                    {{ n(sysStat.load.five, measurementFormat) }}
                </div>
                <div>
                    <strong style="color: var(--system-chart-load-15)">15 min:</strong>
                    {{ n(sysStat.load.fifteen, measurementFormat) }}
                </div>
            </div>
            <SystemHistoryChart
                :history="history"
                :series="['load-1', 'load-5', 'load-15']"
                :maximum="loadMaximum"
                :label="t('system.load')"
            />
        </div>
        <div class="px-4 py-2 border border-primary">
            <div class="text-xl">{{ t('system.memory') }}</div>
            <div class="grid grid-cols-2 gap-2">
                <div>
                    <strong>{{ t('system.total') }}:</strong> {{ formatSize(sysStat.memory.total) }}
                </div>
                <div>
                    <strong style="color: var(--system-chart-memory)">{{ t('system.usage') }}:</strong>
                    {{ formatSize(sysStat.memory.used) }}
                </div>
                <div>
                    <strong style="color: var(--system-chart-process-memory)">{{ t('system.process') }}:</strong>
                    {{ formatSize(sysStat.memory.process) }}
                </div>
            </div>
            <SystemHistoryChart
                :history="history"
                :series="['memory', 'process-memory']"
                :maximum="100"
                :label="t('system.memory')"
            />
        </div>
        <div class="px-4 py-2 border border-primary">
            <div class="text-xl">{{ t('system.swap') }}</div>
            <div class="grid grid-cols-2 gap-2">
                <div>
                    <strong>{{ t('system.total') }}:</strong> {{ formatSize(sysStat.swap.total) }}
                </div>
                <div>
                    <strong>{{ t('system.usage') }}:</strong> {{ formatSize(sysStat.swap.used) }}
                </div>
            </div>
        </div>
        <div class="px-4 py-2 border border-primary">
            <div class="text-xl">
                {{ t('system.network') }} <span v-if="sysStat.network" class="fs-6">{{ sysStat.network?.name }}</span>
            </div>
            <div class="grid grid-cols-2 gap-2">
                <div>
                    <strong style="color: var(--system-chart-received)">{{ t('system.in') }}:</strong>
                    {{ ' ' }}
                    <span class="whitespace-nowrap tabular-nums">
                        {{ latest?.received == null ? '—' : `${formatSize(latest.received)}/s` }}
                    </span>
                </div>
                <div>
                    <strong style="color: var(--system-chart-sent)">{{ t('system.out') }}:</strong>
                    {{ ' ' }}
                    <span class="whitespace-nowrap tabular-nums">
                        {{ latest?.sent == null ? '—' : `${formatSize(latest.sent)}/s` }}
                    </span>
                </div>
                <div>{{ formatSize(sysStat.network?.total_in) }}</div>
                <div>{{ formatSize(sysStat.network?.total_out) }}</div>
            </div>
            <SystemHistoryChart
                :history="history"
                :series="['received', 'sent']"
                :maximum="networkMaximum"
                :label="t('system.network')"
            />
        </div>
        <div v-if="sysStat.storage?.path" class="px-4 py-2 border border-primary">
            <div class="text-xl">{{ t('system.storage') }}</div>

            <div v-if="sysStat.storage" class="grid grid-cols-2 gap-2">
                <div v-if="sysStat.storage" class="col-span-2">
                    <strong>{{ t('system.device') }}:</strong> {{ sysStat.storage?.path }}
                </div>
                <div>
                    <strong>{{ t('system.size') }}:</strong> {{ formatSize(sysStat.storage?.total) }}
                </div>
                <div>
                    <strong>{{ t('system.free') }}:</strong> {{ formatSize(sysStat.storage?.free) }}
                </div>
            </div>
        </div>
        <div v-else class="px-4 py-2 border border-primary" />
    </div>
</template>
