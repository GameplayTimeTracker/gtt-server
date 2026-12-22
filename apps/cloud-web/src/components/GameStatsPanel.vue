<script setup lang="ts">
// The shared stats of a verified game: how many players and how much time, in the last 7 days and in all (ADR 0072, ADR 0080). The
// numbers are anonymous sums; the names are in the ranking.
import { onMounted, ref } from 'vue'
import type { GameStats } from '../api/bindings'
import { isApiError } from '../api/client'
import { getGameStats } from '../api/endpoints'
import { counted, formatDuration } from '../format'
import { describeError } from '../messages'

const props = defineProps<{ gameId: string }>()
const stats = ref<GameStats | null>(null)
const error = ref<string | null>(null)

onMounted(async () => {
  try {
    stats.value = await getGameStats(props.gameId)
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    error.value = describeError(thrown)
  }
})
</script>

<template>
  <section class="panel" aria-labelledby="game-stats-title">
    <h2 id="game-stats-title">On this server</h2>
    <p v-if="error" class="alert" role="alert">{{ error }}</p>
    <p v-else-if="stats === null" class="muted">Loading…</p>
    <dl v-else class="totals">
      <div>
        <dt>Last 7 days, {{ counted(stats.week.players, 'player') }}</dt>
        <dd>{{ formatDuration(stats.week.total_seconds) }}</dd>
      </div>
      <div>
        <dt>All time, {{ counted(stats.all_time.players, 'player') }}</dt>
        <dd>{{ formatDuration(stats.all_time.total_seconds) }}</dd>
      </div>
    </dl>
  </section>
</template>
