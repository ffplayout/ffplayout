<script setup lang="ts">
import VirtualList from 'vue-virtual-sortable'
import dayjs from 'dayjs'

import { ref, nextTick } from 'vue'
import { useI18n } from 'vue-i18n'
import { useWindowSize } from '@vueuse/core'
import { isEqual } from 'es-toolkit/predicate'

import GenericModal from '@/components/utils/GenericModal.vue'
import { authFetch } from '@/composables/authFetch'
import { playlistOperations } from '@/composables/helper'
import { useAuth } from '@/stores/auth'
import { useIndex } from '@/stores/index'
import { useConfig } from '@/stores/config'
import { useMedia } from '@/stores/media'
import { usePlaylist } from '@/stores/playlist'

const { t } = useI18n()
const { width } = useWindowSize({ initialWidth: 800 })
const authStore = useAuth()
const configStore = useConfig()
const indexStore = useIndex()
const mediaStore = useMedia()
const playlistStore = usePlaylist()

const { processPlaylist } = playlistOperations()

const genGroup = ref({ name: 'genGroup', pull: 'clone', put: false })
const targetGroup = ref({ name: 'genGroup', pull: true, put: true })

const props = defineProps({
    close: {
        type: Function,
        default() {
            return ''
        },
    },
})

const advancedGenerator = ref(false)
const selectedFolders = ref([] as string[])
const generateFromAll = ref(false)
const simpleShuffle = ref(false)
const template = ref({
    sources: [
        {
            start: configStore.playout.playlist.day_start,
            duration: '02:00:00',
            shuffle: false,
            paths: [],
        },
    ],
} as Template)

function setSelectedFolder(event: any, folder: string) {
    if (event.target.checked) {
        selectedFolders.value.push(folder)
    } else {
        const index = selectedFolders.value.indexOf(folder)

        if (index > -1) {
            selectedFolders.value.splice(index, 1)
        }
    }
}

function resetCheckboxes() {
    selectedFolders.value = []
    const checkboxes = document.getElementsByClassName('folder-check') as HTMLCollectionOf<HTMLInputElement>

    if (checkboxes) {
        for (const box of checkboxes) {
            box.checked = false
        }
    }
}

function addFolderToTemplate(event: any) {
    const n = event.newIndex

    const media = event.item
    const storagePath = configStore.channels[configStore.i]?.storage
    const navPath = mediaStore.folderCrumbs[mediaStore.folderCrumbs.length - 1]?.path
    const sourcePath = `${storagePath}/${navPath}/${media.name}`.replace(/\/[/]+/g, '/')
    event.item.path = sourcePath

    nextTick(() => {
        if (event.list.filter((item: any) => isEqual(item, event.item)).length > 1) {
            event.list.splice(n, 1)
        }
    })
}

function resetTemplate() {
    template.value.sources = []
}

function removeTemplate(item: TemplateItem) {
    const index = template.value.sources.indexOf(item)

    template.value.sources.splice(index, 1)
}

function addTemplate() {
    const last = template.value.sources[template.value.sources.length - 1]
    let start = dayjs('2000-01-01T00:00:00')

    if (last) {
        const t = dayjs(`2000-01-01T${last.duration}`)
        start = dayjs(`2000-01-01T${last.start}`)
            .add(t.hour(), 'hour')
            .add(t.minute(), 'minute')
            .add(t.second(), 'second')
    }

    template.value.sources.push({
        start: start.format('HH:mm:ss'),
        duration: '02:00:00',
        shuffle: false,
        paths: [],
    })
}

async function generatePlaylist() {
    playlistStore.isLoading = true
    const body = {} as BodyObject

    if (selectedFolders.value.length > 0 && !generateFromAll.value) {
        body.paths = selectedFolders.value
    }

    if (advancedGenerator.value) {
        template.value.sources.forEach((item) => {
            item.paths = item.paths = item.paths
                .map((p) => (typeof p === 'string' ? p : p?.path))
                .filter((p) => typeof p === 'string')
        })
        body.template = template.value
    } else {
        body.shuffle = simpleShuffle.value
    }

    await authFetch<any>(
        `/api/playlist/${configStore.channels[configStore.i]?.id}/generate/${playlistStore.listDate}`,
        {
            method: 'POST',
            headers: { ...configStore.contentType, ...authStore.authHeader },
            body: JSON.stringify(body),
        },
    )
        .then((response: any) => {
            playlistStore.playlist = processPlaylist(playlistStore.listDate, response.program, false)
            indexStore.msgAlert('success', t('player.generateDone'), 2)
        })
        .catch((e: any) => {
            indexStore.msgAlert('error', e.data ? e.data : e, 4)
        })

    // reset selections
    resetCheckboxes()
    resetTemplate()
    simpleShuffle.value = false

    playlistStore.scrollToItem = true
    playlistStore.isLoading = false
}

