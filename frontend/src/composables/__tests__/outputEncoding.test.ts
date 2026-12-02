import assert from 'node:assert/strict'
import { test } from 'node:test'
import { recordingForOutputs } from '../outputEncoding.ts'
import type { Recording } from '../../types/playout_config'

test('saving a stereo-only source switches the recording to its first audio track', () => {
    const recording = { source: 'hls_variant', source_output_id: 7, surround_audio: true } as Recording

    assert.equal(recordingForOutputs(recording, [{ id: 7, audio_mode: 'stereo' }]).surround_audio, false)
    assert.equal(recordingForOutputs(recording, [{ id: 7, audio_mode: null }]).surround_audio, false)
    assert.equal(recording.surround_audio, true)
    assert.equal(recordingForOutputs(recording, [{ id: 7, audio_mode: 'stereo_and_surround' }]), recording)
    assert.equal(recordingForOutputs(recording, [{ id: 8, audio_mode: 'stereo' }]), recording)
})
