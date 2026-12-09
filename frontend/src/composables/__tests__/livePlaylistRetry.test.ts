import assert from 'node:assert/strict'
import { test } from 'node:test'
import { livePlaylistRetry } from '../livePlaylistRetry.ts'

test('reloads the master when live playback stays waiting on a stale media playlist', (context) => {
    context.mock.timers.enable({ apis: ['setTimeout'] })
    const media = { paused: false, seeking: false, readyState: 2 }
    let reloads = 0
    const retry = livePlaylistRetry(
        () => media,
        () => reloads++,
    )

    retry.waiting()
    context.mock.timers.tick(11_999)
    assert.equal(reloads, 0)
    context.mock.timers.tick(1)
    assert.equal(reloads, 1)
})

test('normal buffering, pause and seeking leave the live source alone', (context) => {
    context.mock.timers.enable({ apis: ['setTimeout'] })
    const media = { paused: false, seeking: false, readyState: 2 }
    let reloads = 0
    const retry = livePlaylistRetry(
        () => media,
        () => reloads++,
    )

    retry.waiting()
    retry.progressed()
    context.mock.timers.tick(12_000)
    assert.equal(reloads, 0)

    retry.waiting()
    media.paused = true
    context.mock.timers.tick(12_000)
    assert.equal(reloads, 0)

    media.paused = false
    media.seeking = true
    retry.waiting()
    context.mock.timers.tick(12_000)
    assert.equal(reloads, 0)
})

test('a live error takes priority over a stall and reloads only once', (context) => {
    context.mock.timers.enable({ apis: ['setTimeout'] })
    let reloads = 0
    const retry = livePlaylistRetry(
        () => ({ paused: false, seeking: false, readyState: 2 }),
        () => reloads++,
    )

    retry.waiting()
    retry.error()
    retry.error()
    retry.progressed()
    context.mock.timers.tick(2_000)
    assert.equal(reloads, 1)
    context.mock.timers.tick(12_000)
    assert.equal(reloads, 1)
})
