import assert from 'node:assert/strict'
import { test } from 'node:test'
import { maxRepeatedPlaylistEntries, repeatedPlaylistSize } from '../playlistRepeat.ts'

test('counts full cycles and only the clips needed from the final cycle', () => {
    const clips = [
        { in: 3, out: 7 },
        { in: 2, out: 4 },
    ]
    assert.equal(repeatedPlaylistSize(clips, 12), 4)
    assert.equal(repeatedPlaylistSize(clips, 13), 5)
})

test('rejects invalid durations before repeating clips', () => {
    for (const out of [2, 1, NaN, Infinity]) {
        assert.equal(repeatedPlaylistSize([{ in: 2, out }], 10), 'invalid-clip')
    }
})

test('limits repeat-all before allocating a large playlist', () => {
    const clips = [{ in: 0, out: 1 }]
    assert.equal(repeatedPlaylistSize(clips, maxRepeatedPlaylistEntries), maxRepeatedPlaylistEntries)
    assert.equal(repeatedPlaylistSize(clips, maxRepeatedPlaylistEntries + 1), 'limit')
    assert.equal(repeatedPlaylistSize([{ in: 0, out: 0.001 }], 86_400), 'limit')
})
