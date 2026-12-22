<script setup lang="ts">
// A ranking (ADR 0076, ADR 0078): overall, or of one verified game with `gameId`. The buttons choose the window
// (the last 7 days, UTC days, or all time), and a switch ranks by tracked time only. The list has at most
// 100 entries; the caller's own entry is marked, and shown below the list when it ranks lower.
import { EmptyState, SegmentedControl } from '@gtt/ui/components'
import TrophyIcon from '@gtt/ui/icons/trophy.svg?component'
import { computed, onMounted, ref, watch } from 'vue'
import type { Ranking, RankingBy, RankingWindow } from '../api/bindings'
import { isApiError } from '../api/client'
import { getRanking } from '../api/endpoints'
import { formatDateTime, formatDay } from '../format'
import { describeError } from '../messages'
import { sessionState } from '../stores/session'
import RankingEntryRow from './RankingEntryRow.vue'

const props = defineProps<{ gameId?: string | null; title: string }>()

const PERIODS: readonly { value: RankingWindow; label: string }[] = [
  { value: 'week', label: 'Last 7 days' },
  { value: 'all_time', label: 'All time' },
]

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
    <div class="panel-head">
      <h2 id="ranking-title">{{ title }}</h2>
      <SegmentedControl v-model="period" label="Period" :options="PERIODS" />
    </div>
    <label class="switch-row">
      <input v-model="trackedOnly" type="checkbox" role="switch" class="switch" />
      <span>Tracked only</span>
    </label>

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
      <EmptyState
        v-if="ranking.entries.length === 0 && !ranking.me"
        :icon="TrophyIcon"
        title="Nobody is ranked in this period yet."
      />
      <div v-else class="table-wrap">
        <table class="table">
          <caption class="visually-hidden">
            {{ title }}
          </caption>
          <thead>
            <tr>
              <th scope="col" class="ranking-rank">Rank</th>
              <th scope="col">Player</th>
              <th scope="col" class="ranking-time">{{ trackedOnly ? 'Tracked time' : 'Time' }}</th>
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
          <!-- The caller's own place, in the same table, so its columns line up with the list (audit W10). -->
          <tbody v-if="ranking.me" class="ranking-me">
            <tr>
              <th colspan="3" scope="rowgroup" class="ranking-me__title">Your place</th>
            </tr>
            <RankingEntryRow :entry="ranking.me" own :tracked="trackedOnly" />
          </tbody>
        </table>
      </div>
    </template>
  </section>
</template>

<style scoped>
.ranking-rank {
  width: 1%;
}

.ranking-time {
  width: 9rem;
}

@media (max-width: 47.99rem) {
  .ranking-time {
    width: 1%;
  }
}

.ranking-me__title {
  color: var(--color-text-muted);
  font-weight: 500;
}
</style>
