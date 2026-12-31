<script setup lang="ts">
import type { PropType } from 'vue'
import MediaInfoButton from '@/components/MediaInfoButton.vue'
import VirtualList from 'vue-virtual-sortable'

import { computed, ref, shallowRef, nextTick, onBeforeUnmount, onMounted, useId, watch } from 'vue'
import { cloneDeep } from 'es-toolkit/object'
import { isEqual } from 'es-toolkit/predicate'
import { useI18n } from 'vue-i18n'
import { onClickOutside, useElementSize, useMediaQuery, useWindowSize } from '@vueuse/core'
import { storeToRefs } from 'pinia'

import { stringFormatter, playlistOperations } from '@/composables/helper'
import { randomId } from '@/composables/randomId'
import { blockInsertionIndex, catalogDragType, referenceDragType, scheduleRows } from '@/composables/scheduleCatalog'
import type { CatalogFile } from '@/composables/useMediaCatalog'
import { createEditHistory } from '@/composables/editHistory'
import { hasPlaylistGraphics } from '@/composables/playlistGraphics'
import { broadcastPosition, scheduledRowIndex } from '@/composables/livePlaylistSchedule'
import {
    emptySelection,
    movePlaylistRows,
    playlistRowsDragType,
    selectRow,
    touchDragGroup,
} from '@/composables/playlistSelection'
import { useConfig } from '@/stores/config'
import { usePlaylist } from '@/stores/playlist'

const { t } = useI18n()
const warningLabels = {
    missing: 'mediaLibrary.missing',
    missing_audio: 'mediaLibrary.missingAudio',
    trim_too_long: 'schedule.trimTooLong',
} as const
function warningText(warning: keyof typeof warningLabels) {
    return t(warningLabels[warning])
}
const { width } = useWindowSize({ initialWidth: 800 })
const touch = useMediaQuery('(pointer: coarse)')
const configStore = useConfig()
const playlistStore = usePlaylist()
const touchSortable = computed(
    () => touch.value && width.value > 768 && !playlistStore.isLoading && playlistStore.canEdit,
)
const { secToHMS, filename, secondsToTime, clipName } = stringFormatter()
const { processPlaylist, genUID } = playlistOperations()

const playlistContainer = ref<HTMLElement>()
const editor = ref<HTMLElement>()
const sortContainer = ref()
const channelId = computed(() => configStore.channels[configStore.i]?.id)
const channelConfigReady = computed(
    () => channelId.value !== undefined && channelId.value === configStore.playoutConfigChannel,
)
const { currentIndex, listDate, playoutIsRunning, scrollToItem } = storeToRefs(usePlaylist())

const scrollPending = ref(true)
const scrollViewport = computed<HTMLElement | undefined>(() => sortContainer.value?.$el)
const { height: viewportHeight } = useElementSize(scrollViewport)
const activeRowIndex = computed(() => {
    if (!playoutIsRunning.value || !channelConfigReady.value || playlistStore.last_channel !== channelId.value) {
        return -1
    }
    if (playlistStore.ingestRuns && configStore.playoutSaved.processing.mode === 'playlist') {
        return scheduledRowIndex(
            playlistStore.liveScheduledClip,
            configStore.channels[configStore.i]?.id,
            listDate.value,
            playlistStore.playlist,
        )
    }
    const saved = configStore.playoutSaved.playlist
    const activeDate =
        playlistStore.activePlaylistDate ||
        (saved.infinit ? '' : broadcastPosition(Date.now(), configStore.timezone, saved.startInSec ?? 0).date)
    const index = currentIndex.value

    return listDate.value === activeDate &&
        Number.isInteger(index) &&
        index >= 0 &&
        index < playlistStore.playlist.length
        ? index
        : -1
})

const collapsedBlocks = shallowRef(new Set<string>())
const visibleRows = computed(() => scheduleRows(playlistStore.playlist, collapsedBlocks.value))
const activeRowKey = computed(
    () => visibleRows.value.find((row) => row.index <= activeRowIndex.value && activeRowIndex.value < row.end)?.uid,
)

function toggleBlock(id: string) {
    const ids = new Set(collapsedBlocks.value)
    if (!ids.delete(id)) ids.add(id)
    collapsedBlocks.value = ids
}

