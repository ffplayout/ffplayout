<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import { authFetch } from '@/composables/authFetch'
import { stringFormatter } from '@/composables/helper'
import {
    type MediaCategory,
    type MediaSeries,
    useMediaDraftGuard,
    useMediaCatalog,
} from '@/composables/useMediaCatalog'

type Selector =
    { kind: 'series' | 'category'; id: number } | { kind: 'folder'; path: string } | { kind: 'search'; query: string }

interface Slot {
    weekday: number
    title: string
    minutes: number
    fixed_start: string | null
    selector: Selector
    shuffle: boolean
}

interface WeeklyTemplate {
    id: number
    name: string
    revision: string
    slots: Slot[]
}

interface Proposal {
    program: PlaylistItem[]
    blocks: { id: string; title: string }[]
    notices: { slot: string; code: string }[]
}

const props = defineProps<{
    date: string
    program: PlaylistItem[]
    editable: boolean
    canCreate: boolean
    canUpdate: boolean
    canDelete: boolean
}>()
const emit = defineEmits<{ add: [program: PlaylistItem[]] }>()
const { t, locale } = useI18n()
const { secToHMS } = stringFormatter()
const { channel, data: series } = useMediaCatalog<MediaSeries[]>(ref('catalog-series'))
const { data: categories } = useMediaCatalog<MediaCategory[]>(ref('catalog-categories'))
const templates = ref<WeeklyTemplate[]>([])
const draft = ref<WeeklyTemplate>(emptyTemplate())
const proposal = ref<Proposal>()
const error = ref('')
const saved = ref(false)
const repeatDays = ref(7)
const busy = ref(false)
const weekdays = computed(() => {
    const format = new Intl.DateTimeFormat(locale.value, { weekday: 'short', timeZone: 'UTC' })
    return Array.from({ length: 7 }, (_, index) => format.format(Date.UTC(2026, 0, index + 5)))
})
const canSave = computed(() => (draft.value.id ? props.canUpdate : props.canCreate))
const valid = computed(
    () =>
        draft.value.name.trim() &&
        draft.value.slots.every(
            (slot) =>
                slot.title.trim() &&
                Number.isInteger(slot.minutes) &&
                slot.minutes > 0 &&
                slot.minutes <= 1440 &&
                (slot.selector.kind === 'series' || slot.selector.kind === 'category'
                    ? slot.selector.id > 0
                    : slot.selector.kind === 'folder'
                      ? slot.selector.path.trim()
                      : 'query' in slot.selector && slot.selector.query.trim()),
        ),
)
const snapshot = ref(JSON.stringify(draft.value))
const dirty = computed(() => JSON.stringify(draft.value) !== snapshot.value)
useMediaDraftGuard(dirty)
let previewRequest: AbortController | undefined

function emptyTemplate(): WeeklyTemplate {
    return { id: 0, name: '', revision: '', slots: [] }
}

function choose(id: number) {
    draft.value = JSON.parse(JSON.stringify(templates.value.find((item) => item.id === id) ?? emptyTemplate()))
    snapshot.value = JSON.stringify(draft.value)
    saved.value = false
    error.value = ''
}

function chooseTemplate(event: Event) {
    const select = event.target as HTMLSelectElement
    if (dirty.value && !window.confirm(t('mediaLibrary.discardChanges'))) {
        select.value = String(draft.value.id)
        return
    }
    choose(Number(select.value))
}

function addSlot() {
    const weekday = new Date(`${props.date}T12:00:00Z`).getUTCDay() || 7
    draft.value.slots.push({
        weekday,
        title: '',
        minutes: 30,
        fixed_start: null,
        selector: { kind: 'series', id: 0 },
        shuffle: false,
    })
}

function missingSource(slot: Slot) {
    const selector = slot.selector
    if (selector.kind === 'series' && selector.id && series.value) {
        return !series.value.some((entry) => entry.id === selector.id)
    }
    if (selector.kind === 'category' && selector.id && categories.value) {
        return !categories.value.some((entry) => entry.id === selector.id)
    }
    return false
}

function changeKind(slot: Slot, value: string) {
    if (value === 'series' || value === 'category') slot.selector = { kind: value, id: 0 }
    else if (value === 'folder') slot.selector = { kind: value, path: '.' }
    else slot.selector = { kind: 'search', query: '' }
}

watch(
    channel,
    async (id, _, onCleanup) => {
        templates.value = []
        busy.value = false
        choose(0)
        if (!id) return
        const controller = new AbortController()
        onCleanup(() => controller.abort())
        try {
            const data = await authFetch<WeeklyTemplate[]>(`/api/schedule/${id}/templates`, {
                signal: controller.signal,
            })
            if (!controller.signal.aborted) templates.value = data
        } catch (reason) {
            if (!controller.signal.aborted) error.value = String(reason)
        }
    },
    { immediate: true },
)

