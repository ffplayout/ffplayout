<script setup lang="ts">
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import type { HlsHttpAuth } from '@/composables/outputHls'

const props = defineProps<{ channelId?: number }>()
const auth = defineModel<HlsHttpAuth | null>({ required: true })
const { t } = useI18n()
const prefix = computed(() => `FFPLAYOUT_HLS_${props.channelId ?? ''}_`)
const newHeader = ref('')
const newVariable = ref('')
const method = computed({
    get: () => auth.value?.type ?? '',
    set(type: HlsHttpAuth['type'] | '') {
        switch (type) {
            case 'basic':
                auth.value = { type, username: '', password_env: `${prefix.value}PASSWORD` }
                break
            case 'bearer':
                auth.value = { type, token_env: `${prefix.value}TOKEN` }
                break
            case 'headers':
                auth.value = { type, headers: {} }
                break
            case 'aws_sigv4':
                auth.value = {
                    type,
                    region: 'us-east-1',
                    service: 's3',
                    access_key_id_env: `${prefix.value}ACCESS_KEY_ID`,
                    secret_access_key_env: `${prefix.value}SECRET_ACCESS_KEY`,
                }
                break
            default:
                auth.value = null
        }
    },
})

const fields = computed(() => {
    switch (auth.value?.type) {
        case 'basic':
            return [
                { key: 'username', label: 'hlsAuthUsername', value: auth.value.username },
                { key: 'password_env', label: 'hlsAuthPassword', value: auth.value.password_env },
            ]
        case 'bearer':
            return [{ key: 'token_env', label: 'hlsAuthToken', value: auth.value.token_env }]
        case 'aws_sigv4':
            return [
                { key: 'region', label: 'hlsAuthRegion', value: auth.value.region },
                { key: 'service', label: 'hlsAuthService', value: auth.value.service },
                { key: 'access_key_id_env', label: 'hlsAuthAccessKey', value: auth.value.access_key_id_env },
                { key: 'secret_access_key_env', label: 'hlsAuthSecretKey', value: auth.value.secret_access_key_env },
                { key: 'session_token_env', label: 'hlsAuthSessionToken', value: auth.value.session_token_env },
            ]
        default:
            return []
    }
})

function updateField(key: string, event: Event) {
    if (!auth.value) return

    const value = inputValue(event)
    auth.value = { ...auth.value, [key]: key === 'session_token_env' ? value || undefined : value }
}

function inputValue(event: Event) {
    return (event.target as HTMLInputElement).value.trim()
}

const canAddHeader = computed(
    () =>
        auth.value?.type === 'headers' &&
        newHeader.value &&
        newVariable.value &&
        !Object.keys(auth.value.headers).some((name) => name.toLowerCase() === newHeader.value.toLowerCase()),
)

function setHeader(name: string, variable: string) {
    if (auth.value?.type !== 'headers') return

    auth.value = { ...auth.value, headers: { ...auth.value.headers, [name]: variable } }
}

function addHeader() {
    if (!canAddHeader.value) return

    setHeader(newHeader.value, newVariable.value)
    newHeader.value = ''
    newVariable.value = ''
}

function removeHeader(name: string) {
    if (auth.value?.type !== 'headers') return

    const headers = { ...auth.value.headers }
    delete headers[name]
    auth.value = { ...auth.value, headers }
}
</script>

<template>
    <div>
        <label class="fieldset">
            <span class="fieldset-legend">{{ t('config.hlsAuthMethod') }}</span>
            <select v-model="method" class="select select-sm w-full">
                <option value="">{{ t('config.hlsAuthNone') }}</option>
                <option value="basic">HTTP Basic</option>
                <option value="bearer">Bearer</option>
                <option value="headers">{{ t('config.hlsAuthHeaders') }}</option>
                <option value="aws_sigv4">AWS SigV4</option>
            </select>
            <span v-if="auth" class="fieldset-label">{{ t('config.hlsAuthHelp', { prefix }) }}</span>
        </label>
        <div v-if="fields.length" class="grid gap-x-3 sm:grid-cols-2">
            <label v-for="field in fields" :key="field.key" class="fieldset">
                <span class="fieldset-legend">{{ t('config.' + field.label) }}</span>
                <input
                    :value="field.value"
                    class="input input-sm w-full"
                    type="text"
                    autocomplete="off"
                    spellcheck="false"
                    @input="updateField(field.key, $event)"
                />
            </label>
        </div>
        <div v-if="auth?.type === 'headers'" class="space-y-2">
            <div v-for="(variable, name) in auth.headers" :key="name" class="flex items-center gap-2">
                <label class="flex min-w-0 flex-1 items-center gap-2">
                    <span class="shrink-0">{{ name }}</span>
                    <input
                        :value="variable"
                        class="input input-sm w-full"
                        type="text"
                        autocomplete="off"
                        spellcheck="false"
                        @input="setHeader(name, inputValue($event))"
                    />
                </label>
                <button type="button" class="btn btn-ghost btn-sm" @click="removeHeader(name)">
                    {{ t('config.hlsAuthRemoveHeader') }}
                </button>
            </div>
            <div class="grid items-end gap-2 sm:grid-cols-[1fr_1fr_auto]">
                <label class="fieldset p-0">
                    <span class="fieldset-legend">{{ t('config.hlsAuthHeaderName') }}</span>
                    <input
                        v-model.trim="newHeader"
                        class="input input-sm w-full"
                        type="text"
                        placeholder="AccessKey"
                        autocomplete="off"
                        spellcheck="false"
                    />
                </label>
                <label class="fieldset p-0">
                    <span class="fieldset-legend">{{ t('config.hlsAuthVariable') }}</span>
                    <input
                        v-model.trim="newVariable"
                        class="input input-sm w-full"
                        type="text"
                        :placeholder="`${prefix}STORAGE_KEY`"
                        autocomplete="off"
                        spellcheck="false"
                    />
                </label>
                <button type="button" class="btn btn-sm" :disabled="!canAddHeader" @click="addHeader">
                    {{ t('config.hlsAuthAddHeader') }}
                </button>
            </div>
        </div>
    </div>
</template>
