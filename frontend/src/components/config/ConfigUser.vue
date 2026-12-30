<script setup lang="ts">
import { ref, onMounted } from 'vue'
import { useI18n } from 'vue-i18n'

import { authFetch } from '@/composables/authFetch'
import { useVariables } from '@/composables/variables'
import { useAuth } from '@/stores/auth'
import { useIndex } from '@/stores/index'
import { useConfig } from '@/stores/config'

import Multiselect from '@vueform/multiselect'

import GenericModal from '@/components/utils/GenericModal.vue'

const { t } = useI18n()
const { multiSelectClasses } = useVariables()
const authStore = useAuth()
const configStore = useConfig()
const indexStore = useIndex()

const selected = ref(null as null | number)
const users = ref([] as User[])
const showUserModal = ref(false)
const showDeleteModal = ref(false)
const newPass = ref('')
const confirmPass = ref('')
const currentPass = ref('')

const user = ref({
    id: 0,
    username: '',
    mail: '',
    password: '',
    confirm: '',
    admin: false,
    channel_ids: [configStore.channels[configStore.i]?.id ?? 1],
    role_id: 3,
    two_factor: true,
} as User)

onMounted(() => {
    if (authStore.role === 'global_admin') {
        getUsers()
    }
})

async function getUsers() {
    const data = await authFetch<User[]>('/api/users', {
        method: 'GET',
        headers: authStore.authHeader,
    })

    users.value = data
    selected.value = configStore.currentUser
}

function onChange(event: Event) {
    const target = event.target as HTMLSelectElement
    selected.value = Number(target.value)

    getUserConfig()
}

async function getUserConfig() {
    await authFetch<User>(`/api/user/${selected.value}`, {
        method: 'GET',
        headers: authStore.authHeader,
    }).then((data) => {
        configStore.configUser = data
    })
}

function askDeleteUser() {
    if (configStore.configUser.id === configStore.currentUser) {
        indexStore.msgAlert('error', t('user.deleteNotPossible'), 2)
    } else {
        showDeleteModal.value = true
    }
}

async function deleteUser(confirmed: boolean) {
    showDeleteModal.value = false

    if (!confirmed) {
        return
    }

    if (configStore.configUser.id === configStore.currentUser) {
        indexStore.msgAlert('error', t('user.deleteNotPossible'), 2)
    } else {
        await authFetch(`/api/user/${configStore.configUser.id}`, {
            method: 'DELETE',
            headers: authStore.authHeader,
        })
            .then(async () => {
                indexStore.msgAlert('success', t('user.deleteSuccess'), 2)

                await configStore.getUserConfig()
                await getUsers()
            })
            .catch((e) => {
                indexStore.msgAlert('error', `${t('user.deleteError')}: ${e}`, 2)
            })
    }
}

function clearUser() {
    user.value.id = 0
    user.value.username = ''
    user.value.mail = ''
    user.value.password = ''
    user.value.confirm = ''
    user.value.admin = false
    user.value.channel_ids = [configStore.channels[configStore.i]?.id ?? 1]
    user.value.role_id = 3
    user.value.two_factor = true
}

async function addUser(add: boolean) {
    if (add) {
        if (user.value.admin) {
            user.value.role_id = 2
        } else {
            user.value.role_id = 3
        }

        delete user.value.admin

        if (user.value.username && user.value.password && user.value.password === user.value.confirm) {
            await authStore.inspectToken()
            try {
                const username = user.value.username
                await configStore.addNewUser(user.value)
                showUserModal.value = false

                indexStore.msgAlert('success', t('user.addSuccess'), 2)
                await getUsers()
                const createdUser = users.value.find((item) => item.username === username)
                if (createdUser) {
                    selected.value = createdUser.id
                    await getUserConfig()
                }
            } catch (e) {
                indexStore.msgAlert('error', `${t('user.addFailed')} ${e instanceof Error ? e.message : ''}`, 4)
            }

            clearUser()
        } else {
            indexStore.msgAlert('error', t('user.mismatch'), 3)
        }
    } else {
        showUserModal.value = false
        clearUser()
    }
}

