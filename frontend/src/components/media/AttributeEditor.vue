<script setup lang="ts">
import { ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRouter } from 'vue-router'

import { authFetch } from '@/composables/authFetch'
import AttributeFieldEditor from '@/components/media/AttributeFieldEditor.vue'

type DefinitionField = { key: string; name?: string; input_type?: string; options?: unknown }
type Definition = DefinitionField & { id: number; fields?: DefinitionField[] }
const props = defineProps<{ channel: number; definition?: Definition }>()
const { t } = useI18n()
const router = useRouter()
const emptyField = () => ({
    key: '',
    name: '',
    input_type: 'text',
    options: '',
    choices: '',
    existing: false,
    previousKey: undefined as string | undefined,
})
function fromField(field: DefinitionField) {
    return {
        ...emptyField(),
        key: field.key,
        name: field.name ?? field.key,
        input_type: field.input_type ?? 'text',
        options: JSON.stringify(field.options ?? {}, null, 2),
        existing: true,
        previousKey: field.key,
    }
}
const kind = ref<'fields' | 'types'>(props.definition?.fields ? 'types' : 'fields')
const field = ref(props.definition ? fromField(props.definition) : emptyField())
const name = ref(props.definition?.name ?? '')
const key = ref(props.definition?.key ?? '')
const fields = ref(props.definition?.fields?.map(fromField) ?? [emptyField()])
const removedFields = ref<string[]>([])
const saving = ref(false)
const error = ref('')

function payload(input: ReturnType<typeof emptyField>) {
    const { key, name, input_type } = input
    const options =
        !input.existing && ['select', 'multiselect', 'radio'].includes(input_type)
            ? {
                  choices: [
                      ...new Set(
                          input.choices
                              .split('\n')
                              .map((line) => line.trim())
                              .filter(Boolean),
                      ),
                  ].map((value) => ({ value, label: value })),
              }
            : JSON.parse(input.options.trim() || '{}')

    return { key: key.trim(), name: name.trim(), input_type, options, previous_key: input.previousKey }
}

async function save() {
    if (saving.value) return
    const origin = router.currentRoute.value
    const channel = props.channel
    const mode = kind.value
    saving.value = true
    error.value = ''

    try {
        const body =
            mode === 'fields'
                ? payload(field.value)
                : {
                      name: name.value.trim(),
                      key: key.value.trim(),
                      fields: fields.value.map(payload),
                      removed_fields: removedFields.value,
                  }
        const base = `/api/file/${channel}/catalog-attributes/${mode}`
        const editing = props.definition?.id
        const result = await authFetch<number>(editing == null ? base : `${base}/${editing}`, {
            method: editing == null ? 'POST' : 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(body),
        })
        if (router.currentRoute.value !== origin || props.channel !== channel) return
        await router.push({
            name: 'media-attribute',
            params: { kind: mode, attribute: editing ?? result },
            query: { channel },
        })
    } catch (reason) {
        error.value = String(reason)
    } finally {
        saving.value = false
    }
}

function removeField(index: number) {
    const key = fields.value[index]?.previousKey
    if (key) {
        if (!window.confirm(t('mediaLibrary.removeTypeFieldConfirm'))) return
        removedFields.value.push(key)
    }
    fields.value.splice(index, 1)
}

async function deleteDefinition() {
    const origin = router.currentRoute.value
    const id = props.definition?.id
    const channel = props.channel
    if (id == null || saving.value || !window.confirm(t('mediaLibrary.deleteDefinitionConfirm'))) return
    saving.value = true
    error.value = ''
    try {
        await authFetch(`/api/file/${channel}/catalog-attributes/${kind.value}/${id}`, { method: 'DELETE' })
        if (router.currentRoute.value !== origin || props.channel !== channel) return
        await router.push({ name: 'media-attributes', query: { channel } })
    } catch (reason) {
        error.value = String(reason)
    } finally {
        saving.value = false
    }
}
</script>

<template>
    <details :open="!!definition" class="group media-panel p-4 mb-6">
        <summary class="flex cursor-pointer items-center gap-2 font-medium text-(--media-blue)">
            <i :class="definition ? 'bi-pencil-square' : 'bi-plus-circle'" aria-hidden="true" />
            {{ t(definition ? 'mediaLibrary.editAttribute' : 'mediaLibrary.createAttribute') }}
            <i class="bi-chevron-down ms-auto text-xs group-open:rotate-180" aria-hidden="true" />
        </summary>
        <form class="mt-3 space-y-3" @submit.prevent="save">
            <fieldset :disabled="saving" class="space-y-3">
                <label v-if="!definition" class="fieldset">
                    <span class="label">{{ t('mediaLibrary.definitionKind') }}</span>
                    <select v-model="kind" class="select select-sm">
                        <option value="fields">{{ t('mediaLibrary.fields') }}</option>
                        <option value="types">{{ t('mediaLibrary.types') }}</option>
                    </select>
                </label>
                <AttributeFieldEditor v-if="kind === 'fields'" v-model="field" />
                <template v-else>
                    <div class="grid gap-2 sm:grid-cols-2">
                        <label class="fieldset">
                            <span class="label">{{ t('mediaLibrary.name') }}</span>
                            <input v-model="name" class="input input-sm w-full" required maxlength="128" />
                        </label>
                        <label class="fieldset">
                            <span class="label">{{ t('mediaLibrary.key') }}</span>
                            <input
                                v-model="key"
                                class="input input-sm w-full"
                                required
                                maxlength="64"
                                pattern="[A-Za-z0-9_\-]+"
                            />
                        </label>
                    </div>
                    <div v-for="(_, index) in fields" :key="index" class="border-t border-base-300 pt-2">
                        <AttributeFieldEditor v-model="fields[index]!" />
                        <button
                            v-if="fields.length > 1"
                            type="button"
                            class="btn btn-ghost btn-sm"
                            @click="removeField(index)"
                        >
                            <i class="bi-trash" /> {{ t('media.delete') }}
                        </button>
                    </div>
                    <button
                        type="button"
                        class="btn btn-sm"
                        :disabled="fields.length >= 64"
                        @click="fields.push(emptyField())"
                    >
                        <i class="bi-plus" /> {{ t('mediaLibrary.addField') }}
                    </button>
                </template>
            </fieldset>
            <p v-if="error" class="alert alert-error" role="alert">{{ error }}</p>
            <div class="flex flex-wrap gap-2">
                <button type="submit" class="btn btn-sm btn-primary" :disabled="saving">{{ t('config.save') }}</button>
                <button
                    v-if="definition"
                    type="button"
                    class="btn btn-sm btn-error btn-outline"
                    :disabled="saving"
                    @click="deleteDefinition"
                >
                    <i class="bi-trash" aria-hidden="true" /> {{ t('media.delete') }}
                </button>
            </div>
        </form>
    </details>
</template>
