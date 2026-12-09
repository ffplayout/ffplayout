import assert from 'node:assert/strict'
import { test } from 'node:test'
import { Duration, Wall } from '@moq/clock'
import { Effect, Signal } from '@moq/signals'
import { moqDiagnostics } from '../moqDiagnostics.ts'

test('stall statistics do not shorten the measured gap between incoming video frames', async (t) => {
    t.mock.timers.enable({ apis: ['setInterval'] })
    let time = 0
    t.mock.method(performance, 'now', () => time)
    Object.defineProperty(globalThis, 'document', { value: { hidden: false }, configurable: true })
    t.after(() => Reflect.deleteProperty(globalThis, 'document'))

    const arrival = { timestamp: Duration.ZERO, wall: Wall.UNIX_EPOCH }
    const stats = new Signal({ frames: 1, stalls: 0, arrival })
    const signals = new Effect()
    const playback = {
        signals,
        paused: false,
        muted: true,
        url: new URL('http://127.0.0.1/'),
        video: { out: { stats, timestamp: new Signal(undefined), stalled: new Signal(true) } },
        renderer: { out: { timestamp: new Signal(undefined) } },
        audio: { out: { timestamp: new Signal(undefined), stalled: new Signal(false) } },
        sync: { now: () => undefined, out: { delay: new Signal(Duration.millis(250)) } },
        connection: { transport: new Signal(undefined) },
    }
    const diagnostics = moqDiagnostics(playback as unknown as Parameters<typeof moqDiagnostics>[0])
    t.after(() => {
        diagnostics.close()
        signals.close()
    })

    await Promise.resolve()
    time = 500
    stats.set({ frames: 1, stalls: 1, arrival })
    await Promise.resolve()

    time = 1000
    t.mock.timers.tick(1000)
    assert.deepEqual((diagnostics.snapshot.value as { max_received_gap_ms: number }).max_received_gap_ms, 1000)
})
