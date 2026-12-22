<script setup lang="ts">
// Stats (frontend.md § Cloud web UI): the playtime chart of one range, as bars or lines, split per game, and the
// all-time totals per game. The server splits the days in the time zone that the browser sends (ADR 0022, ADR 0098)
// and the chart is the shared one (ADR 0099). Read-only; nothing about the view is stored.
import {
  civilDateOf,
  formatRange,
  PlaytimeChart,
  RANGE_KINDS,
  unitForRange,
  type ChartType,
} from '@gtt/ui/chart'
import { EmptyState, SegmentedControl } from '@gtt/ui/components'
import ChartIcon from '@gtt/ui/icons/chart.svg?component'
import DownloadIcon from '@gtt/ui/icons/download.svg?component'
import GamepadIcon from '@gtt/ui/icons/gamepad.svg?component'
import { computed, onMounted, ref, useId, watch } from 'vue'
import type { GameTotals, UserGame } from '../api/bindings'
import { isApiError } from '../api/client'
import { getGameTotals, listUserGames } from '../api/endpoints'
import GameIcon from '../components/GameIcon.vue'
import PageHeading from '../components/PageHeading.vue'
import { useNow } from '../composables/useNow'
import { browserTimeZone, formatDuration } from '../format'
import { describeError } from '../messages'
import { hasPlaytime, toChartData } from '../stats/chartData'
import { useDailyStats } from '../stats/useDailyStats'
import { usePicture } from '../stats/usePicture'
import { useRange, type PageRangeKind } from '../stats/useRange'
import { browserWeekStart } from '../stats/weekStart'

const KIND_LABELS: Record<PageRangeKind, string> = {
  week: 'Week',
  month: 'Month',
  year: 'Year',
  custom: 'Custom',
}
const KIND_OPTIONS = ([...RANGE_KINDS, 'custom'] as const).map((value) => ({
  value,
  label: KIND_LABELS[value],
}))
const TYPE_OPTIONS = [
  { value: 'bar', label: 'Bar' },
  { value: 'line', label: 'Line' },
] as const

const ids = { from: useId(), to: useId(), problem: useId() }
const weekStart = browserWeekStart()
const now = useNow()
/** The date now in the browser's zone. */
const today = computed(() => civilDateOf(now.value, browserTimeZone()))
const { kind, setKind, range, from, to, problem, step, showToday, atToday, isNewest } = useRange(
  today,
  weekStart,
)
const selectedKind = computed({ get: () => kind.value, set: setKind })
const rangeText = computed(() => formatRange(range.value))
/** What the step buttons move by. */
const stepName = computed(() => (kind.value === 'custom' ? 'range' : kind.value))
const type = ref<ChartType>('bar')
const unit = computed(() => unitForRange(range.value.from, range.value.to))

const {
  daily,
  error: dailyError,
  reload: reloadDaily,
} = useDailyStats(() => ({ ...range.value, unit: unit.value, weekStart }))

/** `null` until the first answer. The chart needs the names, so it waits for them. */
const games = ref<UserGame[] | null>(null)
const totals = ref<GameTotals[] | null>(null)
const listError = ref<string | null>(null)

async function loadLists(): Promise<void> {
  listError.value = null
  try {
    const [list, perGameTotals] = await Promise.all([
      listUserGames(),
      getGameTotals(browserTimeZone()),
    ])
    games.value = list
    totals.value = perGameTotals
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    listError.value = describeError(thrown)
  }
}
onMounted(loadLists)

const chartData = computed(() => {
  const shown = daily.value
  if (shown === null || (games.value === null && listError.value === null)) return null
  return toChartData(shown.answer, games.value ?? [], today.value, shown.weekStart)
})
const played = computed(() => chartData.value !== null && hasPlaytime(chartData.value))
/** The range of the answer on the screen, which can be an older one while a new one loads. */
const shownRange = computed(() => (daily.value ? formatRange(daily.value) : rangeText.value))

const chart = ref<InstanceType<typeof PlaytimeChart> | null>(null)
const { saving, error: pictureError, save } = usePicture()

function saveImage(): void {
  const shown = daily.value
  const component = chart.value
  if (shown === null || component === null) return
  void save(() => component.toPng(), shown.from, shown.to)
}
// What was said about a picture is about the chart that was there.
watch([range, type], () => (pictureError.value = null))

