export const historyDuration = 300_000
const gapDuration = 4_000

type NetworkCounters = { name: string; total_in: number; total_out: number }

type Reading = {
    sample_time_ms?: number
    cpu: { usage: number }
    load: { one: number; five: number; fifteen: number }
    memory: { used: number; total: number; process: number }
    network?: NetworkCounters
}

export type SystemSample = {
    at: number
    cpu: number
    'load-1': number
    'load-5': number
    'load-15': number
    memory: number | null
    'process-memory': number | null
    received: number | null
    sent: number | null
    network: NetworkCounters
}

export type SystemHistoryMetric = Exclude<keyof SystemSample, 'at' | 'network'>

function memoryPercent(bytes: number, total: number) {
    return total > 0 ? Math.min(100, (100 * bytes) / total) : null
}

export function appendSystemSample(history: SystemSample[], stat: Reading): SystemSample[] {
    const at = stat.sample_time_ms
    if (at === undefined || !Number.isFinite(at)) return history

    const last = history.at(-1)
    // A server restart can reset its monotonic clock.
    const recent = last && at < last.at ? [] : history.filter((sample) => sample.at >= at - historyDuration)
    const previous = recent.at(-1)
    const network = stat.network ?? { name: '', total_in: 0, total_out: 0 }
    let received: number | null = null
    let sent: number | null = null

    if (
        previous &&
        network.name &&
        network.name === previous.network.name &&
        at > previous.at &&
        at - previous.at <= gapDuration &&
        network.total_in >= previous.network.total_in &&
        network.total_out >= previous.network.total_out
    ) {
        let baseline = previous

        for (const sample of recent.slice(-3, -1).reverse()) {
            if (
                baseline.at - sample.at > gapDuration ||
                sample.network.name !== network.name ||
                sample.network.total_in > baseline.network.total_in ||
                sample.network.total_out > baseline.network.total_out
            )
                break

            baseline = sample
        }

        const seconds = (at - baseline.at) / 1000
        received = (network.total_in - baseline.network.total_in) / seconds
        sent = (network.total_out - baseline.network.total_out) / seconds
    }

    recent.push({
        at,
        cpu: Math.min(100, Math.max(0, stat.cpu.usage)),
        'load-1': stat.load.one,
        'load-5': stat.load.five,
        'load-15': stat.load.fifteen,
        memory: memoryPercent(stat.memory.used, stat.memory.total),
        'process-memory': memoryPercent(stat.memory.process, stat.memory.total),
        received,
        sent,
        network,
    })

    return recent
}

export function systemHistoryPath(history: SystemSample[], key: SystemHistoryMetric, maximum: number): string {
    const right = history.at(-1)?.at ?? 0
    let previous: number | undefined
    const points: string[] = []

    for (const sample of history) {
        const value = sample[key]
        if (value === null) {
            previous = undefined
            continue
        }

        const command = previous !== undefined && sample.at - previous <= gapDuration ? 'L' : 'M'
        const x = ((sample.at - right + historyDuration) / historyDuration) * 300
        const y = 60 - (Math.min(maximum, value) / maximum) * 60
        points.push(`${command}${x.toFixed(2)},${y.toFixed(2)}`)
        previous = sample.at
    }

    return points.join(' ')
}
