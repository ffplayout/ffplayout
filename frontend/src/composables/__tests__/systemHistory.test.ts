import assert from 'node:assert/strict'
import { test } from 'node:test'

import { appendSystemSample, historyDuration, systemHistoryPath, type SystemSample } from '../systemHistory.ts'

function reading(total: number, time: number, name = 'eth0') {
    return {
        sample_time_ms: time,
        cpu: { usage: 20 },
        load: { one: 3.25, five: 2.5, fifteen: 1.75 },
        memory: { used: 25, total: 100, process: 5 },
        network: { name, total_in: total, total_out: total / 2 },
    }
}

test('retains five minutes and computes rates from cumulative transfer counters', () => {
    let history: SystemSample[] = []
    for (let at = 0; at <= historyDuration + 2000; at += 1000) {
        history = appendSystemSample(history, reading(at * 2, at))
    }

    assert.equal(history[0]?.at, 2000)
    assert.equal(history.length, 301)
    assert.equal(history.at(-1)?.received, 2000)
    assert.equal(history.at(-1)?.sent, 1000)
    assert.equal(history.at(-1)?.memory, 25)
    assert.equal(history.at(-1)?.['process-memory'], 5)
    assert.equal(history.at(-1)?.['load-1'], 3.25)
    assert.equal(history.at(-1)?.['load-5'], 2.5)
    assert.equal(history.at(-1)?.['load-15'], 1.75)
    assert.match(systemHistoryPath(history, 'load-1', 4), /L300\.00,11\.25$/)
})

test('charts break at gaps and rates restart after counter or interface changes', () => {
    let history = appendSystemSample([], reading(1000, 0))
    history = appendSystemSample(history, reading(2000, 1000))
    history = appendSystemSample(history, reading(2500, 10_000))
    assert.equal(history.at(-1)?.received, null)
    assert.equal(systemHistoryPath(history, 'cpu', 100).match(/M/g)?.length, 2)

    history = appendSystemSample(history, reading(20, 11_000))
    assert.equal(history.at(-1)?.received, null)
    history = appendSystemSample(history, reading(520, 12_000))
    assert.equal(history.at(-1)?.received, 500)
    history = appendSystemSample(history, reading(5000, 13_000, 'eth1'))
    assert.equal(history.at(-1)?.received, null)
})

test('buffered samples use server intervals and a reset clock starts a new history', () => {
    let history: SystemSample[] = []

    for (const time of [1000, 2000, 3000]) {
        history = appendSystemSample(history, reading((time - 1000) * 1000, time))
    }

    assert.equal(history.at(-1)?.received, 1_000_000)
    assert.equal(history.at(-1)?.sent, 500_000)

    history = appendSystemSample(history, reading(1000, 0))
    assert.equal(history.length, 1)
    assert.equal(history.at(-1)?.received, null)
})
