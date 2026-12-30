<script setup lang="ts">
import { onBeforeUnmount, watch } from 'vue'
import { useI18n } from 'vue-i18n'
const { t } = useI18n()

const props = defineProps({
    title: {
        type: String,
        default: '',
    },
    text: {
        type: String,
        default: '',
    },
    modalAction: {
        type: Function,
        default() {
            return ''
        },
    },
    show: {
        type: Boolean,
        default: false,
    },
    confirmDisabled: {
        type: Boolean,
        default: false,
    },
    scrollable: Boolean,
    destructive: Boolean,
    confirmLabel: String,
    maxWidth: String,
    hideButtons: {
        type: Boolean,
        default: false,
    },
})

watch(
    () => props.show,
    (show) => {
        document.body.style.overflow = show ? 'hidden' : ''
    },
    { immediate: true },
)

onBeforeUnmount(() => {
    if (props.show) {
        document.body.style.overflow = ''
    }
})
</script>
<template>
    <div
        v-if="show"
        class="media-ui workspace-controls z-50 fixed inset-0 flex justify-center overflow-auto bg-black/30 backdrop-blur-xs p-3"
        role="dialog"
        aria-modal="true"
        :aria-label="title"
    >
        <div
            class="my-auto flex min-w-0 w-full flex-col rounded-2xl border border-(--media-line) bg-base-100 shadow-xl"
            :class="{ 'max-h-full': scrollable }"
            :style="{ maxWidth: maxWidth ?? '26rem' }"
        >
            <div class="flex items-center gap-2 px-4 py-3 sm:px-5 border-b border-(--media-line)">
                <h2 class="min-w-0 truncate flex-1 text-lg font-semibold tracking-tight" :title="title">
                    {{ title }}
                </h2>
                <button
                    v-if="hideButtons"
                    type="button"
                    class="btn btn-sm btn-circle btn-ghost"
                    :aria-label="t('mediaLibrary.catalogClose')"
                    @click="modalAction(false)"
                >
                    <i class="bi bi-x-lg" />
                </button>
            </div>
            <div class="min-w-0 p-4 sm:p-5" :class="{ 'min-h-0 overflow-y-auto overscroll-contain': scrollable }">
                <slot>
                    <div class="whitespace-pre-line wrap-break-word">{{ text }}</div>
                </slot>
            </div>
            <div
                v-if="!hideButtons"
                class="flex flex-wrap items-center justify-end gap-3 border-t border-(--media-line) px-4 py-3 sm:px-5"
            >
                <slot name="options" />
                <div class="flex gap-2">
                    <button type="button" class="btn btn-sm btn-ghost" @click="modalAction(false)">
                        {{ t('cancel') }}
                    </button>
                    <button
                        type="button"
                        class="btn btn-sm"
                        :class="destructive ? 'btn-error' : 'btn-primary'"
                        :disabled="confirmDisabled"
                        @click="modalAction(true)"
                    >
                        {{ confirmLabel ?? t('ok') }}
                    </button>
                </div>
            </div>
        </div>
    </div>
</template>
