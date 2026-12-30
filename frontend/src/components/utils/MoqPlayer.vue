<script setup lang="ts">
import { onMounted, onBeforeUnmount, computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import type MoqWatch from '@moq/watch/element'
import { authFetch } from '@/composables/authFetch'
import { refreshMoqTicketOnDisconnect } from '@/composables/moqTicketRefresh'
import { resumeMoqAudio } from '@/composables/moqAudioResume'
import { synchronizeMoqAudioLevel } from '@/composables/moqAudioLevelSync'
import { moqRelayUrl, type MoqBootstrap } from '@/composables/moqConnection'
import { rememberMoqLatency } from '@/composables/moqLatencyPreference'

const props = withDefaults(defineProps<{ channel: number; publicAccess?: boolean; audioMeter?: boolean }>(), {
    publicAccess: false,
})
const emit = defineEmits<{ audioLevel: [level: AudioLevel | null] }>()
const { t } = useI18n()
const host = ref<HTMLElement>()
const connectionError = ref('')
const connectionState = ref<'connecting' | 'waiting' | ''>('connecting')
const connectionMessage = computed(() => {
    if (connectionError.value) return connectionError.value
    if (connectionState.value === 'waiting') return t('config.moqWaiting')
    if (connectionState.value === 'connecting') return t('config.moqConnecting')
    return ''
})
let player: MoqWatch | undefined
let disposed = false

async function loadConfig(signal?: AbortSignal): Promise<MoqBootstrap> {
    const path = `${props.publicAccess ? '/moq/config' : '/api/moq/config'}?channel=${props.channel}`
    return props.publicAccess
        ? await fetch(path, { cache: 'no-store', signal }).then(async (response) => {
              if (!response.ok) throw new Error(t('config.moqPublicUnavailable'))
              return (await response.json()) as MoqBootstrap
          })
        : await authFetch<MoqBootstrap>(path, { signal })
}

async function connect(prefetched?: MoqBootstrap, signal?: AbortSignal) {
    if (disposed) return
    connectionError.value = ''
    try {
        const config = prefetched ?? (await loadConfig(signal))
        if (disposed || signal?.aborted || !player) return
        const relay = moqRelayUrl(config, props.channel)
        player.name = config.broadcast
        player.url = relay
    } catch (reason) {
        if (!disposed && !signal?.aborted) {
            connectionError.value = reason instanceof Error ? reason.message : String(reason)
        }
        throw reason
    }
}

onMounted(async () => {
    try {
        const config = await loadConfig()
        if (disposed) return
        await Promise.all([import('@moq/watch/element'), import('@moq/watch/ui')])
        if (disposed || !host.value) return
        const ui = document.createElement('moq-watch-ui')
        // The library renders this button inside its shadow root without a CSS part.
        const buttonStyle = document.createElement('style')
        buttonStyle.textContent = `
            .player { border-radius: 0; }
            .watch-ui__offline-indicator { display: none !important; }
            .center-play {
                width: 3.5rem;
                height: 3.5rem;
                background: #313131;
            }
            .center-play svg { width: 1.5rem; height: 1.5rem; }
            .center-play:hover {
                background: #414141;
                box-shadow: 0 0.5rem 2rem #0008;
            }
        `
        ui.shadowRoot?.append(buttonStyle)
        player = document.createElement('moq-watch')
        player.backend = config.canvas_2d ? '2d' : 'auto'
        rememberMoqLatency(player, config.delay_ms)

        const canvas = document.createElement('canvas')
        canvas.addEventListener('click', () => {
            if (player) player.paused = !player.paused
        })
        player.append(canvas)
        ui.append(player)
        host.value.append(ui)
        player.paused = true
        player.muted = false
        player.signals.run((effect) => {
            const state = effect.get(player!.connection.status)
            const broadcast = effect.get(player!.broadcast.out.status)
            connectionState.value = state !== 'connected' ? 'connecting' : broadcast === 'offline' ? 'waiting' : ''
        })
        resumeMoqAudio(
            player.signals,
            player.audio.out.context,
            { paused: player.controls.paused, muted: player.controls.audio.muted },
            document,
            window,
        )
        if (props.audioMeter && !props.publicAccess) {
            synchronizeMoqAudioLevel(player, (level) => emit('audioLevel', level))
        }
        if (!props.publicAccess) {
            refreshMoqTicketOnDisconnect(player.signals, player.connection, (signal) => connect(undefined, signal))
        }
        await connect(config)
    } catch (reason) {
        connectionError.value = reason instanceof Error ? reason.message : String(reason)
    }
})

onBeforeUnmount(() => {
    disposed = true
    if (player) {
        player.paused = true
        player.url = undefined
        player.signals.close()
    }
    host.value?.replaceChildren()
})
</script>
<template>
    <div class="moq-player relative w-full">
        <div class="relative">
            <div ref="host" class="w-full" />
            <div
                v-if="connectionMessage"
                role="status"
                aria-live="polite"
                class="absolute inset-0 flex items-center justify-center pointer-events-none p-4 text-center text-sm text-white"
            >
                <span class="rounded bg-black/70 px-3 py-2">{{ connectionMessage }}</span>
            </div>
        </div>
    </div>
</template>
<style scoped>
.moq-player :deep(moq-watch-ui),
.moq-player :deep(moq-watch) {
    display: block;
    width: 100%;
}
.moq-player :deep(canvas) {
    display: block;
    width: 100%;
    aspect-ratio: 16 / 9;
    background: #000;
}
</style>
