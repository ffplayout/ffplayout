<script setup lang="ts">
import dayjs from 'dayjs'
import customParseFormat from 'dayjs/plugin/customParseFormat.js'
import LocalizedFormat from 'dayjs/plugin/localizedFormat.js'
import timezone from 'dayjs/plugin/timezone.js'
import utc from 'dayjs/plugin/utc.js'
import { computed, nextTick, ref, onMounted, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useHead } from '@unhead/vue'
import { VueDatePicker } from '@vuepic/vue-datepicker'
import { de, enUS, ptBR, ru, zhCN } from 'date-fns/locale'
import '@vuepic/vue-datepicker/dist/main.css'

import 'dayjs/locale/de'
import 'dayjs/locale/en'
import 'dayjs/locale/es'
import 'dayjs/locale/pt-br'
import 'dayjs/locale/ru'

dayjs.extend(customParseFormat)
dayjs.extend(LocalizedFormat)
dayjs.extend(timezone)
dayjs.extend(utc)

import { authFetch, authFetchRaw } from '@/composables/authFetch'
import { sanitizeLogHtml } from '@/composables/logHtml'
import { useAuth } from '@/stores/auth'
import { useConfig } from '@/stores/config'
import { useIndex } from '@/stores/index'

const { locale, t } = useI18n()
const indexStore = useIndex()

useHead({
    title: computed(() => t('button.logging')),
})

const authStore = useAuth()
const configStore = useConfig()
const channelId = computed(() => configStore.channels[configStore.i]?.id)
const currentLog = ref('')
const loading = ref(false)
const failed = ref(false)
const listDate = ref(dayjs().tz(configStore.timezone).format('YYYY-MM-DD'))
let logRequest = 0
const lang = ref()

const errorLevel = ref(localStorage.getItem('error_level') || 'INFO')

switch (locale.value) {
    case 'de':
        lang.value = de
        break
    case 'pt-br':
        lang.value = ptBR
        break
    case 'ru':
        lang.value = ru
        break
    case 'zh':
        lang.value = zhCN
        break
    default:
        lang.value = enUS
}

onMounted(async () => {
    await getLog()
})

watch(
    [channelId, () => configStore.timezone],
    () => {
        listDate.value = dayjs().tz(configStore.timezone).format('YYYY-MM-DD')
        currentLog.value = ''
    },
    { flush: 'sync' },
)
watch([listDate, channelId, () => configStore.timezone], () => {
    void getLog()
})

watch(errorLevel, (newValue) => {
    localStorage.setItem('error_level', newValue)
})

const visibleLog = computed(() => filterLogsBySeverity(currentLog.value, errorLevel.value))

function scrollTo() {
    const parent = document.getElementById('log-container')
    const child = document.getElementById('log-content')

    if (child && parent) {
        parent.scrollTop = child.scrollHeight
    }
}

function filterLogsBySeverity(logString: string, minSeverity: string): string {
    const minLevel = indexStore.severityLevels[minSeverity] || 0
    const logLines = logString.trim().split(/\r?\n/)

    const filteredLogs = logLines.filter((log) => {
        const match = log.match(/\[ ?(DEBUG|INFO|WARN|ERROR|FATAL)\]/)

        if (match) {
            const logLevel = match[1]
            if (logLevel && indexStore.severityLevels[logLevel] !== undefined) {
                return indexStore.severityLevels[logLevel] >= minLevel
            }
            return true
        }
        return true
    })
    return sanitizeLogHtml(filteredLogs.join('\n'))
}

async function getLog() {
    const request = ++logRequest
    const channel = channelId.value
    const zone = configStore.timezone
    let date = listDate.value

    failed.value = false
    loading.value = channel !== undefined
    if (channel === undefined) return
    if (date === dayjs().tz(zone).format('YYYY-MM-DD')) {
        date = ''
    }

    await authFetch<string>(`/api/log/${channel}?date=${date}&timezone=${encodeURIComponent(zone)}`, {
        method: 'GET',
        headers: authStore.authHeader,
        responseType: 'text',
    })
        .then((data) => {
            if (request !== logRequest) return
            currentLog.value = data

            nextTick(() => {
                scrollTo()
            })
        })
        .catch(() => {
            if (request !== logRequest) return
            currentLog.value = ''
            failed.value = true
        })
        .finally(() => {
            if (request === logRequest) loading.value = false
        })
}

