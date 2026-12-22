import { describe, expect, it } from 'vitest'
import { daysOf, layoutStack, OTHER, topGames, type DayPlay } from './layout'

const days = (count: number): DayPlay[] =>
  Array.from({ length: count }, (_, i) => ({
    date: new Date(Date.UTC(2026, 10, 1 + i)).toISOString().slice(0, 10),
    games: [{ user_game_id: 'a', seconds: 3600 }],
  })) as DayPlay[]

describe('the days of an answer', () => {
  it('hold the games with time, and the others as one that gets no color', () => {
    const result = daysOf({
      unit: 'day',
      games: [
        { user_game_id: 'a', seconds: 90 },
        { user_game_id: 'b', seconds: 60 },
      ],
      other_games: 2,
      buckets: [
        { from: '2026-12-01', to: '2026-12-01', values: [90, 0], other: 500 },
        { from: '2026-12-02', to: '2026-12-02', values: [0, 60], other: 0 },
      ],
    })
    expect(result).toEqual([
      {
        date: '2026-12-01',
        games: [
          { user_game_id: 'a', seconds: 90 },
          { user_game_id: OTHER, seconds: 500 },
        ],
      },
      { date: '2026-12-02', games: [{ user_game_id: 'b', seconds: 60 }] },
    ])
    expect(topGames(result)).toEqual(['a', 'b'])
  })
})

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
