import assert from 'node:assert/strict'
import { test } from 'node:test'

import { createEditHistory } from '../editHistory.ts'

test('undo and redo walk through recorded states', () => {
    const history = createEditHistory<string>()
    history.record('a')
    history.record('b')

    assert.equal(history.undo('c'), 'b')
    assert.equal(history.undo('b'), 'a')
    assert.equal(history.undo('a'), undefined)
    assert.equal(history.redo('a'), 'b')
    assert.equal(history.redo('b'), 'c')
    assert.equal(history.redo('c'), undefined)
})

test('a new edit discards redo states, the limit drops the oldest and reset clears everything', () => {
    const history = createEditHistory<number>(2)
    history.record(1)
    history.record(2)
    history.record(3)

    assert.equal(history.undo(4), 3)
    history.record(9)
    assert.equal(history.redo(9), undefined)
    assert.equal(history.undo(10), 9)
    assert.equal(history.undo(9), 2)
    assert.equal(history.undo(2), undefined)

    history.record(5)
    history.reset()
    assert.equal(history.undo(6), undefined)
})
