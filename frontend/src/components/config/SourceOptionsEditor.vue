<script setup lang="ts">
import { computed, reactive, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import { isSourceOptionsObject, updateSourceOption, type SourceInputOptions } from '@/composables/sourceOptions'

const props = defineProps<{ clip?: boolean }>()
const model = defineModel<SourceInputOptions>()
const emit = defineEmits<{ validity: [valid: boolean] }>()
const { t } = useI18n()

const names = {
    protocol_options: [
        'reconnect',
        'reconnect_on_network_error',
        'reconnect_delay_max',
        'reconnect_max_retries',
        'buffer_size',
        'fifo_size',
        'overrun_nonfatal',
        'latency',
        'rcvlatency',
        'peerlatency',
        'tlpktdrop',
    ],
    demuxer_options: ['probesize', 'analyzeduration', 'max_probe_packets', 'rtsp_transport', 'scan_all_pmts'],
} satisfies Record<keyof SourceInputOptions, string[]>
const layers = ['protocol_options', 'demuxer_options'] as const
const pending = reactive({
    protocol_options: { name: '', value: '' },
    demuxer_options: { name: '', value: '' },
})

const malformed = computed(() => model.value !== undefined && !isSourceOptionsObject(model.value))
const isValid = computed(
    () =>
        !malformed.value &&
        layers.every(
            (layer) =>
                !pending[layer].name &&
                !pending[layer].value.trim() &&
                Object.values(model.value?.[layer] ?? {}).every((value) => value.trim()),
        ),
)
watch(isValid, (valid) => emit('validity', valid), { immediate: true })

function availableNames(layer: keyof SourceInputOptions) {
    const choices = props.clip && layer === 'demuxer_options' ? [...names[layer], 'format'] : names[layer]

    return choices.filter((name) => !Object.hasOwn(model.value?.[layer] ?? {}, name))
}

function setOption(layer: keyof SourceInputOptions, name: string, value: string | null) {
    model.value = updateSourceOption(model.value, layer, name, value, props.clip ?? false)
}

function addOption(layer: keyof SourceInputOptions) {
    const { name, value } = pending[layer]
    if (!name || !value.trim() || !availableNames(layer).includes(name)) return

    setOption(layer, name, value.trim())
    pending[layer] = { name: '', value: '' }
}
</script>

<template>
    <component
        :is="clip ? 'details' : 'div'"
        :class="clip && 'rounded-box border border-base-content/20 p-3'"
        :open="clip && malformed ? true : undefined"
    >
        <summary v-if="clip" class="cursor-pointer font-semibold">{{ t('sourceOptions.title') }}</summary>
        <p class="text-sm" :class="clip && 'mt-2'">
            {{ t(clip ? 'sourceOptions.clipHelp' : 'sourceOptions.defaultsHelp') }}
        </p>
        <p class="my-2 text-xs text-base-content/70">{{ t('sourceOptions.timeoutHelp') }}</p>
        <div v-if="malformed" class="my-2">
            <p role="alert" class="mb-2 text-sm text-error">{{ t('sourceOptions.malformed') }}</p>
            <button type="button" class="btn btn-outline btn-sm" @click="model = undefined">
                {{ t('sourceOptions.resetOverrides') }}
            </button>
        </div>
        <fieldset v-for="layer in malformed ? [] : layers" :key="layer" class="fieldset min-w-0">
            <legend class="fieldset-legend">{{ t(`sourceOptions.${layer}`) }}</legend>
            <div
                v-for="(value, name) in model?.[layer]"
                :key="name"
                class="grid grid-cols-[1fr_1fr_auto] items-center gap-2"
            >
                <code class="min-w-0 break-all">{{ name }}</code>
                <input
                    class="input input-sm min-w-0 w-full"
                    :aria-label="`${name} · ${t('sourceOptions.value')}`"
                    :value="value"
                    @input="setOption(layer, String(name), ($event.target as HTMLInputElement).value)"
                />
                <button
                    class="btn btn-ghost btn-sm btn-square"
                    type="button"
                    :title="t('sourceOptions.remove')"
                    :aria-label="`${t('sourceOptions.remove')} ${name}`"
                    @click="setOption(layer, String(name), null)"
                >
                    <i class="bi-trash" aria-hidden="true" />
                </button>
            </div>
            <div class="grid grid-cols-[1fr_1fr_auto] items-center gap-2">
                <select
                    v-model="pending[layer].name"
                    class="select select-sm min-w-0 w-full"
                    :aria-label="t(`sourceOptions.${layer}`)"
                >
                    <option value="">{{ t('sourceOptions.option') }}</option>
                    <option v-for="name in availableNames(layer)" :key="name" :value="name">{{ name }}</option>
                </select>
                <input
                    v-model="pending[layer].value"
                    class="input input-sm min-w-0 w-full"
                    :placeholder="t('sourceOptions.value')"
                    :aria-label="t('sourceOptions.value')"
                    @keydown.enter.prevent="addOption(layer)"
                />
                <button
                    class="btn btn-outline btn-sm btn-square"
                    type="button"
                    :disabled="!pending[layer].name || !pending[layer].value.trim()"
                    :title="t('sourceOptions.add')"
                    :aria-label="t('sourceOptions.add')"
                    @click="addOption(layer)"
                >
                    <i class="bi-plus-lg" aria-hidden="true" />
                </button>
            </div>
        </fieldset>
        <p v-if="!malformed && !isValid" role="status" class="mt-2 text-sm text-error">
            {{ t('sourceOptions.finish') }}
        </p>
    </component>
</template>
