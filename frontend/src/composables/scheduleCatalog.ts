interface CatalogEpisode {
    id: number
    folder: string
    filename: string
    episode: number | null
    season: number | null
    duration_ms: number | null
    missing_since: number | null
    validation_status: string
}

export const catalogDragType = 'application/x-ffplayout-catalog-files'
export const referenceDragType = 'application/x-ffplayout-reference-clips'

// Keep drag payloads inside storage, matching the catalog's filename rules on the server.
export function validCatalogPath(folder: string, filename: string) {
    const validPart = (part: string) =>
        part.trim().length > 0 &&
        part !== '.' &&
        part !== '..' &&
        !part.includes('\0') &&
        !/[\\/]/.test(part) &&
        !(part.charCodeAt(0) < 128 && part[1] === ':')
    return validPart(filename) && (folder === '.' || folder.split('/').every(validPart))
}

export function catalogSource(file: Pick<CatalogEpisode, 'folder' | 'filename'>) {
    return file.folder === '.' ? file.filename : `${file.folder}/${file.filename}`
}

export function remainingScheduleMs(program: { in: number; out: number }[], length: number) {
    const used = program.reduce((sum, item) => sum + Math.max(0, Math.round((item.out - item.in) * 1000)), 0)
    return Math.max(0, Math.round(length * 1000) - used)
}

export type SeriesPosition = { season: number | null; episode: number }

export function nextEpisodes<T extends CatalogEpisode>(
    ordered: T[],
    program: { source: string }[],
    storage: string,
    budget: number,
    recent: ReadonlySet<number> = new Set(),
    latest?: SeriesPosition,
) {
    const root = storage.replaceAll('\\', '/').replace(/\/+$/, '')
    const scheduled = new Set(
        program.map(({ source }) => {
            const path = source.replaceAll('\\', '/')
            return root && path.startsWith(root + '/') ? path.slice(root.length + 1) : path.replace(/^\.\//, '')
        }),
    )
    const episodeKey = (file: T) => (file.episode == null ? undefined : `${file.season ?? ''}:${file.episode}`)
    const planned = new Set(
        ordered.filter((file) => recent.has(file.id) || scheduled.has(catalogSource(file))).map(episodeKey),
    )
    let newest = ordered.length - 1
    while (newest >= 0) {
        const file = ordered[newest]!
        const key = episodeKey(file)
        if (key !== undefined && planned.has(key)) break
        // The last aired episode can already be missing or archived.
        if (latest && file.episode != null) {
            const season = file.season ?? Infinity
            const lastSeason = latest.season ?? Infinity
            if (season < lastSeason || (season === lastSeason && file.episode <= latest.episode)) break
        }
        newest--
    }

    const result = []
    for (const file of ordered.slice(newest + 1)) {
        const key = episodeKey(file)
        if (key === undefined || planned.has(key) || file.missing_since != null || file.validation_status !== 'valid')
            continue
        if (!file.duration_ms || file.duration_ms <= 0) continue
        if (budget < file.duration_ms) break
        planned.add(key)
        result.push(file)
        budget -= file.duration_ms
    }
    return result
}

export function blockInsertionIndex(program: { block_id?: string }[], gap: number) {
    const block = program[gap - 1]?.block_id
    if (!block) return gap
    while (program[gap]?.block_id === block) gap++
    return gap
}

export function scheduleRows<T extends { uid: string; block_id?: string }>(
    program: readonly T[],
    collapsed: ReadonlySet<string>,
) {
    const rows = []
    for (let index = 0; index < program.length;) {
        const item = program[index]!
        const folded = !!item.block_id && collapsed.has(item.block_id)
        let end = index + 1
        if (folded) {
            while (program[end]?.block_id === item.block_id) end++
        }
        rows.push({ uid: item.uid, item, index, end, folded })
        index = end
    }
    return rows
}
