<script setup lang="ts">
import SourceOptionsEditor from '@/components/config/SourceOptionsEditor.vue'
import dayjs from 'dayjs'
import customParseFormat from 'dayjs/plugin/customParseFormat.js'
import LocalizedFormat from 'dayjs/plugin/localizedFormat.js'
import timezone from 'dayjs/plugin/timezone.js'
import utc from 'dayjs/plugin/utc.js'
import 'dayjs/locale/de'
import 'dayjs/locale/en'
import 'dayjs/locale/es'
import 'dayjs/locale/pt-br'
import 'dayjs/locale/ru'

import { VueDatePicker } from '@vuepic/vue-datepicker'
import { de, enUS, ptBR, ru, zhCN } from 'date-fns/locale'
import '@vuepic/vue-datepicker/dist/main.css'

import { computed, ref, onBeforeMount, onBeforeUnmount, onMounted, watch } from 'vue'
import { onBeforeRouteLeave, onBeforeRouteUpdate, useRoute } from 'vue-router'
import { cloneDeep } from 'es-toolkit/object'
import { isEqual } from 'es-toolkit/predicate'
import { useI18n } from 'vue-i18n'
import { storeToRefs } from 'pinia'
import { useHead } from '@unhead/vue'

dayjs.extend(customParseFormat)
dayjs.extend(LocalizedFormat)
dayjs.extend(timezone)
dayjs.extend(utc)

import PlaylistTable from '@/components/playlist/PlaylistTable.vue'
import ClipTrimPreview from '@/components/player/ClipTrimPreview.vue'
import PlaylistGraphicsEditor from '@/components/graphics/PlaylistGraphicsEditor.vue'
import GenericModal from '@/components/utils/GenericModal.vue'
import FileBrowserModal from '@/components/utils/FileBrowserModal.vue'
import PlaylistGenerator from '@/components/player/PlaylistGenerator.vue'
import VideoPlayer from '@/components/utils/VideoPlayer.vue'
import TimePicker from '@/components/utils/TimePicker.vue'
import SvgIcon from '@/components/utils/SvgIcon.vue'

import { AuthFetchError, authFetch } from '@/composables/authFetch'
import { browseChannelPaths } from '@/composables/fileBrowser'
import { evenlySpacedCuts, maxClipCuts, validClipCuts } from '@/composables/clipSplit'
import { stringFormatter, playlistOperations } from '@/composables/helper'
import { createFilePreviewUrl, storagePreviewPath } from '@/composables/fileAccess'
import { broadcastPosition } from '@/composables/livePlaylistSchedule'
import { hasPlaylistGraphics } from '@/composables/playlistGraphics'
import { maxRepeatedPlaylistEntries, repeatedPlaylistSize } from '@/composables/playlistRepeat'
import { randomId } from '@/composables/randomId'
import { blockInsertionIndex } from '@/composables/scheduleCatalog'
import type { CatalogFile } from '@/composables/useMediaCatalog'
import { useAuth } from '@/stores/auth'
import { useIndex } from '@/stores/index'
import { useConfig } from '@/stores/config'
import { useMedia } from '@/stores/media'
import { usePlaylist } from '@/stores/playlist'

const { locale, t } = useI18n()
const props = defineProps<{
    schedule?: boolean
    referenceOpen?: boolean
    insertCatalog?: (files: CatalogFile[], index: number) => string[] | undefined
}>()
const emit = defineEmits<{ replaceCatalog: [uid: string] }>()
const route = useRoute()
const database = computed(() => configStore.playout.playlist.database === true)
const { mediaType } = stringFormatter()
const { processPlaylist, genUID } = playlistOperations()

const authStore = useAuth()
const configStore = useConfig()
const indexStore = useIndex()
const mediaStore = useMedia()
const playlistStore = usePlaylist()

const { listDate, firstLoad } = storeToRefs(usePlaylist())

const beforeDayStart = ref(false)
const targetDate = ref(dayjs().tz(configStore.timezone).format('YYYY-MM-DD'))
const playlistTable = ref()
const editId = ref(-1)
const importFile = ref<File>()
const importTitle = computed(() => t(database.value ? 'player.importDatabase' : 'player.import'))
const lang = ref()

const showPreviewModal = ref(false)
const showSourceModal = ref(false)
const showImportModal = ref(false)
const showCopyModal = ref(false)
const showDeleteModal = ref(false)
const showPlaylistGenerator = ref(false)

const previewName = ref('')
const previewUrl = ref('')
const previewSource = ref<{ src: string; type: string }>()
const isVideo = ref(false)
const splitCount = ref(0)
const splitTimes = ref<SplitTime[]>([])

const newSource = ref({
    begin: 0,
    title: null,
    in: 0,
    out: 0,
    duration: 0,
    ad: false,
    source: '',
    audio: '',
    uid: '',
} as PlaylistItem)

