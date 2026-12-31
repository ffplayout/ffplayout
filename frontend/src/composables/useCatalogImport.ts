import { onScopeDispose, ref } from 'vue'

import { authFetch, authFetchRaw } from '@/composables/authFetch'

type FileStatus =
    | 'imported'
    | 'updated'
    | 'restored'
    | 'exists'
    | 'moved'
    | 'missing'
    | 'skipped'
    | 'failed'
    | 'removed'
    | 'cancelled'
type Progress = { current: number; total: number }
export type FileEvent = Partial<Progress> & { status: FileStatus; path: string; detail?: string }
type ImportEvent = FileEvent | ({ status: 'started' } & Progress) | { status: 'finished' }

export function useCatalogImport(onFileEvent: (event: FileEvent) => void) {
    const active = ref(false)
    const finished = ref(false)
    const progress = ref<Progress>()
    const error = ref('')
    const canResume = ref(false)
    const canCancel = ref(false)
    const cancelling = ref(false)
    let request: AbortController | undefined
    let jobUrl = ''
    let cursor = 0

    onScopeDispose(() => request?.abort())

    async function readEvents(signal: AbortSignal) {
        const response = await authFetchRaw(`${jobUrl}?after=${cursor}`, { signal })
        if (!response.ok || !response.body) {
            throw new Error(await response.text())
        }

        const reader = response.body.pipeThrough(new TextDecoderStream()).getReader()
        let pending = ''
        try {
            while (!finished.value) {
                const { done, value } = await reader.read()
                if (done || signal.aborted) break
                pending += value
                let end = pending.indexOf('\n\n')
                while (end !== -1) {
                    const lines = pending.slice(0, end).split('\n')
                    pending = pending.slice(end + 2)
                    const data = lines.find((line) => line.startsWith('data:'))
                    const id = lines.find((line) => line.startsWith('id:'))
                    if (data && id) {
                        const event = JSON.parse(data.slice(5)) as ImportEvent
                        if (event.status === 'finished') {
                            finished.value = true
                            canCancel.value = false
                        } else {
                            if (event.current != null && event.total != null) {
                                progress.value = { current: event.current, total: event.total }
                            }
                            if (event.status !== 'started') onFileEvent(event)
                        }
                        cursor = Number(id.slice(3))
                    }
                    end = pending.indexOf('\n\n')
                }
            }
        } finally {
            await reader.cancel().catch(() => undefined)
            reader.releaseLock()
        }
        if (!finished.value) throw new Error('Import stream disconnected')
    }

    async function resume() {
        request?.abort()
        request = new AbortController()
        const { signal } = request
        active.value = true
        error.value = ''
        canResume.value = false
        try {
            for (let attempt = 0; attempt < 3; attempt++) {
                try {
                    await readEvents(signal)
                    return
                } catch (reason) {
                    if (signal.aborted) return
                    if (attempt === 2) throw reason
                    await new Promise((resolve) => setTimeout(resolve, 500))
                    if (signal.aborted) return
                }
            }
        } catch (reason) {
            error.value = String(reason)
            canResume.value = true
        } finally {
            if (!signal.aborted) active.value = false
        }
    }

    function reset() {
        request?.abort()
        request = undefined
        active.value = false
        finished.value = false
        progress.value = undefined
        error.value = ''
        canResume.value = false
        jobUrl = ''
        canCancel.value = false
        cancelling.value = false
        cursor = 0
    }

    async function restore(channel: number | undefined) {
        reset()
        if (channel == null) return

        const baseUrl = `/api/file/${channel}/catalog-import`
        request = new AbortController()
        const { signal } = request
        try {
            const job = await authFetch<{ id: string; after: number } | null>(`${baseUrl}/active`, { signal })
            if (!job || signal.aborted) return
            jobUrl = `${baseUrl}/${job.id}`
            canCancel.value = true
            cursor = job.after
            void resume()
        } catch {
            // Starting a new import remains available if the previous job cannot be found.
        }
    }

    async function start(
        channel: number,
        source: string,
        randomThumbnail = false,
        force = false,
        regeneratePreviews = false,
    ) {
        if (active.value) return
        reset()
        const baseUrl = `/api/file/${channel}/catalog-import`
        request = new AbortController()
        const { signal } = request
        active.value = true
        try {
            const id = await authFetch<string>(baseUrl, {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({
                    source,
                    random_thumbnail: randomThumbnail,
                    force,
                    regenerate_previews: regeneratePreviews,
                }),
                signal,
            })
            if (signal.aborted) return
            jobUrl = `${baseUrl}/${id}`
            canCancel.value = true
            void resume()
        } catch (reason) {
            if (!signal.aborted) {
                error.value = String(reason)
                active.value = false
            }
        }
    }

    async function cancel() {
        if (!canCancel.value || cancelling.value) return
        const url = jobUrl
        cancelling.value = true
        try {
            await authFetch(url, { method: 'DELETE' })
            if (jobUrl === url) canCancel.value = false
        } catch (reason) {
            if (jobUrl === url) error.value = String(reason)
        } finally {
            if (jobUrl === url) cancelling.value = false
        }
    }

    return { start, resume, restore, cancel, active, finished, progress, error, canResume, canCancel, cancelling }
}
