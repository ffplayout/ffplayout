/** Apply native defaults on selection and clear the packager when leaving HLS. */
export function selectHlsPackager(options: Record<string, string>, packager?: string): Record<string, string> {
    const updated = { ...options }
    const previous = options.ffplayout_packager ?? 'ffmpeg'

    if (packager === 'native') {
        updated.ffplayout_packager = packager
        if (previous !== 'native' && !Object.hasOwn(options, 'hls_flags')) {
            updated.hls_flags = 'program_date_time'
        }
    } else {
        delete updated.hls_http_url
        delete updated.hls_http_auth
        if (packager === 'ffmpeg') updated.ffplayout_packager = packager
        else delete updated.ffplayout_packager
        if (previous === 'native') {
            delete updated.hls_segment_type
            delete updated.hls_shared_audio
        }
    }

    return updated
}

export type HlsHttpAuth =
    | { type: 'basic'; username: string; password_env: string }
    | { type: 'bearer'; token_env: string }
    | { type: 'headers'; headers: Record<string, string> }
    | {
          type: 'aws_sigv4'
          region: string
          service: string
          access_key_id_env: string
          secret_access_key_env: string
          session_token_env?: string
      }

export function readHlsHttpAuth(value?: string): HlsHttpAuth | null {
    if (!value) return null

    try {
        const auth = JSON.parse(value)
        switch (auth?.type) {
            case 'basic':
            case 'bearer':
            case 'aws_sigv4':
                return auth
            case 'headers':
                return auth.headers && typeof auth.headers === 'object' && !Array.isArray(auth.headers) ? auth : null
            default:
                return null
        }
    } catch {
        return null
    }
}

export function changeHlsHttpUrl(options: Record<string, string>, url: string): Record<string, string> {
    if ((options.hls_http_url ?? '') === url) return options

    const updated = { ...options }
    if (options.hls_http_url || !/^https:\/\//i.test(url)) delete updated.hls_http_auth
    if (url) updated.hls_http_url = url
    else delete updated.hls_http_url
    return updated
}

export function dedicatedHlsOption(key: string) {
    return key === 'hls_http_url' || key === 'hls_http_auth'
}
