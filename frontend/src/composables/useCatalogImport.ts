import { onScopeDispose, ref } from 'vue'

import { authFetch, authFetchRaw } from '@/composables/authFetch'

type FileStatus = 'imported' | 'updated' | 'exists' | 'failed'
type FileEvent = { status: FileStatus; path: string; detail?: string }
type ImportEvent = FileEvent | { status: 'finished' }

export function useCatalogImport() {
    const active = ref(false)
    const finished = ref(false)
    const events = ref<FileEvent[]>([])
    const error = ref('')
    const canResume = ref(false)
    const hasJob = ref(false)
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
                if (done) break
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
                        } else {
                            events.value.push(event)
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
        events.value = []
        error.value = ''
        canResume.value = false
        hasJob.value = false
        jobUrl = ''
        cursor = 0
    }

    async function restore(channel: number | undefined) {
        reset()
        if (channel == null) return

        const baseUrl = `/api/file/${channel}/catalog-import`
        request = new AbortController()
        const { signal } = request
        try {
            const id = await authFetch<string | null>(baseUrl, { signal })
            if (!id || signal.aborted) return
            jobUrl = `${baseUrl}/${id}`
            hasJob.value = true
            void resume()
        } catch {
            // Starting a new import remains available if the previous job cannot be found.
        }
    }

    async function start(channel: number, source: string, randomThumbnail = false) {
        if (active.value) return
        reset()
        const baseUrl = `/api/file/${channel}/catalog-import`
        request = new AbortController()
        const { signal } = request
        active.value = true
        hasJob.value = true
        try {
            const id = await authFetch<string>(baseUrl, {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ source, random_thumbnail: randomThumbnail }),
                signal,
            })
            if (signal.aborted) return
            jobUrl = `${baseUrl}/${id}`
            void resume()
        } catch (reason) {
            if (!signal.aborted) {
                error.value = String(reason)
                active.value = false
            }
        }
    }

    return { start, resume, restore, hasJob, active, finished, events, error, canResume }
}
