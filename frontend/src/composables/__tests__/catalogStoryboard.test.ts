import assert from 'node:assert/strict'
import { test } from 'node:test'

import { resolveStoryboardImages } from '../catalogStoryboard.ts'

const start = '00:00:00.000 --> 00:00:10.000'
const next = '00:00:10.000 --> 00:00:20.000'
const folder = '00-sprites/Meine Sendungen/'

test('storyboard fetches each local sprite once and retains its timing and crop coordinates', async () => {
    const calls: string[] = []
    const name = 'Ärzte%20%23%201-001.webp'
    const result = await resolveStoryboardImages(
        `WEBVTT\r\n\r\n${start}\r\n${name}#xywh=0,0,160,90\r\n\r\n${next}\r\n${name}#xywh=160,0,160,90\r\n`,
        folder + 'Ärzte # 1.vtt',
        async (path) => {
            calls.push(path)
            return 'blob:http://localhost/image'
        },
    )

    assert.deepEqual(calls, [folder + 'Ärzte # 1-001.webp'])
    assert.equal(
        result,
        `WEBVTT\n\n${start}\nblob:http://localhost/image#xywh=0,0,160,90\n\n${next}\nblob:http://localhost/image#xywh=160,0,160,90\n\n`,
    )
})

test('storyboard rejects links outside its folder before requesting any sprites', async () => {
    for (const reference of [
        '../clip.webp#xywh=0,0,160,90',
        '%2e%2e%2fclip.webp#xywh=0,0,160,90',
        'https://other.invalid/image.webp',
    ]) {
        const loadImage = async () => assert.fail('Unexpected sprite request')
        await assert.rejects(
            resolveStoryboardImages(
                `WEBVTT\n\n${start}\nclip-001.webp#xywh=0,0,160,90\n\n${next}\n${reference}\n`,
                folder + 'clip.vtt',
                loadImage,
            ),
            /Invalid storyboard/,
        )
    }
})
