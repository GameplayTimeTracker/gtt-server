<script setup lang="ts">
// The icon of a game from the SGDB proxy (ADR 0087). Without the proxy (`server-info.sgdb_proxy`), without an SGDB
// ID, or when the image fails, an empty box of the same size stays, so the layout does not move. The name is
// always next to the icon, so the image has an empty `alt`.
import { computed, ref, watch } from 'vue'
import { sgdbImageUrl } from '../api/endpoints'
import { serverInfoState } from '../stores/serverInfo'

const props = withDefaults(defineProps<{ sgdbId?: number | null; size?: number }>(), {
  sgdbId: null,
  size: 32,
})

const failed = ref(false)
watch(
  () => props.sgdbId,
  () => (failed.value = false),
)
const src = computed(() =>
  serverInfoState.info?.sgdb_proxy &&
  props.sgdbId !== null &&
  props.sgdbId !== undefined &&
  !failed.value
    ? sgdbImageUrl(props.sgdbId, 'icon')
    : null,
)
const box = computed(() => ({ width: `${props.size}px`, height: `${props.size}px` }))
</script>

<template>
  <img
    v-if="src"
    class="game-icon"
    :src="src"
    :style="box"
    alt=""
    loading="lazy"
    @error="failed = true"
  />
  <span v-else class="game-icon game-icon--empty" :style="box" aria-hidden="true"></span>
</template>

<style scoped>
.game-icon {
  display: inline-block;
  flex: none;
  border-radius: var(--radius-sm);
  object-fit: cover;
}
</style>
