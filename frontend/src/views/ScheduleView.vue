<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import PlaylistWorkspace from '@/components/playlist/PlaylistWorkspace.vue'
import ScheduleContinuation from '@/components/schedule/ScheduleContinuation.vue'
import ScheduleLibrary from '@/components/schedule/ScheduleLibrary.vue'
import ScheduleReference from '@/components/schedule/ScheduleReference.vue'
import ScheduleTemplates from '@/components/schedule/ScheduleTemplates.vue'
import { catalogSource, validCatalogPath } from '@/composables/scheduleCatalog'
import type { CatalogFile } from '@/composables/useMediaCatalog'
import { useConfig } from '@/stores/config'
import { useIndex } from '@/stores/index'
import { usePlaylist } from '@/stores/playlist'

const { t } = useI18n()
const workspace = ref<InstanceType<typeof PlaylistWorkspace>>()
const configStore = useConfig()
const indexStore = useIndex()
const playlistStore = usePlaylist()
const listDate = computed(() => playlistStore.listDate)
const database = computed(() => configStore.playout.playlist.database === true)
const channel = computed(() => configStore.channels[configStore.i]?.id)
const showReference = ref(false)
const referenceOpen = computed(() => showReference.value && !configStore.playout.playlist.infinit)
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
    showReference.value = false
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
                  duration,
                  warnings: undefined,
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
        :reference-open="referenceOpen"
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
            <div class="flex min-h-0 min-w-0 gap-2">
                <button
                    v-if="!configStore.playout.playlist.infinit"
                    type="button"
                    class="btn btn-ghost btn-sm btn-square self-center"
                    :aria-expanded="showReference"
                    :aria-label="t('schedule.reference')"
                    :title="t('schedule.reference')"
                    @click="showReference = !showReference"
                >
                    <i :class="showReference ? 'bi-chevron-left' : 'bi-chevron-right'" aria-hidden="true" />
                </button>
                <ScheduleReference
                    v-if="referenceOpen"
                    class="min-w-0 flex-1 xl:w-1/2 xl:flex-none"
                    :channel="channel"
                    :date="listDate"
                    :start="configStore.playout.playlist.startInSec"
                    :editable="playlistStore.canEdit && !playlistStore.isLoading"
                    @add="workspace?.insertClips($event)"
                />
                <ScheduleLibrary
                    class="flex-1"
                    :class="{ 'max-xl:hidden': referenceOpen }"
                    :editable="playlistStore.canEdit && !playlistStore.isLoading"
                    :replacement="replacementClip?.title || replacementClip?.source"
                    @replace="replaceCatalogFile"
                    @cancel-replace="replacement = undefined"
                />
            </div>
        </template>
        <template #panels>
            <div
                v-if="!configStore.playout.playlist.infinit && (openedTemplates || showContinuation)"
                v-show="showTemplates || showContinuation"
                class="flex max-h-[55%] shrink-0 flex-col gap-3 overflow-y-auto [&>*]:shrink-0"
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
