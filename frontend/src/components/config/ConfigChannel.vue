<script setup lang="ts">
import { ref, onMounted, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRoute, useRouter } from 'vue-router'
import { storeToRefs } from 'pinia'
import dayjs from 'dayjs'
import { isEqual } from 'es-toolkit/predicate'
import { cloneDeep } from 'es-toolkit/object'

import GenericModal from '@/components/utils/GenericModal.vue'
import SvgIcon from '@/components/utils/SvgIcon.vue'

import { authFetch } from '@/composables/authFetch'
import { useAuth } from '@/stores/auth'
import { useIndex } from '@/stores/index'
import { useConfig } from '@/stores/config'
import { useMedia } from '@/stores/media'

const { t } = useI18n()
const route = useRoute()
const router = useRouter()
const authStore = useAuth()
const configStore = useConfig()
const mediaStore = useMedia()
const indexStore = useIndex()
const { i } = storeToRefs(useConfig())

const saved = ref(true)
const channel = ref({} as Channel)
const channelOrig = ref({} as Channel)

onMounted(() => {
    channel.value = cloneDeep(configStore.channels[i.value] ?? ({} as Channel))
    channelOrig.value = cloneDeep(configStore.channels[i.value] ?? ({} as Channel))
})

watch([i], () => {
    if (configStore.channels[i.value]) {
        channel.value = cloneDeep(configStore.channels[i.value] ?? ({} as Channel))
    }
})

function isChanged() {
    if (isEqual(channel.value, channelOrig.value)) {
        saved.value = true
    } else {
        saved.value = false
    }
}

function rmId(path: string) {
    return path.replace(/\/\d+$/, '')
}

function newChannel() {
    channel.value.id = configStore.channels.length + 1
    channel.value.name = `Channel ${channel.value.id}`
    channel.value.preview_url = ''
    channel.value.public = `${rmId(channel.value.public)}/${channel.value.id}`
    channel.value.playlists = `${rmId(channel.value.playlists)}/${channel.value.id}`
    channel.value.storage = `${rmId(channel.value.storage)}/${channel.value.id}`
    channel.value.timezone = dayjs.tz.guess()

    saved.value = false
}

async function addNewChannel() {
    await authFetch<Channel>('/api/channel', {
        method: 'POST',
        headers: { ...configStore.contentType, ...authStore.authHeader },
        body: JSON.stringify(channel.value),
    })
        .then((chl) => {
            configStore.channels.push(cloneDeep(chl as Channel))
            configStore.channelsRaw.push(chl as Channel)
            configStore.configCount = configStore.channels.length
            configStore.selectChannel(chl.id)
            void router.replace({ path: route.path, query: { ...route.query, channel: chl.id } })

            indexStore.msgAlert('success', t('config.updateChannelSuccess'), 2)
        })
        .catch((cause: unknown) => {
            indexStore.msgAlert('error', cause instanceof Error ? cause.message : t('config.updateChannelFailed'), 8)
        })
}

async function updateChannel() {
    await authFetch(`/api/channel/${channel.value.id}`, {
        method: 'PATCH',
        headers: { ...configStore.contentType, ...authStore.authHeader },
        body: JSON.stringify(channel.value),
    })
        .then(() => {
            const oldTimezone = channelOrig.value.timezone
            const currentTimezone = channel.value.timezone

            for (let i = 0; i < configStore.channels.length; i++) {
                if (configStore.channels[i]?.id === channel.value.id) {
                    configStore.channels[i] = cloneDeep(channel.value)
                    break
                }
            }

            for (let i = 0; i < configStore.channelsRaw.length; i++) {
                if (configStore.channelsRaw[i]?.id === channel.value.id) {
                    configStore.channelsRaw[i] = cloneDeep(channel.value)
                    break
                }
            }

            channel.value = cloneDeep(configStore.channels[i.value] ?? ({} as Channel))
            channelOrig.value = cloneDeep(configStore.channels[i.value] ?? ({} as Channel))

            if (oldTimezone !== currentTimezone) {
                configStore.showRestartModal = true
            }

            indexStore.msgAlert('success', t('config.updateChannelSuccess'), 2)
        })
        .catch((cause: unknown) => {
            indexStore.msgAlert('error', cause instanceof Error ? cause.message : t('config.updateChannelFailed'), 8)
        })
}

async function addUpdateChannel() {
    /*
        Save or update channel settings.
    */
    if (!saved.value) {
        saved.value = true

        if (configStore.channels[i.value]?.id !== channel.value.id) {
            await addNewChannel()
        } else {
            await updateChannel()
        }

        await configStore.getPlayoutConfig()
        await configStore.getPlayoutOutputs()
        await configStore.getUserConfig()
        await mediaStore.getTree('')
    }
}

function resetChannel() {
    channel.value = cloneDeep(configStore.channels[i.value] ?? ({} as Channel))
    saved.value = true
}

