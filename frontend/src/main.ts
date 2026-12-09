import './assets/css/main.css'

import { createApp } from 'vue'
import { createPinia } from 'pinia'
import { createHead } from '@unhead/vue/client'

import i18nInstance from './i18n.ts'
import { initAuthChannel } from './stores/auth.ts'

import App from './App.vue'
import router from './router/index.ts'

declare module 'pinia' {
    export interface PiniaCustomProperties {
        $navigateToLogin: () => Promise<void>
    }
}

const app = createApp(App)
const pinia = createPinia().use(() => ({
    async $navigateToLogin() {
        await router.push({ name: 'login' })
    },
}))

const head = createHead({
    init: [
        {
            title: 'System',
            titleTemplate: '%s | ffplayout',
            htmlAttrs: { lang: 'en' },
        },
    ],
})

app.use(i18nInstance)
app.use(head)
app.use(pinia)
initAuthChannel()
app.use(router)

app.mount('#app')
