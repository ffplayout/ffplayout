<script setup lang="ts">
import { useI18n } from 'vue-i18n'

defineProps<{ reserved: string[] }>()
const draft = defineModel<string>({ required: true })
const { t } = useI18n()
</script>

<template>
    <section class="media-panel space-y-3 p-4 sm:p-5">
        <h2 class="flex items-center gap-2 text-lg font-semibold">
            <i class="bi-folder-x text-(--media-blue)" aria-hidden="true" />
            {{ t('mediaLibrary.excludedFolders') }}
        </h2>
        <div class="flex flex-wrap items-center gap-2 text-sm">
            <span>{{ t('mediaLibrary.reservedFolders') }}</span>
            <code
                v-for="folder in reserved"
                :key="folder"
                class="rounded-md border border-base-content/10 bg-base-100 px-2 py-0.5 text-xs"
                >{{ folder }}</code
            >
        </div>
        <label class="fieldset">
            <span class="label whitespace-normal">{{ t('mediaLibrary.excludedFoldersHelp') }}</span>
            <textarea v-model="draft" class="textarea w-full font-mono" rows="3" placeholder="00-*" />
        </label>
    </section>
</template>
