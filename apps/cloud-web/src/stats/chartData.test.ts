// @vitest-environment node
import { describe, expect, it } from 'vitest'
import type { DailyStats } from '../api/bindings'
import { GAME_A, GAME_B, userGame } from '../test/fixtures'
import { hasPlaytime, toChartData } from './chartData'
import { describeStatsError } from './errors'
import { ApiError } from '../api/client'

const answer: DailyStats = {
  unit: 'week',
  games: [
    { user_game_id: GAME_A, seconds: 90 },
    { user_game_id: GAME_B, seconds: 0 },
  ],
  other_games: 2,
  buckets: [{ from: '2026-12-01', to: '2026-12-06', values: [90, 0], other: 500 }],
}

describe('the chart data of an answer', () => {
  it('turns seconds into milliseconds and names the games', () => {
    const data = toChartData(answer, [userGame()], '2026-12-22', 'sunday')
    expect(data).toEqual({
      unit: 'week',
      buckets: [{ from: '2026-12-01', to: '2026-12-06', values: [90_000, 0], other: 500_000 }],
      games: [
        { id: GAME_A, name: 'Hollow Knight' },
        { id: GAME_B, name: 'Unknown game' },
      ],
      otherGames: 2,
      today: '2026-12-22',
      weekStart: 'sunday',
    })
  })

  it('has playtime only when a bucket has some, in a game or in the others', () => {
    const empty = { from: '2026-12-01', to: '2026-12-01', values: [], other: 0 }
    const data = toChartData(answer, [], '2026-12-22', 'monday')
    expect(hasPlaytime(data)).toBe(true)
    expect(hasPlaytime({ ...data, buckets: [empty] })).toBe(false)
    expect(hasPlaytime({ ...data, buckets: [{ ...empty, other: 1 }] })).toBe(true)
  })
})

const say = (code: 'rate_limited' | 'request.timeout' | 'network') =>
  describeStatsError(new ApiError({ status: 0, code, message: 'x' }))

describe('the errors of the chart', () => {
  it('has its own words for the limits of the stats route', () => {
    expect(say('rate_limited')).toContain('busy')
    expect(say('request.timeout')).toContain('shorter range')
    expect(say('network')).toContain('Cannot reach the server')
  })
})