// The virtual list can receive the scroll request before its row sizes and
// spacer have settled. Keep the request pending until the row is visible.
watch(
    [activeRowKey, () => playlistStore.isLoading, sortContainer, scrollPending, viewportHeight],
    ([key, loading, list, pending, height], _, onCleanup) => {
        if (!key || loading || !list || !pending || height <= 0) return

        let frame: number
        let retry: ReturnType<typeof setTimeout> | undefined

        function locateRow() {
            const viewport = scrollViewport.value
            if (!viewport?.clientHeight) return

            const row = document.getElementById(key!)
            if (row && viewport.contains(row)) {
                const bounds = viewport.getBoundingClientRect()
                const item = row.getBoundingClientRect()
                if (item.top >= bounds.top - 1 && item.bottom <= bounds.bottom + 1) {
                    scrollPending.value = false
                    return
                }

                viewport.scrollTop += item.top - bounds.top
            } else {
                list.scrollToKey(key)
            }

            retry = setTimeout(() => {
                frame = requestAnimationFrame(locateRow)
            }, 100)
        }

        frame = requestAnimationFrame(locateRow)
        onCleanup(() => {
            cancelAnimationFrame(frame)
            clearTimeout(retry)
        })
    },
    { flush: 'post' },
)

const selection = shallowRef(emptySelection())
const blockDialog = ref<HTMLDialogElement>()
const blockNameInput = ref<HTMLInputElement>()
const blockNameLabel = useId()
const blockName = ref('')
onClickOutside(editor, () => {
    if (!blockDialog.value?.open) clearSelection()
})
const clipboard = shallowRef<PlaylistItem[]>([])
const selectedItems = computed(() => playlistStore.playlist.filter((item) => selection.value.keys.has(item.uid)))
const dropGap = ref<number>()
const history = createEditHistory<PlaylistItem[]>()
let lastSnapshot: PlaylistItem[] = []
let scrollFrame: number | undefined
let dragY: number | undefined
let loadTimer: ReturnType<typeof setTimeout> | undefined
let loadGeneration = 0
const touchGroup = { name: touchDragGroup, pull: true, put: true }
const playlistColumns =
    'grid grid-cols-[var(--playlist-start-width)_minmax(0,1fr)_40px_40px_40px] @min-[460px]/playlist:grid-cols-[var(--playlist-start-width)_minmax(0,1fr)_85px_40px_40px_40px] @min-[760px]/playlist:grid-cols-[var(--playlist-start-width)_minmax(0,1fr)_repeat(4,85px)_40px_40px_40px]'

const emit = defineEmits<{ replaceCatalog: [uid: string] }>()
const props = defineProps({
    replaceCatalog: Boolean,
    insertCatalog: Function as PropType<(files: CatalogFile[], index: number) => string[] | undefined>,
    insertReference: Function as PropType<(clips: PlaylistItem[], index: number) => string[] | undefined>,
    inputOptionError: Object as PropType<{ uid: string; detail: string }>,
    editItem: {
        type: Function,
        default() {
            return ''
        },
    },
    preview: {
        type: Function,
        default() {
            return ''
        },
    },
})

onMounted(() => {
    scheduleLoad(150)
})

// Every draft change is recorded as one undo step. Loads are told apart
// synchronously via isLoading, because the flag is cleared before a deferred watcher runs.
let restoring = false

function trackDraft(list: PlaylistItem[]) {
    if (restoring) return
    if (playlistStore.isLoading) {
        history.reset()
    } else if (!isEqual(list, lastSnapshot)) {
        history.record(lastSnapshot)
    } else {
        return
    }
    lastSnapshot = cloneDeep(list)
}

watch(() => playlistStore.playlist, trackDraft, { flush: 'sync' })
watch(() => playlistStore.playlist, trackDraft, { deep: true })

watch([listDate, channelId, channelConfigReady], ([, channel, ready], [, previousChannel, wasReady]) => {
    const channelChanged = channel !== previousChannel
    history.reset()
    collapsedBlocks.value = new Set()
    blockDialog.value?.close()
    selection.value = emptySelection()
    if (channelChanged) clipboard.value = []
    if (ready && wasReady && !channelChanged && configStore.playoutSaved.playlist.infinit) return

    scheduleLoad(ready && (!wasReady || channelChanged) ? 150 : 800)
})

watch([() => playlistStore.activePlaylistDate, () => playlistStore.hasUnsavedChanges], ([date, dirty]) => {
    if (
        configStore.playoutSaved.playlist.infinit &&
        !playlistStore.isLoading &&
        !dirty &&
        date &&
        date !== listDate.value
    ) {
        void getPlaylist()
    }
})

watch([playoutIsRunning, scrollToItem], () => {
    if (playoutIsRunning.value || scrollToItem.value) {
        scrollPending.value = true
        scrollToItem.value = false
    }
})

defineExpose({
    getPlaylist,
})

function scrollTo(index: number) {
    const visible = visibleRows.value.findIndex((row) => row.index <= index && index < row.end)
    if (visible >= 0) sortContainer.value?.scrollToIndex(visible)
}

