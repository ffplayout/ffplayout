<script setup lang="ts">
import { computed, ref, onBeforeMount, onMounted, onUnmounted } from 'vue'
import { RouterView, useRoute } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { useHead } from '@unhead/vue'

import { useIndex } from '@/stores/index'
import { useConfig } from '@/stores/config'

import AlertMsg from '@/components/utils/AlertMsg.vue'
import HeaderMenu from '@/components/HeaderMenu.vue'

const { locale } = useI18n()
const indexStore = useIndex()
const route = useRoute()

const darkThemeMq = window.matchMedia('(prefers-color-scheme: dark)')
const theme = ref(localStorage.getItem('theme'))

const preferDark = computed(() => {
    return theme.value === 'dark' || (!theme.value && darkThemeMq.matches)
})

onBeforeMount(() => {
    indexStore.darkMode = preferDark.value

    darkThemeMq.addEventListener('change', (e) => {
        indexStore.darkMode = e.matches
    })

    window.addEventListener('storage', (e) => {
        if (e.key === 'theme') {
            theme.value = e.newValue
            indexStore.darkMode = preferDark.value
        }
    })
})

useHead({
    htmlAttrs: {
        lang: computed(() => locale.value),
        'data-theme': computed(() => (indexStore.darkMode ? 'ffp-dark' : 'ffp-light')),
    },
})

const showHeader = computed(() => route.meta.showHeader === true)
const configStore = useConfig()
let refreshTimer: ReturnType<typeof setInterval> | undefined

function refreshPermissions() {
    if (showHeader.value && route.name !== 'home' && !document.hidden) {
        void configStore.refreshPermissions().catch(() => {
            // The API still enforces the active permissions if refreshing fails.
        })
    }
}

onMounted(() => {
    window.addEventListener('focus', refreshPermissions)
    refreshTimer = setInterval(refreshPermissions, 30_000)
})
onUnmounted(() => {
    window.removeEventListener('focus', refreshPermissions)
    clearInterval(refreshTimer)
})

const mainClass = computed(() => (showHeader.value ? 'h-[calc(100%-52px)]' : 'h-full'))
</script>
<template>
    <div class="min-h-screen bg-base-200">
        <div v-if="showHeader" class="sticky top-0 z-30">
            <HeaderMenu />
        </div>

        <div
            class="pointer-events-none fixed end-3 top-16 z-50 flex max-h-[calc(100dvh-5rem)] w-[min(30rem,calc(100vw-1.5rem))] flex-col items-end gap-2"
        >
            <div id="catalog-import-notifications" class="contents" />
            <AlertMsg />
        </div>

        <main :class="mainClass">
            <RouterView />
        </main>
    </div>
</template>
