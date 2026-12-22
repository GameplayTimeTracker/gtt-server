import { describe, expect, it } from 'vitest'
import { mountApp, setupApp } from '../test/app'
import { DOMWrapper } from '@vue/test-utils'
import { button, settle, text } from '../test/dom'
import { apiError, json, mockApi } from '../test/fetch'
import {
  BOB_ID,
  GAME_A,
  device,
  ranking,
  rankingEntry,
  serverInfo,
  social,
  sources,
  totals,
  userGame,
} from '../test/fixtures'

setupApp()

const ME = social()
const EVE = { id: '44444444-4444-4444-8444-444444444444', username: 'eve', display_name: null }
const base = () => ({
  'GET /api/v1/server-info': json(serverInfo()),
  'GET /api/v1/me': json(ME),
})

const trackedOnly = () =>
  new DOMWrapper(document.querySelector<HTMLInputElement>('input[type="checkbox"]')!)

const statsWindow = (players: number, total: number) => ({
  players,
  total_seconds: total,
  sources: sources(),
})

const queryOf = (call: { url: string }) => new URL(call.url, 'http://x').searchParams

describe('the rankings page', () => {
  it('shows the week with its days, the time of the computation and the rows', async () => {
    const api = mockApi({
      ...base(),
      'GET /api/v1/rankings': json(
        ranking({
          entries: [
            rankingEntry({ rank: 1 }),
            rankingEntry({ rank: 1, user: EVE, total_seconds: 6000 }),
            rankingEntry({ rank: 3, user: { id: ME.id, username: 'ada', display_name: null } }),
          ],
        }),
      ),
    })
    await mountApp('/rankings')
    const params = queryOf(api.to('GET /api/v1/rankings')[0]!)
    expect(params.get('window')).toBe('week')
    expect(params.get('by')).toBe('total')
    expect(params.get('game_id')).toBeNull()
    expect(text()).toContain('(UTC days)')
    expect(text()).toContain('Updated at')
    const rows = [...document.querySelectorAll('tbody tr')]
    expect(rows.map((r) => r.querySelector('td')?.textContent)).toEqual(['1', '1', '3'])
    expect(rows[0]!.textContent).toContain('Bob Builder')
    expect(rows[0]!.querySelector('a')?.getAttribute('href')).toBe(`/users/${BOB_ID}`)
    expect(rows[0]!.querySelector('.avatar')?.textContent).toBe('BB')
    expect(rows[0]!.querySelector('.source-total')?.getAttribute('title')).toContain(
      'Tracked 1 h 0 m',
    )
    // Only the caller's own row is marked.
    expect(rows.map((r) => r.textContent?.includes('You'))).toEqual([false, false, true])
    expect(rows[2]!.getAttribute('aria-current')).toBe('true')
  })

  it('shows the picture of a ranked player', async () => {
    const PIC = '55555555-5555-4555-8555-555555555555'
    mockApi({
      ...base(),
      'GET /api/v1/rankings': json(
        ranking({
          entries: [rankingEntry({ user: { id: BOB_ID, username: 'bob', avatar: PIC } })],
        }),
      ),
    })
    await mountApp('/rankings')
    expect(document.querySelector('tbody img.avatar')?.getAttribute('src')).toBe(
      `/api/v1/pictures/${PIC}/64`,
    )
  })

  it('switches to all time and to tracked only, and asks again', async () => {
    const api = mockApi({ ...base(), 'GET /api/v1/rankings': json(ranking()) })
    await mountApp('/rankings')
    expect(button('Last 7 days').attributes('aria-pressed')).toBe('true')
    await button('All time').trigger('click')
    await settle()
    expect(button('All time').attributes('aria-pressed')).toBe('true')
    await trackedOnly().setValue(true)
    await settle()
    const calls = api.to('GET /api/v1/rankings').map(queryOf)
    expect(calls).toHaveLength(3)
    expect(calls[1]!.get('window')).toBe('all_time')
    expect(calls[2]!.get('window')).toBe('all_time')
    expect(calls[2]!.get('by')).toBe('tracked')
  })

  it('shows the tracked time when it ranks by tracked time', async () => {
    mockApi({
      ...base(),
      'GET /api/v1/rankings': json(
        ranking({ by: 'tracked', entries: [rankingEntry({ sources: sources({ tracked: 120 }) })] }),
      ),
    })
    await mountApp('/rankings')
    await trackedOnly().setValue(true)
    await settle()
    expect(document.querySelector('tbody .source-total')?.textContent).toContain('2 m')
    expect(text()).toContain('Tracked time')
  })

  it('shows the caller below the list when they rank lower', async () => {
    mockApi({
      ...base(),
      'GET /api/v1/rankings': json(
        ranking({
          me: rankingEntry({
            rank: 140,
            user: { id: ME.id, username: 'ada', display_name: null },
          }),
        }),
      ),
    })
    await mountApp('/rankings')
    const below = document.querySelector('.ranking-me')!
    expect(below.textContent).toContain('Your place')
    expect(below.textContent).toContain('140')
    expect(below.textContent).toContain('You')
  })

  it('shows an empty state', async () => {
    mockApi({ ...base(), 'GET /api/v1/rankings': json(ranking({ entries: [] })) })
    await mountApp('/rankings')
    expect(text()).toContain('Nobody is ranked in this period yet.')
    expect(document.querySelector('table')).toBeNull()
  })

  it('shows no days for all time', async () => {
    mockApi({
      ...base(),
      'GET /api/v1/rankings': json(ranking({ window: 'all_time', from_day: null, to_day: null })),
    })
    await mountApp('/rankings')
    expect(text()).not.toContain('UTC days')
    expect(text()).toContain('Updated at')
  })

  it('shows an error with a retry', async () => {
    const api = mockApi({ ...base(), 'GET /api/v1/rankings': apiError('internal', 500) })
    await mountApp('/rankings')
    expect(document.querySelector('[role="alert"]')?.textContent).toContain(
      'The server had an error',
    )
    api.set('GET /api/v1/rankings', json(ranking()))
    await button('Try again').trigger('click')
    await settle()
    expect(document.querySelectorAll('tbody tr')).toHaveLength(1)
  })
})

