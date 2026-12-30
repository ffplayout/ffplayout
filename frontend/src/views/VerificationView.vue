<script setup lang="ts">
import { ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRouter } from 'vue-router'
import { useAuth } from '@/stores/auth'

const { t } = useI18n()
const router = useRouter()
const auth = useAuth()

const verificationCode = ref('')
const formError = ref('')
const showLoginError = ref(false)

async function verify() {
    try {
        const status = await auth.verifyCode(verificationCode.value)

        verificationCode.value = ''
        formError.value = ''

        if (status === 401 || status === 400 || status === 403) {
            formError.value = t('verification.wrongCode')
            showLoginError.value = true

            setTimeout(() => {
                showLoginError.value = false
            }, 3000)
        }

        if (status === 200) {
            await auth.selectAuthUser()
            await router.push({ name: 'home' })
        }
    } catch (e) {
        formError.value = e as string

        showLoginError.value = true

        setTimeout(() => {
            showLoginError.value = false
        }, 3000)
    }
}
</script>
<template>
    <div
        v-if="!auth.isLogin"
        class="media-ui workspace-controls flex min-h-dvh items-center justify-center bg-base-100 px-4 py-8"
    >
        <div class="media-panel w-full max-w-sm p-5 sm:p-7">
            <h1 class="media-title mb-5 flex items-center gap-3">
                <img src="@/assets/images/ffplayout-small.png" width="36" height="36" alt="" />ffplayout
            </h1>
            <form class="grid gap-4" @submit.prevent="verify">
                <label class="grid gap-1.5 text-sm font-medium">
                    {{ `${t('user.name')} / ${t('user.mail')}` }}
                    <input
                        v-model="auth.username"
                        type="text"
                        name="username"
                        autocomplete="username"
                        class="input w-full"
                        required
                    />
                </label>
                <label class="grid gap-1.5 text-sm font-medium">
                    {{ t('verification.codePlaceholder') }}
                    <input
                        v-model="verificationCode"
                        type="text"
                        name="verification-code"
                        autocomplete="one-time-code"
                        inputmode="numeric"
                        maxlength="6"
                        pattern="[0-9]{6}"
                        class="input w-full text-center font-mono text-lg tracking-[0.5em]"
                        required
                    />
                </label>
                <p v-if="showLoginError" role="alert" class="text-sm text-error wrap-anywhere">{{ formError }}</p>
                <button type="submit" class="btn btn-primary w-full mt-1">{{ t('verification.verify') }}</button>
            </form>
            <RouterLink
                :to="{ name: 'login' }"
                class="btn btn-sm btn-ghost mt-3 w-full"
                @click="auth.cancelVerification()"
                ><i class="bi-arrow-left" />{{ t('button.login') }}</RouterLink
            >
        </div>
    </div>
</template>
