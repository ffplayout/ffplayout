<script setup lang="ts">
// @ts-ignore
import MediaInfoButton from '@/components/MediaInfoButton.vue'
import { Splitpanes, Pane } from 'splitpanes'

import { computed, ref, onMounted, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { storeToRefs } from 'pinia'
import { useWindowSize } from '@vueuse/core'

import { useAuth } from '@/stores/auth'
import { useIndex } from '@/stores/index'
import { useConfig } from '@/stores/config'
import { useMedia } from '@/stores/media'

import GenericModal from '@/components/utils/GenericModal.vue'
import VideoPlayer from '@/components/utils/VideoPlayer.vue'

import { authFetch } from '@/composables/authFetch'
import { stringFormatter } from '@/composables/helper'
import { createFilePreviewUrl } from '@/composables/fileAccess'
import { useFileUpload } from '@/composables/useFileUpload'
import { useCatalogImport } from '@/composables/useCatalogImport'

const { t } = useI18n()
const { width } = useWindowSize({ initialWidth: 800 })
const authStore = useAuth()
const configStore = useConfig()
const indexStore = useIndex()
const mediaStore = useMedia()
const { toMin, mediaType, filename, parent, dir_file } = stringFormatter()
const { i } = storeToRefs(useConfig())
const {
    uploadTask,
    currentNumber,
    currentProgress,
    overallProgress,
    resetUploadState,
    uploadFiles: uploadFilesComposable,
} = useFileUpload()

const {
    start: startCatalogImport,
    resume: resumeCatalogImport,
    restore: restoreCatalogImport,
    hasJob: hasCatalogImport,
    active: catalogImportActive,
    finished: catalogImportFinished,
    events: catalogImportEvents,
    error: catalogImportError,
    canResume: catalogImportCanResume,
} = useCatalogImport()
const showCatalogImport = ref(false)
const canImportCatalog = computed(() => authStore.role !== 'user' && configStore.permissions?.media.create_directory)

watch(
    () => canImportCatalog.value ? configStore.channels[configStore.i]?.id : undefined,
    (channel) => void restoreCatalogImport(channel),
    { immediate: true },
)
watch(hasCatalogImport, (hasJob) => { showCatalogImport.value = hasJob })

const catalogSummary = computed(() => {
    const totals = { imported: 0, updated: 0, exists: 0, failed: 0 }
    for (const event of catalogImportEvents.value) totals[event.status]++
    return totals
})

function importCatalog(name?: string, randomThumbnail = false) {
    const channel = configStore.channels[configStore.i]?.id
    if (channel == null || !canImportCatalog.value) return
    showCatalogImport.value = true
    const source = [mediaStore.folderTree.source, name].filter(Boolean).join('/')
    void startCatalogImport(channel, source, randomThumbnail)
}

const horizontal = ref(false)
const deleteName = ref('')
const recursive = ref(false)
const renameOldName = ref('')
const renameOldPath = ref('')
const renameNewName = ref('')
const renameIsFolder = ref(false)
const previewName = ref('')
const previewUrl = ref('')
const previewSource = ref<{ src: string; type: string }>()
const isVideo = ref(false)
const showDeleteModal = ref(false)
const showPreviewModal = ref(false)
const showRenameModal = ref(false)
const showCreateModal = ref(false)
const showUploadModal = ref(false)
const extensions = ref('')
const extensionsArr = ref([] as string[])
const folderName = ref({} as Folder)
const inputFiles = ref([] as File[])
const fileInputName = ref()
const lastPath = ref('')

document.title = `${t('button.media')} | ffplayout`

onMounted(async () => {
    const config_extensions = configStore.playout.storage.extensions
    let extra_extensions = configStore.channels[configStore.i]?.extra_extensions || []

    if (typeof extra_extensions === 'string') {
        extra_extensions = extra_extensions.split(',')
    }

    extensionsArr.value = [...config_extensions, ...extra_extensions].map((ext) => {
        return `.${ext}`
    })

    extensions.value = extensionsArr.value.join(', ')

    if (
        mediaStore.folderTreeChannel !== configStore.channels[configStore.i]?.id ||
        !mediaStore.folderTree.parent ||
        !mediaStore.currentPath
    ) {
        await mediaStore.getTree('')
    }
})

watch([width], () => {
    if (width.value < 640) {
        horizontal.value = true
    } else {
        horizontal.value = false
    }
})

// A folder can hold tens of thousands of clips. Render the rows in steps
// while scrolling instead of all at once.
const FILE_ROWS_STEP = 300
const fileRowLimit = ref(FILE_ROWS_STEP)
const visibleFiles = computed(() => (mediaStore.folderTree.files ?? []).slice(0, fileRowLimit.value))

watch(
    () => mediaStore.folderTree.source,
    () => {
        fileRowLimit.value = FILE_ROWS_STEP
    },
)

function showMoreFiles(event: Event) {
    const list = event.target as HTMLElement
    const total = mediaStore.folderTree.files?.length ?? 0

    if (fileRowLimit.value < total && list.scrollTop + list.clientHeight >= list.scrollHeight - 600) {
        fileRowLimit.value += FILE_ROWS_STEP
    }
}

watch([i], () => {
    mediaStore.getTree('')
})

function handleDragStart(event: any, itemData: any) {
    event.dataTransfer.setData('application/json', JSON.stringify(itemData))
}

function handleDragOver(event: any) {
    if (!configStore.permissions?.media.move) return
    event.target.style.fontWeight = 'bold'

    if (event.target.firstChild && event.target.firstChild.classList.contains('bi-folder-fill')) {
        event.target.firstChild.classList.remove('bi-folder-fill')
        event.target.firstChild.classList.add('bi-folder2-open')
    }
}

function handleDragLeave(event: any) {
    if (event.target && event.target.style) {
        event.target.style.fontWeight = null
    }

    if (event.target.firstChild && event.target.firstChild.classList.contains('bi-folder2-open')) {
        event.target.firstChild.classList.remove('bi-folder2-open')
        event.target.firstChild.classList.add('bi-folder-fill')
    }
}

async function handleDrop(event: any, targetFolder: any, isParent: boolean | null) {
    if (!configStore.permissions?.media.move) return
    const itemData = JSON.parse(event.dataTransfer.getData('application/json'))
    const source = `/${mediaStore.folderTree.source}/${itemData.name}`.replace(/\/[/]+/g, '/')
    let target

    if (isParent === null) {
        target = `${targetFolder}/${itemData.name}`.replace(/\/[/]+/g, '/')
    } else if (isParent) {
        target = `/${parent(mediaStore.folderTree.source)}/${targetFolder.name}/${itemData.name}`.replace(
            /\/[/]+/g,
            '/',
        )
    } else {
        target = `/${mediaStore.folderTree.source}/${targetFolder.name}/${itemData.name}`.replace(/\/[/]+/g, '/')
    }

    event.target.style.fontWeight = null

    if (event.target.firstChild.classList.contains('bi-folder2-open')) {
        event.target.firstChild.classList.remove('bi-folder2-open')
        event.target.firstChild.classList.add('bi-folder-fill')
    }

    if (source !== target) {
        await authFetch<void>(`/api/file/${configStore.channels[configStore.i]?.id}/rename`, {
            method: 'POST',
            headers: { ...configStore.contentType, ...authStore.authHeader },
            body: JSON.stringify({ source, target }),
        })
            .then(() => {
                mediaStore.getTree(mediaStore.folderTree.source)
            })
            .catch((e) => {
                indexStore.msgAlert('error', `${t('media.moveError')}: ${e}`, 3)
            })
    }
}

async function setPreviewData(path: string) {
    /*
        Set path and player options for video preview.
    */
    let fullPath = path
    if (!path.includes('/')) {
        fullPath = `/${mediaStore.folderTree.parent}/${mediaStore.folderTree.source}/${path}`.replace(/\/[/]+/g, '/')
    }

    previewName.value = fullPath.split('/').slice(-1)[0] || ''

    try {
        previewUrl.value = await createFilePreviewUrl(configStore.channels[configStore.i]?.id, fullPath)
    } catch (error) {
        indexStore.msgAlert('error', error instanceof Error ? error.message : String(error), 5)
        return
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

async function deleteFileOrFolder(del: boolean) {
    if (!configStore.permissions?.media.delete) return
    /*
        Delete function, works for files and folders.
    */
    showDeleteModal.value = false

    if (del) {
        await authFetch<void>(`/api/file/${configStore.channels[configStore.i]?.id}/remove`, {
            method: 'POST',
            headers: { ...configStore.contentType, ...authStore.authHeader },
            body: JSON.stringify({ source: deleteName.value, recursive: recursive.value }),
        })
            .then(() => {
                mediaStore.getTree(mediaStore.folderTree.source)
            })
            .catch((e) => {
                indexStore.msgAlert('error', `${t('media.deleteError')}: ${e}`, 5)
            })

        recursive.value = false
    }

    deleteName.value = ''
}

function setRenameValues(path: string, isFolder: boolean) {
    const filepath = dir_file(path)

    renameOldName.value = filepath.file
    renameOldPath.value = filepath.dir
    renameNewName.value = filepath.file
    renameIsFolder.value = isFolder
    showRenameModal.value = true
}

async function renameFile(ren: boolean) {
    if (!configStore.permissions?.media.move) return
    /*
        Form submit for file rename request.
    */
    showRenameModal.value = false

    if (ren && renameOldName.value !== renameNewName.value) {
        await authFetch<void>(`/api/file/${configStore.channels[configStore.i]?.id}/rename`, {
            method: 'POST',
            headers: { ...configStore.contentType, ...authStore.authHeader },
            body: JSON.stringify({
                source: `${renameOldPath.value}${renameOldName.value}`,
                target: `${renameOldPath.value}${renameNewName.value}`,
            }),
        })
            .then(() => {
                mediaStore.getTree(mediaStore.folderTree.source)
            })
            .catch((e) => {
                indexStore.msgAlert('error', `${t('media.moveError')}: ${e}`, 3)
            })
    }

    renameOldName.value = ''
    renameOldPath.value = ''
    renameNewName.value = ''
    renameIsFolder.value = false
}

function closePlayer() {
    showPreviewModal.value = false
    isVideo.value = false
}

async function createFolder(create: boolean) {
    if (!configStore.permissions?.media.create_directory) return
    showCreateModal.value = false

    if (create) {
        const path = `${mediaStore.folderTree.source}/${folderName.value.name}`.replace(/\/[/]+/g, '/')
        lastPath.value = mediaStore.folderTree.source

        if (mediaStore.folderTree.folders.includes(folderName.value)) {
            indexStore.msgAlert('warning', `${t('media.folderExists')}! "${folderName.value.name}"`, 2)

            return
        }

        await authFetch(`/api/file/${configStore.channels[configStore.i]?.id}/create-folder`, {
            method: 'POST',
            headers: { ...configStore.contentType, ...authStore.authHeader },
            body: JSON.stringify({ source: path }),
        })
            .then(() => {
                indexStore.msgAlert('success', t('media.folderCreate'), 2)
            })
            .catch((e: string) => {
                indexStore.msgAlert('error', `${t('media.folderError')}: ${e}`, 3)
                indexStore.alertVariant = 'error'
            })

        mediaStore.getTree(lastPath.value)
    }

    folderName.value = {} as Folder
}

function onFileChange(evt: any) {
    const files = evt.target.files || evt.dataTransfer.files

    if (!files.length) {
        return
    }

    inputFiles.value = files
}

async function uploadFiles(upl: boolean) {
    if (!configStore.permissions?.media.upload) return
    if (upl) {
        await authStore.inspectToken()
        lastPath.value = mediaStore.folderTree.source

        const filesToUpload = Array.from(inputFiles.value).filter((file) => {
            if (mediaStore.folderTree.files.find((f) => f.name === file.name)) {
                indexStore.msgAlert('warning', t('media.fileExists'), 3)
                return false
            }
            return true
        })

        try {
            await uploadFilesComposable(filesToUpload, {
                buildRequest: (_file, currentIndex, batchCount) => ({
                    url: `/api/file/${configStore.channels[configStore.i]?.id}/upload?path=${encodeURIComponent(
                        mediaStore.crumbs[mediaStore.crumbs.length - 1]?.path ?? '',
                    )}`,
                    headers: authStore.authHeader,
                    method: 'PUT',
                    currentIndex,
                    batchCount,
                }),
            })
        } catch (err: any) {
            indexStore.msgAlert('error', err.message || t('media.folderError'), 3)
        }

        uploadTask.value = t('media.uploadDone')
        mediaStore.getTree(lastPath.value)

        setTimeout(() => {
            fileInputName.value = null
            inputFiles.value = []
            resetUploadState()
            showUploadModal.value = false
        }, 1500)
    } else {
        fileInputName.value = null
        inputFiles.value = []
        resetUploadState()
        showUploadModal.value = false
    }
}
</script>
<template>
    <div>
        <div class="flex h-[calc(100vh-140px)] flex-col px-2">
            <nav class="text-sm breadcrumbs shrink-0 px-2">
                <ul @dragover.prevent>
                    <li
                        v-for="(crumb, index) in mediaStore.crumbs"
                        :key="index"
                        @drop="handleDrop($event, crumb.path, null)"
                        @dragover="handleDragOver"
                        @dragleave="handleDragLeave"
                    >
                        <button
                            v-if="mediaStore.crumbs.length > 1 && mediaStore.crumbs.length - 1 > index"
                            @click="mediaStore.getTree(crumb.path)"
                        >
                            <i class="bi-folder-fill" />
                            {{ crumb.text }}
                        </button>
                        <span v-else>{{ crumb.text }}</span>
                    </li>
                </ul>
            </nav>

            <div class="relative min-h-0 flex-1 bg-base-100">
                <div v-if="mediaStore.isLoading" class="w-full h-full absolute z-10 flex justify-center bg-base-100/70">
                    <span class="loading loading-spinner loading-lg" />
                </div>
                <Splitpanes :horizontal="horizontal" class="h-full border border-base-content/30 rounded-sm shadow">
                    <Pane
                        min-size="14"
                        max-size="80"
                        size="20"
                        class="h-full bg-base-300"
                        :class="horizontal ? 'rounded-t' : 'rounded-s'"
                    >
                        <div class="relative h-full overflow-y-auto">
                            <table
                                v-if="mediaStore.folderTree.parent"
                                class="table table-zebra table-fixed"
                                @dragover.prevent
                            >
                                <tbody>
                                    <template v-if="mediaStore.folderTree.parent_folders.length > 0">
                                        <tr
                                            v-for="folder in mediaStore.folderTree.parent_folders"
                                            :key="folder.uid"
                                            class="grid grid-cols-[auto] border-b border-base-content/20"
                                            :class="
                                                filename(mediaStore.folderTree.source) === folder.name &&
                                                'bg-secondary! text-black'
                                            "
                                            @drop="handleDrop($event, folder, true)"
                                            @dragover="handleDragOver"
                                            @dragleave="handleDragLeave"
                                        >
                                            <td class="px-2 py-1.5 truncate">
                                                <a
                                                    class="cursor-pointer"
                                                    @click="
                                                        mediaStore.getTree(
                                                            `/${parent(mediaStore.folderTree.source)}/${folder.name}`,
                                                        )
                                                    "
                                                >
                                                    <i class="bi-folder-fill" />
                                                    {{ folder.name }}
                                                </a>
                                            </td>
                                        </tr>
                                    </template>

                                    <tr v-else>
                                        <td class="px-2 py-1.5 border-b border-base-content/20">
                                            <i class="bi-folder-fill" />
                                            {{ mediaStore.folderTree.parent }}
                                        </td>
                                    </tr>
                                </tbody>
                            </table>
                        </div>
                    </Pane>
                    <Pane class="h-full bg-base-300!" :class="horizontal ? 'rounded-b' : 'rounded-e'">
                        <div class="relative h-full overflow-y-auto" @scroll.passive="showMoreFiles">
                            <table
                                v-if="mediaStore.folderTree.parent"
                                class="table table-zebra table-fixed"
                                @dragover.prevent
                            >
                                <tbody>
                                    <tr
                                        v-for="folder in mediaStore.folderTree.folders"
                                        :key="folder.uid"
                                        class="grid grid-cols-[minmax(0,1fr)_72px] border-b border-base-content/20"
                                        @drop="handleDrop($event, folder, false)"
                                        @dragover="handleDragOver"
                                        @dragleave="handleDragLeave"
                                    >
                                        <td class="px-2 py-1.5 truncate cursor-pointer">
                                            <a
                                                class="truncate"
                                                @click="
                                                    mediaStore.getTree(
                                                        `/${mediaStore.folderTree.source}/${folder.name}`,
                                                    )
                                                "
                                            >
                                                <i class="bi-folder-fill" />
                                                {{ folder.name }}
                                            </a>
                                        </td>
                                        <td class="flex justify-end px-2 py-1.5">
                                            <button
                                                class="w-6 shrink-0 opacity-30 hover:opacity-100 cursor-pointer"
                                                :title="t('media.rename')"
                                                :disabled="!configStore.permissions?.media.move"
                                                @click="
                                                    setRenameValues(
                                                        `/${mediaStore.folderTree.source}/${folder.name}`.replace(
                                                            /\/[/]+/g,
                                                            '/',
                                                        ),
                                                        true,
                                                    )
                                                "
                                            >
                                                <i class="bi-pencil-square" />
                                            </button>
                                            <button
                                                class="w-6 shrink-0 opacity-30 hover:opacity-100 cursor-pointer"
                                                :title="t('media.delete')"
                                                :disabled="!configStore.permissions?.media.delete"
                                                @click="
                                                    ;((showDeleteModal = true),
                                                        (deleteName =
                                                            `/${mediaStore.folderTree.source}/${folder.name}`.replace(
                                                                /\/[/]+/g,
                                                                '/',
                                                            )))
                                                "
                                            >
                                                <i class="bi-x-circle-fill" />
                                            </button>
                                        </td>
                                    </tr>
                                    <tr
                                        v-for="(element, index) in visibleFiles"
                                        :id="`file_${index}`"
                                        :key="element.name"
                                        class="grid grid-cols-[minmax(0,1fr)_222px] border-b border-base-content/20"
                                        draggable="true"
                                        @dragstart="handleDragStart($event, element)"
                                    >
                                        <td class="px-2 py-1.5 truncate cursor-grab">
                                            <i
                                                v-if="mediaType(element.name) === 'audio'"
                                                class="bi-music-note-beamed"
                                            />
                                            <i v-else-if="mediaType(element.name) === 'video'" class="bi-film" />
                                            <i
                                                v-else-if="mediaType(element.name) === 'image'"
                                                class="bi-file-earmark-image"
                                            />
                                            <i v-else class="bi-file-binary" />

                                            {{ element.name }}
                                        </td>
                                        <td class="px-2 py-1.5 flex">
                                            <div class="min-w-0 flex-1 truncate">{{ toMin(element.duration) }}</div>

                                            <button
                                                v-if="canImportCatalog"
                                                type="button"
                                                class="w-6 shrink-0 cursor-pointer"
                                                :title="t('media.catalogImport')"
                                                :aria-label="t('media.catalogImport')"
                                                :disabled="catalogImportActive"
                                                @click="importCatalog(element.name)"
                                            >
                                                <i class="bi-database-add" />
                                            </button>

                                            <button
                                                v-if="canImportCatalog && mediaType(element.name) === 'video'"
                                                type="button"
                                                class="w-6 shrink-0 cursor-pointer"
                                                :title="t('media.createThumbnail')"
                                                :aria-label="t('media.createThumbnail')"
                                                :disabled="catalogImportActive"
                                                @click="importCatalog(element.name, true)"
                                            >
                                                <i class="bi-camera" />
                                            </button>

                                            <MediaInfoButton
                                                class="w-6 shrink-0"
                                                :source="[mediaStore.folderTree.source, element.name].filter(Boolean).join('/').replace(/^\/+/, '')"
                                            />

                                            <button
                                                class="w-6 shrink-0 cursor-pointer"
                                                :title="t('media.preview')"
                                                @click=";((showPreviewModal = true), setPreviewData(element.name))"
                                            >
                                                <i class="bi-play-fill inline-block translate-x-0.5" />
                                            </button>

                                            <button
                                                class="w-6 shrink-0 cursor-pointer"
                                                :title="t('media.rename')"
                                                :disabled="!configStore.permissions?.media.move"
                                                @click="
                                                    setRenameValues(
                                                        `/${mediaStore.folderTree.source}/${element.name}`.replace(
                                                            /\/[/]+/g,
                                                            '/',
                                                        ),
                                                        false,
                                                    )
                                                "
                                            >
                                                <i class="bi-pencil-square" />
                                            </button>

                                            <button
                                                class="w-6 shrink-0 opacity-30 hover:opacity-100 cursor-pointer"
                                                :title="t('media.delete')"
                                                :disabled="!configStore.permissions?.media.delete"
                                                @click="
                                                    ;((showDeleteModal = true),
                                                        (deleteName =
                                                            `/${mediaStore.folderTree.source}/${element.name}`.replace(
                                                                /\/[/]+/g,
                                                                '/',
                                                            )))
                                                "
                                            >
                                                <i class="bi-x-circle-fill" />
                                            </button>
                                        </td>
                                    </tr>
                                </tbody>
                            </table>
                        </div>
                    </Pane>
                </Splitpanes>
            </div>

            <div class="flex justify-end py-4 pe-2">
                <div class="join">
                    <button
                        v-if="canImportCatalog"
                        type="button"
                        class="btn btn-sm btn-primary join-item"
                        :title="t('media.catalogImportFolder')"
                        :aria-label="t('media.catalogImportFolder')"
                        :disabled="catalogImportActive"
                        @click="importCatalog()"
                    >
                        <i class="bi-database-add" />
                    </button>
                    <button
                        class="btn btn-sm btn-primary join-item"
                        :title="t('media.create')"
                        :disabled="!configStore.permissions?.media.create_directory"
                        @click="showCreateModal = true"
                    >
                        <i class="bi-folder-plus" />
                    </button>
                    <button
                        class="btn btn-sm btn-primary join-item"
                        :title="t('media.upload')"
                        :disabled="!configStore.permissions?.media.upload"
                        @click="showUploadModal = true"
                    >
                        <i class="bi-upload" />
                    </button>
                </div>
            </div>
        </div>

        <section
            v-if="showCatalogImport"
            class="rounded-box border border-base-content/20 bg-base-200 p-3"
            :aria-label="t('media.catalogImport')"
        >
            <div class="flex items-center justify-between gap-2">
                <p role="status">
                    <span v-if="catalogImportActive" class="loading loading-spinner loading-xs me-2" />
                    {{ t(catalogImportFinished ? 'media.catalogFinished' : 'media.catalogImport') }}
                    <span v-if="catalogImportEvents.length">({{ catalogImportEvents.length }})</span>
                </p>
                <button
                    v-if="!catalogImportActive"
                    type="button"
                    class="btn btn-ghost btn-sm"
                    :aria-label="t('media.catalogClose')"
                    @click="showCatalogImport = false"
                >
                    <i class="bi-x-lg" />
                </button>
            </div>
            <ul v-if="catalogImportFinished" class="flex flex-wrap gap-x-4 text-sm">
                <li v-for="(count, status) in catalogSummary" :key="status">
                    {{ t(`media.catalogStatus.${status}`) }} {{ count }}
                </li>
            </ul>
            <p v-if="catalogImportError" class="text-error">{{ catalogImportError }}</p>
            <button
                v-if="catalogImportCanResume"
                type="button"
                class="btn btn-sm"
                @click="resumeCatalogImport"
            >{{ t('media.catalogReconnect') }}</button>
            <ul class="max-h-48 overflow-y-auto text-sm">
                <li v-for="(event, number) in catalogImportEvents" :key="number" class="py-1">
                    <strong :class="event.status === 'failed' && 'text-error'">{{ t(`media.catalogStatus.${event.status}`) }}</strong>
                    {{ event.path }}
                    <span v-if="event.detail">{{ event.detail }}</span>
                </li>
            </ul>
        </section>

        <GenericModal
            :show="showDeleteModal"
            :title="`${t('media.delete')} ${
                extensionsArr.some((suffix) => deleteName.endsWith(suffix)) ? t('media.file') : t('media.folder')
            }`"
            :text="`${t('media.deleteQuestion')}:\n${deleteName}`"
            :modal-action="deleteFileOrFolder"
        >
            <div>
                <input
                    class="input input-sm w-full text-base-content/80!"
                    type="text"
                    :value="dir_file(deleteName).file"
                    disabled
                />
                <div v-if="!extensionsArr.some((suffix) => deleteName.endsWith(suffix))" class="form-control mt-3">
                    <fieldset class="fieldset rounded-box w-full">
                        <label class="fieldset-label text-base-content">
                            <input v-model="recursive" type="checkbox" class="checkbox checkbox-accent" />
                            {{ t('media.recursive') }}
                        </label>
                    </fieldset>
                </div>
            </div>
        </GenericModal>

        <GenericModal
            :show="showPreviewModal"
            :title="`${t('media.preview')}: ${previewName}`"
            :modal-action="closePlayer"
            :hide-buttons="true"
        >
            <div class="w-5xl max-w-full aspect-video">
                <VideoPlayer v-if="isVideo && previewSource" :src="previewSource.src" :type="previewSource.type" />
                <img v-else :src="previewUrl" class="img-fluid" :alt="previewName" />
            </div>
        </GenericModal>

        <GenericModal :show="showRenameModal" :title="t('media.rename')" :modal-action="renameFile">
            <fieldset class="fieldset">
                <legend class="fieldset-legend">
                    {{ renameIsFolder ? t('media.foldername') : t('media.newFile') }}
                </legend>
                <input v-model="renameNewName" type="text" class="input input-sm w-full" />
            </fieldset>
        </GenericModal>

        <GenericModal :show="showCreateModal" :title="t('media.createFolder')" :modal-action="createFolder">
            <fieldset class="fieldset">
                <legend class="fieldset-legend">{{ t('media.foldername') }}</legend>
                <input v-model="folderName.name" type="text" class="input input-sm w-full" />
            </fieldset>
        </GenericModal>

        <GenericModal
            :show="showUploadModal"
            :title="t('media.upload')"
            :disabled="!configStore.permissions?.media.upload"
            :modal-action="uploadFiles"
        >
            <div class="w-175 max-w-full">
                <input
                    ref="fileInputName"
                    type="file"
                    class="file-input w-full"
                    :accept="extensions"
                    multiple
                    @change="onFileChange"
                />

                <fieldset class="fieldset">
                    <legend class="fieldset-legend">{{ t('media.current') }}:</legend>
                    <progress class="progress progress-accent" :value="currentProgress" max="100" />
                </fieldset>

                <fieldset class="fieldset">
                    <legend class="fieldset-legend">
                        {{ t('media.overall') }} ({{ currentNumber }}/{{ inputFiles.length }}):
                    </legend>
                    <progress class="progress progress-accent" :value="overallProgress" max="100" />
                </fieldset>

                <fieldset class="fieldset">
                    <legend class="fieldset-legend">{{ t('media.uploading') }}</legend>
                    <input
                        v-model="uploadTask"
                        type="text"
                        class="input input-sm w-full text-base-content/70"
                        disabled
                    />
                </fieldset>
            </div>
        </GenericModal>
    </div>
</template>
