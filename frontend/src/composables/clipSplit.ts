export const maxClipCuts = 100

export function evenlySpacedCuts(start: number, end: number, count: number): number[] {
    if (
        !Number.isSafeInteger(count) ||
        count < 1 ||
        count > maxClipCuts ||
        !Number.isFinite(start) ||
        !Number.isFinite(end) ||
        end <= start
    ) {
        return []
    }

    return Array.from({ length: count }, (_, index) => start + ((end - start) * (index + 1)) / (count + 1))
}

export function validClipCuts(start: number, end: number, cuts: readonly number[]): boolean {
    if (!Number.isFinite(start) || !Number.isFinite(end) || start < 0 || end <= start) return false

    let previous = start
    for (const cut of cuts) {
        if (!Number.isFinite(cut) || cut <= previous || cut >= end) return false
        previous = cut
    }
    return true
}
