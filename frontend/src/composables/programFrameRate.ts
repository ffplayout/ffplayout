import type { Output } from '../types/playout_config'

const broadcastRates = [
    { labels: [23.976, 23.98], exact: 24000 / 1001 },
    { labels: [29.97], exact: 30000 / 1001 },
    { labels: [47.952], exact: 48000 / 1001 },
    { labels: [59.94], exact: 60000 / 1001 },
]

function exactFrameRate(rate: number) {
    return (
        broadcastRates.find(({ labels, exact }) => [exact, ...labels].some((value) => Math.abs(rate - value) < 1e-9))
            ?.exact ?? rate
    )
}

export function supportsProgramFrameRate(supported: readonly number[] | undefined, rate: number) {
    const exact = exactFrameRate(rate)

    return supported === undefined || supported.some((value) => Math.abs(value - exact) < 1e-9)
}

export function programFrameRateOptions(
    savedRate: number | undefined,
    currentRate: number | undefined,
    outputs: readonly Pick<Output, 'enabled' | 'mode' | 'device_backend' | 'device_identifier'>[],
    codecs: {
        decklink_devices: readonly (readonly [string, string])[]
        decklink_frame_rates?: Record<string, number[]>
    },
) {
    const rates = new Set([23.976, 24, 25, 29.97, 30, 50, 59.94, 60])
    if (savedRate !== undefined) rates.add(savedRate)
    if (currentRate !== undefined) rates.add(currentRate)

    const activeCards = new Set<string>()
    for (const output of outputs) {
        if (!output.enabled || output.mode !== 'device' || output.device_backend !== 'decklink') continue

        const identifier = output.device_identifier.trim()
        if (Object.hasOwn(codecs.decklink_frame_rates ?? {}, identifier)) activeCards.add(identifier)
        for (const [id, name] of codecs.decklink_devices) {
            if (name === identifier) activeCards.add(id)
        }
    }

    const capabilities = [...activeCards].map((id) => codecs.decklink_frame_rates?.[id])

    return [...rates]
        .sort((a, b) => a - b)
        .map((rate) => ({
            rate,
            disabled: capabilities.some((supported) => !supportsProgramFrameRate(supported, rate)),
        }))
}