const sourceBrowserField = ref<'source' | 'audio'>()
const inspectingSource = ref(false)
const graphicsValid = ref(true)
const sourceOptionsValid = ref(true)
const validSplit = computed(
    () =>
        splitCount.value === 0 ||
        (splitCount.value <= maxClipCuts &&
            splitCount.value === splitTimes.value.length &&
            validClipCuts(
                newSource.value.in,
                newSource.value.out,
                splitTimes.value.map((cut) => cut.val),
            )),
)
const hasGraphics = computed(() => hasPlaylistGraphics(newSource.value.graphics))
let sourceInspection: AbortController | undefined
const sourceBrowserPath = computed(() =>
    sourceBrowserField.value ? (newSource.value[sourceBrowserField.value] ?? '') : '',
)

function loadSourcePaths(path: string, initial: boolean, signal: AbortSignal) {
    const channel = configStore.channels[configStore.i]?.id
    if (!channel) throw new Error(t('error.notFound'))
    // Remote sources remain editable as URLs; local browsing starts at storage.
    const source = initial && /^[a-z][a-z0-9+.-]*:\/\//i.test(path) ? '' : path
    return browseChannelPaths(channel, source, initial, signal)
}

async function selectSourcePath(path: string) {
    const field = sourceBrowserField.value
    if (!field) return
    if (field === 'audio') {
        newSource.value.audio = path
        return
    }
    sourceInspection?.abort()
    const controller = new AbortController()
    sourceInspection = controller
    inspectingSource.value = true
    const channel = configStore.channels[configStore.i]?.id
    try {
        const info = await authFetch<{ duration: number }>(`/api/file/${channel}/media-info`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ source: path, input_options: newSource.value.input_options ?? {} }),
            signal: controller.signal,
        })
        if (controller.signal.aborted) return
        newSource.value.source = path
        newSource.value.duration = info.duration
        newSource.value.out = info.duration
        newSource.value.in = 0
        splitCount.value = 0
        splitTimes.value = []
    } catch (reason) {
        if (!controller.signal.aborted)
            indexStore.msgAlert('error', reason instanceof Error ? reason.message : String(reason), 4)
    } finally {
        if (sourceInspection === controller) inspectingSource.value = false
    }
}

function cancelSourceInspection() {
    sourceInspection?.abort()
    inspectingSource.value = false
}
onBeforeUnmount(cancelSourceInspection)

// Editing happens in the browser until the playlist is saved. Ask before a
// navigation, a reload or a closed tab discards it.
function warnBeforeUnload(event: BeforeUnloadEvent) {
    if (playlistStore.hasUnsavedChanges) {
        event.preventDefault()
    }
}

onMounted(() => window.addEventListener('beforeunload', warnBeforeUnload))
onBeforeUnmount(() => window.removeEventListener('beforeunload', warnBeforeUnload))
function confirmDiscard() {
    return !playlistStore.hasUnsavedChanges || window.confirm(t('player.leaveUnsaved'))
}

onBeforeRouteLeave(confirmDiscard)
onBeforeRouteUpdate(
    (to, from) => (to.query.channel === from.query.channel && to.query.date === from.query.date) || confirmDiscard(),
)

function changeDate(date: string | null) {
    if (!date || date === listDate.value || !confirmDiscard()) return
    beforeDayStart.value = false
    firstLoad.value = false
    listDate.value = date
}

watch(
    () => [configStore.channels[configStore.i]?.id, showSourceModal.value],
    () => {
        sourceBrowserField.value = undefined
        cancelSourceInspection()
    },
)

watch([listDate, () => configStore.channels[configStore.i]?.id], () => {
    if (showSourceModal.value) processSource(false)
    showCopyModal.value = false
    showImportModal.value = false
    showPlaylistGenerator.value = false
    showDeleteModal.value = false
    importFile.value = undefined
})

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

useHead({
    title: computed(() => t(props.schedule ? 'schedule.title' : 'button.player')),
    bodyAttrs: {
        class: computed(() => {
            if (showPlaylistGenerator.value) return 'overflow-hidden'

            return ''
        }),
    },
})

function linkedDate() {
    const date = route.query.date
    return props.schedule &&
        !configStore.playout.playlist?.infinit &&
        typeof date === 'string' &&
        dayjs(date, 'YYYY-MM-DD', true).isValid()
        ? date
        : undefined
}

watch(
    () => route.query.date,
    () => {
        const date = linkedDate()
        if (date) {
            beforeDayStart.value = false
            listDate.value = date
        }
    },
)

function selectBroadcastDate() {
    const now = Date.now()
    const start = configStore.playoutSaved.playlist?.startInSec ?? 0
    const { date } = broadcastPosition(now, configStore.timezone, start)

    targetDate.value = dayjs(now).tz(configStore.timezone).format('YYYY-MM-DD')
    const linked = linkedDate()
    beforeDayStart.value = !linked && date !== targetDate.value
    listDate.value = linked ?? date
}

watch(
    () => configStore.playoutConfigChannel,
    (channel) => {
        if (channel === undefined || channel !== configStore.channels[configStore.i]?.id) return

        firstLoad.value = true
        selectBroadcastDate()
    },
)

