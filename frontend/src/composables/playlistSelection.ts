export interface RowSelection {
    keys: ReadonlySet<string>
    anchor: string
}

export const playlistRowsDragType = 'application/x-ffplayout-playlist-rows'
export const mediaRowsDragType = 'application/x-ffplayout-media-rows'
export const touchDragGroup = 'ffplayout-touch-playlist'

export function emptySelection(): RowSelection {
    return { keys: new Set(), anchor: '' }
}

export function selectRow(
    selection: RowSelection,
    order: readonly string[],
    key: string,
    extend: boolean,
    toggle: boolean,
): RowSelection {
    if (extend) {
        const anchor = order.indexOf(selection.anchor)
        const target = order.indexOf(key)

        if (anchor >= 0 && target >= 0) {
            return {
                keys: new Set(order.slice(Math.min(anchor, target), Math.max(anchor, target) + 1)),
                anchor: selection.anchor,
            }
        }
    }

    const keys = new Set(toggle ? selection.keys : [])

    if (keys.has(key)) keys.delete(key)
    else keys.add(key)

    return { keys, anchor: key }
}

/** Move selected rows in playlist order. The destination is a gap in the original list. */
export function movePlaylistRows<T extends { uid: string }>(
    list: readonly T[],
    keys: ReadonlySet<string>,
    gap: number,
): T[] {
    const moved: T[] = []
    const remaining: T[] = []
    let destination = 0

    for (const [index, item] of list.entries()) {
        if (keys.has(item.uid)) {
            moved.push(item)
        } else {
            remaining.push(item)
            if (index < gap) destination++
        }
    }

    return [...remaining.slice(0, destination), ...moved, ...remaining.slice(destination)]
}
