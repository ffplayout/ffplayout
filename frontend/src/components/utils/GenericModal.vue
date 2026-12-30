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
    maxWidth: String,
    panelWidth: String,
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
    <div v-if="show" class="z-50 fixed inset-0 flex justify-center bg-black/30 overflow-auto py-5">
        <div
            class="flex flex-col bg-base-100 w-auto rounded-md p-5 shadow-xl my-auto"
            :class="maxWidth ? 'min-w-0' : 'min-w-82.5 max-w-[90%]'"
            :style="{ maxWidth: maxWidth ? `min(90%, ${maxWidth})` : undefined, width: panelWidth }"
        >
            <div class="inline-block">
                <div class="flex gap-2">
                    <div class="font-bold text-lg truncate flex-1 w-0">{{ title }}</div>
                    <button
                        v-if="hideButtons"
                        type="button"
                        class="btn btn-sm w-8 h-8 rounded-full"
                        @click="modalAction(false)"
                    >
                        <i class="bi bi-x-lg" />
                    </button>
                </div>

                <div class="grow mt-3">
                    <slot>
                        <div class="whitespace-pre-line wrap-break-word">{{ text }}</div>
                    </slot>
                </div>
            </div>

            <div v-if="!hideButtons" class="flex justify-end mt-3">
                <div class="join">
                    <button
                        type="button"
                        class="btn btn-sm bg-base-300 hover:bg-base-300/50 join-item"
                        @click="modalAction(false)"
                    >
                        {{ t('cancel') }}
                    </button>
                    <button
                        type="button"
                        class="btn btn-sm bg-base-300 hover:bg-base-300/50 join-item"
                        :disabled="confirmDisabled"
                        @click="modalAction(true)"
                    >
                        {{ t('ok') }}
                    </button>
                </div>
            </div>
        </div>
    </div>
</template>
