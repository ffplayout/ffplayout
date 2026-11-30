export interface EditHistory<T> {
    record(previous: T): void
    undo(current: T): T | undefined
    redo(current: T): T | undefined
    reset(): void
}

export function createEditHistory<T>(limit = 100): EditHistory<T> {
    let past: T[] = []
    let future: T[] = []

    return {
        record(previous) {
            past.push(previous)
            if (past.length > limit) past.shift()
            future = []
        },
        undo(current) {
            const previous = past.pop()
            if (previous !== undefined) future.push(current)
            return previous
        },
        redo(current) {
            const next = future.pop()
            if (next !== undefined) past.push(current)
            return next
        },
        reset() {
            past = []
            future = []
        },
    }
}