async function onSubmitUser() {
    if (newPass.value) {
        if (newPass.value === confirmPass.value) {
            configStore.configUser.password = newPass.value
        } else {
            indexStore.msgAlert('error', t('user.mismatch'), 3)
            return
        }
    }

    const ownPasswordChanged = Boolean(newPass.value) && configStore.configUser.id === configStore.currentUser

    await authStore.inspectToken()
    try {
        // The server asks for the current password before it changes the
        // password or the mail address of the own account.
        await configStore.setUserConfig({ ...configStore.configUser, current_password: currentPass.value })
        indexStore.msgAlert('success', t('user.updateSuccess'), 2)

        if (ownPasswordChanged) {
            // The server ended all sessions of this account; log in again.
            await configStore.logout()
            return
        }
    } catch (e) {
        indexStore.msgAlert('error', `${t('user.updateFailed')} ${e instanceof Error ? e.message : ''}`, 4)
    }

    newPass.value = ''
    confirmPass.value = ''
    currentPass.value = ''
}
</script>
<template>
    <div class="grid min-w-0 gap-4">
        <h1 class="media-title">{{ t('user.title') }}</h1>
        <div v-if="authStore.role === 'global_admin'" class="flex items-center gap-2 max-w-md">
            <select
                v-model="selected"
                class="select select-sm w-full min-w-0"
                :aria-label="t('config.user')"
                @change="onChange($event)"
            >
                <option v-for="item in users" :key="item.username" :value="item.id">{{ item.username }}</option>
            </select>
            <button
                class="btn btn-sm btn-square btn-primary"
                :aria-label="t('user.add')"
                :title="t('user.add')"
                @click="showUserModal = true"
            >
                <i class="bi-plus-lg" />
            </button>
            <button
                class="btn btn-sm btn-square btn-ghost text-error"
                :aria-label="t('user.delete')"
                :title="t('user.delete')"
                @click="askDeleteUser()"
            >
                <i class="bi-trash" />
            </button>
        </div>
        <form v-if="configStore.configUser" class="grid gap-4" @submit.prevent="onSubmitUser">
            <section class="media-panel settings-panel grid gap-x-4 gap-y-1 sm:grid-cols-2">
                <fieldset class="fieldset">
                    <legend class="fieldset-legend">{{ t('user.name') }}</legend>
                    <input
                        v-model="configStore.configUser.username"
                        type="text"
                        name="username"
                        class="input input-sm w-full bg-base-100!"
                        disabled
                    />
                </fieldset>

                <fieldset class="fieldset">
                    <legend class="fieldset-legend">{{ t('user.mail') }}</legend>
                    <input
                        v-model="configStore.configUser.mail"
                        type="email"
                        name="mail"
                        class="input input-sm w-full"
                    />
                </fieldset>
                <fieldset class="fieldset">
                    <legend class="fieldset-legend">{{ t('user.newPass') }}</legend>
                    <input v-model="newPass" type="password" name="password" class="input input-sm w-full" />
                </fieldset>
                <fieldset class="fieldset">
                    <legend class="fieldset-legend">{{ t('user.confirmPass') }}</legend>
                    <input v-model="confirmPass" type="password" name="password" class="input input-sm w-full" />
                </fieldset>
                <fieldset v-if="configStore.configUser.id === configStore.currentUser" class="fieldset sm:col-span-2">
                    <legend class="fieldset-legend">{{ t('user.currentPass') }}</legend>
                    <input
                        v-model="currentPass"
                        type="password"
                        name="current-password"
                        autocomplete="current-password"
                        class="input input-sm w-full"
                    />
                    <p class="label whitespace-normal">{{ t('user.currentPassHelp') }}</p>
                </fieldset>
            </section>
            <section v-if="authStore.role === 'global_admin'" class="media-panel settings-panel grid gap-3">
                <fieldset class="fieldset">
                    <label class="fieldset-label text-base-content">
                        <input
                            v-model="configStore.configUser.two_factor"
                            type="checkbox"
                            class="checkbox checkbox-sm"
                        />
                        {{ t('user.twoFactor') }}
                    </label>
                </fieldset>

                <div class="max-w-md">
                    <div class="mb-1 text-sm font-semibold">{{ t('button.channels') }}</div>
                    <Multiselect
                        v-model="configStore.configUser.channel_ids"
                        :options="configStore.channels"
                        mode="tags"
                        :close-on-select="true"
                        :can-clear="false"
                        label="name"
                        value-prop="id"
                        :classes="multiSelectClasses"
                        :disabled="configStore.configUser.role_id === 1"
                    />
                </div>
            </section>
            <div class="settings-actions">
                <button class="btn btn-sm btn-primary" type="submit">{{ t('user.save') }}</button>
            </div>
        </form>
    </div>

    <GenericModal
        destructive
        :confirm-label="t('user.delete')"
        :show="showDeleteModal"
        :title="t('user.delete')"
        :text="`${t('media.deleteQuestion')}:\n${configStore.configUser?.username ?? ''}`"
        :modal-action="deleteUser"
    />
    <GenericModal :show="showUserModal" :title="t('user.add')" :modal-action="addUser">
        <div class="grid gap-1">
            <fieldset class="fieldset">
                <legend class="fieldset-legend">{{ t('user.name') }}</legend>
                <input v-model="user.username" type="text" name="username" class="input input-sm w-full" />
            </fieldset>
            <fieldset class="fieldset">
                <legend class="fieldset-legend">{{ t('user.mail') }}</legend>
                <input v-model="user.mail" type="email" name="username" class="input input-sm w-full" />
            </fieldset>
            <fieldset class="fieldset">
                <legend class="fieldset-legend">{{ t('user.password') }}</legend>
                <input v-model="user.password" type="password" name="password" class="input input-sm w-full" />
            </fieldset>
            <fieldset class="fieldset">
                <legend class="fieldset-legend">{{ t('user.confirmPass') }}</legend>
                <input v-model="user.confirm" type="password" name="password" class="input input-sm w-full" />
            </fieldset>

            <div class="mt-2">
                <div class="mb-1 text-sm font-semibold">{{ t('button.channels') }}</div>
                <Multiselect
                    v-model="user.channel_ids"
                    :options="configStore.channels"
                    mode="tags"
                    :close-on-select="true"
                    :can-clear="false"
                    label="name"
                    value-prop="id"
                    :classes="multiSelectClasses"
                />
            </div>

            <fieldset class="fieldset mt-2 rounded-box w-full">
                <label class="fieldset-label text-base-content">
                    <input v-model.number="user.admin" type="checkbox" class="checkbox checkbox-sm" />
                    {{ t('user.admin') }}
                </label>
            </fieldset>

            <fieldset class="fieldset mt-2 rounded-box w-full">
                <label class="fieldset-label text-base-content">
                    <input v-model="user.two_factor" type="checkbox" class="checkbox checkbox-sm" />
                    {{ t('user.twoFactor') }}
                </label>
            </fieldset>
        </div>
    </GenericModal>
</template>