function scheduleLoad(delay: number) {
    clearTimeout(loadTimer)
    clearDrop()
    loadGeneration++
    playlistStore.playlistRequestId++
    playlistStore.isLoading = channelConfigReady.value
    if (channelConfigReady.value) loadTimer = setTimeout(() => void getPlaylist(), delay)
}

async function getPlaylist(replaceDraft = false) {
    if (!channelConfigReady.value) return

    clearTimeout(loadTimer)
    const generation = ++loadGeneration
    playlistStore.isLoading = true
    try {
        await playlistStore.getPlaylist(listDate.value, replaceDraft)
    } finally {
        if (generation === loadGeneration) playlistStore.isLoading = false
    }
    if (generation !== loadGeneration) return

    scrollPending.value = true
}

function selectItem(uid: string, event: MouseEvent) {
    if (playlistStore.isLoading) return
    if (!(event.target as HTMLElement).closest('button')) editor.value?.focus({ preventScroll: true })
    selection.value = selectRow(
        selection.value,
        playlistStore.playlist.map((item) => item.uid),
        uid,
        event.shiftKey,
        event.ctrlKey || event.metaKey,
    )
}

const selectedBlockIds = computed(
    () => new Set(selectedItems.value.flatMap((item) => (item.block_id ? [item.block_id] : []))),
)

function selectBlock(block: string) {
    const items = playlistStore.playlist.filter((item) => item.block_id === block)
    selection.value = { keys: new Set(items.map((item) => item.uid)), anchor: items[0]?.uid ?? null }
}

const canNameBlock = computed(() => {
    const list = playlistStore.playlist
    const selected = selection.value.keys
    const first = list.findIndex((item) => selected.has(item.uid))
    if (first < 0 || !list.slice(first, first + selected.size).every((item) => selected.has(item.uid))) return false
    if (!selectedBlockIds.value.size) return true
    const block = list[first]?.block_id
    return Boolean(
        block &&
        selectedItems.value.every((item) => item.block_id === block) &&
        list.every((item) => item.block_id !== block || selected.has(item.uid)),
    )
})

async function openBlockDialog() {
    if (!playlistStore.canEdit || playlistStore.isLoading || !canNameBlock.value || !blockDialog.value) return
    blockName.value = selectedItems.value[0]?.block_title ?? ''
    blockDialog.value.showModal()
    await nextTick()
    blockNameInput.value?.select()
}

function nameBlock() {
    if (!playlistStore.canEdit || playlistStore.isLoading || !canNameBlock.value) return
    const first = selectedItems.value[0]
    const title = blockName.value.trim()
    if (!title) return
    const id = first?.block_id ?? randomId()
    const selected = selection.value.keys
    replaceDraft(
        playlistStore.playlist.map((item) =>
            selected.has(item.uid) ? { ...item, block_id: id, block_title: title } : item,
        ),
    )
    blockDialog.value?.close()
}

function ungroup() {
    if (!playlistStore.canEdit) return
    replaceDraft(
        playlistStore.playlist.map((item) =>
            item.block_id && selectedBlockIds.value.has(item.block_id)
                ? { ...item, block_id: undefined, block_title: undefined }
                : item,
        ),
    )
}

function replaceDraft(items: PlaylistItem[]) {
    playlistStore.playlist = processPlaylist(listDate.value, items, false)
}

function removeSelected() {
    if (!playlistStore.canEdit) return
    if (playlistStore.isLoading || !selectedItems.value.length) return
    const keys = selection.value.keys
    replaceDraft(playlistStore.playlist.filter((item) => !keys.has(item.uid)))
    selection.value = emptySelection()
    editor.value?.focus({ preventScroll: true })
}

function copySelected(cut = false) {
    if (playlistStore.isLoading || !selectedItems.value.length) return false
    clipboard.value = selectedItems.value.map((item) => cloneDeep(item))
    if (cut) removeSelected()
    return true
}

function insertItems(items: PlaylistItem[], index: number) {
    if (!playlistStore.canEdit) return
    if (!items.length) return
    const list = playlistStore.playlist
    index = blockInsertionIndex(list, index)
    replaceDraft([...list.slice(0, index), ...items, ...list.slice(index)])
    selection.value = { keys: new Set(items.map((item) => item.uid)), anchor: items[0].uid }
    nextTick(() => scrollTo(index))
}

