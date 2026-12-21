<script setup lang="ts">
// The shared stats of a verified game: how many players and how much time, in the last 7 days and in all (ADR 0072, ADR 0080). The
// numbers are anonymous sums; the names are in the ranking.
import { onMounted, ref } from 'vue'
import type { GameStats, GameStatsWindow } from '../api/bindings'
import { isApiError } from '../api/client'
import { getGameStats } from '../api/endpoints'
import { formatDuration } from '../format'
import { describeError } from '../messages'

const props = defineProps<{ gameId: string }>()
const stats = ref<GameStats | null>(null)
const error = ref<string | null>(null)

const players = (period: GameStatsWindow): string =>
  `${period.players} ${period.players === 1 ? 'player' : 'players'}`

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
    <p v-else class="game-stats">
      {{ players(stats.week) }}, {{ formatDuration(stats.week.total_seconds) }} in the last 7 days ·
      {{ players(stats.all_time) }}, {{ formatDuration(stats.all_time.total_seconds) }} all time
    </p>
  </section>
</template>
