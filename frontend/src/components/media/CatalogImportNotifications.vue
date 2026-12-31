<script setup lang="ts">
import { onScopeDispose, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import type { FileEvent } from '@/composables/useCatalogImport'

const props = defineProps<{
    active: boolean
    progress?: { current: number; total: number }
    error: string
    canResume: boolean
    canCancel: boolean
    cancelling: boolean
}>()
const emit = defineEmits<{ resume: []; cancel: []; dismissError: [] }>()
const { t } = useI18n()
const alerts = ref<{ id: number; event: FileEvent }[]>([])
const timers = new Map<number, ReturnType<typeof setTimeout>>()
let nextId = 0
const showCompleted = ref(false)
let progressTimer: ReturnType<typeof setTimeout> | undefined

watch(
    () => props.active,
    (active, wasActive) => {
        clearTimeout(progressTimer)
        showCompleted.value =
            !active &&
            wasActive &&
            !alerts.value.some(({ event }) => event.status === 'cancelled') &&
            props.progress != null &&
            props.progress.current === props.progress.total
        if (showCompleted.value)
            progressTimer = setTimeout(() => {
                showCompleted.value = false
            }, 2000)
    },
)

const variants = {
    imported: { color: 'alert-success', icon: 'bi-check-circle' },
    restored: { color: 'alert-success', icon: 'bi-arrow-counterclockwise' },
    updated: { color: 'alert-info', icon: 'bi-arrow-repeat' },
    exists: { color: 'alert-warning', icon: 'bi-info-circle' },
    moved: { color: 'alert-info', icon: 'bi-arrow-right' },
    missing: { color: 'alert-warning', icon: 'bi-file-earmark-x' },
    skipped: { color: 'alert-warning', icon: 'bi-skip-forward' },
    removed: { color: 'alert-info', icon: 'bi-trash' },
    cancelled: { color: 'alert-warning', icon: 'bi-stop-circle' },
    failed: { color: 'alert-error', icon: 'bi-exclamation-triangle' },
}

function variant(event: FileEvent) {
    if (
        event.detail &&
        (event.status === 'imported' ||
            event.status === 'updated' ||
            event.status === 'restored' ||
            event.status === 'exists')
    ) {
        return variants.failed
    }

    return variants[event.status]
}

function remove(id: number) {
    clearTimeout(timers.get(id))
    timers.delete(id)
    alerts.value = alerts.value.filter((alert) => alert.id !== id)
}

function show(event: FileEvent) {
    const oldest = alerts.value[0]
    if (alerts.value.length >= 5 && oldest) remove(oldest.id)

    const id = nextId++
    alerts.value.push({ id, event })
    timers.set(
        id,
        setTimeout(() => remove(id), event.status === 'failed' || event.detail ? 7000 : 2000),
    )
}

function clear() {
    clearTimeout(progressTimer)
    showCompleted.value = false
    for (const timer of timers.values()) clearTimeout(timer)
    timers.clear()
    alerts.value = []
}

onScopeDispose(clear)
defineExpose({ show, clear })
</script>

<template>
    <Teleport to="#catalog-import-notifications">
        <aside
            v-if="active || showCompleted || error || alerts.length"
            class="flex min-h-0 w-full flex-col gap-2"
            :aria-label="t('media.catalogImport')"
        >
            <div
                v-if="active || showCompleted"
                class="alert bg-base-100 flex shrink-0 flex-wrap gap-2 shadow"
                role="status"
            >
                <i class="bi-info-circle" aria-hidden="true" />
                <span>{{
                    t(
                        showCompleted
                            ? 'media.catalogFinished'
                            : progress
                              ? 'media.catalogImport'
                              : 'media.catalogPreparing',
                    )
                }}</span>
                <span v-if="progress" class="ms-auto tabular-nums">{{ progress.current }}/{{ progress.total }}</span>
                <button
                    v-if="canCancel"
                    type="button"
                    class="btn btn-ghost btn-sm pointer-events-auto"
                    :disabled="cancelling"
                    @click="emit('cancel')"
                >
                    {{ t('mediaLibrary.cancelImport') }}
                </button>
                <progress
                    class="progress progress-warning w-full"
                    :value="progress ? (progress.total ? progress.current : 1) : undefined"
                    :max="progress?.total || 1"
                    :aria-label="t('media.catalogImport')"
                />
            </div>
            <div
                v-if="error"
                class="alert alert-error pointer-events-auto flex flex-wrap gap-2 p-2 text-sm"
                role="alert"
            >
                <i class="bi-exclamation-triangle" aria-hidden="true" />
                <span class="min-w-0 flex-1 break-words">{{ error }}</span>
                <button
                    v-if="canResume && canCancel"
                    type="button"
                    class="btn btn-ghost btn-sm"
                    :disabled="cancelling"
                    @click="emit('cancel')"
                >
                    {{ t('mediaLibrary.cancelImport') }}
                </button>
                <button v-if="canResume" class="btn btn-ghost btn-sm" type="button" @click="emit('resume')">
                    {{ t('media.catalogReconnect') }}
                </button>
                <button
                    class="btn btn-ghost btn-xs"
                    type="button"
                    :aria-label="t('media.catalogClose')"
                    @click="emit('dismissError')"
                >
                    <i class="bi-x-lg" aria-hidden="true" />
                </button>
            </div>
            <div v-if="alerts.length" class="pointer-events-auto flex min-h-0 flex-col gap-2 overflow-y-auto">
                <div
                    v-for="{ id, event } in alerts"
                    :key="id"
                    class="alert flex w-full min-w-0 shrink-0 items-start gap-2 p-2 text-sm shadow"
                    :class="variant(event).color"
                >
                    <i :class="variant(event).icon" aria-hidden="true" />
                    <div class="min-w-0 flex-1">
                        <span v-if="event.total != null" class="tabular-nums"
                            >({{ event.current }}/{{ event.total }})
                        </span>
                        <strong>{{ t(`media.catalogStatus.${event.status}`) }}</strong>
                        <span v-if="event.path" class="block break-all">{{ event.path }}</span>
                        <span v-if="event.detail" class="block whitespace-pre-line break-words">{{
                            event.detail
                        }}</span>
                    </div>
                    <button
                        class="btn btn-ghost btn-xs"
                        type="button"
                        :aria-label="t('media.catalogClose')"
                        @click="remove(id)"
                    >
                        <i class="bi-x-lg" aria-hidden="true" />
                    </button>
                </div>
            </div>
        </aside>
    </Teleport>
</template>
