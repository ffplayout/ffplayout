import assert from 'node:assert/strict'
import { test } from 'node:test'

import { evenlySpacedCuts, maxClipCuts, validClipCuts } from '../clipSplit.ts'

test('automatic cuts split the trimmed range into equal parts', () => {
    assert.deepEqual(evenlySpacedCuts(30, 60, 2), [40, 50])
    assert.deepEqual(evenlySpacedCuts(60, 30, 2), [])
    assert.deepEqual(evenlySpacedCuts(30, 60, 1.5), [])
})

test('moving In or Out past a split point prevents creating invalid clips', () => {
    assert.equal(validClipCuts(0, 60, [30]), true)
    assert.equal(validClipCuts(40, 60, [30]), false)
    assert.equal(validClipCuts(0, 30, [30]), false)
    assert.equal(validClipCuts(0, 60, [20, 20]), false)
    assert.equal(validClipCuts(0, 60, [40, 30]), false)
    assert.equal(validClipCuts(0, 60, [NaN]), false)
})

test('the cut limit is checked before computing or allocating split points', () => {
    assert.equal(evenlySpacedCuts(0, 600, maxClipCuts).length, maxClipCuts)
    assert.deepEqual(evenlySpacedCuts(0, 600, maxClipCuts + 1), [])
    assert.deepEqual(evenlySpacedCuts(0, 600, 2 ** 32), [])
})
