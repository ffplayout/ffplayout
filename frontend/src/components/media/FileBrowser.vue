<script setup lang="ts">
// @ts-ignore
import MediaInfoButton from '@/components/MediaInfoButton.vue'
import { Splitpanes, Pane } from 'splitpanes'

import { computed, ref, onMounted, onBeforeUnmount, watch } from 'vue'
import { RouterLink } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { useWindowSize } from '@vueuse/core'

import { useAuth } from '@/stores/auth'
import { useIndex } from '@/stores/index'
import { useConfig } from '@/stores/config'
import { useMedia } from '@/stores/media'

import CatalogImportNotifications from '@/components/media/CatalogImportNotifications.vue'
import CatalogThumbnail from '@/components/media/CatalogThumbnail.vue'
import GenericModal from '@/components/utils/GenericModal.vue'
import VideoPlayer from '@/components/utils/VideoPlayer.vue'

import { authFetch } from '@/composables/authFetch'
import { stringFormatter } from '@/composables/helper'
import { createFilePreviewUrl, fetchStorageImage } from '@/composables/fileAccess'
import { useFileUpload } from '@/composables/useFileUpload'
import { useCatalogImport } from '@/composables/useCatalogImport'

const { t } = useI18n()
const { width } = useWindowSize({ initialWidth: 800 })
const authStore = useAuth()
const configStore = useConfig()
const indexStore = useIndex()
const mediaStore = useMedia()
const { toMin, mediaType, filename, parent, dir_file } = stringFormatter()
const channelId = computed(() => configStore.channels[configStore.i]?.id)
const {
    uploadTask,
    uploading,
    currentNumber,
    currentProgress,
    overallProgress,
    resetUploadState,
    uploadFiles: uploadFilesComposable,
} = useFileUpload()

const notifications = ref<InstanceType<typeof CatalogImportNotifications>>()
const {
    start: startCatalogImport,
    resume: resumeCatalogImport,
    restore: restoreCatalogImport,
    active: catalogImportActive,
    progress: catalogImportProgress,
    error: catalogImportError,
    canResume: catalogImportCanResume,
    cancel: cancelCatalogImport,
    canCancel: catalogImportCanCancel,
    cancelling: catalogImportCancelling,
} = useCatalogImport((event) => notifications.value?.show(event))
const canImportCatalog = computed(() => authStore.role !== 'user' && configStore.permissions?.media.create_directory)

watch(
    () => (canImportCatalog.value ? configStore.channels[configStore.i]?.id : undefined),
    (channel) => {
        notifications.value?.clear()
        void restoreCatalogImport(channel)
    },
    { immediate: true },
)
function importCatalog(name?: string, randomThumbnail = false, force = false) {
    const channel = configStore.channels[configStore.i]?.id
    if (channel == null || !canImportCatalog.value) return
    notifications.value?.clear()
    const source = [mediaStore.folderTree.source, name].filter(Boolean).join('/')
    void startCatalogImport(channel, source, randomThumbnail, force)
}

const horizontal = computed(() => width.value < 640)
const deleteName = ref('')
const deleteIsFolder = ref(false)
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
const extensions = computed(() => {
    const extra = configStore.channels[configStore.i]?.extra_extensions ?? []
    return [...configStore.playout.storage.extensions, ...(typeof extra === 'string' ? extra.split(',') : extra)]
        .map((ext) => ext.trim().replace(/^\./, '').toLowerCase())
        .filter(Boolean)
})
const acceptedFiles = computed(() => extensions.value.map((ext) => `.${ext}`).join(', '))
const folderName = ref({} as Folder)
const inputFiles = ref([] as File[])
const uploadCloseTimer = ref<ReturnType<typeof setTimeout>>()
let previewRequest: AbortController | undefined
let previewObjectUrl: string | undefined

document.title = `${t('button.media')} | ffplayout`

