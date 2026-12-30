import { computed, onBeforeUnmount, ref, shallowRef, watch } from 'vue'
import { authFetchRaw } from '@/composables/authFetch'
import { broadcastPosition, scheduledClipAt, type ScheduledClip } from '@/composables/livePlaylistSchedule'

export function useLivePlaylistSchedule(
    options: () => {
        active: boolean
        channel: number | undefined
        timezone: string
        start: number
        length: number
        infinite: boolean
        shift: number
    },
) {
    const tick = ref(Date.now())
    const serverOffset = ref(0)
    const program = shallowRef<ScheduledClip[]>([])
    const loadedDate = ref('')
    const fileDate = ref('')
    const loopStart = ref<number>()
    const schedule = computed(() => {
        const config = options()
        return broadcastPosition(tick.value + serverOffset.value, config.timezone, config.start, config.shift)
    })
    const current = computed(() => {
        const config = options()
        if (!config.active || loadedDate.value !== schedule.value.date) return undefined
        if (!config.channel) return undefined
        const elapsed =
            config.infinite && loopStart.value !== undefined
                ? Math.max(0, (tick.value + serverOffset.value - loopStart.value) / 1000)
                : schedule.value.elapsed
        const position = scheduledClipAt(program.value, elapsed, config.length, config.infinite)
        return position ? { ...position, channel: config.channel, date: fileDate.value } : undefined
    })
    let request: AbortController | undefined
    let lastFetch = 0
    async function refresh() {
        const config = options()
        if (!config.active || !config.channel || request) return
        const controller = new AbortController()
        request = controller
        const date = schedule.value.date
        lastFetch = Date.now()
        try {
            const query = config.infinite ? 'active=true' : `date=${date}`
            const response = await authFetchRaw(`/api/playlist/${config.channel}?${query}`, {
                signal: controller.signal,
                cache: 'no-store',
            })
            if (!response.ok) throw new Error('Playlist unavailable')
            const data = (await response.json()) as { date?: string; program?: ScheduledClip[]; loop_start?: number }
            if (controller.signal.aborted) return
            const serverDate = Date.parse(response.headers.get('Date') ?? '')
            if (Number.isFinite(serverDate)) serverOffset.value = serverDate - Date.now()
            program.value = data.program ?? []
            loadedDate.value = date
            fileDate.value = (config.infinite && data.date) || date
            loopStart.value = data.loop_start
        } catch {
            if (!controller.signal.aborted) {
                program.value = []
                loadedDate.value = ''
            }
        } finally {
            if (request === controller) request = undefined
        }
    }
    watch(
        [
            () => options().active,
            () => options().channel,
            () => options().timezone,
            () => options().start,
            () => options().infinite,
            () => schedule.value.date,
        ],
        () => {
            request?.abort()
            request = undefined
            program.value = []
            loadedDate.value = ''
            void refresh()
        },
        { immediate: true },
    )
    const timer = setInterval(() => {
        tick.value = Date.now()
        if (Date.now() - lastFetch >= 30_000) void refresh()
    }, 1000)
    onBeforeUnmount(() => {
        clearInterval(timer)
        request?.abort()
    })
    return current
}
