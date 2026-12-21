export const maxRepeatedPlaylistEntries = 10_000

export function repeatedPlaylistSize(
    clips: readonly { in: number; out: number }[],
    targetSeconds: number,
): number | 'invalid-clip' | 'limit' {
    if (!clips.length || !Number.isFinite(targetSeconds) || targetSeconds <= 0) return 0

    const durations = clips.map((clip) => clip.out - clip.in)
    if (durations.some((duration) => !Number.isFinite(duration) || duration <= 0)) return 'invalid-clip'

    let elapsed = 0
    let count = 0
    while (elapsed < targetSeconds) {
        if (count === maxRepeatedPlaylistEntries) return 'limit'
        elapsed += durations[count % durations.length]!
        count++
    }

    return count
}