onMounted(async () => {
    if (
        mediaStore.folderTreeChannel !== configStore.channels[configStore.i]?.id ||
        !mediaStore.folderTree.parent ||
        !mediaStore.currentPath
    ) {
        await mediaStore.getTree('')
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

watch(showUploadModal, (open) => {
    if (open) return
    clearTimeout(uploadCloseTimer.value)
    uploadCloseTimer.value = undefined
    inputFiles.value = []
    if (!uploading.value) resetUploadState()
})

watch(channelId, (channel) => {
    closePlayer()
    showDeleteModal.value = false
    showRenameModal.value = false
    showCreateModal.value = false
    showUploadModal.value = false
    folderName.value = {} as Folder
    if (channel != null) void mediaStore.getTree('')
})
onBeforeUnmount(() => {
    clearTimeout(uploadCloseTimer.value)
    closePlayer()
})

function handleDragStart(event: any, itemData: any) {
    event.dataTransfer.setData('application/json', JSON.stringify(itemData))
}

function handleDragOver(event: DragEvent) {
    if (!configStore.permissions?.media.move) return
    ;(event.currentTarget as HTMLElement).classList.add('drop-target')
}

function handleDragLeave(event: DragEvent) {
    ;(event.currentTarget as HTMLElement).classList.remove('drop-target')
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

    handleDragLeave(event)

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

function browserPath(name: string) {
    return [mediaStore.folderTree.source, name].filter(Boolean).join('/')
}

function isWebp(name: string) {
    return /\.webp$/i.test(name)
}

function canImportFile(name: string) {
    if (!canImportCatalog.value) return false
    if (!isWebp(name)) return true

    return (
        extensions.value.includes('webp') &&
        !['00-thumbnails', '00-sprites'].includes(mediaStore.folderTree.source.split('/')[0] ?? '')
    )
}

async function setPreviewData(name: string) {
    closePlayer()
    const request = new AbortController()
    previewRequest = request
    previewName.value = name
    showPreviewModal.value = true

    try {
        const channel = channelId.value
        if (channel != null && isWebp(name)) {
            const image = await fetchStorageImage(channel, browserPath(name), request.signal)
            if (request.signal.aborted) return
            previewObjectUrl = URL.createObjectURL(image)
            previewUrl.value = previewObjectUrl
            return
        }

        const url = await createFilePreviewUrl(channel, browserPath(name), request.signal, true)
        if (request.signal.aborted) return

        const ext = name.split('.').pop()?.toLowerCase()
        const kind = mediaType(name)
        const fileType = kind === 'audio' ? `audio/${ext}` : kind === 'live' ? 'application/x-mpegURL' : `video/${ext}`
        isVideo.value = kind !== 'image' && configStore.playout.storage.extensions.includes(`${ext}`)
        previewSource.value = isVideo.value ? { src: url, type: fileType } : undefined
        previewUrl.value = url
    } catch (error) {
        if (request.signal.aborted) return
        closePlayer()
        indexStore.msgAlert('error', error instanceof Error ? error.message : String(error), 5)
    }
}

function confirmDelete(name: string, isFolder: boolean) {
    deleteName.value = browserPath(name)
    deleteIsFolder.value = isFolder
    recursive.value = false
    showDeleteModal.value = true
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
            body: JSON.stringify({ source: deleteName.value, recursive: deleteIsFolder.value && recursive.value }),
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
    previewRequest?.abort()
    previewRequest = undefined
    if (previewObjectUrl) URL.revokeObjectURL(previewObjectUrl)
    previewObjectUrl = undefined
    showPreviewModal.value = false
    isVideo.value = false
    previewUrl.value = ''
    previewSource.value = undefined
}

async function createFolder(create: boolean) {
    if (!configStore.permissions?.media.create_directory) return
    showCreateModal.value = false

    if (create) {
        const path = `${mediaStore.folderTree.source}/${folderName.value.name}`.replace(/\/[/]+/g, '/')
        const channel = channelId.value
        const lastPath = mediaStore.folderTree.source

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

        if (channel === channelId.value) void mediaStore.getTree(lastPath)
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
    if (!upl) {
        showUploadModal.value = false
        return
    }
    if (configStore.permissions?.media.upload && !uploading.value) {
        const channel = channelId.value
        if (channel == null || channel !== mediaStore.folderTreeChannel) return
        const path = mediaStore.folderTree.source
        const url = `/api/file/${channel}/upload?path=${encodeURIComponent(mediaStore.crumbs.at(-1)?.path ?? '')}`
        await authStore.inspectToken()
        if (
            channel !== channelId.value ||
            path !== mediaStore.folderTree.source ||
            !showUploadModal.value ||
            uploading.value
        )
            return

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
                    url,
                    headers: authStore.authHeader,
                    method: 'PUT',
                    currentIndex,
                    batchCount,
                }),
            })
        } catch (err: any) {
            indexStore.msgAlert('error', err.message || t('media.folderError'), 3)
            return
        }

        if (channel !== channelId.value || !showUploadModal.value) {
            resetUploadState()
            return
        }
        uploadTask.value = t('media.uploadDone')
        void mediaStore.getTree(path)

        uploadCloseTimer.value = setTimeout(() => {
            showUploadModal.value = false
        }, 1500)
    }
}
</script>
<template>
    <div class="h-full">
        <CatalogImportNotifications
            ref="notifications"
            :active="catalogImportActive"
            :progress="catalogImportProgress"
            :error="catalogImportError"
            :can-resume="catalogImportCanResume"
            :can-cancel="catalogImportCanCancel"
            :cancelling="catalogImportCancelling"
            @cancel="cancelCatalogImport"
            @resume="resumeCatalogImport"
            @dismiss-error="catalogImportError = ''"
        />
        <div class="flex h-full min-h-80 flex-col">
            <header class="flex flex-wrap items-center gap-2 mb-3">
                <h1 class="media-title">{{ t('mediaLibrary.browser') }}</h1>
                <div class="flex items-center gap-2 ms-auto">
                    <RouterLink
                        v-if="authStore.role === 'global_admin' || authStore.role === 'channel_admin'"
                        class="btn btn-sm btn-ghost px-2"
                        :aria-label="t('mediaLibrary.importSettings')"
                        :title="t('mediaLibrary.importSettings')"
                        :to="{
                            name: 'media-filename-rules',
                            query: { channel: configStore.channels[configStore.i]?.id },
                        }"
                    >
                        <i class="bi-sliders" />
                        <span class="hidden sm:inline">{{ t('mediaLibrary.importSettings') }}</span>
                    </RouterLink>
                    <div class="flex gap-1">
                        <button
                            v-if="canImportCatalog"
                            type="button"
                            class="btn btn-sm btn-square btn-primary"
                            :title="t('media.catalogImportFolder')"
                            :aria-label="t('media.catalogImportFolder')"
                            :disabled="catalogImportActive"
                            @click="importCatalog()"
                        >
                            <i class="bi-database-add" />
                        </button>
                        <button
                            v-if="canImportCatalog"
                            type="button"
                            class="btn btn-sm btn-square"
                            :title="t('mediaLibrary.forceRescan')"
                            :aria-label="t('mediaLibrary.forceRescan')"
                            :disabled="catalogImportActive"
                            @click="importCatalog(undefined, false, true)"
                        >
                            <i class="bi-arrow-repeat" />
                        </button>
                        <button
                            class="btn btn-sm btn-square"
                            :title="t('media.create')"
                            :disabled="!configStore.permissions?.media.create_directory"
                            @click="showCreateModal = true"
                        >
                            <i class="bi-folder-plus" />
                        </button>
                        <button
                            class="btn btn-sm btn-square"
                            :title="t('media.upload')"
                            :disabled="!configStore.permissions?.media.upload || uploading"
                            @click="showUploadModal = true"
                        >
                            <i class="bi-upload" />
                        </button>
                    </div>
                </div>
            </header>
            <div class="media-panel flex min-h-0 flex-1 flex-col overflow-hidden">
                <nav class="text-sm breadcrumbs shrink-0 px-4 py-2.5 border-b border-(--media-line)">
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
                                <i class="bi-folder-fill me-1" />
                                {{ crumb.text }}
                            </button>
                            <span v-else class="font-semibold"
                                ><i class="bi-folder2-open me-2 text-(--media-blue)" aria-hidden="true" />{{
                                    crumb.text
                                }}</span
                            >
                        </li>
                    </ul>
                </nav>

                <div class="relative min-h-0 flex-1 bg-base-100">
                    <div
                        v-if="mediaStore.isLoading"
                        class="w-full h-full absolute z-10 flex justify-center bg-base-100/70"
                    >
                        <span class="loading loading-spinner loading-lg" />
                    </div>
                    <Splitpanes :horizontal="horizontal" class="browser-panes h-full">
                        <Pane
                            min-size="14"
                            max-size="80"
                            :size="horizontal ? 25 : 22"
                            class="h-full bg-(--media-surface)"
                            :class="horizontal ? 'rounded-t' : 'rounded-s'"
                        >
                            <div class="relative h-full overflow-y-auto p-1.5">
                                <table v-if="mediaStore.folderTree.parent" class="table table-fixed" @dragover.prevent>
                                    <tbody>
                                        <template v-if="mediaStore.folderTree.parent_folders.length > 0">
                                            <tr
                                                v-for="folder in mediaStore.folderTree.parent_folders"
                                                :key="folder.uid"
                                                class="folder-row grid grid-cols-[minmax(0,1fr)]"
                                                :class="
                                                    filename(mediaStore.folderTree.source) === folder.name &&
                                                    'selected-folder'
                                                "
                                                @drop="handleDrop($event, folder, true)"
                                                @dragover="handleDragOver"
                                                @dragleave="handleDragLeave"
                                            >
                                                <td class="px-2 py-1.5 truncate">
                                                    <button
                                                        type="button"
                                                        :title="folder.name"
                                                        class="w-full cursor-pointer truncate text-start"
                                                        @click="
                                                            mediaStore.getTree(
                                                                `/${parent(mediaStore.folderTree.source)}/${folder.name}`,
                                                            )
                                                        "
                                                    >
                                                        <i class="bi-folder-fill me-1" />
                                                        {{ folder.name }}
                                                    </button>
                                                </td>
                                            </tr>
                                        </template>

                                        <tr v-else>
                                            <td class="px-2 py-1.5 truncate">
                                                <i class="bi-folder-fill me-1" />
                                                {{ mediaStore.folderTree.parent }}
                                            </td>
                                        </tr>
                                    </tbody>
                                </table>
                            </div>
                        </Pane>
                        <Pane class="h-full bg-(--media-surface)" :class="horizontal ? 'rounded-b' : 'rounded-e'">
                            <div class="relative h-full overflow-y-auto p-1.5" @scroll.passive="showMoreFiles">
                                <table v-if="mediaStore.folderTree.parent" class="table table-fixed" @dragover.prevent>
                                    <tbody>
                                        <tr
                                            v-for="folder in mediaStore.folderTree.folders"
                                            :key="folder.uid"
                                            class="folder-row grid grid-cols-[minmax(0,1fr)_auto]"
                                            @drop="handleDrop($event, folder, false)"
                                            @dragover="handleDragOver"
                                            @dragleave="handleDragLeave"
                                        >
                                            <td class="px-2 py-1.5 truncate">
                                                <button
                                                    type="button"
                                                    :title="folder.name"
                                                    class="w-full cursor-pointer truncate text-start"
                                                    @click="
                                                        mediaStore.getTree(
                                                            `/${mediaStore.folderTree.source}/${folder.name}`,
                                                        )
                                                    "
                                                >
                                                    <i class="bi-folder-fill me-1" />
                                                    {{ folder.name }}
                                                </button>
                                            </td>
                                            <td class="row-actions flex items-center justify-end gap-1 px-2 py-1">
                                                <button
                                                    class="file-action"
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
                                                    class="file-action delete-action"
                                                    :title="t('media.delete')"
                                                    :disabled="!configStore.permissions?.media.delete"
                                                    @click="confirmDelete(folder.name, true)"
                                                >
                                                    <i class="bi-x-circle-fill" />
                                                </button>
                                            </td>
                                        </tr>
                                        <tr
                                            v-for="(element, index) in visibleFiles"
                                            :id="`file_${index}`"
                                            :key="element.name"
                                            class="file-row grid items-center grid-cols-[minmax(0,1fr)_auto]"
                                            draggable="true"
                                            @dragstart="handleDragStart($event, element)"
                                        >
                                            <td :title="element.name" class="flex items-center px-2 py-1.5 cursor-grab">
                                                <div
                                                    v-if="isWebp(element.name)"
                                                    class="me-2 w-14 shrink-0 overflow-hidden rounded"
                                                >
                                                    <CatalogThumbnail
                                                        :channel="channelId"
                                                        :path="browserPath(element.name)"
                                                    />
                                                </div>
                                                <i
                                                    v-else-if="mediaType(element.name) === 'audio'"
                                                    class="bi-music-note-beamed"
                                                />
                                                <i v-else-if="mediaType(element.name) === 'video'" class="bi-film" />
                                                <i
                                                    v-else-if="mediaType(element.name) === 'image'"
                                                    class="bi-file-earmark-image"
                                                />
                                                <i v-else class="bi-file-binary" />

                                                <span class="truncate">{{ element.name }}</span>
                                            </td>
                                            <td class="row-actions flex items-center justify-end gap-1 px-2 py-1">
                                                <div
                                                    class="me-2 hidden text-sm tabular-nums text-base-content/70 sm:block"
                                                >
                                                    {{ toMin(element.duration) }}
                                                </div>

                                                <button
                                                    v-if="canImportFile(element.name)"
                                                    type="button"
                                                    class="file-action"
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
                                                    class="file-action"
                                                    :title="t('media.createThumbnail')"
                                                    :aria-label="t('media.createThumbnail')"
                                                    :disabled="catalogImportActive"
                                                    @click="importCatalog(element.name, true)"
                                                >
                                                    <i class="bi-camera" />
                                                </button>

                                                <MediaInfoButton
                                                    class="file-action"
                                                    :source="
                                                        [mediaStore.folderTree.source, element.name]
                                                            .filter(Boolean)
                                                            .join('/')
                                                            .replace(/^\/+/, '')
                                                    "
                                                />

                                                <button
                                                    type="button"
                                                    class="file-action"
                                                    :title="t('media.preview')"
                                                    :aria-label="t('media.preview')"
                                                    @click="setPreviewData(element.name)"
                                                >
                                                    <i
                                                        :class="
                                                            mediaType(element.name) === 'image'
                                                                ? 'bi-image'
                                                                : 'bi-play-fill'
                                                        "
                                                    />
                                                </button>

                                                <button
                                                    class="file-action"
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
                                                    class="file-action delete-action"
                                                    :title="t('media.delete')"
                                                    :disabled="!configStore.permissions?.media.delete"
                                                    @click="confirmDelete(element.name, false)"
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
            </div>
        </div>

        <GenericModal
            destructive
            :confirm-label="t('media.delete')"
            :show="showDeleteModal"
            :title="`${t('media.delete')} ${deleteIsFolder ? t('media.folder') : t('media.file')}`"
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
                <div v-if="deleteIsFolder" class="form-control mt-3">
                    <fieldset class="fieldset rounded-box w-full">
                        <label class="fieldset-label text-base-content">
                            <input v-model="recursive" type="checkbox" class="checkbox checkbox-sm" />
                            {{ t('media.recursive') }}
                        </label>
                    </fieldset>
                </div>
            </div>
        </GenericModal>

        <GenericModal
            max-width="66rem"
            :show="showPreviewModal"
            :title="`${t('media.preview')}: ${previewName}`"
            :modal-action="closePlayer"
            :hide-buttons="true"
        >
            <div class="aspect-video overflow-hidden rounded-xl bg-black flex items-center justify-center">
                <VideoPlayer v-if="isVideo && previewSource" :src="previewSource.src" :type="previewSource.type" />
                <img v-else-if="previewUrl" :src="previewUrl" class="max-h-full object-contain" :alt="previewName" />
                <span
                    v-else
                    class="loading loading-spinner text-white"
                    role="status"
                    :aria-label="t('mediaLibrary.loading')"
                />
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
            max-width="46rem"
            :show="showUploadModal"
            :title="t('media.upload')"
            :confirm-disabled="
                !configStore.permissions?.media.upload || uploading || !!uploadCloseTimer || !inputFiles.length
            "
            :confirm-label="t('media.upload')"
            :modal-action="uploadFiles"
        >
            <div class="grid gap-2">
                <input
                    type="file"
                    class="file-input file-input-sm w-full rounded-lg border-(--media-line)"
                    :accept="acceptedFiles"
                    :disabled="uploading || !!uploadCloseTimer"
                    multiple
                    @change="onFileChange"
                />

                <fieldset class="fieldset">
                    <legend class="fieldset-legend">{{ t('media.current') }}:</legend>
                    <progress class="progress text-(--media-blue)" :value="currentProgress" max="100" />
                </fieldset>

                <fieldset class="fieldset">
                    <legend class="fieldset-legend">
                        {{ t('media.overall') }} ({{ currentNumber }}/{{ inputFiles.length }}):
                    </legend>
                    <progress class="progress text-(--media-blue)" :value="overallProgress" max="100" />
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

