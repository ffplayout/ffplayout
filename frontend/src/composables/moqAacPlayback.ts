let result: Promise<boolean> | undefined

export function probeMoqAacLc(): Promise<boolean | undefined> {
    // When WebCodecs audio is missing, the player can load its own decoder.
    if (typeof AudioDecoder === 'undefined' || typeof EncodedAudioChunk === 'undefined') {
        return Promise.resolve(undefined)
    }

    return (result ??= decodeAacLcSample())
}

async function decodeAacLcSample(): Promise<boolean> {
    let decoder: AudioDecoder | undefined
    let timeout: ReturnType<typeof setTimeout> | undefined

    try {
        return await new Promise<boolean>((resolve) => {
            timeout = setTimeout(() => resolve(false), 2000)
            decoder = new AudioDecoder({
                output(frame) {
                    frame.close()
                    resolve(true)
                },
                error: () => resolve(false),
            })
            // AAC-LC, 48 kHz stereo. The raw access unit encodes silence.
            decoder.configure({
                codec: 'mp4a.40.2',
                sampleRate: 48_000,
                numberOfChannels: 2,
                description: Uint8Array.of(0x11, 0x90),
            })
            decoder.decode(
                new EncodedAudioChunk({
                    type: 'key',
                    timestamp: 0,
                    data: Uint8Array.of(0x21, 0x10, 0x04, 0x60, 0x8c, 0x1c),
                }),
            )
            void decoder.flush().then(
                () => resolve(false),
                () => resolve(false),
            )
        })
    } catch {
        return false
    } finally {
        clearTimeout(timeout)
        if (decoder && decoder.state !== 'closed') decoder.close()
    }
}
