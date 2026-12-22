// The server's answer of the daily stats (ADR 0098) as the shared chart takes it: whole seconds become milliseconds,
// and the games get their names.
import type { ChartData, CivilDate, WeekStart } from '@gtt/ui/chart'
import type { DailyStats, UserGame } from '../api/bindings'

export function toChartData(
  answer: DailyStats,
  games: readonly UserGame[],
  today: CivilDate,
  weekStart: WeekStart,
): ChartData {
  const names = new Map(games.map((game) => [game.id, game.display_name]))
  return {
    unit: answer.unit,
    buckets: answer.buckets.map((bucket) => ({
      from: bucket.from,
      to: bucket.to,
      values: bucket.values.map((seconds) => seconds * 1000),
      other: bucket.other * 1000,
    })),
    games: answer.games.map(({ user_game_id: id }) => ({
      id,
      name: names.get(id) ?? 'Unknown game',
    })),
    otherGames: answer.other_games,
    today,
    weekStart,
  }
}

export const hasPlaytime = (data: ChartData): boolean =>
  data.buckets.some((bucket) => bucket.other > 0 || bucket.values.some((ms) => ms > 0))
