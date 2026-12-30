<script setup lang="ts">
import { computed } from 'vue'
import { useRoute } from 'vue-router'
import { useI18n } from 'vue-i18n'
import MoqPlayer from '@/components/utils/MoqPlayer.vue'
const route = useRoute()
const { t } = useI18n()
const channel = computed(() => Number(route.query.channel))
const validChannel = computed(() => Number.isSafeInteger(channel.value) && channel.value > 0)
</script>
<template>
    <div class="media-ui min-h-dvh flex items-center justify-center bg-base-100 sm:p-4">
        <div class="w-full max-w-5xl overflow-hidden sm:rounded-2xl">
            <MoqPlayer v-if="validChannel" :key="channel" :channel="channel" public-access />
            <p v-else role="status" class="media-panel p-5 text-center">{{ t('config.moqPublicUnavailable') }}</p>
        </div>
    </div>
</template>