const perGame = computed(() =>
  (totals.value ?? [])
    .map((t) => {
      const game = games.value?.find((g) => g.id === t.user_game_id)
      return {
        id: t.user_game_id,
        name: game?.display_name ?? 'Unknown game',
        sgdbId: game?.sgdb_id ?? null,
        seconds: t.totals.total_seconds,
      }
    })
    .toSorted((a, b) => b.seconds - a.seconds || a.name.localeCompare(b.name)),
)
</script>

<template>
  <section class="page">
    <PageHeading>Stats</PageHeading>

    <section class="panel" aria-labelledby="daily-title">
      <div class="panel-head">
        <h2 id="daily-title">Playtime per {{ chartData?.unit ?? unit }}</h2>
        <SegmentedControl v-model="selectedKind" label="Range" :options="KIND_OPTIONS" />
      </div>

      <div class="move" role="group" aria-label="Move through time">
        <p class="move__range" role="status">{{ rangeText }}</p>
        <button type="button" class="btn btn--quiet move__previous" @click="step(-1)">
          <span>Previous <span class="move__unit">{{ stepName }}</span></span>
        </button>
        <button
          type="button"
          class="btn btn--quiet move__next"
          :disabled="isNewest"
          @click="step(1)"
        >
          <span>Next <span class="move__unit">{{ stepName }}</span></span>
        </button>
        <button
          type="button"
          class="btn btn--quiet move__today"
          :disabled="atToday"
          @click="showToday"
        >
          Today
        </button>
      </div>

      <div v-if="kind === 'custom'" class="dates">
        <div class="field">
          <label class="field__label" :for="ids.from">From</label>
          <input
            :id="ids.from"
            v-model="from"
            type="date"
            class="input"
            :aria-invalid="problem !== null"
            :aria-describedby="problem ? ids.problem : undefined"
          />
        </div>
        <div class="field">
          <label class="field__label" :for="ids.to">To</label>
          <input
            :id="ids.to"
            v-model="to"
            type="date"
            class="input"
            :aria-invalid="problem !== null"
            :aria-describedby="problem ? ids.problem : undefined"
          />
        </div>
      </div>
      <p v-if="problem" :id="ids.problem" class="alert" role="alert">{{ problem }}</p>

      <div class="panel-head">
        <SegmentedControl v-model="type" label="Chart type" :options="TYPE_OPTIONS" />
        <button
          type="button"
          class="btn btn--quiet"
          :disabled="saving || !played"
          @click="saveImage"
        >
          <DownloadIcon class="icon" />
          Save as image
        </button>
      </div>
      <p v-if="pictureError" class="alert" role="alert">{{ pictureError }}</p>

      <p v-if="dailyError" class="alert" role="alert">
        {{ dailyError }}
        <button type="button" class="btn btn--quiet" @click="reloadDaily">Try again</button>
      </p>
      <!-- No playtime in the range: the empty state, not an empty chart (ADR 0093). -->
      <EmptyState
        v-else-if="chartData && !played"
        :icon="ChartIcon"
        :title="`No playtime in ${shownRange}`"
      >
        Choose another range.
      </EmptyState>
      <PlaytimeChart v-else-if="chartData" ref="chart" :data="chartData" :type="type" />
      <p v-else class="muted" role="status">Loading…</p>
    </section>

    <section class="panel" aria-labelledby="games-title">
      <h2 id="games-title">All time, per game</h2>
      <p v-if="listError" class="alert" role="alert">
        {{ listError }}
        <button type="button" class="btn btn--quiet" @click="loadLists">Try again</button>
      </p>
      <p v-else-if="totals === null" class="muted">Loading…</p>
      <EmptyState v-else-if="perGame.length === 0" :icon="GamepadIcon" title="No games yet.">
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

<style scoped>
.move {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

.move__range {
  order: 1;
  min-width: 14rem;
  margin: 0;
  text-align: center;
  font-weight: 600;
}

.move__next {
  order: 2;
}

.move__today {
  order: 3;
}

.dates {
  display: flex;
  flex-wrap: wrap;
  gap: 0.75rem 1.5rem;
}

/* A phone has no room for the range between its buttons: it takes a line of its own, above them. The buttons show no
   unit there, which stays in their names for a screen reader. */
@media (max-width: 47.99rem) {
  .move {
    display: grid;
    grid-template-columns: repeat(3, 1fr);
  }

  .move__unit {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
  }

  .move__range {
    order: -1;
    grid-column: 1 / -1;
    min-width: 0;
  }

  .dates {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(9rem, 100%), 1fr));
    gap: 0.75rem;
  }
}
</style>
