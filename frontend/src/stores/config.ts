import { cloneDeep } from 'es-toolkit/object'
import { defineStore } from 'pinia'

import { authFetch } from '@/composables/authFetch'
import { recordingForOutputs } from '@/composables/outputEncoding'
import type { Audio } from '@/types/playout_config'
import { useAuth } from './auth'
import { useIndex } from './index'
import { i18n } from '../i18n'
import { stringFormatter } from '../composables/helper'

type HostPermissions = {
    media: { upload: boolean; delete: boolean; move: boolean; create_directory: boolean }
    playlists: { write: boolean; update: boolean; delete: boolean }
}

type AudioUpdate = { audio: Audio; requires_restart: boolean }
let permissionsRequest: Promise<void> | undefined
const pendingAudioUpdates = new Map<number, Promise<AudioUpdate | undefined>>()

export const useConfig = defineStore('config', {
    state: () => ({
        i: 0,
        permissions: undefined as HostPermissions | undefined,
        configCount: 0,
        contentType: { 'content-type': 'application/json;charset=UTF-8' },
        channels: [] as Channel[],
        channelsRaw: [] as Channel[],
        playlistLength: 86400.0,
        playout: {} as PlayoutConfigExt,
        playoutSaved: {} as PlayoutConfigExt,
        playoutConfigChannel: undefined as number | undefined,
        outputs: [] as PlayoutOutput[],
        outputCodecs: {
            desktop_available: false,
            ndi_available: false,
            decklink_available: false,
            decklink_devices: [],
            decklink_frame_rates: {},
            moq: { video: [], audio: [] },
            hls: { video: [], audio: [] },
            rtmp: { video: [], audio: [] },
            srt: { video: [], audio: [] },
            udp: { video: [], audio: [] },
            custom: { video: [], audio: [] },
            recording: { video: [], audio: [] },
        } as PlayoutCodecOptions,
        currentUser: 0,
        configUser: {} as User,
        timezone: 'UTC',
        onetimeInfo: true,
        showPlayer: true,
        showRestartModal: false,
    }),

    getters: {},
    actions: {
        async configInit(channelId?: number) {
            const authStore = useAuth()

            if (authStore.isLogin) {
                await authStore.obtainUuid()
                await this.refreshPermissions().catch((error) => {
                    this.permissions = undefined
                    useIndex().msgAlert('error', String(error), 3)
                })
                await this.getChannelConfig().then(async () => {
                    this.selectChannel(channelId)
                    await this.getPlayoutConfig()
                    await this.getPlayoutOutputs()
                    await this.getPlayoutCodecs()
                    await this.getUserConfig()
                })
            }
        },

        async refreshPermissions() {
            if (!useAuth().isLogin) return
            permissionsRequest ??= authFetch<HostPermissions>('/api/permissions')
                .then((permissions) => {
                    this.permissions = permissions
                })
                .finally(() => {
                    permissionsRequest = undefined
                })
            await permissionsRequest
        },

        async logout() {
            const authStore = useAuth()
            // Stores run outside of component setup, where `useRouter()` has no
            // injection context. Import lazily: the router imports this store.
            const { default: router } = await import('@/router')

            await authStore.logout()
            await router.push({ name: 'login' })
        },

        async getChannelConfig() {
            const authStore = useAuth()
            const indexStore = useIndex()

            await authFetch<Channel[]>('/api/channels', {
                method: 'GET',
                headers: authStore.authHeader,
            })
                .then((objs) => {
                    if (!objs[0]) {
                        this.logout()
                        throw new Error('User not found')
                    }

                    this.timezone = objs[0].timezone ?? 'UTC'
                    this.channels = objs
                    this.channelsRaw = cloneDeep(objs)
                    this.configCount = objs.length
                })
                .catch((e) => {
                    if (e.response?.status === 401) {
                        this.logout()
                    }

                    this.channels = [
                        {
                            id: 1,
                            extra_extensions: '',
                            name: 'Channel 1',
                            preview_url: '',
                            public: '',
                            playlists: '',
                            storage: '',
                        },
                    ]

                    indexStore.msgAlert('error', e, 3)
                })
        },

        selectChannel(channelId?: number) {
            const index = this.channels.findIndex((channel) => channel.id === channelId)
            this.i = index >= 0 ? index : 0
        },

        async getPlayoutConfig() {
            const { timeToSeconds } = stringFormatter()
            const authStore = useAuth()
            const indexStore = useIndex()
            const id = this.channels[this.i]?.id
            if (id === undefined) return
            await pendingAudioUpdates.get(id)?.catch(() => undefined)
            if (this.channels[this.i]?.id !== id) return

            await authFetch<PlayoutConfigExt>(`/api/playout/config/${id}`, {
                method: 'GET',
                headers: authStore.authHeader,
            })
                .then((data: PlayoutConfigExt) => {
                    if (this.channels[this.i]?.id !== id) return
                    data.playlist.startInSec = timeToSeconds(data.playlist.day_start ?? 0)
                    data.playlist.lengthInSec = timeToSeconds(data.playlist.length ?? this.playlistLength)

                    data.outputs ??= []
                    for (const output of [data.output, ...data.outputs]) {
                        output.public_moq ??= false
                        output.enabled ??= true
                        output.label ??= ''
                        output.inherit_resolution ??= false
                        output.share_encoding ??= true
                        output.encoding_source_id ??= null
                        output.encoding_variant ??= ''
                    }
                    const previousProgram =
                        [data.output, ...data.outputs].find((output) => output.enabled && output.mode === 'desktop') ??
                        data.output
                    data.program ??= {
                        width: previousProgram.width,
                        height: previousProgram.height,
                        fps: previousProgram.fps,
                    }
                    this.playout = data
                    this.playoutSaved = cloneDeep(data)
                    this.playoutConfigChannel = id
                })
                .catch(() => {
                    indexStore.msgAlert('error', i18n.t('config.noPlayoutConfig'), 3)
                })
        },

        async patchAudioConfig(
            id: number,
            getPatch: () => Partial<Audio>,
            {
                onSaved,
                restartIfRunning = false,
            }: {
                onSaved?: (patch: Partial<Audio>) => void
                restartIfRunning?: boolean
            } = {},
        ) {
            const authStore = useAuth()
            const previous = pendingAudioUpdates.get(id)
            const update = (async () => {
                await previous?.catch(() => undefined)
                const patch = getPatch()
                if (Object.keys(patch).length === 0) return

                const query = restartIfRunning ? '?restart_if_running=true' : ''
                const result = await authFetch<AudioUpdate>(`/api/playout/config/${id}/audio${query}`, {
                    method: 'PATCH',
                    headers: { ...this.contentType, ...authStore.authHeader },
                    body: JSON.stringify(patch),
                })
                if (this.playoutConfigChannel === id) {
                    Object.assign(this.playout.audio, result.audio)
                    Object.assign(this.playoutSaved.audio, result.audio)
                }
                onSaved?.(patch)
                return result
            })()
            pendingAudioUpdates.set(id, update)
            try {
                return await update
            } finally {
                if (pendingAudioUpdates.get(id) === update) pendingAudioUpdates.delete(id)
            }
        },

        async getPlayoutOutputs() {
            const authStore = useAuth()
            const indexStore = useIndex()
            const id = this.channels[this.i]?.id

            await authFetch<PlayoutOutput[]>(`/api/playout/outputs/${id}`, {
                method: 'GET',
                headers: authStore.authHeader,
            })
                .then((data: PlayoutOutput[]) => {
                    if (this.channels[this.i]?.id === id) this.outputs = data
                })
                .catch(() => {
                    indexStore.msgAlert('error', i18n.t('config.noPlayoutConfig'), 3)
                })
        },

        async getPlayoutCodecs() {
            const authStore = useAuth()
            const indexStore = useIndex()
            const id = this.channels[this.i]?.id

            if (id === undefined) return

            await authFetch<PlayoutCodecOptions>(`/api/playout/codecs/${id}`, {
                method: 'GET',
                headers: authStore.authHeader,
            })
                .then((data: PlayoutCodecOptions) => {
                    if (this.channels[this.i]?.id === id) this.outputCodecs = data
                })
                .catch(() => {
                    if (this.channels[this.i]?.id !== id) return
                    indexStore.msgAlert('error', i18n.t('config.noPlayoutConfig'), 3)
                })
        },

        async setPlayoutConfig(obj: any, scope?: 'ingest') {
            const { timeToSeconds } = stringFormatter()
            const authStore = useAuth()
            const id = this.channels[this.i]?.id

            if (scope === 'ingest') {
                return authFetch<{ requires_restart: boolean }>(`/api/playout/config/${id}?scope=ingest`, {
                    method: 'PUT',
                    headers: { ...this.contentType, ...authStore.authHeader },
                    body: JSON.stringify(obj),
                })
            }

            this.playlistLength = timeToSeconds(obj.playlist.length)
            this.playout.playlist.startInSec = timeToSeconds(obj.playlist.day_start)
            this.playout.playlist.lengthInSec = timeToSeconds(obj.playlist.length)

            const collection = [obj.output, ...(obj.outputs ?? [])] as PlayoutConfigExt['output'][]
            const firstEnabled = collection.findIndex((output) => output.enabled)
            // Preserve the legacy wire format while exposing a collection in the UI.
            if (firstEnabled > 0) collection.unshift(collection.splice(firstEnabled, 1)[0]!)
            obj.output = collection[0]
            obj.outputs = collection.slice(1)
            for (const output of collection) {
                output.share_encoding = output.encoding_source_id !== null
                output.fps = obj.program?.fps ?? obj.output.fps
                if (output.inherit_resolution && obj.program) {
                    output.width = obj.program.width
                    output.height = obj.program.height
                }
            }

            const recording = recordingForOutputs(obj.recording, collection)
            const update = await authFetch<{ requires_restart: boolean }>(`/api/playout/config/${id}`, {
                method: 'PUT',
                headers: { ...this.contentType, ...authStore.authHeader },
                body: JSON.stringify({ ...obj, recording }),
            })

            return update
        },

        async applyAudioEffects(volume: number) {
            const authStore = useAuth()
            const id = this.channels[this.i]?.id

            return authFetch<void>(`/api/control/${id}/audio`, {
                method: 'PUT',
                headers: { ...this.contentType, ...authStore.authHeader },
                body: JSON.stringify({ volume }),
            })
        },

        async getUserConfig() {
            const authStore = useAuth()

            await authFetch<User>('/api/user', {
                method: 'GET',
                headers: authStore.authHeader,
            }).then((data) => {
                if (data.id === 0) {
                    this.logout()
                    throw new Error('User not found')
                }

                this.currentUser = data.id
                this.configUser = data
            })
        },

        async setUserConfig(obj: any) {
            const authStore = useAuth()

            const update = await authFetch<User>(`/api/user/${obj.id}`, {
                method: 'PUT',
                headers: { ...this.contentType, ...authStore.authHeader },
                body: JSON.stringify(obj),
            })

            return update
        },

        async addNewUser(user: User) {
            const authStore = useAuth()
            delete user.confirm

            const update = await authFetch<User>('/api/user', {
                method: 'Post',
                headers: { ...this.contentType, ...authStore.authHeader },
                body: JSON.stringify(user),
            })

            return update
        },

        async restart(res: boolean) {
            if (res) {
                const authStore = useAuth()
                const indexStore = useIndex()
                const id = this.channels[this.i]?.id

                await authFetch(`/api/control/${id}/process`, {
                    method: 'POST',
                    headers: { ...this.contentType, ...authStore.authHeader },
                    body: JSON.stringify({ command: 'restart' }),
                }).catch((e) => {
                    indexStore.msgAlert('error', e.data, 3)
                })
            }

            this.showRestartModal = false
        },
    },
})
