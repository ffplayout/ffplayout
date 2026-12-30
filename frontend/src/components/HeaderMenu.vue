<script setup lang="ts">
import { ref } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { onClickOutside } from '@vueuse/core'

import { useAuth } from '@/stores/auth'
import { useIndex } from '@/stores/index'
import { useConfig } from '@/stores/config'

const { t } = useI18n()
const router = useRouter()
const route = useRoute()

const authStore = useAuth()
const configStore = useConfig()
const indexStore = useIndex()

const menuDropdown = ref<HTMLElement>()
const isOpen = ref(false)
onClickOutside(menuDropdown, () => {
    isOpen.value = false
})

const menuItems = [
    { icon: 'bi-house', label: 'button.home', link: '/' },
    { icon: 'bi-play-circle', label: 'button.player', link: '/player' },
    { icon: 'bi-calendar-week', label: 'schedule.title', link: '/schedule' },
    { icon: 'bi-folder2', label: 'button.media', link: '/media' },
    { icon: 'bi-layers', label: 'graphicsPage.title', link: '/graphics' },
    { icon: 'bi-journal-text', label: 'button.logging', link: '/logging' },
]

function closeOnFocusOut(event: FocusEvent) {
    if (event.relatedTarget instanceof Node && !menuDropdown.value?.contains(event.relatedTarget)) {
        isOpen.value = false
    }
}

async function logout() {
    await authStore.logout()
    await router.push({ name: 'login' })
}

function channelLink(path: string) {
    const channelId = configStore.channels[configStore.i]?.id

    return channelId ? { path, query: { channel: channelId } } : path
}

async function changeChannel(event: Event) {
    const select = event.target as HTMLSelectElement
    const channelId = Number(select.value)
    // Keep the current channel selected until navigation guards allow the change.
    select.value = String(configStore.channels[configStore.i]?.id)

    if (route.name === 'media-file') {
        await router.push({ name: 'media-catalog', query: { channel: channelId } })
        return
    }

    await router.push({ path: route.path, query: { ...route.query, channel: channelId } })
}

function toggleTheme() {
    indexStore.darkMode = !indexStore.darkMode
    localStorage.setItem('theme', indexStore.darkMode ? 'dark' : 'light')
}
</script>
<template>
    <header
        class="media-ui flex h-13 items-center gap-2 border-b border-(--media-line) bg-base-100 px-2 sm:px-4 lg:gap-5"
    >
        <RouterLink
            class="flex shrink-0 items-center gap-2 text-lg font-semibold tracking-tight"
            :to="channelLink('/')"
            :title="t('button.home')"
        >
            <img src="@/assets/images/ffplayout-small.png" alt="ffplayout" width="28" height="28" />
            <span class="hidden sm:inline" aria-hidden="true">ffplayout</span>
        </RouterLink>
        <nav ref="menuDropdown" class="relative" @keydown.esc="isOpen = false" @focusout="closeOnFocusOut">
            <button
                type="button"
                class="nav-item lg:hidden!"
                :aria-label="t('button.menu')"
                :aria-expanded="isOpen"
                aria-controls="primary-links"
                @click="isOpen = !isOpen"
            >
                <i class="bi-list text-lg" />
            </button>
            <div
                id="primary-links"
                class="absolute start-0 top-full mt-2 w-52 rounded-xl border border-(--media-line) bg-base-100 p-1.5 shadow-lg lg:static lg:mt-0 lg:flex lg:w-auto lg:gap-0.5 lg:border-0 lg:p-0 lg:shadow-none"
                :class="{ hidden: !isOpen }"
            >
                <RouterLink
                    v-for="item in menuItems"
                    :key="item.link"
                    :to="channelLink(item.link)"
                    class="nav-item gap-2 px-2.5"
                    :class="{ active: route.path === item.link || route.path.startsWith(item.link + '/') }"
                    @click="isOpen = false"
                >
                    <i class="text-base" :class="item.icon" aria-hidden="true" />
                    {{ t(item.label) }}
                </RouterLink>
            </div>
        </nav>
        <div class="ms-auto flex min-w-0 items-center gap-0.5">
            <select
                v-if="configStore.channels.length > 1"
                class="select select-sm me-1 min-w-0 max-w-44 truncate rounded-lg border-(--media-line) bg-(--media-surface) shadow-none"
                :aria-label="t('config.channel')"
                :value="configStore.channels[configStore.i]?.id"
                @change="changeChannel"
            >
                <option v-for="channel in configStore.channels" :key="channel.id" :value="channel.id">
                    {{ channel.name }}
                </option>
            </select>
            <RouterLink
                :to="channelLink('/configure')"
                class="nav-item"
                :class="{ active: route.path.startsWith('/configure') }"
                :title="t('button.configure')"
                :aria-label="t('button.configure')"
            >
                <i class="bi-gear" />
            </RouterLink>
            <button
                type="button"
                class="nav-item"
                :title="t('button.theme')"
                :aria-label="t('button.theme')"
                @click="toggleTheme"
            >
                <i :class="indexStore.darkMode ? 'bi-brightness-high' : 'bi-moon'" />
            </button>
            <button
                type="button"
                class="nav-item"
                :title="t('button.logout')"
                :aria-label="t('button.logout')"
                @click="logout"
            >
                <i class="bi-box-arrow-right" />
            </button>
        </div>
    </header>
</template>

<style scoped>
.nav-item {
    display: flex;
    align-items: center;
    min-width: 2.25rem;
    min-height: 2.25rem;
    flex-shrink: 0;
    cursor: pointer;
    border-radius: 0.5rem;
    font-size: var(--text-sm);
    font-weight: 500;
    white-space: nowrap;
    transition: background-color 120ms;
    &:hover {
        background: var(--media-line);
    }
    &.active {
        color: var(--media-blue);
        background: var(--media-selection);
    }
}
button.nav-item,
header > div .nav-item {
    justify-content: center;
    font-size: 1.1rem;
}
</style>
