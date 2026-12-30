<script setup lang="ts">
import VirtualList from 'vue-virtual-sortable'

import { computed, onMounted, shallowRef, watch } from 'vue'
import { useMediaQuery, useWindowSize } from '@vueuse/core'
import { storeToRefs } from 'pinia'

import { stringFormatter } from '@/composables/helper'
import { emptySelection, mediaRowsDragType, selectRow, touchDragGroup } from '@/composables/playlistSelection'
import { useConfig } from '@/stores/config'
import { useMedia } from '@/stores/media'

const { width } = useWindowSize({ initialWidth: 800 })
const touch = useMediaQuery('(pointer: coarse)')
const { secToHMS, mediaType } = stringFormatter()

const configStore = useConfig()
const mediaStore = useMedia()
const { i } = storeToRefs(useConfig())
const channelId = computed(() => configStore.channels[i.value]?.id)

const fileSelection = shallowRef(emptySelection())
const dragEnabled = computed(() => width.value > 739 && configStore.playout.processing.mode === 'playlist')
const touchSortable = computed(() => touch.value && dragEnabled.value && !mediaStore.isLoading)
const touchGroup = { name: touchDragGroup, pull: 'clone' as const, put: false }

defineProps({
    preview: {
        type: Function,
        default() {
            return ''
        },
    },
})

onMounted(async () => {
    if (mediaStore.folderTreeChannel !== channelId.value || !mediaStore.folderTree.parent || !mediaStore.currentPath) {
        await mediaStore.getTree('')
    }
})

watch(channelId, () => {
    mediaStore.getTree('')
})

watch([channelId, () => mediaStore.folderTree.source], () => {
    fileSelection.value = emptySelection()
})

function selectFile(name: string, event: MouseEvent) {
    fileSelection.value = selectRow(
        fileSelection.value,
        mediaStore.folderTree.files.map((file) => file.name),
        name,
        event.shiftKey,
        event.ctrlKey || event.metaKey,
    )
}

function clearSelectionOnBackground(event: MouseEvent) {
    if (!(event.target as HTMLElement).closest('li, button') && fileSelection.value.keys.size) {
        fileSelection.value = emptySelection()
    }
}

function dragFiles(name: string, event: DragEvent) {
    const channel = channelId.value
    if (
        !event.dataTransfer ||
        mediaStore.isLoading ||
        channel === undefined ||
        mediaStore.folderTreeChannel !== channel
    ) {
        return
    }

    const keys = fileSelection.value.keys
    const names = keys.has(name)
        ? mediaStore.folderTree.files.filter((file) => keys.has(file.name)).map((file) => file.name)
        : [name]
    event.dataTransfer.effectAllowed = 'copy'
    event.dataTransfer.setData(
        mediaRowsDragType,
        JSON.stringify({ channel, folder: mediaStore.folderTree.source, names }),
    )
}
</script>
<template>
    <div class="flex h-full min-h-0 flex-col" @click="clearSelectionOnBackground">
        <div v-if="mediaStore.isLoading" class="h-full w-full absolute z-10 flex justify-center bg-base-100/70">
            <span class="loading loading-spinner loading-lg" />
        </div>
        <div class="shrink-0 bg-base-100 border-b border-(--media-line)">
            <div v-if="mediaStore.folderTree.parent && mediaStore.crumbs">
                <nav class="breadcrumbs px-2 py-2 text-sm">
                    <ul>
                        <li v-for="(crumb, index) in mediaStore.crumbs" :key="index">
                            <button
                                v-if="mediaStore.crumbs.length > 1 && mediaStore.crumbs.length - 1 > index"
                                class="flex items-center"
                                @click="mediaStore.getTree(crumb.path)"
                            >
                                <i class="bi-folder-fill text-(--media-blue)" />
                                <span class="font-semibold text-base-content/70">
                                    {{ crumb.text }}
                                </span>
                            </button>
                            <div v-else class="flex items-center">
                                <span class="font-semibold text-base-content/70">{{ crumb.text }}</span>
                            </div>
                        </li>
                    </ul>
                </nav>
            </div>
        </div>

        <div class="w-full min-h-0 flex-1">
            <VirtualList
                v-if="mediaStore.folderTree.files.length > 0 || mediaStore.folderTree.folders.length > 0"
                id="mediaList"
                :key="Number(touchSortable)"
                :model-value="mediaStore.folderTree.files"
                class="w-full h-full"
                :data-key="'name'"
                wrap-tag="ul"
                wrap-class="list-none text-sm"
                :disabled="!touchSortable"
                :handle="'.touch-drag-handle'"
                :group="touchGroup"
                :sortable="false"
                ghost-class="opacity-60"
                placeholder-class="opacity-40"
            >
                <template #header>
                    <ul class="border-b border-(--media-line) list-none text-sm">
                        <li
                            v-for="folder in mediaStore.folderTree.folders"
                            :key="folder.uid"
                            class="grid grid-cols-[30px_auto] even:bg-base-100/60 py-1.5 items-center hover:bg-base-content/5 cursor-pointer"
                            @click="mediaStore.getTree(`/${mediaStore.folderTree.source}/${folder.name}`)"
                        >
                            <div class="px-2">
                                <i class="bi-folder-fill text-(--media-blue)" />
                            </div>
                            <div class="truncate pe-1">
                                {{ folder.name }}
                            </div>
                        </li>
                    </ul>
                </template>
                <template #item="{ item, index }">
                    <li
                        :id="`file-${index}`"
                        :key="item.name"
                        class="grid grid-cols-[30px_auto_32px_62px] border-b border-(--media-line) py-1.5 items-center hover:bg-base-content/5"
                        :class="[
                            mediaStore.folderTree.folders.length % 2 === 0
                                ? 'even:bg-base-100/60'
                                : 'odd:bg-base-100/60',
                            { 'bg-(--media-selection)!': fileSelection.keys.has(item.name) },
                        ]"
                        :draggable="!touch && dragEnabled"
                        @dragstart="dragFiles(item.name, $event)"
                        @click="selectFile(item.name, $event)"
                    >
                        <div class="px-2" :class="{ timeHidden: configStore.playout.playlist.infinit }">
                            <i v-if="mediaType(item.name) === 'audio'" class="bi-music-note-beamed" />
                            <i v-else-if="mediaType(item.name) === 'video'" class="bi-film" />
                            <i v-else-if="mediaType(item.name) === 'image'" class="bi-file-earmark-image" />
                            <i v-else class="bi-file-binary" />
                        </div>
                        <button
                            type="button"
                            class="touch-drag-handle truncate text-left"
                            :aria-pressed="fileSelection.keys.has(item.name)"
                            :class="{
                                'cursor-grab': dragEnabled,
                            }"
                        >
                            {{ item.name }}
                        </button>
                        <div class="text-center leading-3">
                            <button class="cursor-pointer" @click.stop="preview(item.name)">
                                <i class="bi-play-fill" />
                            </button>
                        </div>
                        <div class="text-nowrap">
                            {{ secToHMS(item.duration) }}
                        </div>
                        <div class="hidden">00:00:00</div>
                        <div class="hidden">{{ secToHMS(item.duration) }}</div>
                        <div class="hidden">&nbsp;</div>
                        <div class="hidden">&nbsp;</div>
                        <div class="hidden">&nbsp;</div>
                    </li>
                </template>
            </VirtualList>
        </div>
    </div>
</template>
