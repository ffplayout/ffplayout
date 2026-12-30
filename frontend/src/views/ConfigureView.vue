<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { useHead } from '@unhead/vue'
import { RouterView, useRoute, useRouter } from 'vue-router'
import WorkspaceTabs from '@/components/utils/WorkspaceTabs.vue'
import { useAuth } from '@/stores/auth'

const { t } = useI18n()
const authStore = useAuth()
const route = useRoute()
const router = useRouter()
const sections = [
    { name: 'configure-channel', label: 'config.channel', icon: 'bi-broadcast' },
    { name: 'configure-general', label: 'config.settingsGeneral', icon: 'bi-sliders' },
    { name: 'configure-ingest', label: 'config.ingest', icon: 'bi-box-arrow-in-down' },
    { name: 'configure-audio', label: 'config.audio', icon: 'bi-soundwave' },
    { name: 'configure-recording', label: 'config.recording', icon: 'bi-record-circle' },
    { name: 'configure-outputs', label: 'config.outputs', icon: 'bi-box-arrow-up-right' },
    { name: 'configure-user', label: 'config.user', icon: 'bi-person' },
    { name: 'configure-global', label: 'config.global', icon: 'bi-globe2' },
]
const tabs = computed(() =>
    sections.filter(({ name }) => {
        const roles = router.resolve({ name }).meta.roles as string[] | undefined
        return !roles || roles.includes(authStore.role)
    }),
)
const active = computed(() => tabs.value.find((tab) => tab.name === route.name))

useHead({
    title: computed(() =>
        active.value ? `${t('button.configure')} · ${t(active.value.label)}` : t('button.configure'),
    ),
})
</script>
<template>
    <div class="media-ui workspace-controls flex h-[calc(100dvh-52px)] flex-col md:flex-row">
        <WorkspaceTabs
            :label="t('button.configure')"
            :tabs="tabs"
            :active="active?.name"
            :query="{ channel: route.query.channel }"
            :class="{ 'settings-tabs': tabs.length > 4 }"
        />
        <section
            :key="route.name"
            class="settings-ui min-h-0 min-w-0 flex-1 overflow-y-auto scroll-pb-16 border-base-content/10 bg-base-100 px-3 pt-4 sm:px-6 md:border-s md:pt-6 lg:px-8"
        >
            <div class="max-w-4xl">
                <RouterView />
            </div>
        </section>
    </div>
</template>
<style scoped>
@media (width < 48rem) {
    .settings-tabs {
        display: grid;
        grid-template-columns: repeat(4, minmax(0, 1fr));
        overflow-wrap: anywhere;
        max-height: 36dvh;
    }
}
</style>
