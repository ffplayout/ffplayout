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
            if (request === logRequest) currentLog.value = ''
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
    <div class="w-full flex flex-col">
        <div class="flex justify-end p-3 h-14">
            <div class="join">
                <select v-model="errorLevel" class="join-item select select-sm w-24">
                    <option
                        v-for="(index, value) in indexStore.severityLevels"
                        :key="index"
                        :value="value"
                        :selected="value === errorLevel"
                    >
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
                    class="max-w-48 border border-base-content/30"
                    :locale="lang"
                    :dark="indexStore.darkMode"
                    :ui="{ input: 'join-item input input-sm! max-w-48! text-right pe-3!' }"
                    required
                />
                <button class="btn btn-sm btn-primary join-item" :title="t('log.reload')" @click="getLog()">
                    <i class="bi-arrow-repeat" />
                </button>
                <button class="btn btn-sm btn-primary join-item" :title="t('log.download')" @click="downloadLog">
                    <i class="bi-download" />
                </button>
            </div>
        </div>
        <div class="px-3 inline-block h-[calc(100vh-140px)] text-[13px]">
            <div id="log-container" class="bg-base-300 h-full font-mono overflow-auto p-3">
                <div id="log-content" class="whitespace-pre" v-html="filterLogsBySeverity(currentLog, errorLevel)" />
            </div>
        </div>
    </div>
</template>
<style>
.log-gray {
    color: #666864;
}

.log-number {
    color: var(--my-yellow);
}

.log-addr {
    color: var(--my-purple);
    font-weight: 500;
}

.log-cmd {
    color: var(--my-blue);
}

.level-info {
    color: var(--my-green);
}

.level-warning {
    color: var(--color-warning);
}

.level-error {
    color: var(--color-error);
}

.level-fatal {
    color: var(--color-error);
    font-weight: 700;
}

.level-debug {
    color: #6e99c7;
}

.log-decoder {
    color: #56efff;
}

.log-encoder {
    color: #45ccee;
}

.log-server {
    color: #23cbdd;
}

.log-validate {
    color: #23cbdd;
}
</style>