async function deleteChannel() {
    if (channel.value.id === 1) {
        indexStore.msgAlert('warning', t('config.errorChannelDelete'), 2)
        return
    }

    try {
        await authFetch(`/api/channel/${channel.value.id}`, {
            method: 'DELETE',
            headers: authStore.authHeader,
        })
    } catch {
        indexStore.msgAlert('error', t('config.deleteChannelFailed'), 2)
        return
    }

    await configStore.getChannelConfig()
    const previousChannel = configStore.channels[Math.max(0, i.value - 1)]
    configStore.selectChannel(previousChannel?.id)
    await configStore.getPlayoutConfig()
    await configStore.getPlayoutOutputs()
    await configStore.getUserConfig()
    await mediaStore.getTree('')

    const selectedChannel = configStore.channels[configStore.i]?.id
    if (selectedChannel) {
        await router.replace({ path: route.path, query: { ...route.query, channel: selectedChannel } })
    }

    indexStore.msgAlert('success', t('config.deleteChannelSuccess'), 2)
}
</script>
<template>
    <div v-if="channel" class="grid min-w-0 gap-4">
        <div class="flex flex-wrap items-center justify-between gap-3">
            <h1 class="media-title">
                {{ t('config.channelConf') }}
                <span class="text-base font-medium text-base-content/60">#{{ channel.id }}</span>
            </h1>

            <button v-if="authStore.role === 'global_admin'" class="btn btn-sm btn-primary" @click="newChannel()">
                <i class="bi-plus-lg" />{{ t('config.addChannel') }}
            </button>
        </div>
        <div class="media-panel settings-panel grid gap-x-4 gap-y-1 sm:grid-cols-2">
            <fieldset class="fieldset" :class="{ 'sm:col-span-2': authStore.role !== 'global_admin' }">
                <legend class="fieldset-legend">{{ t('config.name') }}</legend>
                <input
                    v-model="channel.name"
                    type="text"
                    name="name"
                    :placeholder="t('config.typeHere')"
                    class="input input-sm w-full"
                    @keyup="isChanged"
                    :disabled="authStore.role === 'user'"
                />
            </fieldset>

            <fieldset v-if="authStore.role === 'global_admin'" class="fieldset">
                <legend class="fieldset-legend">{{ t('config.timezone') }}</legend>
                <select v-model="channel.timezone" class="select select-sm w-full" @change="isChanged">
                    <option v-for="zone in Intl.supportedValuesOf('timeZone')" :key="zone" :value="zone">
                        {{ zone }}
                    </option>
                </select>
            </fieldset>
            <fieldset class="fieldset sm:col-span-2">
                <legend class="fieldset-legend">{{ t('config.previewUrl') }}</legend>
                <input
                    v-model="channel.preview_url"
                    type="text"
                    name="preview_url"
                    :placeholder="t('config.previewUrlAuto')"
                    class="input input-sm w-full"
                    @keyup="isChanged"
                    :disabled="authStore.role === 'user'"
                />
            </fieldset>

            <fieldset class="fieldset sm:col-span-2">
                <legend class="fieldset-legend">{{ t('config.extensions') }}</legend>
                <input
                    v-model="channel.extra_extensions"
                    type="text"
                    name="extra_extensions"
                    class="input input-sm w-full"
                    @keyup="isChanged"
                    :disabled="authStore.role === 'user'"
                />
            </fieldset>
        </div>
        <section v-if="authStore.role === 'global_admin'" class="media-panel settings-panel grid gap-1">
            <h2 class="settings-heading"><i class="bi-folder2" aria-hidden="true" />{{ t('config.storage') }}</h2>
            <div v-if="configStore.playout.storage.shared_storage" class="text-sm font-semibold text-warning">
                <p>
                    <SvgIcon name="warning" classes="inline mr-2" />
                    <span>{{ t('config.sharedStorage') }}</span>
                </p>
            </div>
            <fieldset class="fieldset">
                <legend class="fieldset-legend">{{ t('config.publicPath') }}</legend>
                <input
                    v-model="channel.public"
                    type="text"
                    name="public"
                    class="input input-sm w-full"
                    @keyup="isChanged"
                />
            </fieldset>

            <fieldset class="fieldset">
                <legend class="fieldset-legend">{{ t('config.playlistPath') }}</legend>
                <input
                    v-model="channel.playlists"
                    type="text"
                    name="playlists"
                    class="input input-sm w-full"
                    @keyup="isChanged"
                />
            </fieldset>

            <fieldset class="fieldset">
                <legend class="fieldset-legend">{{ t('config.storagePath') }}</legend>
                <input
                    v-model="channel.storage"
                    type="text"
                    name="storage"
                    class="input input-sm w-full"
                    @keyup="isChanged"
                />
            </fieldset>
        </section>

        <div v-if="authStore.role !== 'user'" class="settings-actions">
            <button class="btn btn-sm btn-primary" @click="addUpdateChannel()">
                <i v-if="!saved" class="bi-circle-fill text-[8px]" aria-hidden="true" />
                {{ t('config.save') }}
            </button>
            <button
                v-if="authStore.role === 'global_admin' && configStore.channels.length > 1 && channel.id > 1 && saved"
                class="btn btn-sm btn-ghost text-error ms-auto"
                @click="deleteChannel()"
            >
                {{ t('config.delete') }}
            </button>
            <button
                v-if="!saved"
                class="btn btn-sm btn-square btn-ghost"
                :title="t('graphicsPage.resetEdits')"
                :aria-label="t('graphicsPage.resetEdits')"
                @click="resetChannel()"
            >
                <i class="bi-arrow-repeat" />
            </button>
        </div>
        <GenericModal
            :title="t('config.restartTile')"
            :text="t('config.restartText')"
            :show="configStore.showRestartModal"
            :modal-action="configStore.restart"
        />
    </div>
</template>