onBeforeMount(() => {
    if (firstLoad.value || linkedDate()) selectBroadcastDate()

    if (configStore.onetimeInfo && configStore.playout.playlist.infinit) {
        indexStore.msgAlert('warning', t('player.infinitInfo'), 7)
        configStore.onetimeInfo = false
    }
})

function closePlayer() {
    showPreviewModal.value = false
    isVideo.value = false
}

function copiedClips(clips: PlaylistItem[]) {
    const blocks = new Map<string, string>()
    return clips.map((item) => {
        const clip = cloneDeep(item)
        clip.uid = genUID()
        clip.item_id = database.value ? randomId() : undefined
        if (!database.value) {
            delete clip.block_id
            delete clip.block_title
            delete clip.media_file_id
            delete clip.audio_file_id
        } else if (clip.block_id) {
            const id = blocks.get(clip.block_id) ?? randomId()
            blocks.set(clip.block_id, id)
            clip.block_id = id
        }
        return clip
    })
}

function insertClips(clips: PlaylistItem[], index = playlistStore.playlist.length) {
    if (!playlistStore.canEdit || playlistStore.isLoading || !clips.length) return
    if (
        clips.some(
            (clip) =>
                !clip ||
                typeof clip.source !== 'string' ||
                !Number.isFinite(clip.in) ||
                !Number.isFinite(clip.out) ||
                !Number.isFinite(clip.duration) ||
                clip.out <= clip.in,
        )
    )
        return
    const copies = copiedClips(clips)
    const program = [...playlistStore.playlist]
    program.splice(blockInsertionIndex(program, index), 0, ...copies)
    playlistStore.playlist = processPlaylist(listDate.value, program, false)
    return copies.map((clip) => clip.uid)
}

defineExpose({ insertClips })

async function setPreviewData(path: string) {
    const fullPath = storagePreviewPath(path, configStore.channels[configStore.i]?.storage ?? '')

    previewName.value = fullPath.split('/').slice(-1)[0] ?? ''
    showPreviewModal.value = true

    if (path.match(/^http/)) {
        previewUrl.value = path
    } else {
        try {
            previewUrl.value = await createFilePreviewUrl(configStore.channels[configStore.i]?.id, fullPath)
        } catch (error) {
            indexStore.msgAlert('error', error instanceof Error ? error.message : String(error), 5)
            return
        }
    }

    const ext = previewName.value.split('.').slice(-1)[0]?.toLowerCase()

    const fileType =
        mediaType(previewName.value) === 'audio'
            ? `audio/${ext}`
            : mediaType(previewName.value) === 'live'
              ? 'application/x-mpegURL'
              : `video/${ext}`

    if (configStore.playout.storage.extensions.includes(`${ext}`)) {
        isVideo.value = true
        previewSource.value = { src: previewUrl.value, type: fileType }
    } else {
        isVideo.value = false
    }
}

function splitClip() {
    splitTimes.value = evenlySpacedCuts(newSource.value.in, newSource.value.out, splitCount.value).map((val, id) => ({
        id,
        val,
    }))
}

function splitSource(pos: number) {
    if (!playlistStore.canEdit) return
    for (let i = 0; i < splitTimes.value.length; i++) {
        const source = cloneDeep(newSource.value)
        if (i > 0) {
            source.uid = genUID()
            source.item_id = database.value ? randomId() : undefined
        }
        source.out = splitTimes.value[i]?.val ?? 0

        if (i > 0) {
            source.in = splitTimes.value[i - 1]?.val ?? 0
        }

        if (pos === -1) {
            playlistStore.playlist.push(source)
        } else if (i === 0) {
            playlistStore.playlist[pos] = source
        } else {
            playlistStore.playlist.splice(pos + i, 0, source)
        }
    }

    const source = cloneDeep(newSource.value)
    source.uid = genUID()
    source.item_id = database.value ? randomId() : undefined
    source.in = splitTimes.value[splitCount.value - 1]?.val ?? 0

    if (pos === -1) {
        playlistStore.playlist.push(source)
    } else {
        playlistStore.playlist.splice(pos + splitCount.value, 0, source)
    }
}

function processSource(process: boolean) {
    if (!playlistStore.canEdit) return
    if (
        process &&
        (playlistStore.isLoading || inspectingSource.value || !validSplit.value || !sourceOptionsValid.value)
    )
        return
    if (process && (!graphicsValid.value || (splitCount.value > 0 && hasGraphics.value))) {
        indexStore.msgAlert(
            'error',
            t(!graphicsValid.value ? 'graphicsEditor.fixErrors' : 'graphicsEditor.splitHelp'),
            4,
        )
        return
    }
    cancelSourceInspection()
    showSourceModal.value = false

    if (process) {
        const existing = playlistStore.playlist[editId.value]
        if (existing?.source !== newSource.value.source) delete newSource.value.media_file_id
        if (existing?.audio !== newSource.value.audio) delete newSource.value.audio_file_id

        if (splitCount.value > 0) {
            splitSource(editId.value)
        } else if (editId.value === -1) {
            playlistStore.playlist.push(newSource.value)
        } else {
            playlistStore.playlist[editId.value] = newSource.value
        }

        processPlaylist(listDate.value, playlistStore.playlist, false)
    }

    editId.value = -1
    graphicsValid.value = true
    sourceOptionsValid.value = true
    newSource.value = {
        begin: 0,
        title: '',
        in: 0,
        out: 0,
        duration: 0,
        ad: false,
        source: '',
        audio: '',
        uid: genUID(),
    }

    splitCount.value = 0
    splitTimes.value = []
}

