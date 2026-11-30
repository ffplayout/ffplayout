import { defineStore } from 'pinia'

import { authFetch } from '@/composables/authFetch'
import { i18n } from '@/i18n'
import { useAuth } from './auth'
import { useConfig } from './config'
import { useIndex } from './index'

import { playlistOperations } from '../composables/helper'

const { genUID } = playlistOperations()

function emptyFolderTree(): FileFolderObject {
    return { source: '', parent: '', parent_folders: [], folders: [], files: [] }
}

export const useMedia = defineStore('media', {
    state: () => ({
        currentPath: '',
        crumbs: [] as Crumb[],
        folderTree: emptyFolderTree(),
        folderTreeChannel: undefined as number | undefined,
        treeRequestId: 0,
        folderRequestId: 0,
        folderList: {
            source: '',
            parent: '',
            folders: [],
        } as FolderObject,
        folderCrumbs: [] as Crumb[],
        isLoading: false,
    }),

    getters: {},
    actions: {
        async getTree(path: string, foldersOnly: boolean = false) {
            const authStore = useAuth()
            const configStore = useConfig()
            const indexStore = useIndex()
            const id = configStore.channels[configStore.i]?.id
            const requestId = foldersOnly ? ++this.folderRequestId : ++this.treeRequestId
            const isLatestRequest = () => requestId === (foldersOnly ? this.folderRequestId : this.treeRequestId)
            const isCurrentRequest = () => isLatestRequest() && id === configStore.channels[configStore.i]?.id

            if (!foldersOnly) {
                this.isLoading = true
                if (this.folderTreeChannel !== id) {
                    this.currentPath = ''
                    this.crumbs = []
                    this.folderTree = emptyFolderTree()
                    this.folderTreeChannel = undefined
                }
            }

            const crumbs: Crumb[] = []
            let root = '/'

            await authFetch<any>(`/api/file/${id}/browse`, {
                method: 'POST',
                headers: { ...configStore.contentType, ...authStore.authHeader },
                body: JSON.stringify({ source: path, folders_only: foldersOnly }),
            })
                .then((data) => {
                    if (!isCurrentRequest()) return
                    const pathStr = `${data.parent}/` + data.source
                    const pathArr = pathStr.split('/')

                    if (path && path !== '/') {
                        for (const crumb of pathArr) {
                            if (crumb === data.parent) {
                                crumbs.push({ text: crumb, path: root })
                            } else if (crumb) {
                                root += crumb + '/'
                                crumbs.push({ text: crumb, path: root })
                            }
                        }
                    } else {
                        crumbs.push({ text: data.parent, path: '' })
                    }

                    if (foldersOnly) {
                        this.folderCrumbs = crumbs
                        data.parent_folders = data.parent_folders?.map((i: any) => ({ uid: genUID(), name: i })) ?? []
                        data.folders = Array.isArray(data.folders)
                            ? data.folders.map((i: any) => ({ uid: genUID(), name: i }))
                            : []
                        data.files = Array.isArray(data.files) ? data.files : []
                        this.folderList = data
                    } else {
                        this.currentPath = path
                        this.crumbs = crumbs
                        data.parent_folders = data.parent_folders?.map((i: any) => ({ uid: genUID(), name: i })) ?? []
                        data.folders = Array.isArray(data.folders)
                            ? data.folders.map((i: any) => ({ uid: genUID(), name: i }))
                            : []
                        data.files = Array.isArray(data.files) ? data.files : []
                        this.folderTree = data
                        this.folderTreeChannel = id
                    }
                })
                .catch(() => {
                    if (isCurrentRequest()) indexStore.msgAlert('error', i18n.t('media.notExists'), 3)
                })

            if (!foldersOnly && isLatestRequest()) this.isLoading = false
        },
    },
})