function pasteItems() {
    if (!playlistStore.canEdit) return
    if (playlistStore.isLoading || !clipboard.value.length) return false
    const list = playlistStore.playlist
    const lastSelected = selectedItems.value.at(-1)
    const last = lastSelected ? list.indexOf(lastSelected) : -1
    const blocks = new Map<string, string>()
    const items = clipboard.value.map((item) => {
        const copy = { ...cloneDeep(item), uid: genUID(), item_id: item.item_id ? randomId() : undefined }
        if (copy.block_id) {
            const id = blocks.get(copy.block_id) ?? randomId()
            blocks.set(copy.block_id, id)
            copy.block_id = id
        }
        return copy
    })
    insertItems(items, last < 0 ? list.length : last + 1)
    return true
}

function clearSelection() {
    if (selection.value.keys.size) selection.value = emptySelection()
}

function clearSelectionOnBackground(event: MouseEvent) {
    if (!(event.target as HTMLElement).closest('li')) clearSelection()
}

function restore(items: PlaylistItem[] | undefined) {
    if (!playlistStore.canEdit) return
    if (!items) return
    restoring = true
    playlistStore.playlist = processPlaylist(listDate.value, cloneDeep(items), false)
    restoring = false
    lastSnapshot = cloneDeep(playlistStore.playlist)
    selection.value = emptySelection()
}

function clipboardShortcut(event: KeyboardEvent) {
    if (playlistStore.isLoading || event.defaultPrevented || event.altKey || event.repeat) return
    if (!playlistStore.canEdit && (!(event.ctrlKey || event.metaKey) || event.key.toLowerCase() !== 'c')) return
    if ((event.target as HTMLElement | null)?.closest('input, textarea, select, [contenteditable]')) return

    if (event.key === 'Escape' && selectedItems.value.length) {
        selection.value = emptySelection()
        event.preventDefault()
        return
    }

    const deleteSelection =
        !event.ctrlKey && (event.metaKey ? event.key === 'Backspace' && !event.shiftKey : event.key === 'Delete')
    if (deleteSelection && selectedItems.value.length) {
        removeSelected()
        event.preventDefault()
        return
    }

    if (event.ctrlKey || event.metaKey) {
        const key = event.key.toLowerCase()
        if (key === 'z' || key === 'y') {
            const redo = key === 'y' || event.shiftKey
            const current = cloneDeep(playlistStore.playlist)
            restore(redo ? history.redo(current) : history.undo(current))
            event.preventDefault()
            return
        }
        const handled = key === 'c' ? copySelected() : key === 'x' ? copySelected(true) : key === 'v' && pasteItems()
        if (handled) event.preventDefault()
    }
}

function dragRows(uid: string, event: DragEvent) {
    if (!playlistStore.canEdit) return
    const transfer = event.dataTransfer
    if (playlistStore.isLoading || !transfer) return
    const keys = selection.value.keys
    const items = keys.has(uid) ? selectedItems.value.map((item) => item.uid) : [uid]
    transfer.effectAllowed = 'move'
    transfer.setData(playlistRowsDragType, JSON.stringify(items))
}

function gapAt(y: number) {
    return blockInsertionIndex(playlistStore.playlist, rawGapAt(y))
}

function rawGapAt(y: number) {
    const rows = playlistContainer.value?.querySelectorAll<HTMLElement>('[data-playlist-index]')
    if (!rows?.length) return playlistStore.playlist.length

    for (const row of rows) {
        const bounds = row.getBoundingClientRect()
        if (y < bounds.top + bounds.height / 2) return Number(row.dataset.playlistIndex)
    }

    return Number(rows[rows.length - 1].dataset.playlistEnd)
}

function scrollDuringDrag() {
    scrollFrame = undefined
    const viewport = playlistContainer.value?.querySelector<HTMLElement>('#sort-container')
    if (dragY === undefined || !viewport) return
    const { top, bottom } = viewport.getBoundingClientRect()
    const edge = 36
    const step = dragY < top + edge ? -12 : dragY > bottom - edge ? 12 : 0
    if (!step) return

    const previous = viewport.scrollTop
    viewport.scrollTop += step
    dropGap.value = gapAt(dragY)
    if (viewport.scrollTop !== previous) scrollFrame = requestAnimationFrame(scrollDuringDrag)
}

function clearDrop() {
    dragY = undefined
    dropGap.value = undefined
    if (scrollFrame !== undefined) cancelAnimationFrame(scrollFrame)
    scrollFrame = undefined
}

function allowDrop(event: DragEvent) {
    if (!playlistStore.canEdit) return
    const transfer = event.dataTransfer
    if (playlistStore.isLoading || !transfer) return
    const move = transfer.types.includes(playlistRowsDragType)
    const catalog = props.insertCatalog && transfer.types.includes(catalogDragType)
    const reference = props.insertReference && transfer.types.includes(referenceDragType)
    if (!move && !catalog && !reference) return

    event.preventDefault()
    transfer.dropEffect = move ? 'move' : 'copy'
    dragY = event.clientY
    dropGap.value = gapAt(dragY)
    scrollFrame ??= requestAnimationFrame(scrollDuringDrag)
}

