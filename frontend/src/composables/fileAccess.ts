import { authFetch } from '@/composables/authFetch'

type FileAccessResponse = {
    access: string
    expires_in_seconds: number
}

function storageFileUrl(channelId: number, path: string, query: URLSearchParams): string {
    const encodedPath = encodeURIComponent(`/file/${channelId}/${path.replace(/^\/+/, '')}`).replace(/%2F/g, '/')

    return `${encodedPath}?${query}`
}

export async function fetchStorageImage(channelId: number, path: string, signal: AbortSignal): Promise<Blob> {
    const image = await authFetch<Blob>(
        storageFileUrl(channelId, path, new URLSearchParams({ storage_relative: 'true' })),
        {
            signal,
            responseType: 'blob',
            cache: 'no-cache',
        },
    )
    return /\.webp$/i.test(path) && image.type !== 'image/webp' ? image.slice(0, image.size, 'image/webp') : image
}

export function fetchStorageStoryboard(channelId: number, path: string, signal: AbortSignal): Promise<string> {
    return authFetch<string>(storageFileUrl(channelId, path, new URLSearchParams({ storage_relative: 'true' })), {
        signal,
        responseType: 'text',
        cache: 'no-cache',
    })
}

export async function createFilePreviewUrl(
    channelId: number | undefined,
    path: string,
    signal?: AbortSignal,
    storageRelative = false,
): Promise<string> {
    return (await createFilePreviewAccess(channelId, path, signal, storageRelative)).url
}

export async function createFilePreviewAccess(
    channelId: number | undefined,
    path: string,
    signal?: AbortSignal,
    storageRelative = false,
) {
    if (!channelId) {
        throw new Error('Missing channel id')
    }

    const requestedAt = Date.now()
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

    return { url: storageFileUrl(channelId, path, query), expiresAt: requestedAt + token.expires_in_seconds * 1000 }
}

/** Playlist paths are storage-relative; browser names also include its current folder. */
export function storagePreviewPath(path: string, root: string, folder?: string): string {
    if (/^[a-z][a-z0-9+.-]*:\/\//i.test(path)) return path
    if (isAbsoluteMediaPath(path)) return path
    const relative = [folder, path].filter(Boolean).join('/')
    if (!root || !relative) return root || relative
    return `${root.replace(/[\\/]+$/, '')}/${relative}`
}

export function isAbsoluteMediaPath(path: string): boolean {
    return path.startsWith('/') || path.startsWith('\\\\') || /^[a-z]:[\\/]/i.test(path)
}
