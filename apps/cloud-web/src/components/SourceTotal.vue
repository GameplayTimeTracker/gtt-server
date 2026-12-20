<script setup lang="ts">
// A total of public time. The breakdown by source is the tooltip, and the same text is visually hidden, so a screen
// reader (and a touch screen, which has no tooltip) gets it too.
import { computed } from 'vue'
import type { SourceSeconds } from '../api/bindings'
import { formatDuration } from '../format'

const props = defineProps<{ seconds: number; sources: SourceSeconds }>()
const breakdown = computed(
  () =>
    `Tracked ${formatDuration(props.sources.tracked)}, manual ${formatDuration(props.sources.manual)}, imported ${formatDuration(props.sources.imported)}, imported offset ${formatDuration(props.sources.offset)}`,
)
</script>

<template>
  <span class="source-total" :title="breakdown"
    >{{ formatDuration(seconds) }}<span class="visually-hidden"> ({{ breakdown }})</span></span
  >
</template>

<style scoped>
.source-total {
  white-space: nowrap;
}
</style>
