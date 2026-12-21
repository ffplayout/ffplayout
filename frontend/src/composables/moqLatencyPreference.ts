import { Duration } from '@moq/clock'
import type { Effect, Getter } from '@moq/signals'
import type { Delay } from '@moq/watch'

const key = 'moq_delay'

export function rememberMoqLatency(
    player: { delay: Delay; controls: { delay: Getter<Delay> }; signals: Effect },
    fallbackMs: number,
    browser: { localStorage: Pick<Storage, 'getItem' | 'setItem'> } = window,
) {
    player.delay = Duration.millis(fallbackMs)
    try {
        const saved = browser.localStorage.getItem(key)
        if (saved === 'auto' || saved === 'instant') player.delay = saved
        else if (saved && /^\d+$/.test(saved) && Number.isSafeInteger(Number(saved))) {
            player.delay = Duration.millis(Number(saved))
        }
    } catch {
        // Storage can be unavailable in the browser.
    }

    const serialize = (delay: Delay) => (Duration.is(delay) ? String(Math.round(delay.asMillis())) : delay)
    let previous = serialize(player.delay)

    player.signals.run((effect) => {
        const value = serialize(effect.get(player.controls.delay))
        if (value === previous) return
        previous = value
        try {
            browser.localStorage.setItem(key, value)
        } catch {
            // A blocked preference write must not interrupt playback.
        }
    })
}
