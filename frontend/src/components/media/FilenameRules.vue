<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { RouterLink, useRouter } from 'vue-router'

import ImportExclusions from '@/components/media/ImportExclusions.vue'
import { authFetch } from '@/composables/authFetch'
import {
    useMediaDraftGuard,
    useMediaCatalog,
    type AttributeField,
    type AttributeType,
} from '@/composables/useMediaCatalog'

type Capture =
    { file_field: string } | { attribute: string; separator?: string } | { entry_type: string; separator?: string }
type Rule = { pattern: string; captures: Record<string, Capture> }
type Mapping = { group: string; target: string; separator: string }
type Draft = { pattern: string; mappings: Mapping[] }

const { t } = useI18n()
const { channel, data, loading, error } = useMediaCatalog<Rule[]>(ref('catalog-filename-rules'))
const { data: definitions, error: definitionsError } = useMediaCatalog<{
    fields: AttributeField[]
    types: AttributeType[]
}>(ref('catalog-attributes'))
const rules = ref<Draft[]>([])
const saving = ref(false)
const router = useRouter()
const { data: excluded, error: exclusionError } = useMediaCatalog<{ reserved: string[]; folders: string[] }>(
    ref('catalog-excluded-folders'),
)
const folders = ref('')
const savedRules = ref('')
const rulesChanged = computed(() => JSON.stringify(rules.value) !== savedRules.value)
const foldersChanged = computed(() => !!excluded.value && folders.value !== excluded.value.folders.join('\n'))
const dirty = computed(() => !!data.value && (rulesChanged.value || foldersChanged.value))
const saveError = ref('')

useMediaDraftGuard(dirty)

watch(excluded, (value) => {
    folders.value = value?.folders.join('\n') ?? ''
})

watch(data, (value) => {
    saveError.value = ''
    rules.value = (value ?? []).map(({ pattern, captures }) => ({
        pattern,
        mappings: Object.entries(captures).map(([group, capture]) => ({
            group,
            target:
                'file_field' in capture
                    ? `file:${capture.file_field}`
                    : 'attribute' in capture
                      ? `attribute:${capture.attribute}`
                      : `entry:${capture.entry_type}`,
            separator: 'separator' in capture ? (capture.separator ?? '') : '',
        })),
    }))
    savedRules.value = JSON.stringify(rules.value)
})

function move(index: number, offset: number) {
    const next = index + offset
    const [rule] = rules.value.splice(index, 1)
    if (rule) rules.value.splice(next, 0, rule)
}

function rulePayload({ pattern, mappings }: Draft): Rule {
    const captures = new Map<string, Capture>()
    for (const { group, target, separator } of mappings) {
        const name = group.trim()
        if (captures.has(name)) throw new Error(t('mediaLibrary.duplicateGroup', { name }))
        const key = target.slice(target.indexOf(':') + 1)
        captures.set(
            name,
            target.startsWith('file:')
                ? { file_field: key }
                : target.startsWith('attribute:')
                  ? { attribute: key, separator: separator || undefined }
                  : { entry_type: key, separator: separator || undefined },
        )
    }
    return { pattern, captures: Object.fromEntries(captures) }
}

async function save() {
    const id = channel.value
    if (!id || saving.value) return
    saving.value = true
    saveError.value = ''

    const current = () => channel.value === id && router.currentRoute.value.name === 'media-filename-rules'
    const put = (resource: string, payload: unknown) =>
        authFetch(`/api/file/${id}/${resource}`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload),
        })

    let rulesSaved = false
    try {
        if (rulesChanged.value) {
            await put('catalog-filename-rules', rules.value.map(rulePayload))
            if (!current()) return
            savedRules.value = JSON.stringify(rules.value)
            rulesSaved = true
        }
        if (foldersChanged.value && excluded.value) {
            const paths = folders.value
                .split('\n')
                .map((line) => line.trim())
                .filter(Boolean)
            await put('catalog-excluded-folders', paths)
            if (!current()) return
            excluded.value = { ...excluded.value, folders: paths }
            folders.value = paths.join('\n')
        }
        await router.push({ name: 'media', query: { channel: id } })
    } catch (reason) {
        if (current()) {
            saveError.value = rulesSaved
                ? t('mediaLibrary.exclusionSaveFailed', { error: String(reason) })
                : String(reason)
        }
    } finally {
        saving.value = false
    }
}
</script>

