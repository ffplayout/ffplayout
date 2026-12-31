<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import PlaylistWorkspace from '@/components/playlist/PlaylistWorkspace.vue'
import ScheduleContinuation from '@/components/schedule/ScheduleContinuation.vue'
import ScheduleLibrary from '@/components/schedule/ScheduleLibrary.vue'
import ScheduleReference from '@/components/schedule/ScheduleReference.vue'
import ScheduleTemplates from '@/components/schedule/ScheduleTemplates.vue'
import { stringFormatter } from '@/composables/helper'
import { catalogSource, validCatalogPath } from '@/composables/scheduleCatalog'
import type { CatalogFile } from '@/composables/useMediaCatalog'
import { useConfig } from '@/stores/config'
import { useIndex } from '@/stores/index'
import { usePlaylist } from '@/stores/playlist'

const { t } = useI18n()
const { clipName } = stringFormatter()
const workspace = ref<InstanceType<typeof PlaylistWorkspace>>()
const configStore = useConfig()
const indexStore = useIndex()
const playlistStore = usePlaylist()
const listDate = computed(() => playlistStore.listDate)
const database = computed(() => configStore.playout.playlist.database === true)
const channel = computed(() => configStore.channels[configStore.i]?.id)
const sidebarTabs = { catalog: 'mediaLibrary.catalog', reference: 'schedule.reference' } as const
const sidebar = ref<keyof typeof sidebarTabs>('catalog')
const referenceOpen = computed(() => sidebar.value === 'reference' && !configStore.playout.playlist.infinit)
const showContinuation = ref(false)
const showTemplates = ref(false)
const openedTemplates = ref(false)
const replacement = ref<string>()
watch([channel, listDate], () => {
    replacement.value = undefined
})

function toggleTemplates() {
    openedTemplates.value = true
    showTemplates.value = !showTemplates.value
}

function insertCatalogFiles(files: CatalogFile[], index?: number) {
    const clips: PlaylistItem[] = []
    for (const file of files) {
        if (
            !file ||
            typeof file.folder !== 'string' ||
            typeof file.filename !== 'string' ||
            typeof file.name !== 'string' ||
            !Number.isSafeInteger(file.duration_ms) ||
            !file.duration_ms ||
            file.duration_ms <= 0 ||
            file.missing_since != null
        )
            continue
        if (!validCatalogPath(file.folder, file.filename)) continue
        const duration = file.duration_ms / 1000
        clips.push({
            media_file_id: database.value ? file.id : undefined,
            uid: '',
            begin: 0,
            source: catalogSource(file),
            media_name: file.name,
            title: file.name,
            in: 0,
            out: duration,
            duration,
        })
    }
    return workspace.value?.insertClips(clips, index)
}

const replacementClip = computed(() => playlistStore.playlist.find((item) => item.uid === replacement.value))

function replaceFromLibrary(uid: string) {
    replacement.value = uid
    sidebar.value = 'catalog'
}

function replaceCatalogFile(file: CatalogFile) {
    const clip = replacementClip.value
    if (!database.value || !clip || !playlistStore.canEdit || playlistStore.isLoading) return
    const duration = (file.duration_ms ?? 0) / 1000
    if (file.missing_since != null || duration < clip.out || duration <= clip.in) {
        indexStore.msgAlert('warning', t('schedule.trimTooLong'), 4)
        return
    }
    playlistStore.playlist = playlistStore.playlist.map((item) =>
        item.uid === clip.uid
            ? {
                  ...item,
                  source: catalogSource(file),
                  media_file_id: file.id,
                  media_archive_id: undefined,
                  media_name: file.name,
                  title: item.title && item.title === item.media_name ? file.name : item.title,
                  duration,
                  warnings: item.warnings?.filter((warning) => warning === 'missing_audio'),
              }
            : item,
    )
    replacement.value = undefined
}
</script>

<template>
    <PlaylistWorkspace
        ref="workspace"
        schedule
        :insert-catalog="insertCatalogFiles"
        @replace-catalog="replaceFromLibrary"
    >
        <template #tools>
            <div v-if="!configStore.playout.playlist.infinit" class="flex flex-wrap gap-1">
                <button
                    type="button"
                    class="btn btn-sm"
                    :aria-pressed="showContinuation"
                    @click="showContinuation = !showContinuation"
                >
                    <i class="bi-arrow-right-circle" aria-hidden="true" />{{ t('schedule.continue') }}
                </button>
                <button type="button" class="btn btn-sm" :aria-pressed="showTemplates" @click="toggleTemplates">
                    <i class="bi-calendar-week" aria-hidden="true" />{{ t('schedule.weekly.title') }}
                </button>
            </div>
        </template>
        <template #sidebar>
            <aside class="media-panel flex min-h-0 min-w-0 flex-col overflow-hidden">
                <div
                    v-if="!configStore.playout.playlist.infinit"
                    role="group"
                    :aria-label="t('schedule.title')"
                    class="mx-2 mt-2 grid shrink-0 grid-cols-2 gap-0.5 rounded-lg bg-base-300 p-0.5 lg:mx-3 lg:mt-3"
                >
                    <button
                        v-for="(label, tab) in sidebarTabs"
                        :key="tab"
                        type="button"
                        class="cursor-pointer rounded-md px-1 py-1 text-sm leading-tight font-medium text-balance hover:bg-base-100/50 aria-pressed:bg-base-100 aria-pressed:text-(--media-blue) aria-pressed:shadow-sm"
                        :aria-pressed="sidebar === tab"
                        @click="sidebar = tab"
                    >
                        {{ t(label) }}
                    </button>
                </div>
                <h2 v-else class="px-2 pt-2 font-semibold lg:px-3 lg:pt-3">{{ t('mediaLibrary.catalog') }}</h2>
                <ScheduleReference
                    v-if="referenceOpen"
                    :channel="channel"
                    :date="listDate"
                    :start="configStore.playout.playlist.startInSec"
                    :editable="playlistStore.canEdit && !playlistStore.isLoading"
                    @add="workspace?.insertClips($event)"
                />
                <ScheduleLibrary
                    v-show="!referenceOpen"
                    :editable="playlistStore.canEdit && !playlistStore.isLoading"
                    :replacement="replacementClip && clipName(replacementClip)"
                    @replace="replaceCatalogFile"
                    @cancel-replace="replacement = undefined"
                />
            </aside>
        </template>
        <template #panels>
            <div
                v-if="!configStore.playout.playlist.infinit && (openedTemplates || showContinuation)"
                v-show="showTemplates || showContinuation"
                class="flex max-h-[55%] shrink-0 flex-col gap-3 overflow-y-auto *:shrink-0"
            >
                <ScheduleTemplates
                    v-if="openedTemplates"
                    v-show="showTemplates"
                    :date="listDate"
                    :program="playlistStore.playlist"
                    :editable="playlistStore.canEdit && !playlistStore.isLoading"
                    :can-create="configStore.permissions?.playlists.write === true"
                    :can-update="configStore.permissions?.playlists.update === true"
                    :can-delete="configStore.permissions?.playlists.delete === true"
                    @add="workspace?.insertClips($event)"
                />
                <ScheduleContinuation
                    v-if="showContinuation"
                    :date="listDate"
                    :program="playlistStore.playlist"
                    :storage="configStore.channels[configStore.i]?.storage ?? ''"
                    :length="configStore.playout.playlist.lengthInSec"
                    :editable="playlistStore.canEdit && !playlistStore.isLoading"
                    @add="insertCatalogFiles"
                />
            </div>
        </template>
    </PlaylistWorkspace>
</template>
