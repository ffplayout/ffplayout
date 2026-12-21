import assert from 'node:assert/strict'
import { test, type TestContext } from 'node:test'
import { Duration } from '@moq/clock'
import { Effect, Signal } from '@moq/signals'
import type { Delay } from '@moq/watch'
import { rememberMoqLatency } from '../moqLatencyPreference.ts'

function player(t: TestContext) {
    const delay = new Signal<Delay>('auto')
    const signals = new Effect()
    t.after(() => signals.close())
    return {
        signals,
        controls: { delay },
        get delay() {
            return delay.peek()
        },
        set delay(value: Delay) {
            delay.set(value)
        },
    }
}

function browser() {
    const values = new Map<string, string>()
    return {
        values,
        localStorage: {
            getItem: (key: string) => values.get(key) ?? null,
            setItem: (key: string, value: string) => values.set(key, value),
        },
    }
}

test('remembers fixed and automatic latency across player instances', async (t) => {
    const storage = browser()
    const first = player(t)
    rememberMoqLatency(first, 250, storage)
    assert.equal(Duration.is(first.delay) && first.delay.asMillis(), 250)
    assert.equal(storage.values.size, 0)

    first.delay = Duration.secs(2)
    await Promise.resolve()
    assert.equal(storage.localStorage.getItem('moq_delay'), '2000')

    const second = player(t)
    rememberMoqLatency(second, 250, storage)
    assert.equal(Duration.is(second.delay) && second.delay.asMillis(), 2000)

    second.delay = 'auto'
    await Promise.resolve()
    assert.equal(storage.localStorage.getItem('moq_delay'), 'auto')

    const third = player(t)
    rememberMoqLatency(third, 250, storage)
    assert.equal(third.delay, 'auto')
})

test('falls back to the server delay for an invalid stored value', (t) => {
    const preview = player(t)
    const storage = browser()
    storage.localStorage.setItem('moq_delay', '-2000')

    rememberMoqLatency(preview, 250, storage)

    assert.equal(Duration.is(preview.delay) && preview.delay.asMillis(), 250)
    assert.equal(storage.localStorage.getItem('moq_delay'), '-2000')
})
