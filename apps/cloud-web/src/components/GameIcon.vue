<script setup lang="ts">
// The icon of a game from the SGDB proxy (ADR 0087). Without the proxy (`server-info.sgdb_proxy`), without an SGDB
// ID, or when the image fails, the first letter of the name shows on a tile of the same size, as on the desktop
// (ADR 0093), so no gap stays. The name is always next to the icon, so the image has an empty `alt`.
import { computed, ref, watch } from 'vue'
import { sgdbImageUrl } from '../api/endpoints'
import { serverInfoState } from '../stores/serverInfo'

const props = withDefaults(defineProps<{ name: string; sgdbId?: number | null; size?: number }>(), {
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
const initial = computed(() => Array.from(props.name.trim())[0]?.toUpperCase() ?? '?')
const box = computed(() => ({
  width: `${props.size}px`,
  height: `${props.size}px`,
  fontSize: `${Math.round(props.size * 0.5)}px`,
}))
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
  <span v-else class="game-icon game-icon--initial" :style="box" aria-hidden="true">{{
    initial
  }}</span>
</template>

<style scoped>
.game-icon {
  display: inline-flex;
  flex: none;
  align-items: center;
  justify-content: center;
  border-radius: var(--radius-sm);
  object-fit: cover;
}

/* The same tile as the desktop's: `buttonText` on `button` is in the contrast table. */
.game-icon--initial {
  background: var(--color-button);
  color: var(--color-button-text);
  font-weight: 700;
  line-height: 1;
}
</style>
