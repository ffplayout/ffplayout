<script setup lang="ts">
import { ref, watch } from 'vue'
import { useIntersectionObserver, useSupported } from '@vueuse/core'

import { fetchStorageImage } from '@/composables/fileAccess'

const props = defineProps<{ channel?: number; path: string | null }>()
const box = ref<HTMLElement>()
const visible = ref(false)
const url = ref('')
const observingSupported = useSupported(() => 'IntersectionObserver' in window)
const { stop } = useIntersectionObserver(
    box,
    (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
            visible.value = true
            stop()
        }
    },
    { rootMargin: '160px' },
)

watch(
    [() => props.channel, () => props.path, visible, observingSupported],
    async ([channel, path, inView, supported], _, onCleanup) => {
        url.value = ''
        if (!channel || !path || (!inView && supported)) return

        const controller = new AbortController()
        let objectUrl: string | undefined
        onCleanup(() => {
            controller.abort()
            if (objectUrl) URL.revokeObjectURL(objectUrl)
        })

        try {
            const image = await fetchStorageImage(channel, path, controller.signal)
            if (controller.signal.aborted) return
            objectUrl = URL.createObjectURL(image)
            url.value = objectUrl
        } catch {
            // Missing previews use the placeholder.
        }
    },
    { immediate: true },
)
</script>

<template>
    <div ref="box" class="grid aspect-video w-full place-items-center overflow-hidden bg-base-300" aria-hidden="true">
        <img v-if="url" :src="url" alt="" class="h-full w-full object-contain" decoding="async" draggable="false" />
        <i v-else class="bi-film text-xl text-base-content/50" />
    </div>
</template>
