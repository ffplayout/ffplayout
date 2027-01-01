import { createRouter, createWebHistory } from 'vue-router'
// import { i18n } from '../i18n'
import HomeView from '@/views/HomeView.vue'
import LoginView from '@/views/LoginView.vue'

import { useAuth } from '@/stores/auth'
import { useConfig } from '@/stores/config'

const router = createRouter({
    history: createWebHistory(import.meta.env.BASE_URL),
    routes: [
        {
            path: '/moq/player',
            name: 'moq-player',
            component: () => import('@/views/MoqPlayerView.vue'),
            meta: { public: true, showHeader: false },
        },
        {
            path: '/login',
            name: 'login',
            component: LoginView,
            meta: { public: true, showHeader: false },
        },
        {
            path: '/',
            name: 'home',
            component: HomeView,
            meta: { showHeader: true },
        },
        {
            path: '/verification',
            name: 'verification',
            component: () => import('@/views/VerificationView.vue'),
            meta: { public: true, showHeader: false },
        },
        {
            path: '/init',
            name: 'init',
            component: () => import('@/views/InitView.vue'),
            meta: { public: true, showHeader: false },
        },
        {
            path: '/player',
            name: 'player',
            component: () => import('@/views/PlayerView.vue'),
            meta: { showHeader: true },
        },
        {
            path: '/schedule',
            name: 'schedule',
            component: () => import('@/views/ScheduleView.vue'),
            meta: { showHeader: true },
        },
        {
            path: '/media',
            component: () => import('@/views/MediaView.vue'),
            meta: { showHeader: true },
            children: [
                { path: '', name: 'media', component: () => import('@/components/media/FileBrowser.vue') },
                {
                    path: 'filename-rules',
                    name: 'media-filename-rules',
                    component: () => import('@/components/media/FilenameRules.vue'),
                    meta: { roles: ['global_admin', 'channel_admin'] },
                },
                {
                    path: 'catalog',
                    name: 'media-catalog',
                    component: () => import('@/components/media/MediaCatalog.vue'),
                },
                {
                    path: 'catalog/:file',
                    name: 'media-file',
                    component: () => import('@/components/media/MediaFile.vue'),
                },
                {
                    path: 'series',
                    name: 'media-series',
                    component: () => import('@/components/media/CatalogGroups.vue'),
                    props: { kind: 'series' },
                },
                {
                    path: 'sources',
                    name: 'media-sources',
                    component: () => import('@/components/media/CatalogGroups.vue'),
                    props: { kind: 'sources' },
                },
                {
                    path: 'attributes',
                    name: 'media-attributes',
                    component: () => import('@/components/media/MediaAttributes.vue'),
                },
                {
                    path: 'attributes/:kind(fields|types)/:attribute',
                    name: 'media-attribute',
                    component: () => import('@/components/media/MediaAttribute.vue'),
                },
            ],
        },
        {
            path: '/message',
            name: 'message',
            redirect: (to) => ({ name: 'graphics-text', query: to.query }),
        },
        {
            path: '/graphics',
            component: () => import('@/views/GraphicsView.vue'),
            meta: { showHeader: true },
            children: [
                {
                    path: '',
                    name: 'graphics-live',
                    component: () => import('@/components/graphics/GraphicsControl.vue'),
                },
                { path: 'text', name: 'graphics-text', component: () => import('@/views/MessageView.vue') },
                {
                    path: 'logo',
                    name: 'graphics-logo',
                    component: () => import('@/components/graphics/ProgramLogoEditor.vue'),
                },
                {
                    path: 'settings',
                    name: 'graphics-settings',
                    component: () => import('@/components/graphics/GraphicsCacheSettings.vue'),
                },
            ],
        },
        {
            path: '/logging',
            name: 'logging',
            component: () => import('@/views/LoggingView.vue'),
            meta: { showHeader: true },
        },
        {
            path: '/configure',
            name: 'configure',
            component: () => import('@/views/ConfigureView.vue'),
            meta: { showHeader: true },
            redirect: { name: 'configure-channel' },
            children: [
                {
                    path: 'channel',
                    name: 'configure-channel',
                    component: () => import('@/components/config/ConfigChannel.vue'),
                    meta: { showHeader: true, roles: ['global_admin', 'channel_admin', 'user'] },
                },
                {
                    path: 'general',
                    name: 'configure-general',
                    component: () => import('@/components/config/ConfigGeneral.vue'),
                    meta: { showHeader: true, roles: ['global_admin', 'channel_admin'] },
                },
                {
                    path: 'ingest',
                    name: 'configure-ingest',
                    component: () => import('@/components/config/ConfigIngest.vue'),
                    meta: { showHeader: true, roles: ['global_admin', 'channel_admin'] },
                },
                {
                    path: 'audio',
                    name: 'configure-audio',
                    component: () => import('@/components/config/ConfigAudio.vue'),
                    meta: { showHeader: true, roles: ['global_admin', 'channel_admin'] },
                },
                {
                    path: 'outputs',
                    name: 'configure-outputs',
                    component: () => import('@/components/config/ConfigOutputs.vue'),
                    meta: { showHeader: true, roles: ['global_admin', 'channel_admin'] },
                },
                {
                    path: 'preview',
                    name: 'configure-preview',
                    redirect: (to) => ({ name: 'configure-outputs', query: to.query }),
                },
                {
                    path: 'recording',
                    name: 'configure-recording',
                    component: () => import('@/components/config/ConfigRecording.vue'),
                    meta: { showHeader: true, roles: ['global_admin', 'channel_admin'] },
                },
                {
                    path: 'user',
                    name: 'configure-user',
                    component: () => import('@/components/config/ConfigUser.vue'),
                    meta: { showHeader: true, roles: ['global_admin', 'channel_admin', 'user'] },
                },
                {
                    path: 'global',
                    name: 'configure-global',
                    component: () => import('@/components/config/ConfigGlobal.vue'),
                    meta: { showHeader: true, roles: ['global_admin'] },
                },
            ],
        },
    ],
})

router.beforeEach(async (to) => {
    const auth = useAuth()

    if (to.name === 'home') {
        const setupResponse = await fetch('/api/setup').catch(() => undefined)
        if (setupResponse?.ok && (await setupResponse.json()).required) {
            return { name: 'init' }
        }
    }

    await auth.inspectToken()

    const isVerificationRoute = to.name === 'verification'
    const isPublicRoute = to.meta.public === true

    if (isVerificationRoute) {
        if (auth.isLogin) {
            return { name: 'home' }
        }
        if (!auth.verificationPending) {
            return { name: 'login' }
        }
        return
    }

    if (!auth.isLogin && !isPublicRoute) {
        // const loc = i18n.locale.value === 'en-US' ? '' : `${i18n.locale.value}/`
        return { name: 'login' }
    }

    if (auth.isLogin && to.name === 'login') {
        return { name: 'home' }
    }

    const allowedRoles = to.meta.roles as string[] | undefined

    if (allowedRoles && !allowedRoles.includes(auth.role)) {
        return { name: 'configure-channel' }
    }
})

// Keep the current channel and its drafts intact until component guards have agreed.
router.beforeResolve(async (to) => {
    if (to.meta.public) return

    const channelQuery = Array.isArray(to.query.channel) ? to.query.channel[0] : to.query.channel
    const channelId = channelQuery ? Number(channelQuery) : undefined
    await useConfig().configInit(Number.isSafeInteger(channelId) ? channelId : undefined)
})

export default router
