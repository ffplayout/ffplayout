<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { useHead } from '@unhead/vue'

import { locales } from '@/i18n'
import { useConfig } from '@/stores/config'
import SystemStats from '@/components/SystemStats.vue'

const { locale, t } = useI18n()
const configStore = useConfig()

useHead({ title: computed(() => t('system.title')) })

function changeLang(event: Event) {
    locale.value = (event.target as HTMLSelectElement).value
    localStorage.setItem('language', locale.value)
}
</script>

<template>
    <div class="media-ui workspace-controls min-h-[calc(100dvh-52px)] bg-base-100 px-3 py-5 sm:px-6 sm:py-6">
        <div class="mx-auto max-w-4xl">
            <div class="mb-5 flex flex-wrap items-center justify-between gap-3">
                <h1 class="media-title">{{ t('system.title') }}</h1>
                <label class="flex items-center gap-2 text-sm">
                    <i class="bi-globe2 text-(--media-blue)" aria-hidden="true" />
                    <select
                        class="select select-sm w-auto border-(--media-line)"
                        :value="locale"
                        :aria-label="t('system.language')"
                        @change="changeLang"
                    >
                        <option v-for="lang in locales" :key="lang.code" :value="lang.code">{{ lang.name }}</option>
                    </select>
                </label>
            </div>
            <SystemStats v-if="configStore.channels.length > 0" />
        </div>
    </div>
</template>
