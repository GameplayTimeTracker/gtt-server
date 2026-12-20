<script setup lang="ts">
// A ranking (ADR 0076, ADR 0078): overall, or of one verified game with `gameId`. The buttons choose the window
// (this week is the last 7 UTC days, or all time), and a checkbox ranks by tracked time only. The list has at most
// 100 entries; the caller's own entry is marked, and shown below the list when it ranks lower.
import { computed, onMounted, ref, watch } from 'vue'
import type { Ranking, RankingBy, RankingWindow } from '../api/bindings'
import { isApiError } from '../api/client'
import { getRanking } from '../api/endpoints'
import { formatDateTime, formatDay } from '../format'
import { describeError } from '../messages'
import { sessionState } from '../stores/session'
import RankingEntryRow from './RankingEntryRow.vue'

const props = defineProps<{ gameId?: string | null; title: string }>()

const period = ref<RankingWindow>('week')
const trackedOnly = ref(false)
const ranking = ref<Ranking | null>(null)
const error = ref<string | null>(null)
let generation = 0

const by = computed<RankingBy>(() => (trackedOnly.value ? 'tracked' : 'total'))
const myId = computed(() => sessionState.user?.id ?? null)
const days = computed(() =>
  ranking.value?.from_day && ranking.value.to_day
    ? `${formatDay(ranking.value.from_day)} to ${formatDay(ranking.value.to_day)} (UTC days)`
    : null,
)

async function load(): Promise<void> {
  const mine = ++generation
  error.value = null
  try {
    const found = await getRanking({ window: period.value, by: by.value, gameId: props.gameId })
    if (mine === generation) ranking.value = found
  } catch (thrown) {
    if (mine !== generation) return
    if (!isApiError(thrown)) throw thrown
    error.value = describeError(thrown)
  }
}

onMounted(load)
watch([period, trackedOnly, () => props.gameId], load)
</script>

<template>
  <section class="panel" aria-labelledby="ranking-title">
    <h2 id="ranking-title">{{ title }}</h2>
    <div class="ranking-controls">
      <div class="ranking-controls__window" role="group" aria-label="Period">
        <button
          type="button"
          class="btn"
          :class="{ 'btn--quiet': period !== 'week' }"
          :aria-pressed="period === 'week'"
          @click="period = 'week'"
        >
          This week
        </button>
        <button
          type="button"
          class="btn"
          :class="{ 'btn--quiet': period !== 'all_time' }"
          :aria-pressed="period === 'all_time'"
          @click="period = 'all_time'"
        >
          All time
        </button>
      </div>
      <label class="ranking-controls__tracked">
        <input v-model="trackedOnly" type="checkbox" />
        Tracked only
      </label>
    </div>

    <p v-if="error" class="alert" role="alert">
      {{ error }} <button type="button" class="btn btn--quiet" @click="load">Try again</button>
    </p>
    <p v-else-if="ranking === null" class="muted">Loading…</p>
    <template v-else>
      <p class="muted">
        <template v-if="days">{{ days }} · </template>
        <template v-else-if="ranking.window === 'week'">The last 7 days · </template>
        Updated at {{ formatDateTime(ranking.computed_at) }}
      </p>
      <p v-if="ranking.entries.length === 0" class="muted">Nobody is ranked in this period yet.</p>
      <div v-else class="table-wrap">
        <table class="table">
          <caption class="visually-hidden">
            {{ title }}
          </caption>
          <thead>
            <tr>
              <th scope="col">Rank</th>
              <th scope="col">Player</th>
              <th scope="col">{{ trackedOnly ? 'Tracked time' : 'Time' }}</th>
            </tr>
          </thead>
          <tbody>
            <RankingEntryRow
              v-for="entry in ranking.entries"
              :key="entry.user.id"
              :entry="entry"
              :own="entry.user.id === myId"
              :tracked="trackedOnly"
            />
          </tbody>
        </table>
      </div>
      <div v-if="ranking.me" class="table-wrap ranking-me">
        <table class="table">
          <caption>
            Your place
          </caption>
          <tbody>
            <RankingEntryRow :entry="ranking.me" own :tracked="trackedOnly" />
          </tbody>
        </table>
      </div>
    </template>
  </section>
</template>

<style scoped>
.ranking-controls {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.75rem 1.5rem;
}

.ranking-controls__window {
  display: flex;
  gap: 0.5rem;
}

.ranking-controls__tracked {
  display: inline-flex;
  align-items: center;
  gap: 0.5rem;
}

.ranking-me caption {
  padding: 0.375rem 0.75rem;
  color: var(--color-text-muted);
  text-align: left;
}

.table-wrap {
  overflow-x: auto;
}

.table {
  width: 100%;
  border-collapse: collapse;
}

.table th,
.table td {
  padding: 0.375rem 0.75rem;
  text-align: left;
}

.table th {
  border-bottom: 1px solid var(--color-text-muted);
  font-weight: 600;
}
</style>
