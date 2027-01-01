import { computed, shallowRef, ref, watch, type Ref } from 'vue'
import { onBeforeRouteLeave, onBeforeRouteUpdate, useRoute } from 'vue-router'
import { useI18n } from 'vue-i18n'

import { authFetch } from '@/composables/authFetch'
import { useConfig } from '@/stores/config'

export interface CatalogPage<T> {
    items: T[]
    next_offset: number | null
    previous_offset: number | null
}

export interface CatalogFile {
    id: number
    name: string
    filename: string
    folder: string
    duration_ms: number | null
    thumbnail: string | null
    validation_issues: string[] | null
    validation_status: 'unknown' | 'valid' | 'issues'
    missing_since: number | null
    series_id: number | null
    category_id: number | null
    season: number | null
    episode: number | null
}

export interface MediaCategory {
    id: number
    name: string
    ui_color: string
}

export interface MediaSource {
    id: number
    name: string
    path: string
    file_count: number
}

export interface MediaSeries {
    id: number
    name: string
    description: string
}

export interface AttributeType {
    id: number
    name: string
    key: string
}

export interface AttributeField extends AttributeType {
    input_type: string
}

export interface CatalogEntry {
    id: number
    definition: AttributeType
    values: Record<string, unknown>
}

export interface CatalogEntryRecord extends CatalogEntry {
    position: number
    usage_count: number
}

export interface CatalogFileDetail extends CatalogFile {
    sprite_vtt: string | null
    description: string
    width: number | null
    height: number | null
    size_bytes: number | null
    created_at: number | null
    file_hash: string
    metadata: Record<string, unknown>
    attributes: (AttributeField & { value: unknown })[]
    entries: CatalogEntry[]
}

export function useCatalogPage() {
    const route = useRoute()
    return computed(() => {
        const offset = Number(route.query.offset ?? 0)
        return Number.isSafeInteger(offset) && offset > 0 ? offset : 0
    })
}

export function useMediaChannel() {
    const route = useRoute()
    const config = useConfig()

    return computed(() => {
        const requested = Array.isArray(route.query.channel) ? route.query.channel[0] : route.query.channel
        const id = Number(requested)
        return Number.isSafeInteger(id) && id > 0 ? id : config.channels[config.i]?.id
    })
}

export function useMediaCatalog<T>(resource: Ref<string>, keepDataOnReload = false) {
    const channel = useMediaChannel()
    const data = shallowRef<T>()
    const loading = ref(false)
    const error = ref('')
    const revision = ref(0)

    watch(
        [channel, resource, revision],
        async ([id, path], [previousId, previousPath], onCleanup) => {
            if (!keepDataOnReload || id !== previousId || path !== previousPath) data.value = undefined
            error.value = ''
            loading.value = false
            if (id == null || !path) return

            const controller = new AbortController()
            const { signal } = controller
            onCleanup(() => controller.abort())
            loading.value = true
            try {
                const response = await authFetch<T>(`/api/file/${id}/${path}`, { signal })
                if (!signal.aborted) data.value = response
            } catch (reason) {
                if (!signal.aborted) error.value = String(reason)
            } finally {
                if (!signal.aborted) loading.value = false
            }
        },
        { immediate: true },
    )

    return { channel, data, loading, error, reload: () => revision.value++ }
}

export function catalogValue(value: unknown): string {
    if (value == null || value === '') return '—'
    if (Array.isArray(value)) return value.length ? value.map(catalogValue).join(', ') : '—'
    return typeof value === 'object' ? JSON.stringify(value) : String(value)
}

export function useMediaDraftGuard(dirty: Ref<boolean>) {
    const { t } = useI18n()
    const confirmLeave = () => !dirty.value || window.confirm(t('mediaLibrary.discardChanges'))
    onBeforeRouteLeave(confirmLeave)
    onBeforeRouteUpdate(confirmLeave)
}