function leaveDropTarget(event: DragEvent) {
    if (!(event.relatedTarget instanceof Node) || !playlistContainer.value?.contains(event.relatedTarget)) clearDrop()
}

const droppedRows = shallowRef(new Set<string>())
let dropHighlightTimer: ReturnType<typeof setTimeout> | undefined

function highlightDropped(ids?: string[]) {
    if (!ids?.length) return
    droppedRows.value = new Set([...droppedRows.value, ...ids])
    clearTimeout(dropHighlightTimer)
    dropHighlightTimer = setTimeout(() => {
        droppedRows.value = new Set()
    }, 1400)
}

function receiveDrop(event: DragEvent) {
    if (!playlistStore.canEdit) return
    clearDrop()
    // A drag ends without a click, so the editor would otherwise miss the next shortcut.
    editor.value?.focus({ preventScroll: true })
    const transfer = event.dataTransfer
    if (playlistStore.isLoading || !transfer) return
    const dragged = transfer.getData(playlistRowsDragType)
    const catalog = props.insertCatalog && transfer.getData(catalogDragType)
    const reference = props.insertReference && transfer.getData(referenceDragType)
    if (!dragged && !catalog && !reference) return

    event.preventDefault()
    const index = gapAt(event.clientY)
    let data
    try {
        data = JSON.parse(dragged || catalog || reference || '')
    } catch {
        return
    }

    if (dragged) {
        if (!Array.isArray(data)) return
        moveRows(new Set(data), index)
        return
    }

    if (channelId.value == null || data?.channel !== channelId.value) return
    if (catalog && Array.isArray(data.files)) highlightDropped(props.insertCatalog?.(data.files, index))
    if (reference && Array.isArray(data.clips)) highlightDropped(props.insertReference?.(data.clips, index))
}

function moveRows(keys: ReadonlySet<string>, gap: number) {
    if (!playlistStore.canEdit) return
    const list = playlistStore.playlist
    const groups = new Set(
        list
            .filter((item) => keys.has(item.uid))
            .map((item) => item.block_id)
            .filter(Boolean),
    )
    const moved = new Set(
        list.filter((item) => keys.has(item.uid) || groups.has(item.block_id)).map((item) => item.uid),
    )
    const reordered = movePlaylistRows(list, moved, blockInsertionIndex(list, gap))
    if (reordered.some((item, position) => item !== list[position])) replaceDraft(reordered)
}

function receiveTouchDrop(drop: { changed: boolean; item?: { uid: string }; oldIndex: number; newIndex: number }) {
    editor.value?.focus({ preventScroll: true })
    if (!touch.value || playlistStore.isLoading || !drop.changed || drop.newIndex < 0 || !drop.item) return
    const { uid } = drop.item
    const keys = selection.value.keys.has(uid) ? selection.value.keys : new Set([uid])
    const target = visibleRows.value[drop.newIndex]
    if (target) moveRows(keys, drop.oldIndex < drop.newIndex ? target.end : target.index)
}

onBeforeUnmount(() => {
    clearTimeout(loadTimer)
    clearTimeout(dropHighlightTimer)
    loadGeneration++
    clearDrop()
})
</script>
<style>
#sort-container .timeHidden {
    display: none !important;
}

#playlist-container .dropped-row {
    position: relative;
}

#playlist-container .dropped-row::after {
    position: absolute;
    inset: 0;
    pointer-events: none;
    content: '';
    background-color: var(--media-blue);
    opacity: 0.24;
    animation: playlist-drop-fade 1400ms ease-out both;
}

@keyframes playlist-drop-fade {
    to {
        opacity: 0;
    }
}

@media (prefers-reduced-motion: reduce) {
    #playlist-container .dropped-row::after {
        animation: none;
    }
}

#playlist-container .drop-before {
    box-shadow: inset 0 2px var(--my-blue);
}

