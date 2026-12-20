<script setup lang="ts">
// The avatar until S3 brings pictures (ADR 0070, ADR 0078): a circle with the initials of the name. The name is
// always next to it in the page, so a screen reader skips the circle.
import { computed } from 'vue'
import { initials } from '../format'

const props = defineProps<{ name: string }>()
const letters = computed(() => initials(props.name))
</script>

<template>
  <span class="avatar" aria-hidden="true">{{ letters }}</span>
</template>

<style scoped>
.avatar {
  display: inline-flex;
  flex: none;
  align-items: center;
  justify-content: center;
  width: 2.25rem;
  height: 2.25rem;
  border: 1px solid var(--color-text-muted);
  border-radius: 50%;
  background: var(--color-surface);
  color: var(--color-text);
  font-size: 0.875rem;
  font-weight: 600;
}
</style>