watch(
    draft,
    () => {
        saved.value = false
    },
    { deep: true, flush: 'sync' },
)
watch(
    [draft, repeatDays, () => props.date, () => props.program, channel],
    () => {
        previewRequest?.abort()
        proposal.value = undefined
    },
    { deep: true },
)
onBeforeUnmount(() => previewRequest?.abort())

async function saveTemplate() {
    const id = channel.value
    if (!id || !valid.value || !canSave.value || busy.value) return
    busy.value = true
    error.value = ''
    try {
        const value = await authFetch<WeeklyTemplate>(`/api/schedule/${id}/templates`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(draft.value),
        })
        if (channel.value !== id) return
        templates.value = [...templates.value.filter((template) => template.id !== value.id), value]
        choose(value.id)
        saved.value = true
    } catch (reason) {
        if (channel.value === id) error.value = String(reason)
    } finally {
        if (channel.value === id) busy.value = false
    }
}

async function deleteTemplate() {
    const id = channel.value
    const { id: template, revision } = draft.value
    if (!id || !template || !props.canDelete || busy.value || !window.confirm(t('schedule.weekly.deleteConfirm')))
        return
    busy.value = true
    error.value = ''
    try {
        await authFetch(`/api/schedule/${id}/templates/${template}?${new URLSearchParams({ revision })}`, {
            method: 'DELETE',
        })
        if (channel.value !== id) return
        templates.value = templates.value.filter((entry) => entry.id !== template)
        choose(0)
    } catch (reason) {
        if (channel.value === id) error.value = String(reason)
    } finally {
        if (channel.value === id) busy.value = false
    }
}

async function previewTemplate() {
    const id = channel.value
    if (
        !id ||
        !valid.value ||
        !props.editable ||
        busy.value ||
        !Number.isInteger(repeatDays.value) ||
        repeatDays.value < 0 ||
        repeatDays.value > 65535
    )
        return
    previewRequest?.abort()
    const request = new AbortController()
    previewRequest = request
    error.value = ''
    proposal.value = undefined
    try {
        const value = await authFetch<Proposal>(`/api/schedule/${id}/preview`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                ...draft.value,
                date: props.date,
                repeat_days: repeatDays.value,
                program: props.program,
            }),
            signal: request.signal,
        })
        if (!request.signal.aborted) proposal.value = value
    } catch (reason) {
        if (!request.signal.aborted) error.value = String(reason)
    }
}

function appendProposal() {
    if (!proposal.value?.program.length || !props.editable) return
    const titles = new Map(proposal.value.blocks.map(({ id, title }) => [id, title]))
    emit(
        'add',
        proposal.value.program.map((item) => ({
            ...item,
            ...(item.block_id && { block_title: titles.get(item.block_id) }),
        })),
    )
    proposal.value = undefined
}
</script>

