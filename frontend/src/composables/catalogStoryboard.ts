/** Resolve the generated WebVTT image filenames within the storyboard's own folder. */
export async function resolveStoryboardImages(
    vtt: string,
    path: string,
    loadImage: (path: string) => Promise<string>,
): Promise<string> {
    const folder = path.slice(0, path.lastIndexOf('/') + 1)
    if (!folder.startsWith('00-sprites/')) {
        throw new Error('Invalid catalog storyboard')
    }

    const [header, ...blocks] = vtt.trimEnd().split(/(?:\r?\n){2,}/)
    if (header?.replace(/^\uFEFF/, '') !== 'WEBVTT') throw new Error('Invalid storyboard header')

    const images = new Map<string, Promise<string>>()
    // Validate all paths before starting requests. Catalog cues reference a
    // percent-encoded WebP basename and a pixel fragment on a single line.
    const references = blocks.map((block) => {
        const [timing, payload, ...extra] = block.split(/\r?\n/)
        const image = /^([^#]+)(#xywh=\d+,\d+,\d+,\d+)$/.exec(payload ?? '')
        if (!timing || !image || extra.length || !/^\d+:\d{2}:\d{2}\.\d{3} --> \d+:\d{2}:\d{2}\.\d{3}$/.test(timing)) {
            throw new Error('Invalid storyboard cue')
        }
        const name = decodeURIComponent(image[1]!)
        if (!/^[^/\\\u0000-\u001f]+\.webp$/i.test(name) || name[1] === ':') {
            throw new Error('Invalid storyboard image path')
        }

        return { timing, path: folder + name, fragment: image[2] }
    })

    const cues = await Promise.all(
        references.map(async (image) => {
            let url = images.get(image.path)
            if (!url) {
                url = loadImage(image.path)
                images.set(image.path, url)
            }
            return `${image.timing}\n${await url}${image.fragment}`
        }),
    )
    return ['WEBVTT', ...cues, ''].join('\n\n')
}