function editPlaylistItem(i: number) {
    if (!playlistStore.canEdit) return
    if (playlistStore.isLoading) return
    const item = playlistStore.playlist[i]
    if (!item) return
    editId.value = i
    // Keep optional/future fields and isolate dialog edits until confirmation.
    newSource.value = cloneDeep(item)
    graphicsValid.value = true
    showSourceModal.value = true
}

function loopClips() {
    if (!playlistStore.canEdit) return
    const clips = playlistStore.playlist
    const count = repeatedPlaylistSize(clips, configStore.playlistLength)
    if (count === 'invalid-clip') {
        indexStore.msgAlert('error', t('player.invalidClipRange'), 4)
        return
    }
    if (count === 'limit') {
        indexStore.msgAlert('error', t('player.repeatPlaylistLimit', { max: maxRepeatedPlaylistEntries }), 4)
        return
    }
    if (!count) return

    const tempList: PlaylistItem[] = []
    while (tempList.length < count) {
        tempList.push(...copiedClips(clips.slice(0, count - tempList.length)))
    }
    playlistStore.playlist = processPlaylist(listDate.value, tempList, false)
}

function onFileChange(event: Event) {
    importFile.value = (event.target as HTMLInputElement).files?.[0]
}

// Both operations write directly to the server. Reload the persisted items, ids and revision together.
async function updateStoredPlaylist(write: (channel: number, date: string) => Promise<string>) {
    const channel = configStore.channels[configStore.i]?.id
    if (channel == null || playlistStore.isLoading) return
    if (playlistStore.hasUnsavedChanges) {
        indexStore.msgAlert('warning', t('player.unsavedProgram'), 3)
        return
    }

    const date = listDate.value
    const requestId = playlistStore.playlistRequestId
    const isCurrent = () =>
        requestId === playlistStore.playlistRequestId &&
        channel === configStore.channels[configStore.i]?.id &&
        date === listDate.value

    playlistStore.isLoading = true
    try {
        const message = await write(channel, date)
        if (!isCurrent()) return
        indexStore.msgAlert('success', message, 2)
        if (playlistStore.hasUnsavedChanges) return
        // A failed reload must not leave the previous revision available for editing.
        playlistStore.existingPlaylist = null
        await playlistTable.value?.getPlaylist(true)
    } catch (error) {
        if (isCurrent()) indexStore.msgAlert('error', error instanceof Error ? error.message : String(error), 4)
    } finally {
        if (requestId === playlistStore.playlistRequestId) playlistStore.isLoading = false
    }
}

function importPlaylist(confirmed: boolean) {
    showImportModal.value = false
    const file = importFile.value
    importFile.value = undefined
    if (!confirmed || !file || !playlistStore.canEdit) return

    const formData = new FormData()
    formData.append(file.name, file)
    return updateStoredPlaylist((channel, date) =>
        authFetch<string>(`/api/file/${channel}/import?file=${encodeURIComponent(file.name)}&date=${date}`, {
            method: 'PUT',
            headers: authStore.authHeader,
            body: formData,
        }),
    )
}

function generatePlaylist(body: BodyObject) {
    if (!configStore.permissions?.playlists.write) return
    return updateStoredPlaylist(async (channel, date) => {
        await authFetch(`/api/playlist/${channel}/generate/${date}`, {
            method: 'POST',
            headers: { ...configStore.contentType, ...authStore.authHeader },
            body: JSON.stringify(body),
        })
        return t('player.generateDone')
    })
}

const inputOptionFailure = ref<{ channel?: number; date: string; clip: PlaylistItem; detail: string }>()
let playlistSaveRequest = 0

const inputOptionError = computed(() => {
    const failure = inputOptionFailure.value
    if (!failure || failure.channel !== configStore.channels[configStore.i]?.id || failure.date !== listDate.value) {
        return undefined
    }

    const clip = playlistStore.playlist.find((item) => item.uid === failure.clip.uid)
    if (clip?.source === failure.clip.source && isEqual(clip.input_options, failure.clip.input_options)) {
        return { uid: clip.uid, detail: failure.detail }
    }

    return undefined
})

