<script setup lang="ts">
import { onBeforeUnmount, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import { authFetch } from '@/composables/authFetch'
import { stringFormatter } from '@/composables/helper'
import { nextEpisodes, remainingScheduleMs, type SeriesPosition } from '@/composables/scheduleCatalog'
import { useMediaCatalog, type CatalogFile, type CatalogPage, type MediaSeries } from '@/composables/useMediaCatalog'

const props = defineProps<{
    date: string
    editable: boolean
    program: PlaylistItem[]
    storage: string
    length: number
}>()
const emit = defineEmits<{ add: [files: CatalogFile[]] }>()
const { t } = useI18n()
const { secToHMS } = stringFormatter()
const { channel, data: series } = useMediaCatalog<MediaSeries[]>(ref('catalog-series'))
const seriesId = ref('')
const repeatDays = ref(7)
const busy = ref(false)
const error = ref('')
const proposal = ref<CatalogFile[]>()
let request: AbortController | undefined

function clearPreview() {
    request?.abort()
    proposal.value = undefined
    busy.value = false
    error.value = ''
}

watch(
    [
        channel,
        () => props.date,
        seriesId,
        repeatDays,
        () => props.program,
        () => props.length,
        () => props.storage,
        () => props.editable,
    ],
    clearPreview,
    { deep: true },
)
watch(channel, () => {
    seriesId.value = ''
})
onBeforeUnmount(clearPreview)

async function preview() {
    const id = channel.value
    if (
        !id ||
        !seriesId.value ||
        !props.editable ||
        !Number.isInteger(repeatDays.value) ||
        repeatDays.value < 0 ||
        repeatDays.value > 65535
    )
        return
    clearPreview()
    const controller = new AbortController()
    request = controller
    busy.value = true
    const params = new URLSearchParams({
        series_id: seriesId.value,
        episode_order: 'true',
    })
    try {
        const query = new URLSearchParams({ date: props.date, days: String(repeatDays.value), with_episodes: 'true' })
        const recent =
            repeatDays.value === 0
                ? undefined
                : await authFetch<{ ids: number[]; latest: Record<string, SeriesPosition> }>(
                      `/api/schedule/${id}/recent-media?${query}`,
                      { signal: controller.signal },
                  )
        let offset: number | null = 0
        const files: CatalogFile[] = []
        while (offset != null && !controller.signal.aborted) {
            params.set('offset', String(offset))
            const page: CatalogPage<CatalogFile> = await authFetch(`/api/file/${id}/catalog?${params}`, {
                signal: controller.signal,
            })
            files.push(...page.items)
            offset = page.next_offset
        }
        if (!controller.signal.aborted) {
            proposal.value = nextEpisodes(
                files,
                props.program,
                props.storage,
                remainingScheduleMs(props.program, props.length),
                new Set(recent?.ids),
                recent?.latest[seriesId.value],
            )
        }
    } catch (reason) {
        if (!controller.signal.aborted) error.value = String(reason)
    } finally {
        if (request === controller) busy.value = false
    }
}

function appendProposal() {
    if (!proposal.value?.length) return
    emit('add', proposal.value)
    clearPreview()
}
</script>

<template>
    <section class="media-panel p-2">
        <form class="flex flex-wrap items-center gap-2" @submit.prevent="preview">
            <label class="flex flex-wrap items-center gap-2 font-semibold">
                {{ t('schedule.continue') }}
                <select v-model="seriesId" class="select select-sm" :disabled="!editable">
                    <option value="">{{ t('mediaLibrary.series') }}</option>
                    <option v-for="item in series" :key="item.id" :value="String(item.id)">{{ item.name }}</option>
                </select>
            </label>
            <label class="flex items-center gap-2 text-sm">
                {{ t('schedule.weekly.repeatDays') }}
                <input
                    v-model.number="repeatDays"
                    class="input input-sm w-20"
                    type="number"
                    min="0"
                    max="65535"
                    step="1"
                    required
                />
            </label>
            <button type="submit" class="btn btn-sm" :disabled="busy || !editable || !seriesId">
                {{ t('schedule.previewContinuation') }}
            </button>
            <button
                v-if="proposal?.length"
                type="button"
                class="btn btn-sm btn-primary"
                :disabled="!editable"
                @click="appendProposal"
            >
                {{ t('schedule.addSelection') }}
            </button>
        </form>
        <p v-if="error" class="mt-2 text-sm text-error" role="alert">{{ error }}</p>
        <p v-else-if="proposal && !proposal.length" class="mt-2 text-sm" role="status">
            {{ t('schedule.noContinuation') }}
        </p>
        <ol v-else-if="proposal?.length" class="mt-2 max-h-36 overflow-y-auto px-2 text-sm">
            <li
                v-for="file in proposal"
                :key="file.id"
                class="flex justify-between gap-3 border-b border-(--media-line) p-1"
            >
                <span>{{ file.name }}</span><span class="tabular-nums">{{
                    secToHMS((file.duration_ms ?? 0) / 1000)
                }}</span>
            </li>
        </ol>
    </section>
</template>