function finish(generate: boolean) {
    if (generate) void generatePlaylist()
    props.close()
}
</script>
<template>
    <GenericModal show :title="t('player.generateProgram')" max-width="54rem" :modal-action="finish">
        <div role="tablist" class="tabs gap-1">
            <input
                type="radio"
                name="my_tabs_2"
                role="tab"
                class="tab"
                :aria-label="t('player.simple')"
                checked
                @change="advancedGenerator = false"
            />
            <div role="tabpanel" class="tab-content min-w-0 w-full pt-3">
                <div class="w-full">
                    <div class="grid">
                        <nav class="breadcrumbs px-3 pt-0">
                            <ul>
                                <li v-for="(crumb, index) in mediaStore.folderCrumbs" :key="index">
                                    <button
                                        v-if="
                                            mediaStore.folderCrumbs.length > 1 &&
                                            mediaStore.folderCrumbs.length - 1 > index
                                        "
                                        @click="mediaStore.getTree(crumb.path, true)"
                                    >
                                        <i class="bi-folder-fill me-1" />
                                        {{ crumb.text }}
                                    </button>
                                    <span v-else><i class="bi-folder-fill me-1" />{{ crumb.text }}</span>
                                </li>
                            </ul>
                        </nav>
                    </div>

                    <ul class="media-panel h-[clamp(12rem,50dvh,30rem)] overflow-auto py-1">
                        <li
                            v-for="folder in mediaStore.folderList.folders"
                            :key="folder.uid"
                            class="even:bg-base-100/60 hover:bg-(--media-selection) px-3 py-1.5 w-full"
                        >
                            <div class="grid grid-cols-[auto_24px]">
                                <button
                                    class="truncate text-left"
                                    @click="
                                        ;[
                                            (selectedFolders = []),
                                            mediaStore.getTree(
                                                `/${mediaStore.folderList.source}/${folder.name}`.replace(
                                                    /\/[/]+/g,
                                                    '/',
                                                ),
                                                true,
                                            ),
                                        ]
                                    "
                                >
                                    <i class="bi-folder-fill" />
                                    {{ folder.name }}
                                </button>
                                <div v-if="!generateFromAll" class="text-center">
                                    <input
                                        class="checkbox checkbox-xs rounded"
                                        type="checkbox"
                                        @change="
                                            setSelectedFolder(
                                                $event,
                                                `/${mediaStore.folderList.source}/${folder.name}`.replace(
                                                    /\/[/]+/g,
                                                    '/',
                                                ),
                                            )
                                        "
                                    />
                                </div>
                            </div>
                        </li>
                    </ul>
                </div>
            </div>

            <input
                type="radio"
                name="my_tabs_2"
                role="tab"
                class="tab"
                :aria-label="t('player.advanced')"
                @change=";((advancedGenerator = true), resetCheckboxes())"
            />
            <div role="tabpanel" class="tab-content min-w-0 w-full pt-3">
                <div class="w-full">
                    <div class="grid grid-cols-[auto_48px] px-3 pt-0">
                        <nav class="breadcrumbs pt-0">
                            <ul>
                                <li v-for="(crumb, index) in mediaStore.folderCrumbs" :key="index">
                                    <button
                                        v-if="
                                            mediaStore.folderCrumbs.length > 1 &&
                                            mediaStore.folderCrumbs.length - 1 > index
                                        "
                                        @click="mediaStore.getTree(crumb.path, true)"
                                    >
                                        <i class="bi-folder-fill me-1" />
                                        {{ crumb.text }}
                                    </button>
                                    <span v-else><i class="bi-folder-fill me-1" />{{ crumb.text }}</span>
                                </li>
                            </ul>
                        </nav>
                        <div class="flex justify-end">
                            <button
                                type="button"
                                class="btn btn-sm btn-primary"
                                :title="t('player.addBlock')"
                                @click="addTemplate()"
                            >
                                <i class="bi bi-folder-plus" />
                            </button>
                        </div>
                    </div>
                    <div
                        class="media-panel grid h-[clamp(18rem,50dvh,30rem)] overflow-hidden"
                        :class="width < 740 ? 'grid-cols-1 grid-rows-2' : 'grid-cols-[34%_minmax(0,1fr)]'"
                    >
                        <VirtualList
                            id="genSource"
                            v-model="mediaStore.folderList.folders"
                            class="h-full min-h-0 py-1 border-(--media-line)"
                            :group="genGroup"
                            :data-key="'uid'"
                            :class="width < 740 ? 'border-b' : 'border-e'"
                            chosen-class="cursor-grabbing"
                            wrap-tag="ul"
                            :sortable="false"
                        >
                            <template #item="{ item }">
                                <li
                                    :id="`folder-${item.uid}`"
                                    :key="item.uid"
                                    class="even:bg-base-100/60 hover:bg-(--media-selection) cursor-grab px-3 py-1 w-full"
                                >
                                    <button
                                        class="w-full truncate text-left"
                                        @click="
                                            ;[
                                                (selectedFolders = []),
                                                mediaStore.getTree(
                                                    `/${mediaStore.folderList.source}/${item.name}`.replace(
                                                        /\/[/]+/g,
                                                        '/',
                                                    ),
                                                    true,
                                                ),
                                            ]
                                        "
                                    >
                                        <i class="bi-folder-fill" />
                                        {{ item.name }}
                                    </button>
                                </li>
                            </template>
                        </VirtualList>
                        <ul class="overflow-auto px-1 pb-1">
                            <li
                                v-for="item in template.sources"
                                :key="item.start"
                                class="flex flex-col gap-1 justify-center items-center border border-(--media-line) rounded-xl mt-1 p-2 bg-base-100"
                            >
                                <div class="flex w-full flex-wrap items-end gap-2">
                                    <label class="fieldset min-w-24 flex-1"
                                        >{{ t('player.start') }}
                                        <input
                                            v-model="item.start"
                                            type="text"
                                            class="input input-sm w-full tabular-nums"
                                        />
                                    </label>
                                    <label class="fieldset min-w-24 flex-1"
                                        >{{ t('player.duration') }}
                                        <input
                                            v-model="item.duration"
                                            type="text"
                                            class="input input-sm w-full tabular-nums"
                                        />
                                    </label>
                                    <label class="flex items-center gap-2 py-2 text-sm">
                                        <input
                                            v-model="item.shuffle"
                                            type="checkbox"
                                            class="checkbox checkbox-xs rounded"
                                        />
                                        {{ t('player.shuffle') }}
                                    </label>
                                </div>
                                <VirtualList
                                    v-model="item.paths"
                                    :group="targetGroup"
                                    :data-key="'uid'"
                                    class="w-full border border-base-content/30 rounded"
                                    :style="`height: ${item.paths ? item.paths.length * 23 + 31 : 300}px`"
                                    wrap-tag="ul"
                                    @drop="addFolderToTemplate"
                                >
                                    <template #item="{ item }">
                                        <li :id="`path-${item.uid}`" :key="item.uid" class="py-0 even:bg-base-200 px-2">
                                            <i class="bi-folder-fill" />
                                            {{ item.name }}
                                        </li>
                                    </template>
                                </VirtualList>

                                <div class="w-full flex justify-end">
                                    <button
                                        type="button"
                                        class="btn btn-sm btn-ghost text-error"
                                        :title="t('player.delete')"
                                        @click="removeTemplate(item)"
                                    >
                                        <i class="bi-trash" />
                                    </button>
                                </div>
                            </li>
                        </ul>
                    </div>
                </div>
            </div>
        </div>
        <template #options>
            <div v-if="!advancedGenerator" class="me-auto flex flex-wrap gap-3">
                <label class="label cursor-pointer gap-2">
                    <span class="label-text">{{ t('player.all') }}</span>
                    <input
                        v-model="generateFromAll"
                        type="checkbox"
                        class="checkbox checkbox-xs rounded"
                        @change="resetCheckboxes()"
                    />
                </label>
                <label class="label cursor-pointer gap-2">
                    <span class="label-text">{{ t('player.shuffle') }}</span>
                    <input v-model="simpleShuffle" type="checkbox" class="checkbox checkbox-xs rounded" />
                </label>
            </div>
        </template>
    </GenericModal>
</template>

<style scoped>
.tab {
    height: 2rem;
    padding-inline: 0.875rem;
    border-radius: 0.5rem;
    font-weight: 500;
    &:checked {
        color: var(--media-blue);
        background: var(--media-selection);
    }
}
.bi-folder-fill {
    color: var(--media-blue);
}
</style>