<template>
    <div class="mx-auto max-w-4xl">
        <RouterLink class="media-back mb-4" :to="{ name: 'media', query: { channel } }">
            <i class="bi-chevron-left" /> {{ t('mediaLibrary.browser') }}
        </RouterLink>
        <h1 class="media-title mb-5">{{ t('mediaLibrary.importSettings') }}</h1>
        <p v-if="error || definitionsError || exclusionError" class="alert alert-error">
            {{ error || definitionsError || exclusionError }}
        </p>
        <span
            v-else-if="loading || !definitions || !excluded"
            class="loading loading-spinner"
            role="status"
            :aria-label="t('mediaLibrary.loading')"
        />
        <form v-else-if="data" @submit.prevent="save">
            <fieldset :disabled="saving" class="space-y-5 min-w-0">
                <ImportExclusions v-model="folders" :reserved="excluded.reserved" />
                <section class="media-panel space-y-3 p-4 sm:p-5">
                    <h2 class="flex items-center gap-2 text-lg font-semibold">
                        <i class="bi-regex text-(--media-blue)" aria-hidden="true" /> {{ t('mediaLibrary.extraction') }}
                    </h2>
                    <p class="text-sm text-base-content/80">{{ t('mediaLibrary.ruleHelp') }}</p>
                    <fieldset
                        v-for="(rule, index) in rules"
                        :key="index"
                        class="fieldset min-w-0 gap-3 border border-base-content/15 rounded-xl bg-base-100 p-3"
                    >
                        <legend class="fieldset-legend px-1 text-sm">
                            {{ t('mediaLibrary.rule', { index: index + 1 }) }}
                        </legend>
                        <div class="flex flex-wrap gap-2">
                            <label class="flex-1 min-w-0 basis-64">
                                <span class="label">{{ t('mediaLibrary.pattern') }}</span>
                                <input
                                    v-model="rule.pattern"
                                    class="input input-sm font-mono w-full"
                                    required
                                    maxlength="8192"
                                    placeholder="^(?P&lt;field&gt;.+)$"
                                />
                            </label>
                            <div class="join self-end">
                                <button
                                    type="button"
                                    class="btn btn-sm join-item"
                                    :disabled="index === 0"
                                    :aria-label="t('mediaLibrary.moveUp')"
                                    :title="t('mediaLibrary.moveUp')"
                                    @click="move(index, -1)"
                                >
                                    <i class="bi-arrow-up" />
                                </button>
                                <button
                                    type="button"
                                    class="btn btn-sm join-item"
                                    :disabled="index + 1 === rules.length"
                                    :aria-label="t('mediaLibrary.moveDown')"
                                    :title="t('mediaLibrary.moveDown')"
                                    @click="move(index, 1)"
                                >
                                    <i class="bi-arrow-down" />
                                </button>
                                <button
                                    type="button"
                                    class="btn btn-sm join-item"
                                    :aria-label="t('media.delete')"
                                    :title="t('media.delete')"
                                    @click="rules.splice(index, 1)"
                                >
                                    <i class="bi-trash" />
                                </button>
                            </div>
                        </div>
                        <div
                            v-for="(mapping, row) in rule.mappings"
                            :key="row"
                            class="grid gap-2 md:grid-cols-[1fr_1.5fr_1fr_auto] items-end"
                        >
                            <label>
                                <span class="label">{{ t('mediaLibrary.capture') }}</span>
                                <input v-model="mapping.group" required class="input input-sm w-full" />
                            </label>
                            <label>
                                <span class="label">{{ t('mediaLibrary.target') }}</span>
                                <select v-model="mapping.target" required class="select select-sm w-full">
                                    <option value="file:name">{{ t('mediaLibrary.name') }}</option>
                                    <option value="file:description">{{ t('mediaLibrary.description') }}</option>
                                    <option value="file:series">{{ t('mediaLibrary.series') }}</option>
                                    <option value="file:season">{{ t('mediaLibrary.season') }}</option>
                                    <option value="file:episode">{{ t('mediaLibrary.episode') }}</option>
                                    <optgroup :label="t('mediaLibrary.fields')">
                                        <option
                                            v-for="field in definitions.fields"
                                            :key="field.key"
                                            :value="`attribute:${field.key}`"
                                        >
                                            {{ field.name }}
                                        </option>
                                    </optgroup>
                                    <optgroup :label="t('mediaLibrary.types')">
                                        <option
                                            v-for="type in definitions.types"
                                            :key="type.key"
                                            :value="`entry:${type.key}`"
                                        >
                                            {{ type.name }}
                                        </option>
                                    </optgroup>
                                </select>
                            </label>
                            <label>
                                <span class="label">{{ t('mediaLibrary.separator') }}</span>
                                <input
                                    v-model="mapping.separator"
                                    :disabled="mapping.target.startsWith('file:')"
                                    class="input input-sm w-full"
                                    placeholder=","
                                />
                            </label>
                            <button
                                type="button"
                                class="btn btn-sm btn-ghost justify-self-end"
                                :aria-label="t('media.delete')"
                                :title="t('media.delete')"
                                @click="rule.mappings.splice(row, 1)"
                            >
                                <i class="bi-trash" />
                            </button>
                        </div>
                        <button
                            type="button"
                            class="btn btn-sm btn-ghost justify-self-start"
                            @click="rule.mappings.push({ group: '', target: 'file:name', separator: '' })"
                        >
                            <i class="bi-plus" /> {{ t('mediaLibrary.addMapping') }}
                        </button>
                    </fieldset>
                    <div class="flex flex-wrap gap-2 items-center">
                        <button
                            type="button"
                            class="btn btn-sm"
                            :disabled="saving || rules.length >= 100"
                            @click="rules.push({ pattern: '', mappings: [] })"
                        >
                            <i class="bi-plus" /> {{ t('mediaLibrary.addRule') }}
                        </button>
                    </div>
                </section>
                <div
                    class="sticky bottom-0 flex flex-wrap items-center justify-end gap-3 border-t border-(--media-line) bg-base-100/95 py-3 backdrop-blur-md"
                >
                    <p v-if="saveError" class="alert alert-error w-full" role="alert">{{ saveError }}</p>
                    <RouterLink class="btn btn-sm btn-ghost" :to="{ name: 'media', query: { channel } }">{{
                        t('cancel')
                    }}</RouterLink>
                    <button class="btn btn-sm btn-primary" type="submit">
                        <span v-if="saving" class="loading loading-spinner loading-xs" />
                        {{ t('config.save') }}
                    </button>
                </div>
            </fieldset>
        </form>
    </div>
</template>
