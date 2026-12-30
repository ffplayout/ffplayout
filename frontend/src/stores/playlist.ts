import dayjs from 'dayjs'
import { isEqual } from 'es-toolkit/predicate'
import { differenceWith } from 'es-toolkit/array'
import { omit } from 'es-toolkit/object'
import utc from 'dayjs/plugin/utc.js'
import timezone from 'dayjs/plugin/timezone.js'

import { defineStore } from 'pinia'

import { authFetch } from '@/composables/authFetch'
import type { ScheduledPlaylistPosition } from '@/composables/livePlaylistSchedule'
import { i18n } from '@/i18n'
import { playlistOperations } from '@/composables/helper'
import { useAuth } from '@/stores/auth'
import { useIndex } from '@/stores/index'
import { useConfig } from '@/stores/config'

dayjs.extend(utc)
dayjs.extend(timezone)

const { processPlaylist } = playlistOperations()
const playlistDeletions = new Map<number, Set<Promise<void>>>()

/** The fields an operator edits; ids and computed times do not count as changes. */
function editedContent(playlist: PlaylistItem[]): string {
    return JSON.stringify(
        playlist.map((item) => [
            item.source,
            item.in,
            item.out,
            item.duration,
            item.audio ?? '',
            item.title ?? '',
            item.ad ?? false,
            item.custom_filter ?? '',
            item.graphics ?? null,
            item.input_options ?? null,
            item.media_file_id ?? null,
            item.audio_file_id ?? null,
            item.block_id ?? null,
            item.block_title ?? null,
        ]),
    )
}

