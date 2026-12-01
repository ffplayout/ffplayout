import assert from 'node:assert/strict'
import { test } from 'node:test'

import { isSourceOptionsObject, updateSourceOption } from '../sourceOptions.ts'

test('editing one input layer preserves the other and isolates the draft', () => {
    const current = {
        protocol_options: { reconnect: '1' },
        demuxer_options: { probesize: '5000000' },
    }

    assert.deepEqual(updateSourceOption(current, 'demuxer_options', 'probesize', '8000000', true), {
        protocol_options: { reconnect: '1' },
        demuxer_options: { probesize: '8000000' },
    })
    assert.equal(current.demuxer_options.probesize, '5000000')
})

test('removing the final clip override restores inheritance', () => {
    const current = {
        protocol_options: {},
        demuxer_options: { rtsp_transport: 'tcp' },
    }

    assert.equal(updateSourceOption(current, 'demuxer_options', 'rtsp_transport', null, true), undefined)
    assert.deepEqual(updateSourceOption(current, 'demuxer_options', 'rtsp_transport', null, false), {
        protocol_options: {},
        demuxer_options: {},
    })
})

test('malformed stored overrides can be detected before rendering the editor', () => {
    assert.equal(isSourceOptionsObject({ demuxer_options: { probesize: 1000000 } }), false)
    assert.equal(isSourceOptionsObject({ demuxer_option: {} }), false)
    assert.equal(isSourceOptionsObject(null), false)
    assert.equal(isSourceOptionsObject({ demuxer_options: { probesize: '1000000' } }), true)
    assert.equal(isSourceOptionsObject({}), true)
})
