// The geometry of the stacked daily chart (ADR 0023). Pure functions: days in, numbers out. The component copies them
// into SVG attributes, so nothing here reads the DOM or a theme.
import type { DailyStats, GameSeconds } from '../api/bindings'

/** How many games get a color of their own. The rest are summed into one "Other" series. */
export const SERIES_COLORS = 4
export const OTHER = 'other'

export const CHART_WIDTH = 720
export const CHART_HEIGHT = 280
const MARGIN = { top: 12, right: 16, bottom: 32, left: 56 }
const BAR_FILL = 0.75
const BAR_MAX_WIDTH = 48
const MAX_TICKS = 4
const STEPS_MIN = [1, 2, 5, 10, 15, 20, 30, 60, 120, 180, 240, 360, 480, 720, 1440]

/** One day of the chart: its games with time, and `OTHER` for those that the server names no more. */
export interface DayPlay {
  date: string
  games: GameSeconds[]
}

/** The days of an answer in the unit `day`. */
export function daysOf(stats: DailyStats): DayPlay[] {
  return stats.buckets.map((bucket) => ({
    date: bucket.from,
    games: [
      ...stats.games.map((g, i) => ({
        user_game_id: g.user_game_id,
        seconds: bucket.values[i] ?? 0,
      })),
      { user_game_id: OTHER, seconds: bucket.other },
    ].filter((g) => g.seconds > 0),
  }))
}

/** The game IDs that get a color: the most played of the range first. */
export function topGames(days: readonly DayPlay[]): string[] {
  const sums = new Map<string, number>()
  for (const day of days) {
    for (const g of day.games) sums.set(g.user_game_id, (sums.get(g.user_game_id) ?? 0) + g.seconds)
  }
  sums.delete(OTHER)
  return [...sums.entries()]
    .toSorted((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
    .slice(0, SERIES_COLORS)
    .map(([id]) => id)
}

/** The y axis: whole minutes or whole hours, at most four steps above zero. `max` is in seconds. */
export function niceAxis(maxSeconds: number): {
  max: number
  ticks: { value: number; label: string }[]
} {
  const wanted = maxSeconds > 0 ? maxSeconds / 60 : 60
  const step =
    STEPS_MIN.find((s) => Math.ceil(wanted / s) <= MAX_TICKS) ??
    Math.ceil(wanted / MAX_TICKS / 60) * 60
  const count = Math.ceil(wanted / step)
  const ticks = Array.from({ length: count + 1 }, (_, i) => {
    const minutes = i * step
    const label = i === 0 ? '0' : step >= 60 ? `${minutes / 60} h` : `${minutes} m`
    return { value: minutes * 60, label }
  })
  return { max: count * step * 60, ticks }
}

export interface Segment {
  /** The index of the series: a color slot, or `SERIES_COLORS` for "Other". */
  series: number
  seconds: number
  y: number
  height: number
}

export interface DayBar {
  date: string
  total: number
  x: number
  width: number
  slotX: number
  slotWidth: number
  segments: Segment[]
}

const round = (v: number): number => Math.round(v * 100) / 100

/** The room that a date under the chart needs. */
const LABEL_WIDTH = 78
/** The steps between the dates: each day, then whole weeks, so the labels fall on the same weekday. */
const LABEL_STEPS = [1, 2, 7, 14, 28, 42]
/** A single week has no two equal weekdays. */
const LABEL_STEPS_WEEK = [1, 2, 3]

/**
 * `width` is the width of the chart on the page, in CSS pixels. The SVG is drawn in that width, not scaled to it, so
 * the text keeps its size on a phone (audit W1).
 */
export function layoutStack(days: readonly DayPlay[], top: readonly string[], width = CHART_WIDTH) {
  const plot = {
    left: MARGIN.left,
    top: MARGIN.top,
    right: width - MARGIN.right,
    bottom: CHART_HEIGHT - MARGIN.bottom,
  }
  const plotHeight = plot.bottom - plot.top
  const slotWidth = days.length === 0 ? 0 : (plot.right - plot.left) / days.length
  const barWidth = Math.min(slotWidth * BAR_FILL, BAR_MAX_WIDTH)

  const perSeries = days.map((day) => {
    const seconds = Array.from({ length: SERIES_COLORS + 1 }, () => 0)
    for (const g of day.games) {
      const i = top.indexOf(g.user_game_id)
      seconds[i === -1 ? SERIES_COLORS : i]! += Math.max(0, g.seconds)
    }
    return seconds
  })
  const totals = perSeries.map((s) => s.reduce((a, b) => a + b, 0))
  const axis = niceAxis(Math.max(0, ...totals))

  const bars = days.map((day, i): DayBar => {
    const slotX = plot.left + i * slotWidth
    let y = plot.bottom
    const segments: Segment[] = []
    perSeries[i]!.forEach((seconds, series) => {
      if (seconds <= 0) return
      const height = (seconds / axis.max) * plotHeight
      y -= height
      segments.push({ series, seconds, y: round(y), height: round(height) })
    })
    return {
      date: day.date,
      total: totals[i]!,
      x: round(slotX + (slotWidth - barWidth) / 2),
      width: round(barWidth),
      slotX: round(slotX),
      slotWidth: round(slotWidth),
      segments,
    }
  })

  const yLabels = axis.ticks.map((t) => ({
    ...t,
    y: round(plot.bottom - (t.value / axis.max) * plotHeight),
  }))
  // The smallest step at which the labels do not touch.
  const steps = days.length <= 7 ? LABEL_STEPS_WEEK : LABEL_STEPS
  const every = steps.find((step) => step * slotWidth >= LABEL_WIDTH) ?? steps.at(-1)!
  const xLabels = bars
    .map((bar, i) => ({ date: bar.date, x: round(bar.slotX + slotWidth / 2), i }))
    .filter((l) => l.i % every === 0)
    // The text stays inside the chart: a date at the edge moves in, and its mark stays under the bar.
    .map((l) => ({ ...l, textX: Math.min(l.x, width - LABEL_WIDTH / 2) }))

  return { plot, axis, bars, yLabels, xLabels, plotHeight, tick: 4 }
}
