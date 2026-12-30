<script setup lang="ts">
import { ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { useHead } from '@unhead/vue'
import { useRouter } from 'vue-router'

import { useAuth } from '@/stores/auth'
import { useIndex } from '@/stores/index'

const { t } = useI18n()
const authStore = useAuth()
const indexStore = useIndex()
const router = useRouter()

const formError = ref('')
const showLoginError = ref(false)
const formPassword = ref('')
const disabled = ref(false)

useHead({
    title: 'Login',
})

async function login() {
    disabled.value = true

    try {
        const result = await authStore.obtainVerificationCode(formPassword.value)

        formPassword.value = ''
        formError.value = ''

        if (result.status !== 200) {
            formError.value = t('alert.wrongLogin')
            showLoginError.value = true
            disabled.value = false

            setTimeout(() => {
                showLoginError.value = false
            }, 3000)

            return
        }

        if (result.verificationRequired) {
            authStore.beginVerification()
            indexStore.msgAlert('success', t('alert.verificationSent'))
            await router.push({ name: 'verification' })
            disabled.value = false
            return
        }

        await router.replace({ name: 'home' })
        disabled.value = false
    } catch (e) {
        disabled.value = false
        formError.value = e as string
    }
}
</script>
<template>
    <div class="media-ui workspace-controls flex min-h-dvh items-center justify-center bg-base-100 px-4 py-8">
        <div class="media-panel w-full max-w-sm p-5 sm:p-7">
            <h1 class="media-title mb-5 flex items-center gap-3">
                <img src="@/assets/images/ffplayout-small.png" width="36" height="36" alt="" />ffplayout
            </h1>
            <form class="grid gap-4" @submit.prevent="login">
                <label class="grid gap-1.5 text-sm font-medium">
                    {{ t('input.username') }}
                    <input
                        v-model="authStore.username"
                        type="text"
                        name="username"
                        autocomplete="username"
                        class="input w-full"
                        required
                    />
                </label>
                <label class="grid gap-1.5 text-sm font-medium">
                    {{ t('input.password') }}
                    <input
                        v-model="formPassword"
                        type="password"
                        name="password"
                        autocomplete="current-password"
                        class="input w-full"
                        required
                    />
                </label>
                <p v-if="showLoginError" role="alert" class="text-sm text-error wrap-anywhere">{{ formError }}</p>
                <button type="submit" class="btn btn-primary w-full mt-1" :disabled="disabled">
                    {{ t('button.login') }}
                </button>
            </form>
        </div>
    </div>
</template>