#playlist-container .drop-after {
    box-shadow: inset 0 -2px var(--my-blue);
}
</style>
<template>
    <div
        ref="editor"
        tabindex="-1"
        class="@container/playlist relative flex h-full min-h-0 w-full flex-col tabular-nums"
        :class="configStore.playout.playlist.infinit ? '[--playlist-start-width:0px]' : '[--playlist-start-width:85px]'"
        @keydown="clipboardShortcut"
    >
        <div v-if="playlistStore.isLoading" class="w-full h-full absolute z-2 flex justify-center bg-base-100/70">
            <span class="loading loading-spinner loading-lg" />
        </div>

        <div
            :class="playlistColumns"
            class="shrink-0 overflow-hidden scrollbar-gutter-stable bg-base-100 border-b border-(--media-line) py-2 text-sm font-semibold text-base-content/70"
        >
            <div v-if="!configStore.playout.playlist.infinit" class="col-start-1 px-3">
                {{ t('player.start') }}
            </div>
            <div class="col-start-2 truncate">
                {{ t('mediaLibrary.name') }}
            </div>
            <div class="px-2 hidden @min-[460px]/playlist:block text-center">
                {{ t('player.duration') }}
            </div>
            <div class="px-2 hidden @min-[760px]/playlist:block text-center">
                {{ t('player.in') }}
            </div>
            <div class="px-2 hidden @min-[760px]/playlist:block text-center">
                {{ t('player.out') }}
            </div>
            <div class="px-2 hidden @min-[760px]/playlist:block text-center" :title="t('player.ad')">
                {{ t('player.adShort') }}
            </div>
            <div class="text-center" :title="t('mediaInfo.title')">
                <i class="bi-info-circle" aria-hidden="true" />
                <span class="sr-only">{{ t('mediaInfo.title') }}</span>
            </div>
            <div class="text-center" :title="t('player.play')">
                <i class="bi-play-fill" aria-hidden="true" />
                <span class="sr-only">{{ t('player.play') }}</span>
            </div>
            <div class="text-center" :title="t('player.edit')">
                <i class="bi-pencil-square" aria-hidden="true" />
                <span class="sr-only">{{ t('player.edit') }}</span>
            </div>
        </div>

        <div
            v-if="!playlistStore.isLoading && (selectedItems.length || clipboard.length)"
            class="absolute bottom-3 left-1/2 z-3 flex w-max max-w-[calc(100%-1rem)] -translate-x-1/2 flex-wrap items-center justify-center gap-1 rounded-2xl border border-base-content/20 bg-base-100 px-2 py-1 shadow-lg"
        >
            <span v-if="selectedItems.length" class="mx-1 whitespace-nowrap text-xs tabular-nums" aria-live="polite">
                {{ t('player.selectedCount', { count: selectedItems.length }) }}
            </span>
            <button
                v-if="replaceCatalog && playlistStore.canEdit && selectedItems.length === 1"
                type="button"
                class="btn btn-ghost btn-xs @min-[760px]/playlist:btn-sm"
                :aria-label="t('schedule.replaceSource')"
                :title="t('schedule.replaceSource')"
                @click="emit('replaceCatalog', selectedItems[0]!.uid)"
            >
                <i class="bi-arrow-left-right" aria-hidden="true" />
                <span class="hidden @min-[760px]/playlist:inline">{{ t('schedule.replaceSource') }}</span>
            </button>
            <template v-if="configStore.playout.playlist.database && playlistStore.canEdit && selectedItems.length">
                <button
                    type="button"
                    class="btn btn-ghost btn-xs @min-[760px]/playlist:btn-sm"
                    :aria-label="t('schedule.blockName')"
                    :title="t('schedule.blockName')"
                    :disabled="!canNameBlock"
                    @click="openBlockDialog"
                >
                    <i class="bi-collection" aria-hidden="true" />
                    <span class="hidden @min-[760px]/playlist:inline">{{ t('schedule.blockName') }}</span>
                </button>
                <button
                    v-if="selectedBlockIds.size"
                    type="button"
                    class="btn btn-ghost btn-xs @min-[760px]/playlist:btn-sm"
                    :aria-label="t('schedule.ungroup')"
                    :title="t('schedule.ungroup')"
                    @click="ungroup"
                >
                    <i class="bi-distribute-vertical" aria-hidden="true" />
                    <span class="hidden @min-[760px]/playlist:inline">{{ t('schedule.ungroup') }}</span>
                </button>
            </template>

            <div class="join shrink-0">
                <button
                    type="button"
                    class="btn btn-xs btn-ghost join-item"
                    :disabled="!selectedItems.length"
                    :title="`${t('player.copySelected')} (Ctrl+C)`"
                    :aria-label="t('player.copySelected')"
                    @click="copySelected()"
                >
                    <i class="bi-copy" />
                </button>
                <button
                    type="button"
                    class="btn btn-xs btn-ghost join-item"
                    :disabled="!playlistStore.canEdit || !selectedItems.length"
                    :title="`${t('player.cutSelected')} (Ctrl+X)`"
                    :aria-label="t('player.cutSelected')"
                    @click="copySelected(true)"
                >
                    <i class="bi-scissors" />
                </button>
                <button
                    type="button"
                    class="btn btn-xs btn-ghost join-item"
                    :disabled="!playlistStore.canEdit || !clipboard.length"
                    :title="`${t('player.pasteSelected')} (Ctrl+V)`"
                    :aria-label="t('player.pasteSelected')"
                    @click="pasteItems"
                >
                    <i class="bi-clipboard" />
                </button>
                <button
                    type="button"
                    class="btn btn-xs btn-ghost join-item"
                    :disabled="!playlistStore.canEdit || !selectedItems.length"
                    :title="`${t('player.delete')} (Del / ⌘⌫)`"
                    :aria-label="t('player.delete')"
                    aria-keyshortcuts="Delete Meta+Backspace"
                    @click="removeSelected"
                >
                    <i class="bi-trash" />
                </button>
                <button
                    type="button"
                    class="btn btn-xs btn-ghost join-item"
                    :disabled="!selectedItems.length"
                    :title="`${t('player.clearSelection')} (Esc)`"
                    :aria-label="t('player.clearSelection')"
                    @click="clearSelection"
                >
                    <i class="bi-x-lg" />
                </button>
            </div>
        </div>

        <div
            id="playlist-container"
            ref="playlistContainer"
            class="min-h-0 flex-1 over"
            :class="{
                'outline outline-(--my-blue) -outline-offset-2': dropGap === 0 && !playlistStore.playlist.length,
            }"
            @wheel.passive="scrollPending = false"
            @touchmove.passive="scrollPending = false"
            @click="clearSelectionOnBackground"
            @dragover="allowDrop"
            @dragleave="leaveDropTarget"
            @drop="receiveDrop"
        >
            <VirtualList
                id="sort-container"
                :key="Number(touchSortable)"
                ref="sortContainer"
                :model-value="visibleRows"
                class="h-full scrollbar-gutter-stable"
                :data-key="'uid'"
                :size="37"
                wrap-tag="ul"
                wrap-class="relative list-none text-sm"
                :tableMode="false"
                :disabled="!touchSortable"
                :handle="'.touch-drag-handle'"
                :group="touchGroup"
                ghost-class="opacity-60"
                placeholder-class="opacity-40"
                @drop="receiveTouchDrop"
            >
                <template #header>
                    <div v-if="playlistStore.playlist.length === 0" class="is-empty relative">
                        <div class="absolute text-5xl text-base-content/40 text-center w-full mt-10">
                            <i class="bi-box-arrow-in-down" />
                        </div>
                    </div>
                </template>
                <template #item="{ item: { item, index, end, folded } }">
                    <li
                        :id="item.uid"
                        :key="item.uid"
                        :data-playlist-index="index"
                        :data-playlist-end="end"
                        :draggable="!touch && width > 768 && !playlistStore.isLoading && playlistStore.canEdit"
                        class="odd:bg-base-100/60 hover:bg-base-content/5 border-b border-(--media-line) py-2 select-none"
                        :class="[
                            playlistColumns,
                            {
                                'bg-lime-500/30!': item.uid === activeRowKey,
                                'bg-amber-600/40!': item.overtime,
                                'text-base-content/60': item.ad,
                                'bg-(--media-selection)!':
                                    selection.keys.has(item.uid) && item.uid !== activeRowKey && !item.overtime,
                                'dropped-row': droppedRows.has(item.uid),
                                'drop-before': dropGap === index,
                                'drop-after': dropGap === end && end === playlistStore.playlist.length,
                            },
                        ]"
                        @dragstart="dragRows(item.uid, $event)"
                        @dragend="clearDrop"
                        @click="folded && item.block_id ? selectBlock(item.block_id) : selectItem(item.uid, $event)"
                    >
                        <div
                            v-if="item.block_id && playlistStore.playlist[index - 1]?.block_id !== item.block_id"
                            class="col-span-full row-start-1 px-2"
                        >
                            <button
                                type="button"
                                class="btn btn-xs btn-ghost btn-square touch-drag-handle"
                                :aria-expanded="!folded"
                                :aria-label="t(folded ? 'schedule.expandBlock' : 'schedule.collapseBlock')"
                                :title="t(folded ? 'schedule.expandBlock' : 'schedule.collapseBlock')"
                                @click.stop="toggleBlock(item.block_id)"
                            >
                                <i :class="folded ? 'bi-chevron-right' : 'bi-chevron-down'" aria-hidden="true" />
                            </button>
                            <button
                                type="button"
                                class="btn btn-xs btn-ghost font-semibold"
                                @click.stop="selectBlock(item.block_id)"
                            >
                                <i class="bi-collection" aria-hidden="true" />{{ item.block_title }}
                            </button>
                            <span v-if="folded" class="ms-2 text-xs text-base-content/70">{{
                                t('schedule.blockClips', end - index)
                            }}</span>
                        </div>
                        <template v-if="!folded">
                            <div v-if="!configStore.playout.playlist.infinit" class="col-start-1 px-3 text-left">
                                {{ secondsToTime(item.begin) }}
                            </div>
                            <button
                                type="button"
                                class="touch-drag-handle col-start-2 flex items-center gap-1 text-left truncate"
                                :class="{ 'cursor-grab': width > 768, 'font-semibold': selection.keys.has(item.uid) }"
                                :aria-pressed="selection.keys.has(item.uid)"
                            >
                                <i
                                    v-if="inputOptionError && inputOptionError.uid === item.uid"
                                    class="bi-exclamation-triangle-fill shrink-0 text-error"
                                    role="img"
                                    :aria-label="inputOptionError.detail"
                                    :title="inputOptionError.detail"
                                />
                                <span v-if="hasPlaylistGraphics(item.graphics)" class="shrink-0">
                                    <i class="bi-layers-fill" :title="t('graphicsEditor.title')" aria-hidden="true" />
                                    <span class="sr-only">{{ t('graphicsEditor.title') }}</span>
                                </span>
                                <i
                                    v-for="warning in item.warnings"
                                    :key="warning"
                                    class="bi-exclamation-triangle shrink-0 text-warning"
                                    :aria-label="warningText(warning)"
                                    :title="warningText(warning)"
                                    role="img"
                                />
                                <span class="truncate" :title="clipName(item)">{{ clipName(item) }}</span>
                                <i
                                    v-if="item.audio"
                                    class="bi-music-note-beamed shrink-0"
                                    :title="`${t('player.audio')}: ${filename(item.audio)}`"
                                />
                            </button>
                            <div class="text-center hidden @min-[460px]/playlist:block">
                                {{ secToHMS(item.duration) }}
                            </div>
                            <div class="text-center hidden @min-[760px]/playlist:block">
                                {{ secToHMS(item.in) }}
                            </div>
                            <div class="text-center hidden @min-[760px]/playlist:block">
                                {{ secToHMS(item.out) }}
                            </div>
                            <div class="text-center hidden @min-[760px]/playlist:block leading-3">
                                <input
                                    v-model="item.ad"
                                    class="checkbox checkbox-xs rounded"
                                    type="checkbox"
                                    :disabled="playlistStore.isLoading || !playlistStore.canEdit"
                                    @click.stop
                                />
                            </div>
                            <div class="text-center">
                                <MediaInfoButton
                                    :source="item.source"
                                    :input-options="item.input_options"
                                    preview-path
                                />
                            </div>
                            <div class="text-center hover:text-base-content/70">
                                <button
                                    class="cursor-pointer"
                                    :aria-label="t('player.play')"
                                    @click.stop="preview(item.source)"
                                >
                                    <i class="bi-play-fill" />
                                </button>
                            </div>
                            <div class="text-center hover:text-base-content/70">
                                <button
                                    class="cursor-pointer"
                                    :aria-label="t('player.edit')"
                                    :disabled="!playlistStore.canEdit"
                                    @click.stop="editItem(index)"
                                >
                                    <i class="bi-pencil-square" />
                                </button>
                            </div>
                        </template>
                    </li>
                </template>
            </VirtualList>
        </div>
    </div>
    <Teleport to="body">
        <dialog
            ref="blockDialog"
            class="modal media-ui workspace-controls backdrop-blur-xs"
            :aria-labelledby="blockNameLabel"
            @click.self="blockDialog?.close()"
        >
            <form
                class="modal-box w-full max-w-[26rem] rounded-2xl border border-(--media-line) p-4 sm:p-5"
                @submit.prevent="nameBlock"
            >
                <h2 :id="blockNameLabel" class="mb-3 text-lg font-semibold tracking-tight">
                    {{ t('schedule.blockName') }}
                </h2>
                <input
                    ref="blockNameInput"
                    v-model="blockName"
                    type="text"
                    class="input input-sm w-full"
                    :aria-labelledby="blockNameLabel"
                    autofocus
                    required
                />
                <div class="mt-4 flex justify-end gap-2">
                    <button type="button" class="btn btn-sm btn-ghost" @click="blockDialog?.close()">
                        {{ t('cancel') }}
                    </button>
                    <button
                        type="submit"
                        class="btn btn-sm btn-primary"
                        :disabled="
                            !blockName.trim() || !playlistStore.canEdit || playlistStore.isLoading || !canNameBlock
                        "
                    >
                        {{ t('player.save') }}
                    </button>
                </div>
            </form>
        </dialog>
    </Teleport>
</template>
