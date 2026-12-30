<script setup lang="ts">
import PlaylistWorkspace from '@/components/playlist/PlaylistWorkspace.vue'
import PlayerControl from '@/components/player/PlayerControl.vue'
</script>

<template>
    <PlaylistWorkspace>
        <template #monitor>
            <div class="max-h-[55%] shrink-0 overflow-y-auto"><PlayerControl /></div>
        </template>
    </PlaylistWorkspace>
</template>
