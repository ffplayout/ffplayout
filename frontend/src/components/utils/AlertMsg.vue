<script setup lang="ts">
import { useIndex } from '@/stores/index'

import SvgIcon from '@/components/utils/SvgIcon.vue'

const indexStore = useIndex()
</script>
<template>
    <div
        v-if="indexStore.showAlert"
        role="alert"
        class="alert fixed top-16 end-3 z-40 flex items-start gap-3 max-h-[60dvh] w-fit max-w-[min(30rem,calc(100vw-1.5rem))] overflow-auto px-4 py-3 text-start text-sm leading-6 shadow-lg"
        :class="{
            'alert-error': indexStore.alertVariant === 'error',
            'alert-info': indexStore.alertVariant === 'info',
            'alert-success': indexStore.alertVariant === 'success',
            'alert-warning': indexStore.alertVariant === 'warning',
        }"
    >
        <SvgIcon :name="indexStore.alertVariant" />
        <span class="min-w-0 whitespace-pre-line">{{ indexStore.alertMsg }}</span>
    </div>
</template>
