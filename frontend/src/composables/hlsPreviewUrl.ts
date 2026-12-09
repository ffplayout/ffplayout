type HlsPreviewOutput = {
    hls_playlist_name: string
    hls_variants: string[]
    audio_mode?: string | null
    muxer_options: Record<string, string>
}

export function hlsPreviewUrl(
    channelId: number,
    savedUrl: string,
    origin: string,
    output?: HlsPreviewOutput,
    subtitles = false,
): string {
    const directory = `/public/${channelId}/live/`
    const configured = savedUrl.trim()

    if (configured) {
        try {
            const url = new URL(configured, origin)
            const loopback =
                ['http:', 'https:'].includes(url.protocol) && ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname)
            if (loopback && url.pathname.startsWith(directory)) return `${url.pathname}${url.search}${url.hash}`

            return configured
        } catch {
            return configured
        }
    }

    if (!output || output.muxer_options.hls_http_url) return ''

    const sharedAudio =
        output.muxer_options.ffplayout_packager === 'native' &&
        (output.muxer_options.hls_shared_audio === '1' || output.audio_mode === 'stereo_and_surround')
    const master = output.hls_variants.length > 0 || subtitles || sharedAudio
    const name = master ? 'master' : output.hls_playlist_name.trim() || 'stream'

    return `${directory}${encodeURIComponent(name)}.m3u8`
}