describe('the game page with shared stats', () => {
  const CATALOG = 'cccccccc-cccc-4ccc-8ccc-cccccccccccc'
  const game = (over = {}) => ({
    ...base(),
    [`GET /api/v1/user-games/${GAME_A}`]: json({
      user_game: userGame(over),
      totals: totals(),
    }),
    'GET /api/v1/devices': json([device()]),
    'GET /api/v1/sessions': json({ sessions: [] }),
    [`GET /api/v1/games/${CATALOG}/stats`]: json({
      game: { game_id: CATALOG, name: 'Hollow Knight', verified: true },
      week: statsWindow(3, 7200),
      all_time: statsWindow(5, 36000),
    }),
    'GET /api/v1/rankings': json(ranking()),
  })

  it('shows the players and the time, and the ranking of the game, for a verified game', async () => {
    const api = mockApi(game())
    await mountApp(`/games/${GAME_A}`)
    const sums = [...document.querySelectorAll('dl.totals > div')].map((e) =>
      [...e.children].map((c) => c.textContent),
    )
    expect(sums).toContainEqual(['Last 7 days, 3 players', '2 h 0 m'])
    expect(sums).toContainEqual(['All time, 5 players', '10 h 0 m'])
    const params = queryOf(api.to('GET /api/v1/rankings')[0]!)
    expect(params.get('game_id')).toBe(CATALOG)
    expect(document.querySelectorAll('tbody tr').length).toBeGreaterThan(0)
    expect(text()).toContain('Ranking')
  })

  it('shows nothing of it for a game that is not verified', async () => {
    const api = mockApi(game({ verified: false }))
    await mountApp(`/games/${GAME_A}`)
    expect(text()).not.toContain('On this server')
    expect(api.to(`GET /api/v1/games/${CATALOG}/stats`)).toHaveLength(0)
    expect(api.to('GET /api/v1/rankings')).toHaveLength(0)
  })

  it('shows nothing of it for a game that is not identified', async () => {
    const api = mockApi(game({ game_id: null, verified: false }))
    await mountApp(`/games/${GAME_A}`)
    expect(text()).not.toContain('On this server')
    expect(api.to('GET /api/v1/rankings')).toHaveLength(0)
  })

  it('shows an error for the stats and keeps the page', async () => {
    mockApi({ ...game(), [`GET /api/v1/games/${CATALOG}/stats`]: apiError('not_found', 404) })
    await mountApp(`/games/${GAME_A}`)
    expect(document.querySelector('h1')?.textContent).toBe('Hollow Knight')
    expect(text()).toContain('On this server')
  })
})
