import { authFetch } from '@/composables/authFetch'

type FileAccessResponse = {
    access: string
    expires_in_seconds: number
}

function storageFileUrl(channelId: number, path: string, query: URLSearchParams): string {
    const encodedPath = encodeURIComponent(`/file/${channelId}/${path.replace(/^\/+/, '')}`).replace(/%2F/g, '/')

    return `${encodedPath}?${query}`
}

export function fetchStorageImage(channelId: number, path: string, signal: AbortSignal): Promise<Blob> {
    return authFetch<Blob>(storageFileUrl(channelId, path, new URLSearchParams({ storage_relative: 'true' })), {
        signal,
        responseType: 'blob',
    })
}

export async function createFilePreviewUrl(
    channelId: number | undefined,
    path: string,
    signal?: AbortSignal,
    storageRelative = false,
): Promise<string> {
    if (!channelId) {
        throw new Error('Missing channel id')
    }

    const token = await authFetch<FileAccessResponse>(`/api/file/${channelId}/access-token`, {
        method: 'POST',
        headers: {
            'Content-Type': 'application/json',
        },
        body: JSON.stringify({ filename: path, ...(storageRelative && { storage_relative: true }) }),
        signal,
    })

    const query = new URLSearchParams({ access: token.access })
    if (storageRelative) query.set('storage_relative', 'true')

    return storageFileUrl(channelId, path, query)
}

/** Playlist paths are storage-relative; browser names also include its current folder. */
export function storagePreviewPath(path: string, root: string, folder?: string): string {
    if (/^[a-z][a-z0-9+.-]*:\/\//i.test(path)) return path
    const absolute = path.startsWith('/') || /^[a-z]:[\\/]/i.test(path)
    if (absolute) return path
    return [root.replace(/[\\/]+$/, ''), folder, path].filter(Boolean).join('/')
}
