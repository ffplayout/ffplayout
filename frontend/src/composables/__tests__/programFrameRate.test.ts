import assert from 'node:assert/strict'
import { test } from 'node:test'
import { programFrameRateOptions, supportsProgramFrameRate } from '../programFrameRate.ts'

const virtualCard = {
    enabled: true,
    mode: 'device',
    device_backend: 'decklink',
    device_identifier: 'Virtual DeckLink',
} as const
const codecs = {
    decklink_devices: [
        ['id:1', 'Virtual DeckLink'],
        ['id:2', 'Studio SDI'],
    ] as [string, string][],
    decklink_frame_rates: { 'id:1': [24, 25], 'id:2': [25, 30000 / 1001] },
}

test('active SDI cards constrain the selection to their common rates', () => {
    const selectable = (outputs: Parameters<typeof programFrameRateOptions>[2]) =>
        programFrameRateOptions(25, 25, outputs, codecs)
            .filter(({ disabled }) => !disabled)
            .map(({ rate }) => rate)

    assert.deepEqual(selectable([virtualCard]), [24, 25])
    assert.deepEqual(selectable([virtualCard, { ...virtualCard, device_identifier: 'id:2' }]), [25])
    assert.deepEqual(selectable([{ ...virtualCard, device_identifier: 'id:2' }]), [25, 29.97])
})

test('legacy rates remain visible and offline or disabled cards do not constrain the selection', () => {
    const outputs = [
        { ...virtualCard, enabled: false },
        { ...virtualCard, device_identifier: 'offline' },
    ]
    const options = programFrameRateOptions(24.1, 25, outputs, codecs)

    assert.deepEqual(
        options.map(({ rate }) => rate),
        [23.976, 24, 24.1, 25, 29.97, 30, 50, 59.94, 60],
    )
    assert.ok(options.every(({ disabled }) => !disabled))
    assert.deepEqual(
        programFrameRateOptions(29.97, 29.97, [virtualCard], codecs).find(({ rate }) => rate === 29.97),
        { rate: 29.97, disabled: true },
    )
})

test('DeckLink support checks use the same fractional rate aliases as the backend', () => {
    assert.equal(supportsProgramFrameRate([24000 / 1001], 23.976), true)
    assert.equal(supportsProgramFrameRate([24000 / 1001], 23.98), true)
    assert.equal(supportsProgramFrameRate([24], 23.98), false)
    assert.equal(supportsProgramFrameRate([30], 29.97), false)
    assert.equal(supportsProgramFrameRate([], 25), false)
})

test('switching a DeckLink device updates the available program rates before saving', () => {
    const selected = (identifier: string, rate: number) =>
        programFrameRateOptions(25, rate, [{ ...virtualCard, device_identifier: identifier }], {
            ...codecs,
            decklink_frame_rates: { ...codecs.decklink_frame_rates, 'id:2': [60000 / 1001] },
        })

    assert.deepEqual(
        selected('id:1', 25)
            .filter(({ disabled }) => !disabled)
            .map(({ rate }) => rate),
        [24, 25],
    )
    assert.equal(selected('id:2', 25).find(({ rate }) => rate === 25)?.disabled, true)
    assert.deepEqual(
        selected('id:2', 59.94)
            .filter(({ disabled }) => !disabled)
            .map(({ rate }) => rate),
        [59.94],
    )
})
