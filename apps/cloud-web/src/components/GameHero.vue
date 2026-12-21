<script setup lang="ts">
// The banner of a game from the SGDB proxy (ADR 0087). When the proxy is off, the game has no SGDB ID or the image
// fails, nothing shows: a banner that is not there must not leave a gap.
import { computed, ref, watch } from 'vue'
import { sgdbImageUrl } from '../api/endpoints'
import { serverInfoState } from '../stores/serverInfo'

const props = defineProps<{ sgdbId?: number | null }>()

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
    ? sgdbImageUrl(props.sgdbId, 'hero')
    : null,
)
</script>

<template>
  <img v-if="src" class="game-hero" :src="src" alt="" loading="lazy" @error="failed = true" />
</template>

<style scoped>
.game-hero {
  display: block;
  width: 100%;
  max-height: 14rem;
  border-radius: var(--radius-md);
  object-fit: cover;
}
</style>