<template>
    <section class="media-panel space-y-3 p-3">
        <fieldset :disabled="busy" class="flex flex-wrap items-end gap-2">
            <label class="fieldset">
                <span class="label">{{ t('schedule.weekly.title') }}</span>
                <select class="select select-sm" :value="draft.id" @change="chooseTemplate">
                    <option :value="0">{{ t('schedule.weekly.new') }}</option>
                    <option v-for="item in templates" :key="item.id" :value="item.id">{{ item.name }}</option>
                </select>
            </label>
            <label class="fieldset">
                <span class="label">{{ t('mediaLibrary.name') }}</span>
                <input v-model="draft.name" class="input input-sm" maxlength="150" />
            </label>
            <button type="button" class="btn btn-sm" @click="addSlot">{{ t('schedule.weekly.addSlot') }}</button>
            <button type="button" class="btn btn-sm" :disabled="!valid || !canSave" @click="saveTemplate">
                {{ t('config.save') }}
            </button>
            <button
                v-if="draft.id && canDelete"
                type="button"
                class="btn btn-sm btn-error btn-ghost"
                @click="deleteTemplate"
            >
                {{ t('media.delete') }}
            </button>
        </fieldset>
        <ol v-if="draft.slots.length" class="max-h-64 space-y-2 overflow-auto">
            <li v-for="(slot, index) in draft.slots" :key="index" class="rounded-lg border border-(--media-line) p-2">
                <fieldset :disabled="busy" class="flex flex-wrap items-end gap-2">
                    <label class="fieldset">
                        <span class="label">{{ t('schedule.weekly.day') }}</span>
                        <select v-model.number="slot.weekday" class="select select-sm w-auto">
                            <option v-for="(label, day) in weekdays" :key="day" :value="day + 1">{{ label }}</option>
                        </select>
                    </label>
                    <label class="fieldset">
                        <span class="label">{{ t('schedule.weekly.slot') }}</span>
                        <input v-model="slot.title" class="input input-sm w-34" />
                    </label>
                    <label class="fieldset">
                        <span class="label">{{ t('schedule.weekly.fixedStart') }}</span>
                        <input
                            type="time"
                            class="input input-sm w-auto"
                            :value="slot.fixed_start ?? ''"
                            @input="slot.fixed_start = ($event.target as HTMLInputElement).value || null"
                        />
                    </label>
                    <label class="fieldset">
                        <span class="label">{{ t('schedule.weekly.minutes') }}</span>
                        <input
                            v-model.number="slot.minutes"
                            type="number"
                            min="1"
                            max="1440"
                            step="1"
                            class="input input-sm w-22"
                        />
                    </label>
                    <label class="fieldset">
                        <span class="label">{{ t('schedule.weekly.source') }}</span>
                        <select
                            :value="slot.selector.kind"
                            class="select select-sm w-auto"
                            @change="changeKind(slot, ($event.target as HTMLSelectElement).value)"
                        >
                            <option value="series">{{ t('mediaLibrary.series') }}</option>
                            <option value="category">{{ t('mediaLibrary.category') }}</option>
                            <option value="folder">{{ t('media.foldername') }}</option>
                            <option value="search">{{ t('schedule.search') }}</option>
                        </select>
                    </label>
                    <label class="fieldset">
                        <span class="label"></span>
                        <select
                            v-if="slot.selector.kind === 'series' || slot.selector.kind === 'category'"
                            v-model.number="slot.selector.id"
                            :aria-label="t('schedule.weekly.source')"
                            class="select select-sm w-34"
                        >
                            <option :value="0">—</option>
                            <option v-if="missingSource(slot)" :value="slot.selector.id">
                                {{ t('schedule.weekly.missingSource') }}
                            </option>
                            <option
                                v-for="item in slot.selector.kind === 'series' ? series : categories"
                                :key="item.id"
                                :value="item.id"
                            >
                                {{ item.name }}
                            </option>
                        </select>

                        <input
                            v-else-if="slot.selector.kind === 'folder'"
                            v-model="slot.selector.path"
                            class="input input-sm w-34"
                            :aria-label="t('media.foldername')"
                        />
                        <input
                            v-else-if="'query' in slot.selector"
                            v-model="slot.selector.query"
                            class="input input-sm w-34"
                            :aria-label="t('schedule.search')"
                        />
                    </label>
                    <label v-if="slot.selector.kind !== 'series'" class="label h-8 gap-1">
                        <input v-model="slot.shuffle" type="checkbox" class="checkbox checkbox-sm" />
                        {{ t('player.shuffle') }}
                    </label>
                    <button
                        type="button"
                        class="btn btn-sm btn-square btn-ghost"
                        :aria-label="t('mediaLibrary.moveUp')"
                        :disabled="!index"
                        @click="draft.slots.splice(index - 1, 0, draft.slots.splice(index, 1)[0]!)"
                    >
                        <i class="bi-chevron-up" />
                    </button>
                    <button
                        type="button"
                        class="btn btn-sm btn-square btn-ghost text-error"
                        :aria-label="t('media.delete')"
                        @click="draft.slots.splice(index, 1)"
                    >
                        <i class="bi-trash" />
                    </button>
                </fieldset>
            </li>
        </ol>
        <div class="flex flex-wrap items-center gap-2">
            <label class="flex items-center gap-2 text-sm">
                {{ t('schedule.weekly.repeatDays') }}
                <input
                    v-model.number="repeatDays"
                    class="input input-sm w-20"
                    type="number"
                    min="0"
                    max="65535"
                    step="1"
                />
            </label>
            <button type="button" class="btn btn-sm" :disabled="!valid || !editable || busy" @click="previewTemplate">
                {{ t('schedule.weekly.preview') }}
            </button>
            <button
                v-if="proposal?.program.length"
                type="button"
                class="btn btn-sm btn-primary"
                @click="appendProposal"
            >
                {{ t('schedule.addSelection') }}
            </button>
            <span v-if="saved" role="status" class="text-sm">{{ t('mediaLibrary.saved') }}</span>
        </div>
        <p v-if="error" class="text-sm text-error" role="alert">{{ error }}</p>
        <ul v-if="proposal?.notices.length" class="space-y-1 text-sm text-warning">
            <li v-for="(notice, index) in proposal.notices" :key="index">
                {{ notice.slot }} · {{ t('schedule.weekly.notice.' + notice.code) }}
            </li>
        </ul>
        <ol v-if="proposal?.program.length" class="max-h-36 overflow-auto text-sm">
            <li
                v-for="item in proposal.program"
                :key="item.item_id"
                class="flex justify-between gap-2 border-b border-(--media-line) p-1"
            >
                <span>{{ item.title || t('schedule.weekly.filler') }}</span>
                <span class="tabular-nums">{{ secToHMS(item.out - item.in) }}</span>
            </li>
        </ol>
        <p v-else-if="proposal && !proposal.notices.length" class="text-sm" role="status">
            {{ t('schedule.weekly.noSlots') }}
        </p>
    </section>
</template>
