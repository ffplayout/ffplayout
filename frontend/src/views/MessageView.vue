<script setup lang="ts">
import { computed, ref, nextTick, onMounted, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { storeToRefs } from 'pinia'
import { useHead } from '@unhead/vue'

import GenericModal from '@/components/utils/GenericModal.vue'

import { authFetch } from '@/composables/authFetch'
import { useAuth } from '@/stores/auth'
import { useIndex } from '@/stores/index'
import { useConfig } from '@/stores/config'

const { t } = useI18n()
const authStore = useAuth()
const configStore = useConfig()
const indexStore = useIndex()
const { i } = storeToRefs(useConfig())

useHead({
    title: computed(() => `${t('graphicsPage.title')} · ${t('graphicsPage.tabs.graphics-text')}`),
})

interface PresetName {
    name: string
    value: number
}

const defaultForm = (): TextPreset => ({
    id: 0,
    channel_id: configStore.channels[configStore.i]?.id ?? 1,
    persistent: false,
    name: '',
    text: '',
    use_filename: false,
    font_family: 'DejaVu Sans',
    font_weight: 'normal',
    filename_regex: '^.+[/\\\\](.*)(.mp4|.mkv|.webm)$',
    position_x: 'center',
    position_y: 'end:72',
    font_size: 24,
    line_spacing: 4,
    text_color: '#ffffff',
    text_opacity: 1,
    background_enabled: true,
    background_color: '#000000',
    background_opacity: 0.8,
    background_padding: 4,
    opacity: 1,
    scroll_direction: 'none',
    scroll_speed: 100,
    scroll_repeat: -1,
    fade_in_seconds: 0,
    fade_out_seconds: 0,
})
const form = ref<TextPreset>(defaultForm())

const showCreateModal = ref(false)
const showDeleteModal = ref(false)
const selected = ref<string | null>(null)
const newPresetName = ref('')
const presets = ref([] as PresetName[])
const fontFamilies = ref<string[]>([])

onMounted(() => {
    getPreset(-1)
    getFontFamilies()
})

watch([i], () => {
    nextTick(() => {
        getPreset(-1)
    })
})

async function getPreset(index: number) {
    authFetch<TextPreset[]>(`/api/presets/${configStore.channels[configStore.i]?.id}`, {
        method: 'GET',
        headers: authStore.authHeader,
    }).then((data) => {
        if (index === -1) {
            presets.value = [{ value: -1, name: '' }]

            for (let i = 0; i < data.length; i++) {
                const elem = data[i]
                presets.value.push({ value: i, name: elem.name })
            }

            const persistentPreset = data.find((preset) => preset.persistent)

            if (persistentPreset) {
                selected.value = persistentPreset.name
                form.value = persistentPreset
            } else {
                selected.value = null
                form.value = defaultForm()
            }
        } else {
            form.value = data[index]
        }
    })
}

async function getFontFamilies() {
    const response = await authFetch<string[]>('/api/text/fonts', {
        method: 'GET',
        headers: authStore.authHeader,
    })
    fontFamilies.value = response
}

function onChange(event: Event) {
    const select = event.target as HTMLSelectElement
    selected.value = select.value || null

    if (select.selectedIndex === 0) {
        form.value = defaultForm()
        return
    }

    getPreset(select.selectedIndex - 1)
}

async function savePreset() {
    if (selected.value) {
        try {
            await authFetch<TextPreset>(`/api/presets/${configStore.channels[configStore.i]?.id}/${form.value.id}`, {
                method: 'PUT',
                headers: { ...configStore.contentType, ...authStore.authHeader },
                body: JSON.stringify(form.value),
            })

            indexStore.msgAlert('success', t('message.saveDone'), 2)
        } catch {
            indexStore.msgAlert('error', t('message.saveFailed'), 2)
        }
    }
}

async function createNewPreset(create: boolean) {
    showCreateModal.value = false

    if (create) {
        const preset = {
            ...form.value,
            name: newPresetName.value,
            channel_id: configStore.channels[configStore.i]?.id,
        }

        try {
            await authFetch<TextPreset>(`/api/presets/${configStore.channels[configStore.i]?.id}/`, {
                method: 'POST',
                headers: { ...configStore.contentType, ...authStore.authHeader },
                body: JSON.stringify(preset),
            })

            indexStore.msgAlert('success', t('message.saveDone'), 2)
            getPreset(-1)
        } catch {
            indexStore.msgAlert('error', t('message.saveFailed'), 2)
        }
    }

    newPresetName.value = ''
}

async function deletePreset(del: boolean) {
    showDeleteModal.value = false

    if (del && selected.value && selected.value !== '') {
        await authFetch(`/api/presets/${configStore.channels[configStore.i]?.id}/${form.value.id}`, {
            method: 'DELETE',
            headers: authStore.authHeader,
        })

        getPreset(-1)
    }
}

async function submitMessage() {
    try {
        await authFetch<void>(`/api/control/${configStore.channels[configStore.i]?.id}/text`, {
            method: 'POST',
            headers: { ...configStore.contentType, ...authStore.authHeader },
            body: JSON.stringify(form.value),
        })

        indexStore.msgAlert('success', t('message.sendDone'), 2)
    } catch {
        indexStore.msgAlert('error', t('message.sendFailed'), 2)
    }
}
</script>
<template>
    <div>
        <div class="max-w-4xl">
            <div class="media-panel mb-4 flex flex-wrap items-center gap-2 p-3">
                <label for="preset" class="flex items-center gap-2 text-sm font-medium"
                    ><i class="bi-bookmark text-(--media-blue)" />{{ t('message.preset') }}</label
                >
                <div class="min-w-28 flex-1">
                    <select id="preset" v-model="selected" class="select select-sm w-full" @change="onChange($event)">
                        <option v-for="item in presets" :key="item.name">{{ item.name }}</option>
                    </select>
                </div>
                <button
                    class="btn btn-sm btn-square btn-ghost text-base"
                    :title="t('message.savePreset')"
                    @click="savePreset()"
                >
                    <i class="bi-cloud-upload" />
                </button>
                <button
                    class="btn btn-sm btn-square btn-ghost text-base"
                    :title="t('message.newPreset')"
                    @click="showCreateModal = true"
                >
                    <i class="bi-file-plus" />
                </button>
                <button
                    class="btn btn-sm btn-square btn-ghost text-base text-[light-dark(#be2929,#ff9087)]"
                    :title="t('message.delPreset')"
                    @click="showDeleteModal = true"
                >
                    <i class="bi-file-minus" />
                </button>
            </div>

            <form class="grid gap-4" @submit.prevent="submitMessage">
                <div class="media-panel grid min-w-0 gap-2 p-4">
                    <textarea
                        v-model="form.text"
                        class="textarea w-full"
                        rows="4"
                        :placeholder="t('message.placeholder')"
                        :aria-label="t('message.placeholder')"
                    />
                    <div class="flex flex-wrap gap-x-5">
                        <fieldset class="fieldset min-w-0">
                            <label class="flex items-center gap-2 text-sm">
                                <input v-model="form.use_filename" type="checkbox" class="checkbox checkbox-sm" />
                                {{ t('message.useFilename') }}
                            </label>
                        </fieldset>
                        <fieldset class="fieldset min-w-0">
                            <label class="flex items-center gap-2 text-sm">
                                <input
                                    v-model="form.persistent"
                                    type="checkbox"
                                    class="checkbox checkbox-sm"
                                    :disabled="form.id <= 0"
                                />
                                {{ t('message.persistent') }}
                            </label>
                        </fieldset>
                    </div>
                    <fieldset v-if="form.use_filename" class="fieldset min-w-0">
                        <legend class="fieldset-legend whitespace-normal">{{ t('message.filenameRegex') }}</legend>
                        <input v-model="form.filename_regex" type="text" class="input input-sm w-full" />
                    </fieldset>
                </div>
                <div class="media-panel grid min-w-0 grid-cols-2 gap-x-4 gap-y-2 p-4 lg:grid-cols-4">
                    <fieldset class="fieldset min-w-0">
                        <legend class="fieldset-legend whitespace-normal">{{ t('message.font') }}</legend>
                        <select v-model="form.font_family" class="select select-sm w-full">
                            <option
                                v-if="form.font_family && !fontFamilies.includes(form.font_family)"
                                :value="form.font_family"
                            >
                                {{ form.font_family }}
                            </option>
                            <option v-for="family in fontFamilies" :key="family" :value="family">
                                {{ family }}
                            </option>
                        </select>
                    </fieldset>
                    <fieldset class="fieldset min-w-0">
                        <legend class="fieldset-legend whitespace-normal">{{ t('message.weight') }}</legend>
                        <select v-model="form.font_weight" class="select select-sm w-full">
                            <option value="normal">{{ t('message.weightNormal') }}</option>
                            <option value="semibold">{{ t('message.weightSemibold') }}</option>
                            <option value="bold">{{ t('message.weightBold') }}</option>
                        </select>
                    </fieldset>
                    <fieldset class="fieldset min-w-0">
                        <legend class="fieldset-legend whitespace-normal">{{ t('message.size') }}</legend>
                        <input v-model="form.font_size" type="number" min="0" class="input input-sm w-full" required />
                    </fieldset>
                    <fieldset class="fieldset min-w-0">
                        <legend class="fieldset-legend whitespace-normal">{{ t('message.spacing') }}</legend>
                        <input
                            v-model="form.line_spacing"
                            type="number"
                            min="0"
                            class="input input-sm w-full"
                            required
                        />
                    </fieldset>
                    <fieldset class="fieldset min-w-0">
                        <legend class="fieldset-legend whitespace-normal">{{ t('message.fontColor') }}</legend>
                        <input v-model="form.text_color" type="color" class="input input-sm w-full cursor-pointer" />
                    </fieldset>
                    <fieldset class="fieldset min-w-0">
                        <legend class="fieldset-legend whitespace-normal">{{ t('message.fontAlpha') }}</legend>
                        <input
                            v-model="form.text_opacity"
                            type="number"
                            min="0"
                            max="1"
                            step="0.01"
                            class="input input-sm w-full"
                            required
                        />
                    </fieldset>
                    <fieldset class="fieldset min-w-0">
                        <legend class="fieldset-legend whitespace-normal">{{ t('message.overallAlpha') }}</legend>
                        <input
                            v-model="form.opacity"
                            type="number"
                            min="0"
                            max="1"
                            step="0.01"
                            class="input input-sm w-full"
                            required
                        />
                    </fieldset>
                    <fieldset class="fieldset min-w-0">
                        <legend class="fieldset-legend whitespace-normal">{{ t('message.borderWidth') }}</legend>
                        <input
                            v-model="form.background_padding"
                            type="number"
                            min="0"
                            class="input input-sm w-full"
                            required
                        />
                    </fieldset>
                </div>
                <div class="media-panel grid min-w-0 grid-cols-2 gap-x-4 gap-y-2 p-4 lg:grid-cols-4">
                    <div class="col-span-full">
                        <fieldset class="fieldset min-w-0">
                            <label class="flex items-center gap-2 text-sm">
                                <input v-model="form.background_enabled" type="checkbox" class="checkbox checkbox-sm" />
                                {{ t('message.showBox') }}
                            </label>
                        </fieldset>
                    </div>
                    <fieldset class="fieldset min-w-0">
                        <legend class="fieldset-legend whitespace-normal">{{ t('message.boxColor') }}</legend>
                        <input
                            v-model="form.background_color"
                            type="color"
                            class="input input-sm w-full cursor-pointer"
                        />
                    </fieldset>
                    <fieldset class="fieldset min-w-0">
                        <legend class="fieldset-legend whitespace-normal">{{ t('message.boxAlpha') }}</legend>
                        <input
                            v-model="form.background_opacity"
                            type="number"
                            min="0"
                            max="1"
                            step="0.01"
                            class="input input-sm w-full"
                            required
                        />
                    </fieldset>
                    <fieldset class="fieldset min-w-0">
                        <legend class="fieldset-legend whitespace-normal">{{ t('message.xAxis') }}</legend>
                        <input v-model="form.position_x" type="text" name="x" class="input input-sm w-full" />
                    </fieldset>
                    <fieldset class="fieldset min-w-0">
                        <legend class="fieldset-legend whitespace-normal">{{ t('message.yAxis') }}</legend>
                        <input v-model="form.position_y" type="text" name="y" class="input input-sm w-full" />
                    </fieldset>
                </div>
                <div class="media-panel grid min-w-0 grid-cols-2 gap-x-4 gap-y-2 p-4 lg:grid-cols-5">
                    <fieldset class="fieldset min-w-0">
                        <legend class="fieldset-legend whitespace-normal">{{ t('message.scrolling') }}</legend>
                        <select v-model="form.scroll_direction" class="select select-sm w-full">
                            <option value="none">{{ t('message.scrollNone') }}</option>
                            <option value="left_to_right">{{ t('message.scrollLeftToRight') }}</option>
                            <option value="right_to_left">{{ t('message.scrollRightToLeft') }}</option>
                        </select>
                    </fieldset>
                    <fieldset class="fieldset min-w-0">
                        <legend class="fieldset-legend whitespace-normal">{{ t('message.speed') }}</legend>
                        <input v-model="form.scroll_speed" type="number" min="1" class="input input-sm w-full" />
                    </fieldset>
                    <fieldset class="fieldset min-w-0">
                        <legend class="fieldset-legend whitespace-normal">{{ t('message.repeat') }}</legend>
                        <input v-model="form.scroll_repeat" type="number" min="-1" class="input input-sm w-full" />
                        <p class="label">{{ t('message.repeatHelp') }}</p>
                    </fieldset>
                    <fieldset class="fieldset min-w-0">
                        <legend class="fieldset-legend whitespace-normal">{{ t('message.fadeIn') }}</legend>
                        <input
                            v-model="form.fade_in_seconds"
                            type="number"
                            min="0"
                            step="0.1"
                            class="input input-sm w-full"
                        />
                    </fieldset>
                    <fieldset class="fieldset min-w-0">
                        <legend class="fieldset-legend whitespace-normal">{{ t('message.fadeOut') }}</legend>
                        <input
                            v-model="form.fade_out_seconds"
                            type="number"
                            min="0"
                            step="0.1"
                            class="input input-sm w-full"
                        />
                    </fieldset>
                </div>
                <button class="btn btn-sm btn-primary justify-self-start" type="submit">
                    <i class="bi-send" />{{ t('message.send') }}
                </button>
            </form>
        </div>

        <GenericModal :show="showCreateModal" :title="t('message.newPreset')" :modal-action="createNewPreset">
            <fieldset class="fieldset min-w-0">
                <legend class="fieldset-legend whitespace-normal">{{ t('message.name') }}</legend>
                <input
                    v-model="newPresetName"
                    type="text"
                    name="overall_alpha"
                    class="input input-sm w-full"
                    required
                />
            </fieldset>
        </GenericModal>

        <GenericModal
            destructive
            :confirm-label="t('player.delete')"
            :show="showDeleteModal"
            :title="t('message.delPreset')"
            :text="`${t('message.delText')}: ${selected}?`"
            :modal-action="deletePreset"
        />
    </div>
</template>