export const usePlaylist = defineStore('playlist', {
    state: () => ({
        playlist: [] as PlaylistItem[],
        savedContent: editedContent([]),
        playlistRequestId: 0,
        isLoading: true,
        existingPlaylist: null as {
            channel: number | undefined
            date: string
            exists: boolean
            revision?: string | null
        } | null,
        listDate: dayjs().format('YYYY-MM-DD'),
        progressValue: 0,
        current: {} as PlaylistItem,
        currentIndex: 0,
        activePlaylistDate: '',
        liveScheduledClip: undefined as ScheduledPlaylistPosition | undefined,
        ingestRuns: false,
        ingestInputs: [] as LiveInputStatus[],
        ingestListenerId: null as number | null,
        ingestListenerName: null as string | null,
        ingestListenerBackend: null as string | null,
        audioLevel: null as AudioLevel | null,
        elapsedSec: 0,
        shift: 0,
        playoutIsRunning: false,
        last_channel: 0,
        firstLoad: true,
        scrollToItem: false,
    }),

    getters: {
        canEdit(): boolean {
            const config = useConfig()
            const permissions = config.permissions?.playlists
            const target = this.existingPlaylist
            if (
                !permissions ||
                !target ||
                target.date !== this.listDate ||
                target.channel !== config.channels[config.i]?.id ||
                target.channel !== config.playoutConfigChannel
            )
                return false
            return target.exists ? permissions.update : permissions.write
        },
        /** The playlist differs from what was last loaded from or saved to the server. */
        hasUnsavedChanges: (state) => editedContent(state.playlist) !== state.savedContent,
    },
    actions: {
        /** Remember the current playlist as the state stored on the server. */
        markSaved(playlist?: PlaylistItem[]) {
            this.savedContent = editedContent(playlist ?? this.playlist)
        },

        async deletePlaylist(channel: number, date: string) {
            const authStore = useAuth()
            const configStore = useConfig()
            const pending = playlistDeletions.get(channel) ?? new Set<Promise<void>>()
            const revision = this.existingPlaylist?.revision
            const query = revision ? '?' + new URLSearchParams({ revision }) : ''
            const request = authFetch<void>(`/api/playlist/${channel}/${date}${query}`, {
                method: 'DELETE',
                headers: { ...configStore.contentType, ...authStore.authHeader },
            }).then(() => {
                if (this.last_channel === channel && this.playlist[0]?.date === date) {
                    this.playlist = []
                    this.markSaved()
                }
            })

            pending.add(request)
            playlistDeletions.set(channel, pending)
            try {
                await request
            } finally {
                pending.delete(request)
                if (!pending.size) playlistDeletions.delete(channel)
            }
        },

        async getPlaylist(date: string, replaceDraft = false) {
            const authStore = useAuth()
            const configStore = useConfig()
            const indexStore = useIndex()
            const channel = configStore.channels[configStore.i]?.id
            if (channel === undefined || channel !== configStore.playoutConfigChannel) return

            const infinite = configStore.playoutSaved.playlist.infinit
            const query = infinite ? 'active=true' : `date=${date}`
            const requestId = ++this.playlistRequestId
            const isCurrentRequest = () =>
                requestId === this.playlistRequestId &&
                channel === configStore.channels[configStore.i]?.id &&
                channel === configStore.playoutConfigChannel &&
                (infinite || date === this.listDate)
            const isSameDraft = () => channel === this.last_channel && (infinite || this.playlist[0]?.date === date)

            // Returning to a channel must not reload a file that is still being deleted.
            const pending = playlistDeletions.get(channel)
            if (pending?.size) {
                await Promise.allSettled(pending)
                if (!isCurrentRequest()) return
            }

            await authFetch<(Playlist & { exists?: boolean }) | undefined>(`/api/playlist/${channel}?${query}`, {
                method: 'GET',
                headers: authStore.authHeader,
            })
                .then((data) => {
                    if (!isCurrentRequest()) return
                    if (data?.program) {
                        const loadedDate = infinite ? data.date : date
                        if (data.revision != null && isSameDraft() && this.hasUnsavedChanges && !replaceDraft) return
                        if (infinite) {
                            if (!replaceDraft && channel === this.last_channel && this.hasUnsavedChanges) {
                                return
                            }
                            this.listDate = loadedDate
                        }

                        const titles = new Map(data.blocks?.map(({ id, title }) => [id, title]))
                        const programData = processPlaylist(
                            loadedDate,
                            data.program.map((item) => ({
                                ...item,
                                ...(item.block_id && { block_title: titles.get(item.block_id) }),
                            })),
                            false,
                        )

                        if (
                            isSameDraft() &&
                            this.playlist.length > 0 &&
                            programData.length > 0 &&
                            !configStore.playout.playlist.database &&
                            !infinite &&
                            !replaceDraft &&
                            differenceWith(this.playlist, programData, (a, b) => {
                                return isEqual(omit(a, ['uid']), omit(b, ['uid']))
                            }).length > 0
                        ) {
                            indexStore.msgAlert('warning', i18n.t('player.unsavedProgram'), 3)
                        } else {
                            this.existingPlaylist = {
                                channel,
                                date: loadedDate,
                                exists: data.exists ?? true,
                                revision: data.revision,
                            }
                            this.playlist = programData
                            this.markSaved()
                        }
                    } else {
                        this.existingPlaylist = { channel, date, exists: false }
                        if (!isSameDraft() || replaceDraft) {
                            this.playlist = []
                            this.markSaved()
                        }
                    }
                })
                .catch((e) => {
                    if (!isCurrentRequest()) return
                    if (infinite && channel === this.last_channel && this.hasUnsavedChanges) {
                        indexStore.msgAlert('error', e.message, 5)
                        return
                    }
                    if (e.status >= 400) {
                        indexStore.msgAlert('error', e.message, 5)

                        if (!isSameDraft()) {
                            this.playlist = []
                            this.markSaved()
                        }
                    } else if (isSameDraft() && !infinite && this.playlist.length > 0) {
                        indexStore.msgAlert('warning', i18n.t('player.unsavedProgram'), 3)
                    } else {
                        this.playlist = []
                        this.markSaved()
                    }
                })

            if (isCurrentRequest()) this.last_channel = channel
        },

        setStatus(item: PlayoutStatus) {
            this.playoutIsRunning = true
            this.current = item.media
            this.currentIndex = item.index
            this.activePlaylistDate = item.playlist_date ?? ''
            this.elapsedSec = item.elapsed
            this.ingestRuns = item.ingest
            this.ingestInputs = item.ingest_inputs ?? []
            this.ingestListenerId = item.ingest ? (item.ingest_listener_id ?? null) : null
            this.ingestListenerName = item.ingest ? (item.ingest_listener_name ?? null) : null
            this.ingestListenerBackend = item.ingest ? (item.ingest_listener_backend ?? null) : null
            this.audioLevel = item.audio ?? null
            this.shift = item.shift

            this.progressValue = (this.elapsedSec * 100) / this.current.out
        },
    },
})
