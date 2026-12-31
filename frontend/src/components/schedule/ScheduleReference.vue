<script setup lang="ts">
import dayjs from 'dayjs'
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import DatePicker from '@/components/utils/DatePicker.vue'
import { authFetch } from '@/composables/authFetch'
import { emptySelection, selectRow } from '@/composables/playlistSelection'
import { referenceDragType } from '@/composables/scheduleCatalog'
import { stringFormatter } from '@/composables/helper'

const props = defineProps<{ channel?: number; date: string; editable: boolean; start: number }>()
const emit = defineEmits<{ add: [clips: PlaylistItem[]] }>()
const { t } = useI18n()
const { secToHMS, clipName } = stringFormatter()
const selectedDate = ref('')
const loading = ref(false)
const error = ref('')
const program = ref<PlaylistItem[]>([])
const selection = ref(emptySelection())

watch(
    () => [props.date, props.channel],
    () => {
        selectedDate.value = dayjs(props.date).subtract(1, 'day').format('YYYY-MM-DD')
    },
    { immediate: true },
)

watch(
    [() => props.channel, selectedDate],
    async ([channel, referenceDate], _, onCleanup) => {
        program.value = []
        selection.value = emptySelection()
        error.value = ''
        loading.value = false
        if (!channel || !referenceDate) return

        const controller = new AbortController()
        onCleanup(() => controller.abort())
        loading.value = true
        try {
            const response = await authFetch<Playlist>(
                `/api/playlist/${channel}?date=${encodeURIComponent(referenceDate)}`,
                { signal: controller.signal },
            )
            if (!controller.signal.aborted) {
                const titles = new Map(response?.blocks?.map(({ id, title }) => [id, title]))
                program.value = (response?.program ?? []).map((clip) => ({
                    ...clip,
                    ...(clip.block_id && { block_title: titles.get(clip.block_id) }),
                }))
            }
        } catch (reason) {
            if (!controller.signal.aborted) error.value = String(reason)
        } finally {
            if (!controller.signal.aborted) loading.value = false
        }
    },
    { immediate: true },
)

const rows = computed(() => {
    let time = props.start
    return program.value.map((clip) => {
        const begin = time
        time += Math.max(0, clip.out - clip.in)
        return { name: clipName(clip), begin }
    })
})

function select(index: number, event: MouseEvent | KeyboardEvent) {
    if (!props.editable) return
    selection.value = selectRow(
        selection.value,
        program.value.map((_, index) => String(index)),
        String(index),
        event.shiftKey,
        event.ctrlKey || event.metaKey,
    )
}

function drag(event: DragEvent, index: number) {
    if (!props.editable || !props.channel || !event.dataTransfer) return
    const keys = selection.value.keys
    const clips = keys.has(String(index))
        ? program.value.filter((_, position) => keys.has(String(position)))
        : [program.value[index]]
    event.dataTransfer.effectAllowed = 'copy'
    event.dataTransfer.setData(referenceDragType, JSON.stringify({ channel: props.channel, clips }))
}

function copySelection() {
    emit(
        'add',
        program.value.filter((_, index) => selection.value.keys.has(String(index))),
    )
    selection.value = emptySelection()
}
</script>

<template>
    <section class="flex min-h-0 flex-1 flex-col">
        <div class="flex flex-wrap items-center gap-2 border-b border-(--media-line) p-2 lg:p-3">
            <DatePicker
                :model-value="selectedDate"
                :label="t('schedule.reference')"
                format="EEEE dd. LLL yyyy"
                class="min-w-0 flex-1 lg:basis-full"
                teleport
                @update:model-value="selectedDate = $event ?? selectedDate"
            />
            <button
                type="button"
                class="btn btn-sm max-lg:btn-square lg:btn-xs lg:flex-1"
                :aria-label="t('schedule.copySelection')"
                :title="t('schedule.copySelection')"
                :disabled="!editable || !selection.keys.size"
                @click="copySelection"
            >
                <i class="bi-copy lg:hidden" aria-hidden="true" />
                <span class="max-lg:hidden">{{ t('schedule.copySelection') }}</span>
            </button>
            <button
                type="button"
                class="btn btn-sm max-lg:btn-square lg:btn-xs lg:flex-1"
                :aria-label="t('schedule.copyAll')"
                :title="t('schedule.copyAll')"
                :disabled="!editable || !program.length"
                @click="emit('add', program)"
            >
                <i class="bi-collection lg:hidden" aria-hidden="true" />
                <span class="max-lg:hidden">{{ t('schedule.copyAll') }}</span>
            </button>
        </div>
        <div class="min-h-0 flex-1 overflow-y-auto p-2" :aria-busy="loading">
            <p v-if="error" class="text-sm text-error" role="alert">{{ error }}</p>
            <p v-else-if="!loading && !rows.length" class="text-sm text-base-content/70">
                {{ t('schedule.noProgram') }}
            </p>
            <ol v-else>
                <li
                    v-for="({ name, begin }, index) in rows"
                    :key="index"
                    class="flex items-center gap-2 border-b border-(--media-line) p-1.5 text-sm last:border-b-0"
                    :class="{
                        'cursor-grab select-none active:cursor-grabbing': editable,
                        'bg-(--media-selection)': selection.keys.has(String(index)),
                    }"
                    :draggable="editable"
                    :tabindex="editable ? 0 : undefined"
                    @click="select(index, $event)"
                    @keydown.space.prevent="select(index, $event)"
                    @dragstart="drag($event, index)"
                >
                    <i v-if="editable" class="bi-grip-vertical text-base-content/50" aria-hidden="true" />
                    <time class="tabular-nums text-base-content/70">{{ secToHMS(begin % 86400) }}</time>
                    <span class="truncate" :title="name">{{ name }}</span>
                </li>
            </ol>
        </div>
    </section>
</template>
