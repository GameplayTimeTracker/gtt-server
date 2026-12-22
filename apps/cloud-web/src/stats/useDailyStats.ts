// The playtime of one range (`GET /stats/daily`). Only the answer to the newest question counts.
import type { CivilDate, WeekStart } from '@gtt/ui/chart'
import { ref, shallowRef, watch } from 'vue'
import type { DailyStats, StatsUnit } from '../api/bindings'
import { isApiError } from '../api/client'
import { getDailyStats } from '../api/endpoints'
import { browserTimeZone } from '../format'
import { describeStatsError } from './errors'

export interface DailyQuery {
  from: CivilDate
  to: CivilDate
  unit: StatsUnit
  weekStart: WeekStart
}

export function useDailyStats(query: () => DailyQuery) {
  /** The answer with its question. While another range loads, it is still the one before. */
  const daily = shallowRef<(DailyQuery & { answer: DailyStats }) | null>(null)
  const error = ref<string | null>(null)
  let newest = 0

  async function reload(): Promise<void> {
    const mine = ++newest
    const asked = query()
    error.value = null
    try {
      const answer = await getDailyStats(
        asked.from,
        asked.to,
        browserTimeZone(),
        asked.unit,
        asked.weekStart,
      )
      if (mine === newest) daily.value = { ...asked, answer }
    } catch (thrown) {
      if (!isApiError(thrown)) throw thrown
      if (mine !== newest) return
      // Another range has nothing to show.
      daily.value = null
      error.value = describeStatsError(thrown)
    }
  }

  // The week start is fixed, and the unit follows from the range.
  watch(
    () => `${query().from} ${query().to}`,
    () => void reload(),
    { immediate: true },
  )

  return { daily, error, reload }
}
