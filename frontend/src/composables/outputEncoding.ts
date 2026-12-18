import type { Output, Recording } from '../types/playout_config'

export const moqOwnAudioOption = 'moq_own_audio'

export const moqCanvas2dOption = 'moq_canvas_2d'

export function dedicatedMoqOption(key: string): boolean {
    return key === moqOwnAudioOption || key === moqCanvas2dOption
}

export function moqOwnAudioEnabled(output: Pick<Output, 'mode' | 'encoding_source_id' | 'muxer_options'>): boolean {
    return output.mode === 'moq' && output.encoding_source_id != null && output.muxer_options[moqOwnAudioOption] === '1'
}

export function recordingForOutputs(recording: Recording, outputs: Pick<Output, 'id' | 'audio_mode'>[]): Recording {
    const source = outputs.find((output) => output.id === recording.source_output_id)
    if (
        recording.source !== 'encode' &&
        recording.surround_audio &&
        source &&
        (source.audio_mode ?? 'stereo') === 'stereo'
    ) {
        return { ...recording, surround_audio: false }
    }
    return recording
}

/** A derived HLS output publishes one rendition under its own playlist name. */
export function outputVariantNames(output: Output): string[] {
    if (output.mode !== 'hls') return []
    return [
        output.hls_playlist_name,
        ...(output.encoding_source_id === null ? output.hls_variants.map((spec) => spec.split(':')[0]) : []),
    ]
}

/** Resolve the owner without modifying draft settings; invalid chains aren't offered as sources. */
export function encodingOwner(candidate: Output, outputs: Output[], destination?: Output): Output | undefined {
    const visited = new Set<Output>()
    let current: Output | undefined = candidate
    while (current) {
        if (
            current === destination ||
            visited.has(current) ||
            current.mode === 'desktop' ||
            current.mode === 'device'
        ) {
            return undefined
        }
        visited.add(current)
        if (current.encoding_source_id === null) return current
        const sourceId: number = current.encoding_source_id
        current = outputs.find((item) => item.id === sourceId)
    }
    return undefined
}

export function videoChoiceDisabled(key: string, value: string, options: Record<string, string>) {
    return key === 'preset' && options.rtc === '1' && Number(value) < 7
}

export function updateVideoOption(options: Record<string, string>, key: string, value: string | number) {
    const updated = { ...options, [key]: String(value) }
    if (key === 'rtc' && videoChoiceDisabled('preset', updated.preset, updated)) {
        updated.preset = '7'
    }
    return updated
}
