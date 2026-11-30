import assert from 'node:assert/strict'
import { test } from 'node:test'

import { emptySelection, movePlaylistRows, selectRow } from '../playlistSelection.ts'

const order = ['a', 'b', 'c', 'd', 'e']

test('selecting a range keeps its anchor when the range shrinks or reverses', () => {
    const anchor = selectRow(emptySelection(), order, 'c', false, false)
    const forward = selectRow(anchor, order, 'e', true, false)
    const reverse = selectRow(forward, order, 'a', true, false)

    assert.deepEqual([...forward.keys], ['c', 'd', 'e'])
    assert.deepEqual([...reverse.keys], ['a', 'b', 'c'])
    assert.equal(reverse.anchor, 'c')
})

test('noncontiguous selection can toggle rows and falls back if the range anchor was removed', () => {
    const first = selectRow(emptySelection(), order, 'd', false, false)
    const both = selectRow(first, order, 'b', false, true)
    const reduced = selectRow(both, order, 'd', false, true)

    assert.deepEqual([...both.keys], ['d', 'b'])
    assert.deepEqual([...reduced.keys], ['b'])
    assert.deepEqual([...selectRow(reduced, ['a', 'b'], 'a', true, false).keys], ['a'])
})

test('moving rows preserves their playlist order and interprets the gap before removal', () => {
    const rows = order.map((uid) => ({ uid }))
    const moved = new Set(['d', 'b'])
    const keys = (gap: number) => movePlaylistRows(rows, moved, gap).map((row) => row.uid)

    assert.deepEqual(keys(5), ['a', 'c', 'e', 'b', 'd'])
    assert.deepEqual(keys(0), ['b', 'd', 'a', 'c', 'e'])
    assert.deepEqual(keys(3), ['a', 'c', 'b', 'd', 'e'])
    assert.deepEqual(movePlaylistRows(rows, new Set(['b', 'c']), 2), rows)
    assert.deepEqual(
        rows.map((row) => row.uid),
        order,
    )
})
