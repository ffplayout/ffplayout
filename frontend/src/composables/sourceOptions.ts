import type { PlayoutConfig } from '../types/playout_config'

export type SourceInputOptions = PlayoutConfig['source']

const layers = ['protocol_options', 'demuxer_options'] as const

export function isSourceOptionsObject(value: unknown): boolean {
    const isObject = (entry: unknown): entry is Record<string, unknown> =>
        entry !== null && typeof entry === 'object' && !Array.isArray(entry)

    return (
        isObject(value) &&
        Object.entries(value).every(
            ([key, options]) =>
                layers.some((layer) => layer === key) &&
                isObject(options) &&
                Object.values(options).every((option) => typeof option === 'string'),
        )
    )
}

export function updateSourceOption(
    current: SourceInputOptions | undefined,
    layer: keyof SourceInputOptions,
    name: string,
    value: string | null,
    omitEmpty: boolean,
): SourceInputOptions | undefined {
    const options = { ...current?.[layer] }
    if (value === null) delete options[name]
    else options[name] = value

    const next = { protocol_options: {}, demuxer_options: {}, ...current, [layer]: options }
    if (omitEmpty && !Object.keys(next.protocol_options).length && !Object.keys(next.demuxer_options).length) {
        return undefined
    }

    return next
}
