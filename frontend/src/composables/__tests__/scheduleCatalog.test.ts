import assert from 'node:assert/strict'
import { test } from 'node:test'

import {
    blockInsertionIndex,
    catalogSource,
    nextEpisodes,
    remainingScheduleMs,
    scheduleRows,
    validCatalogPath,
} from '../scheduleCatalog.ts'

function episode(number: number, duration_ms: number, overrides: { folder?: string; missing_since?: number } = {}) {
    return {
        id: number,
        name: `Episode ${number}`,
        filename: `${number}.mp4`,
        folder: 'TV',
        episode: number,
        season: 1,
        series_id: 1,
        category_id: null,
        duration_ms,
        thumbnail: null,
        validation_issues: null,
        validation_status: 'valid',
        missing_since: null,
        ...overrides,
    }
}

test('schedule paths preserve the folder name and use plain filenames at the root', () => {
    assert.equal(catalogSource(episode(1, 2000)), 'TV/1.mp4')
    assert.equal(catalogSource(episode(1, 2000, { folder: '.' })), '1.mp4')
})

test('continuation resumes after the last scheduled episode and preserves episode order', () => {
    const ordered = [
        episode(1, 2000),
        episode(2, 2000),
        episode(3, 2000, { missing_since: 1 }),
        episode(4, 2000),
        episode(5, 4000),
        episode(6, 1000),
    ]
    const program = [{ source: '/storage/TV/2.mp4', in: 1.005, out: 3.005 }]
    const budget = remainingScheduleMs(program, 5)

    assert.equal(budget, 3000)
    assert.deepEqual(
        nextEpisodes(ordered, program, '/storage/', budget).map((file) => file.episode),
        [4],
    )
    assert.equal(remainingScheduleMs(program, 1), 0)
})

test('continuation remembers aired episodes after they leave the catalog', () => {
    const ordered = [episode(1, 2000), episode(3, 2000), episode(4, 2000)]
    const latest = { season: 1, episode: 2 }
    assert.deepEqual(nextEpisodes(ordered, [], '', 2000, new Set(), latest), [ordered[1]])
    assert.deepEqual(nextEpisodes(ordered, [], '', 2000, new Set(), { season: null, episode: 1 }), [])
})

test('collapsed blocks map visible rows back to their full playlist range', () => {
    const program = [{ uid: 'a', block_id: 'group' }, { uid: 'b', block_id: 'group' }, { uid: 'c' }]
    const folded = scheduleRows(program, new Set(['group']))

    assert.deepEqual(
        folded.map(({ uid, index, end }) => [uid, index, end]),
        [
            ['a', 0, 2],
            ['c', 2, 3],
        ],
    )
    assert.equal(folded[0]?.folded, true)
    assert.equal(folded[1]?.folded, false)
    assert.deepEqual(
        scheduleRows(program, new Set()).map(({ uid }) => uid),
        ['a', 'b', 'c'],
    )
})

test('catalog drops accept colons in titles but reject drive prefixes and unsafe segments', () => {
    assert.ok(validCatalogPath('Archive/Season: One', 'Episode 01: Intro.mp4'))
    assert.ok(validCatalogPath('.', 'Ä: Intro.mp4'))
    assert.ok(validCatalogPath('TV/a/b', 'clip.mp4'))
    assert.equal(validCatalogPath('.', 'a/b'), false)
    for (const name of ['', ' ', '..', '.', '/etc', 'a\\b', 'C:clip', 'a\0b']) {
        assert.equal(validCatalogPath('.', name), false)
        assert.equal(validCatalogPath('TV/' + name, 'clip.mp4'), false)
    }
})

test('insertion indicators and drops respect complete block boundaries', () => {
    const program = [{}, { block_id: 'a' }, { block_id: 'a' }, { block_id: 'b' }, { block_id: 'b' }]
    assert.deepEqual(
        [0, 1, 2, 3, 4, 5].map((gap) => blockInsertionIndex(program, gap)),
        [0, 1, 3, 3, 5, 5],
    )
})