async function savePlaylist(save: boolean) {
    showCopyModal.value = false

    if (save && !playlistStore.isLoading) {
        if (playlistStore.playlist.length === 0) {
            return
        }

        const channel = configStore.channels[configStore.i]
        const date = targetDate.value
        const editorDate = listDate.value
        if (date === editorDate && !playlistStore.canEdit) return
        const target = playlistStore.existingPlaylist
        const update = date === editorDate
        if (database.value && update) {
            for (const item of playlistStore.playlist) item.item_id ??= randomId()
        }
        const snapshot = cloneDeep(playlistStore.playlist)
        const clips = update ? cloneDeep(snapshot) : copiedClips(snapshot)
        const saveList = database.value ? clips : processPlaylist(editorDate, clips, true)
        const blocks = new Map<string, string>()
        if (database.value) {
            for (const item of saveList) {
                if (item.block_id && item.block_title) blocks.set(item.block_id, item.block_title)
                delete item.block_title
            }
        }
        const request = ++playlistSaveRequest
        inputOptionFailure.value = undefined

        await authFetch<string | { revision: string }>(`/api/playlist/${channel?.id}`, {
            method: 'POST',
            headers: { ...configStore.contentType, ...authStore.authHeader },
            body: JSON.stringify({
                channel: channel?.name,
                date,
                program: saveList,
                ...(database.value && {
                    blocks: Array.from(blocks, ([id, title]) => ({ id, title })),
                    revision: update ? (target?.revision ?? null) : null,
                }),
            }),
        })
            .then((response) => {
                indexStore.msgAlert('success', typeof response === 'string' ? response : t('mediaLibrary.saved'), 2)

                if (
                    date === editorDate &&
                    listDate.value === editorDate &&
                    configStore.channels[configStore.i]?.id === channel?.id
                ) {
                    playlistStore.existingPlaylist = {
                        channel: channel?.id,
                        date,
                        exists: true,
                        revision: typeof response === 'string' ? undefined : response.revision,
                    }
                    playlistStore.markSaved(snapshot)
                }
            })
            .catch((e: any) => {
                if (
                    request === playlistSaveRequest &&
                    e instanceof AuthFetchError &&
                    e.data &&
                    typeof e.data === 'object' &&
                    'code' in e.data &&
                    e.data.code === 'invalid_input_options' &&
                    'clip_index' in e.data &&
                    typeof e.data.clip_index === 'number' &&
                    Number.isInteger(e.data.clip_index) &&
                    'detail' in e.data &&
                    typeof e.data.detail === 'string'
                ) {
                    const clip = snapshot[e.data.clip_index]
                    if (clip)
                        inputOptionFailure.value = {
                            channel: channel?.id,
                            date: editorDate,
                            clip,
                            detail: e.data.detail,
                        }
                }

                if (e.status === 409) {
                    indexStore.msgAlert('warning', e.message, 2)
                } else {
                    indexStore.msgAlert('error', e, 4)
                }
            })
    }
}

async function exportPlaylist() {
    const channel = configStore.channels[configStore.i]?.id
    if (!channel || !playlistStore.existingPlaylist?.exists) return
    const query = new URLSearchParams({ date: listDate.value, portable: 'true' })
    try {
        const data = await authFetch<Playlist>(`/api/playlist/${channel}?${query}`)
        const url = URL.createObjectURL(new Blob([JSON.stringify(data, null, 2)], { type: 'application/json' }))
        const link = document.createElement('a')
        link.href = url
        link.download = `${data.date}.json`
        link.click()
        setTimeout(() => URL.revokeObjectURL(url), 1000)
    } catch (reason) {
        indexStore.msgAlert('error', String(reason), 4)
    }
}

