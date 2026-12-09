const ERROR_RETRY_MS = 2_000
const STALL_RETRY_MS = 12_000

type Playback = Pick<HTMLMediaElement, 'paused' | 'seeking' | 'readyState'>

export function livePlaylistRetry(getPlayback: () => Playback | undefined, reload: () => void) {
    let timer: ReturnType<typeof setTimeout> | undefined
    let retryingError = false

    function cancel() {
        clearTimeout(timer)
        timer = undefined
        retryingError = false
    }

    return {
        waiting() {
            const media = getPlayback()
            if (timer !== undefined || !media || media.paused || media.seeking) return

            timer = setTimeout(() => {
                cancel()
                const current = getPlayback()
                // HAVE_FUTURE_DATA means playback has data beyond the current position.
                if (current && !current.paused && !current.seeking && current.readyState < 3) reload()
            }, STALL_RETRY_MS)
        },
        error() {
            if (retryingError) return

            cancel()
            retryingError = true
            timer = setTimeout(() => {
                cancel()
                reload()
            }, ERROR_RETRY_MS)
        },
        progressed() {
            if (!retryingError) cancel()
        },
        cancel,
    }
}