async function downloadLog() {
    const id = configStore.channels[configStore.i]?.id
    let date = listDate.value

    if (date === dayjs().tz(configStore.timezone).format('YYYY-MM-DD')) {
        date = ''
    }

    const response = await authFetchRaw(
        `/api/log/${id}?date=${date}&timezone=${encodeURIComponent(configStore.timezone)}&download=true`,
        {
            method: 'GET',
            headers: authStore.authHeader,
        },
    )

    if (!response.ok) {
        indexStore.msgAlert('error', await response.text(), 7)
        return
    }

    if (date) {
        date = `_${date}`
    }

    const blob = await response.blob()
    const url = URL.createObjectURL(blob)
    const link = document.createElement('a')

    link.href = url
    link.download = `ffplayout_${id}${date}.log`
    document.body.appendChild(link)
    link.click()
    document.body.removeChild(link)
    URL.revokeObjectURL(url)
}
</script>
<template>
    <div
        class="media-ui workspace-controls flex h-[calc(100dvh-52px)] flex-col gap-4 bg-base-100 px-3 py-4 sm:px-6 md:py-6 lg:px-8"
    >
        <div class="flex flex-wrap items-center gap-2">
            <h1 class="media-title me-auto">{{ t('button.logging') }}</h1>
            <div class="order-last flex w-full items-center gap-2 sm:order-none sm:w-auto">
                <select
                    v-model="errorLevel"
                    class="select select-sm w-24 border-(--media-line)"
                    :aria-label="t('log.level')"
                    :title="t('log.level')"
                >
                    <option v-for="(_, value) in indexStore.severityLevels" :key="value" :value="value">
                        {{ value }}
                    </option>
                </select>
                <VueDatePicker
                    v-model="listDate"
                    :clearable="false"
                    :hide-navigation="['time']"
                    :action-row="{ showCancel: false, showSelect: false, showPreview: false }"
                    :formats="{ day: 'dd', input: 'EEE dd. LLL yyyy' }"
                    :time-config="{ enableTimePicker: false }"
                    model-type="yyyy-MM-dd"
                    auto-apply
                    class="min-w-0 sm:w-48!"
                    :locale="lang"
                    :dark="indexStore.darkMode"
                    :ui="{ input: 'input input-sm! w-full! text-right pe-3!' }"
                    required
                />
            </div>
            <div class="flex gap-2">
                <button
                    class="btn btn-sm btn-square btn-ghost text-base"
                    :disabled="loading"
                    :title="t('log.reload')"
                    :aria-label="t('log.reload')"
                    @click="getLog()"
                >
                    <i :class="loading ? 'loading loading-spinner loading-xs' : 'bi-arrow-clockwise'" />
                </button>
                <button
                    class="btn btn-sm btn-square btn-primary text-base"
                    :title="t('log.download')"
                    :aria-label="t('log.download')"
                    @click="downloadLog"
                >
                    <i class="bi-download" />
                </button>
            </div>
        </div>
        <div id="log-container" class="media-panel min-h-0 flex-1 overflow-auto p-4" :aria-busy="loading">
            <div
                v-if="visibleLog"
                id="log-content"
                class="whitespace-pre-wrap wrap-anywhere sm:whitespace-pre font-mono text-[13px] leading-relaxed"
                v-html="visibleLog"
            />
            <p
                v-else
                class="flex h-full flex-col items-center justify-center gap-2 text-sm text-base-content/70"
                role="status"
            >
                <i
                    class="text-xl"
                    :class="failed ? 'bi-exclamation-triangle text-warning' : 'bi-journal-text text-(--media-blue)'"
                />
                {{ t(loading ? 'fileBrowser.loading' : failed ? 'log.failed' : 'log.empty') }}
            </p>
        </div>
    </div>
</template>
<style>
#log-content {
    & .log-gray {
        color: light-dark(#60676f, #a5a9ae);
    }
    & .log-number {
        color: light-dark(#835604, #e2c317);
    }
    & .log-addr {
        color: light-dark(#83167e, #dda0da);
        font-weight: 500;
    }
    & .log-cmd,
    & .level-debug {
        color: var(--media-blue);
    }
    & .level-info {
        color: light-dark(#187139, #8ae234);
    }
    & .level-warning {
        color: light-dark(#904b00, #ffae57);
    }
    & .level-error,
    & .level-fatal {
        color: light-dark(#b90202, #ff9087);
    }
    & .level-fatal {
        font-weight: 700;
    }
    & .log-decoder,
    & .log-encoder,
    & .log-server,
    & .log-validate {
        color: light-dark(#00717b, #5cddeb);
    }
}
</style>
