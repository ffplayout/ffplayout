import assert from 'node:assert/strict'
import { test } from 'node:test'

import { hlsPreviewUrl } from '../hlsPreviewUrl.ts'

const origin = 'https://panel.example'
const hls = { hls_playlist_name: 'programme', hls_variants: [], muxer_options: {} }

test('built-in preview selects a base playlist or a master from the active layout', () => {
    assert.equal(hlsPreviewUrl(2, '', origin, hls), '/public/2/live/programme.m3u8')
    assert.equal(hlsPreviewUrl(2, '', origin, { ...hls, hls_variants: ['mobile'] }), '/public/2/live/master.m3u8')
    assert.equal(hlsPreviewUrl(2, '', origin, hls, true), '/public/2/live/master.m3u8')
    assert.equal(
        hlsPreviewUrl(2, '', origin, {
            ...hls,
            muxer_options: { ffplayout_packager: 'native', hls_shared_audio: '1' },
        }),
        '/public/2/live/master.m3u8',
    )
    assert.equal(
        hlsPreviewUrl(2, '', origin, {
            ...hls,
            audio_mode: 'stereo_and_surround',
            muxer_options: { ffplayout_packager: 'native' },
        }),
        '/public/2/live/master.m3u8',
    )
})

test('custom previews survive and a built-in loopback preview follows the panel origin', () => {
    const path = '/public/2/live/programme.m3u8'
    assert.equal(hlsPreviewUrl(2, `http://127.0.0.1:8787${path}?token=a#v`, origin, hls), `${path}?token=a#v`)
    assert.equal(hlsPreviewUrl(2, '/public/2/live/master.m3u8', origin, hls), '/public/2/live/master.m3u8')
    assert.equal(hlsPreviewUrl(2, 'https://cdn.example/master.m3u8', origin, hls), 'https://cdn.example/master.m3u8')
    const base = `${origin}/public/2/live/stream.m3u8`
    const master = `${origin}/public/2/live/master.m3u8`
    assert.equal(hlsPreviewUrl(2, base, origin, { ...hls, hls_variants: ['mobile'] }), base)
    assert.equal(hlsPreviewUrl(2, master, origin, hls), master)
    assert.equal(
        hlsPreviewUrl(2, 'http://localhost:8787/public/2/live/master.m3u8', origin, hls),
        '/public/2/live/master.m3u8',
    )
    assert.equal(hlsPreviewUrl(2, '', origin), '')
})

test('direct HTTP HLS uses an explicit playback URL', () => {
    const remote = { ...hls, muxer_options: { hls_http_url: 'https://origin.example/live/' } }
    const playback = 'https://cdn.example/live/programme.m3u8'

    assert.equal(hlsPreviewUrl(2, '', origin, remote), '')
    assert.equal(hlsPreviewUrl(2, playback, origin, remote), playback)
})

test('source variant mode uses the master only while stream copy is enabled', () => {
    const sourceVariants = { ...hls, muxer_options: { hls_copy_source_variants: '1' } }
    assert.equal(hlsPreviewUrl(2, '', origin, sourceVariants, false, true), '/public/2/live/master.m3u8')
    assert.equal(hlsPreviewUrl(2, '', origin, sourceVariants), '/public/2/live/programme.m3u8')
})