async function deletePlaylist(del: boolean) {
    if (!configStore.permissions?.playlists.delete) return
    showDeleteModal.value = false

    const channel = configStore.channels[configStore.i]?.id
    if (!del || channel == null || playlistStore.isLoading) return

    const date = listDate.value
    const requestId = playlistStore.playlistRequestId
    const isCurrentDeletion = () =>
        requestId === playlistStore.playlistRequestId &&
        configStore.channels[configStore.i]?.id === channel &&
        listDate.value === date

    playlistStore.isLoading = true
    try {
        await playlistStore.deletePlaylist(channel, date)
        if (isCurrentDeletion()) {
            playlistStore.playlist = []
            playlistStore.existingPlaylist = { channel, date, exists: false }
            playlistStore.markSaved()
            indexStore.msgAlert('warning', t('player.deleteSuccess'), 2)
        }
    } catch (error) {
        if (isCurrentDeletion()) indexStore.msgAlert('error', String(error), 4)
    } finally {
        if (requestId === playlistStore.playlistRequestId) playlistStore.isLoading = false
    }
}
</script>
<template>
    <div
        class="media-ui workspace-controls flex h-[calc(100dvh-3.25rem)] min-h-0 flex-col gap-4 bg-base-100 p-3 md:p-4 xl:p-5"
    >
        <slot name="monitor" />
        <div
            v-if="configStore.playout.processing.mode === 'playlist'"
            class="flex shrink-0 flex-wrap items-center justify-between gap-2"
        >
            <div class="flex flex-wrap items-center gap-2">
                <h1 class="text-lg font-semibold tracking-tight">
                    {{ t(schedule ? 'schedule.title' : 'config.playlist') }}
                </h1>
                <div v-if="firstLoad && beforeDayStart" class="text-warning flex-none flex justify-end">
                    <div class="tooltip tooltip-right tooltip-warning" :data-tip="t('player.dateYesterday')">
                        <SvgIcon name="warning" />
                    </div>
                </div>
            </div>
            <slot name="tools" />
            <div class="ms-auto flex min-w-0 flex-wrap items-center justify-end gap-1">
                <VueDatePicker
                    v-if="!configStore.playout.playlist.infinit"
                    :model-value="listDate"
                    :hide-navigation="['time']"
                    :action-row="{ showCancel: false, showSelect: false, showPreview: false }"
                    :formats="{ day: 'dd', input: 'EEEE dd. LLL yyyy' }"
                    :time-config="{ enableTimePicker: false }"
                    model-type="yyyy-MM-dd"
                    auto-apply
                    class="w-60! min-w-0 max-w-full flex-none"
                    :locale="lang"
                    :dark="indexStore.darkMode"
                    :ui="{ input: 'input input-sm text-right pe-3!' }"
                    required
                    @update:model-value="changeDate($event as string | null)"
                />
                <fieldset
                    :disabled="playlistStore.isLoading"
                    class="flex max-w-full shrink-0 flex-wrap justify-end gap-1 [&_i]:text-base"
                >
                    <template v-if="schedule">
                        <button
                            class="btn btn-sm btn-square btn-ghost"
                            :title="t('player.copy')"
                            :disabled="
                                !(configStore.permissions?.playlists.write || configStore.permissions?.playlists.update)
                            "
                            @click="showCopyModal = true"
                        >
                            <i class="bi-files" />
                        </button>
                        <button
                            v-if="!configStore.playout.playlist.infinit"
                            class="btn btn-sm btn-square btn-ghost"
                            :title="t('player.loop')"
                            :disabled="!playlistStore.canEdit"
                            @click="loopClips()"
                        >
                            <i class="bi-view-stacked" />
                        </button>
                        <button
                            class="btn btn-sm btn-square btn-ghost"
                            :title="t('player.remote')"
                            :disabled="!playlistStore.canEdit"
                            @click="showSourceModal = true"
                        >
                            <i class="bi-file-earmark-plus" />
                        </button>
                        <button
                            class="btn btn-sm btn-square btn-ghost"
                            :title="playlistStore.hasUnsavedChanges ? t('player.unsavedProgram') : importTitle"
                            :aria-label="importTitle"
                            :disabled="!playlistStore.canEdit || playlistStore.hasUnsavedChanges"
                            @click="showImportModal = true"
                        >
                            <i class="bi-file-text" />
                        </button>
                        <button
                            class="btn btn-sm btn-square btn-ghost"
                            :title="t(playlistStore.hasUnsavedChanges ? 'player.unsavedProgram' : 'player.generate')"
                            :aria-label="t('player.generate')"
                            :disabled="!configStore.permissions?.playlists.write || playlistStore.hasUnsavedChanges"
                            @click="(mediaStore.getTree('', true), (showPlaylistGenerator = true))"
                        >
                            <i class="bi-sort-down-alt" />
                        </button>
                        <button
                            v-if="database"
                            type="button"
                            class="btn btn-sm btn-square btn-ghost"
                            :title="t('schedule.exportJson')"
                            :aria-label="t('schedule.exportJson')"
                            :disabled="!playlistStore.existingPlaylist?.exists"
                            @click="exportPlaylist"
                        >
                            <i class="bi-box-arrow-up" />
                        </button>
                    </template>
                    <button
                        class="btn btn-sm btn-square btn-ghost"
                        :title="t('player.reset')"
                        :aria-label="t('player.reset')"
                        @click="playlistTable?.getPlaylist(true)"
                    >
                        <i class="bi-arrow-counterclockwise" />
                    </button>
                    <button
                        class="btn btn-sm btn-square btn-primary"
                        :title="t('player.save')"
                        :aria-label="t('player.save')"
                        :disabled="!playlistStore.canEdit"
                        @click=";((targetDate = listDate), savePlaylist(true))"
                    >
                        <i class="bi-download" />
                    </button>
                    <button
                        v-if="schedule"
                        class="btn btn-sm btn-square btn-ghost enabled:text-[light-dark(#be2929,#ff9087)]"
                        :title="t('player.deletePlaylist')"
                        :disabled="!configStore.permissions?.playlists.delete"
                        @click="showDeleteModal = true"
                    >
                        <i class="bi-trash" />
                    </button>
                </fieldset>
            </div>
        </div>
        <div
            v-if="configStore.playout.processing.mode === 'playlist'"
            class="grid min-h-0 flex-1 gap-3"
            :class="
                schedule
                    ? [
                          'grid-rows-[minmax(0,2fr)_minmax(0,3fr)] lg:grid-rows-[minmax(0,1fr)] lg:grid-cols-[minmax(18rem,1fr)_minmax(0,2fr)]',
                          { 'xl:grid-cols-2': referenceOpen },
                      ]
                    : 'grid-cols-1 grid-rows-[minmax(0,1fr)]'
            "
        >
            <slot name="sidebar" />
            <div class="flex min-h-0 min-w-0 flex-col gap-3">
                <slot name="panels" />
                <div class="media-panel min-h-0 flex-1 overflow-hidden">
                    <PlaylistTable
                        ref="playlistTable"
                        :edit-item="editPlaylistItem"
                        :preview="setPreviewData"
                        :input-option-error="inputOptionError"
                        :insert-catalog="insertCatalog"
                        :insert-reference="schedule ? insertClips : undefined"
                        :replace-catalog="schedule && database"
                        @replace-catalog="emit('replaceCatalog', $event)"
                    />
                </div>
            </div>
        </div>
        <p v-else-if="schedule" class="media-panel p-4">{{ t('schedule.playlistMode') }}</p>

        <GenericModal
            max-width="66rem"
            :show="showPreviewModal"
            :title="`${t('media.preview')}: ${previewName}`"
            :hide-buttons="true"
            :modal-action="closePlayer"
        >
            <div class="aspect-video overflow-hidden rounded-xl bg-black flex items-center justify-center">
                <VideoPlayer v-if="isVideo && previewSource" :src="previewSource.src" :type="previewSource.type" />
                <img v-else :src="previewUrl" class="max-h-full object-contain" :alt="previewName" />
            </div>
        </GenericModal>

        <GenericModal :show="showCopyModal" :title="t('player.copyTo')" :modal-action="savePlaylist">
            <VueDatePicker
                v-model="targetDate"
                :clearable="false"
                :hide-navigation="['time']"
                :action-row="{ showCancel: false, showSelect: false, showPreview: false }"
                :formats="{ day: 'dd', input: 'EEEE dd. LLL yyyy' }"
                :time-config="{ enableTimePicker: false }"
                model-type="yyyy-MM-dd"
                auto-apply
                class="w-full"
                :locale="lang"
                :dark="indexStore.darkMode"
                :ui="{ input: 'input input-sm w-full text-right pe-3' }"
                required
            />
        </GenericModal>

        <GenericModal
            max-width="62rem"
            scrollable
            :show="showSourceModal"
            :title="t('player.addEdit')"
            :modal-action="processSource"
            :confirm-disabled="
                playlistStore.isLoading ||
                inspectingSource ||
                !validSplit ||
                !graphicsValid ||
                !sourceOptionsValid ||
                (splitCount > 0 && hasGraphics)
            "
        >
            <div class="w-full">
                <div v-if="inspectingSource" role="status" class="flex justify-center py-2">
                    <span class="loading loading-spinner loading-sm" :aria-label="t('fileBrowser.loading')" />
                </div>
                <fieldset :disabled="inspectingSource" class="grid min-w-0 items-start gap-4 md:grid-cols-2">
                    <div class="media-panel min-w-0 p-3 sm:p-4">
                        <ClipTrimPreview
                            v-if="showSourceModal && !inspectingSource && !sourceBrowserField"
                            v-model:in-point="newSource.in"
                            v-model:out-point="newSource.out"
                            :channel="configStore.channels[configStore.i]?.id"
                            :storage="configStore.channels[configStore.i]?.storage ?? ''"
                            :source="newSource.source"
                        />
                        <fieldset class="fieldset">
                            <legend class="fieldset-legend">{{ t('player.title') }}</legend>
                            <input v-model="newSource.title" type="text" name="source" class="input input-sm w-full" />
                        </fieldset>
                        <fieldset class="fieldset">
                            <legend class="fieldset-legend">{{ t('player.file') }}</legend>
                            <div class="flex gap-2 w-full">
                                <input
                                    v-model="newSource.source"
                                    type="text"
                                    name="source"
                                    class="input input-sm min-w-0 flex-1"
                                />
                                <button
                                    type="button"
                                    class="btn btn-sm btn-square text-(--media-blue)"
                                    :title="t('fileBrowser.title')"
                                    :aria-label="t('fileBrowser.title')"
                                    @click="sourceBrowserField = 'source'"
                                >
                                    <i class="bi-folder2-open" />
                                </button>
                            </div>
                        </fieldset>
                        <fieldset class="fieldset">
                            <legend class="fieldset-legend">{{ t('player.audio') }}</legend>
                            <div class="flex gap-2 w-full">
                                <input
                                    v-model="newSource.audio"
                                    type="text"
                                    name="audio"
                                    class="input input-sm min-w-0 flex-1"
                                    :placeholder="t('player.audioSourcePlaceholder')"
                                />
                                <button
                                    type="button"
                                    class="btn btn-sm btn-square text-(--media-blue)"
                                    :title="t('fileBrowser.title')"
                                    :aria-label="t('fileBrowser.title')"
                                    @click="sourceBrowserField = 'audio'"
                                >
                                    <i class="bi-folder2-open" />
                                </button>
                            </div>
                        </fieldset>
                        <p
                            v-if="
                                inputOptionError &&
                                inputOptionError.uid === newSource.uid &&
                                newSource.source === inputOptionFailure?.clip.source &&
                                isEqual(newSource.input_options, inputOptionFailure?.clip.input_options)
                            "
                            role="alert"
                            class="mt-3 text-sm text-error"
                        >
                            {{ t('sourceOptions.title') }} — {{ inputOptionError.detail }}
                        </p>
                        <SourceOptionsEditor
                            v-if="showSourceModal"
                            v-model="newSource.input_options"
                            @validity="sourceOptionsValid = $event"
                            clip
                            class="mt-3"
                        />
                        <fieldset class="fieldset mt-2 rounded-box w-full">
                            <label class="flex gap-2 items-center text-sm">
                                <input v-model="newSource.ad" type="checkbox" class="checkbox checkbox-sm" />
                                {{ t('player.ad') }}
                            </label>
                        </fieldset>
                    </div>
                    <div class="grid min-w-0 gap-4">
                        <div class="media-panel min-w-0 p-3 sm:p-4">
                            <div class="grid grid-cols-1 gap-x-3 xs:grid-cols-2">
                                <fieldset class="fieldset col-span-full min-w-0 [&>.input]:w-full">
                                    <legend class="fieldset-legend">{{ t('player.duration') }}</legend>
                                    <TimePicker v-model="newSource.duration" />
                                </fieldset>
                                <fieldset class="fieldset min-w-0 [&>.input]:w-full">
                                    <legend class="fieldset-legend">{{ t('player.in') }}</legend>
                                    <TimePicker v-model="newSource.in" />
                                </fieldset>
                                <fieldset class="fieldset min-w-0 [&>.input]:w-full">
                                    <legend class="fieldset-legend">{{ t('player.out') }}</legend>
                                    <TimePicker v-model="newSource.out" />
                                </fieldset>
                            </div>
                            <div class="mt-3 border-t border-(--media-line) pt-3">
                                <h4 class="flex items-center gap-2 font-semibold">
                                    <i class="bi-scissors text-(--media-blue)" />{{ t('player.splitVideo') }}
                                </h4>

                                <fieldset class="fieldset">
                                    <legend class="fieldset-legend">{{ t('player.cuts') }}</legend>
                                    <input
                                        v-model="splitCount"
                                        :disabled="hasGraphics"
                                        type="number"
                                        min="0"
                                        :max="maxClipCuts"
                                        step="1"
                                        class="input input-sm w-full"
                                        @change="splitClip"
                                    />
                                </fieldset>

                                <p v-if="hasGraphics" class="text-sm text-base-content/70">
                                    {{ t('graphicsEditor.splitHelp') }}
                                </p>
                                <div v-for="time in splitTimes" :key="time.id" class="form-control mt-2">
                                    <TimePicker v-model="time.val" />
                                </div>
                                <p v-if="splitCount > maxClipCuts" role="alert" class="mt-2 text-sm text-error">
                                    {{ t('player.tooManyCuts', { max: maxClipCuts }) }}
                                </p>
                                <p v-else-if="!validSplit" role="alert" class="mt-2 text-sm text-error">
                                    {{ t('player.invalidSplitPoints') }}
                                </p>
                            </div>
                        </div>
                        <fieldset :disabled="splitCount > 0" class="media-panel min-w-0 p-3 sm:p-4">
                            <p v-if="splitCount > 0" class="text-sm text-base-content/70">
                                {{ t('graphicsEditor.splitHelp') }}
                            </p>
                            <PlaylistGraphicsEditor
                                v-if="showSourceModal"
                                v-model="newSource.graphics"
                                :duration="Math.max(0, newSource.out - newSource.in)"
                                :load="loadSourcePaths"
                                :channel="configStore.channels[configStore.i]?.id"
                                @validity="graphicsValid = $event"
                            />
                        </fieldset>
                    </div>
                </fieldset>
            </div>
        </GenericModal>

        <FileBrowserModal
            :show="Boolean(sourceBrowserField)"
            :initial-path="sourceBrowserPath"
            path-format="absolute"
            :extensions="configStore.playout.storage.extensions"
            :load="loadSourcePaths"
            @select="selectSourcePath"
            @close="sourceBrowserField = undefined"
        />

        <GenericModal
            :show="showImportModal"
            :title="importTitle"
            :confirm-disabled="!importFile"
            :modal-action="importPlaylist"
        >
            <input
                type="file"
                class="file-input file-input-sm w-full rounded-lg border-(--media-line)"
                :accept="database ? '.json,.txt,.m3u,.m3u8,text/plain' : '.txt,.m3u,.m3u8,text/plain'"
                :aria-label="importTitle"
                @change="onFileChange"
            />
        </GenericModal>

        <GenericModal
            destructive
            :confirm-label="t('player.delete')"
            :show="showDeleteModal"
            :title="t('player.deletePlaylist')"
            :modal-action="deletePlaylist"
        >
            <span>
                {{ t('player.deleteFrom') }} <strong>{{ listDate }}</strong>
            </span>
        </GenericModal>

        <PlaylistGenerator
            v-if="showPlaylistGenerator"
            @close="showPlaylistGenerator = false"
            @generate="generatePlaylist"
        />
    </div>
</template>
