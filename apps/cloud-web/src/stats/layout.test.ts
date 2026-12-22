import { describe, expect, it } from 'vitest'
import type { DailyStatsDay } from '../api/bindings'
import { layoutStack } from './layout'

const days = (count: number): DailyStatsDay[] =>
  Array.from({ length: count }, (_, i) => ({
    date: new Date(Date.UTC(2026, 10, 1 + i)).toISOString().slice(0, 10),
    games: [{ user_game_id: 'a', seconds: 3600 }],
  })) as DailyStatsDay[]

describe('the layout of the stats chart', () => {
  it.each([260, 324, 720, 960])('keeps its dates apart and inside a width of %i', (width) => {
    for (const count of [7, 30, 90]) {
      const { xLabels } = layoutStack(days(count), ['a'], width)
      expect(xLabels.length).toBeGreaterThan(1)
      const gaps = xLabels.slice(1).map((label, i) => label.x - xLabels[i]!.x)
      expect(Math.min(...gaps)).toBeGreaterThanOrEqual(78)
      expect(Math.max(...xLabels.map((label) => label.textX)) + 39).toBeLessThanOrEqual(width)
    }
  })

  it('draws in the given width', () => {
    const { bars, plot } = layoutStack(days(7), ['a'], 324)
    const last = bars.at(-1)!
    expect(plot.right).toBe(308)
    expect(last.x + last.width).toBeLessThanOrEqual(plot.right)
  })
})