<style scoped>
.drop-target {
    background: var(--media-selection);
    font-weight: 600;
    outline: 1px solid var(--media-blue);
    outline-offset: -1px;
}

.browser-panes {
    & :is(.folder-row, .file-row) {
        border: 0;
        border-radius: 0.5rem;
    }
    & tr:nth-child(even) {
        background: color-mix(in srgb, var(--color-base-content) 4%, transparent);
    }
    & :is(.folder-row, .file-row):hover,
    & .folder-row.selected-folder {
        background: var(--media-selection);
    }
    & .bi-folder-fill,
    & .bi-folder2-open {
        color: var(--media-blue);
    }
    & .file-row td:first-child i {
        margin-inline-end: 0.25rem;
        opacity: 0.75;
    }
}
.row-actions :deep(.file-action) {
    display: inline-grid;
    place-items: center;
    width: 1.625rem;
    height: 1.625rem;
    font-size: 1rem;
    line-height: 1;
    border-radius: 0.375rem;
    color: color-mix(in srgb, var(--color-base-content) 75%, transparent);
    cursor: pointer;
    &:disabled {
        opacity: 0.35;
        cursor: default;
    }
    &:enabled:hover {
        color: var(--media-blue);
        background: var(--media-selection);
    }
    &.delete-action:enabled:hover {
        color: var(--color-error);
    }
}
@media (width < 30rem) {
    .browser-panes .file-row {
        grid-template-columns: minmax(0, 1fr);
        & td:first-child {
            padding-bottom: 0;
        }
        & .row-actions div {
            display: block;
            margin-inline-end: auto;
        }
    }
}
</style>
