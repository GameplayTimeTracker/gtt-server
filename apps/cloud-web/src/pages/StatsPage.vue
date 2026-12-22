<script setup lang="ts">
// Stats: a daily stacked chart for the last 7, 30 or 90 days, and the totals per game. The server counts the days in
// the time zone that the browser sends (ADR 0022, ADR 0048). Read-only.
import { EmptyState, SegmentedControl } from '@gtt/ui/components'
import ChartIcon from '@gtt/ui/icons/chart.svg?component'
import GamepadIcon from '@gtt/ui/icons/gamepad.svg?component'
import { computed, onMounted, ref, watch } from 'vue'
import type { DailyStats, GameTotals, UserGame } from '../api/bindings'
import { isApiError } from '../api/client'
import { getDailyStats, getGameTotals, listUserGames } from '../api/endpoints'
import GameIcon from '../components/GameIcon.vue'
import PageHeading from '../components/PageHeading.vue'
import StatsChart from '../components/StatsChart.vue'
import { browserTimeZone, formatDuration, localDay } from '../format'
import { describeError } from '../messages'
import { daysOf } from '../stats/layout'

const RANGES = [
  { value: '7', label: '7 days' },
  { value: '30', label: '30 days' },
  { value: '90', label: '90 days' },
] as const

const range = ref<(typeof RANGES)[number]['value']>('30')
const daily = ref<DailyStats | null>(null)
const playedDays = computed(() => (daily.value ? daysOf(daily.value) : []))
const totals = ref<GameTotals[] | null>(null)
const games = ref<UserGame[]>([])
const error = ref<string | null>(null)
let generation = 0

const gameNames = computed(() => new Map(games.value.map((g) => [g.id, g.display_name])))
const perGame = computed(() =>
  (totals.value ?? [])
    .map((t) => ({
      id: t.user_game_id,
      name: gameNames.value.get(t.user_game_id) ?? 'Unknown game',
      sgdbId: games.value.find((g) => g.id === t.user_game_id)?.sgdb_id ?? null,
      seconds: t.totals.total_seconds,
    }))
    .toSorted((a, b) => b.seconds - a.seconds || a.name.localeCompare(b.name)),
)

/** The last `days` local days, today included, as `YYYY-MM-DD`. */
function dateRange(days: number): { from: string; to: string } {
  const today = new Date()
  const start = new Date(today.getFullYear(), today.getMonth(), today.getDate() - (days - 1))
  return { from: localDay(start), to: localDay(today) }
}

async function loadDaily(): Promise<void> {
  const mine = ++generation
  daily.value = null
  const { from, to } = dateRange(Number(range.value))
  try {
    const answer = await getDailyStats(from, to, browserTimeZone())
    if (mine === generation) daily.value = answer
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    if (mine === generation) error.value = describeError(thrown)
  }
}

onMounted(async () => {
  const tz = browserTimeZone()
  void loadDaily()
  try {
    const [list, perGameTotals] = await Promise.all([listUserGames(), getGameTotals(tz)])
    games.value = list
    totals.value = perGameTotals
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    error.value = describeError(thrown)
  }
})
watch(range, () => void loadDaily())
</script>

<template>
  <section class="page">
    <PageHeading>Stats</PageHeading>
    <p v-if="error" class="alert" role="alert">{{ error }}</p>

    <section class="panel" aria-labelledby="daily-title">
      <div class="panel-head">
        <h2 id="daily-title">Per day</h2>
        <SegmentedControl v-model="range" label="Range" :options="RANGES" />
      </div>
      <p v-if="daily === null && !error" class="muted">Loading…</p>
      <EmptyState
        v-else-if="daily && daily.games.length === 0"
        :icon="ChartIcon"
        title="No playtime in this range."
      />
      <StatsChart v-else-if="daily" :days="playedDays" :game-names="gameNames" />
    </section>

    <section class="panel" aria-labelledby="games-title">
      <h2 id="games-title">All time, per game</h2>
      <p v-if="totals === null && !error" class="muted">Loading…</p>
      <EmptyState
        v-else-if="perGame.length === 0 && totals"
        :icon="GamepadIcon"
        title="No games yet."
      >
        They appear here after a desktop app syncs with this server.
      </EmptyState>
      <ul v-else class="rows">
        <li v-for="game in perGame" :key="game.id" class="row row--link">
          <GameIcon :name="game.name" :sgdb-id="game.sgdbId" />
          <RouterLink class="row__main name-link" to="game" :params="{ id: game.id }">{{
            game.name
          }}</RouterLink>
          <span>{{ formatDuration(game.seconds) }}</span>
        </li>
      </ul>
    </section>
  </section>
</template>
