import { describe, expect, it } from 'vitest'
import { mountApp, setupApp } from '../test/app'
import { settle } from '../test/dom'
import { json, mockApi } from '../test/fetch'
import {
  BOB_ID,
  GAME_A,
  GAME_B,
  device,
  publicProfile,
  serverInfo,
  social,
  totals,
  userGame,
} from '../test/fixtures'
import GameIcon from '../components/GameIcon.vue'
import { mount } from '@vue/test-utils'
import { loadServerInfo } from '../stores/serverInfo'

setupApp()

const games = () => ({
  'GET /api/v1/me': json(social()),
  'GET /api/v1/user-games': json([
    userGame(),
    userGame({ id: GAME_B, display_name: 'Celeste', game_id: null, sgdb_id: null }),
  ]),
  'GET /api/v1/stats/games': json([{ user_game_id: GAME_A, totals: totals() }]),
})

const srcs = (root: ParentNode = document) =>
  [...root.querySelectorAll('img')].map((i) => i.getAttribute('src'))

describe('SGDB icons', () => {
  it('show in the games list with the initial, in the same size, for a game without an ID', async () => {
    mockApi({ ...games(), 'GET /api/v1/server-info': json(serverInfo({ sgdb_proxy: true })) })
    await mountApp('/games')
    const rows = [...document.querySelectorAll('.rows .row')]
    const icon = rows[0]!.querySelector('img')!
    expect(icon.getAttribute('src')).toBe('/api/v1/sgdb/games/123/image?kind=icon')
    expect(icon.getAttribute('loading')).toBe('lazy')
    expect(icon.getAttribute('alt')).toBe('')
    // The second game has no ID: the initial of the same size, no request.
    expect(rows[1]!.querySelector('img')).toBeNull()
    expect(rows[1]!.querySelector('.game-icon--initial')).not.toBeNull()
    expect(rows[1]!.querySelector<HTMLElement>('.game-icon--initial')!.style.width).toBe(
      icon.style.width,
    )
  })

  it('leave the initial when the server has no SGDB proxy', async () => {
    mockApi({ ...games(), 'GET /api/v1/server-info': json(serverInfo({ sgdb_proxy: false })) })
    await mountApp('/games')
    expect(srcs()).toEqual([])
    expect(document.querySelectorAll('.rows .game-icon--initial')).toHaveLength(2)
  })

  it('leave the initial when the image fails', async () => {
    mockApi({ ...games(), 'GET /api/v1/server-info': json(serverInfo({ sgdb_proxy: true })) })
    await mountApp('/games')
    document.querySelector('.rows img')!.dispatchEvent(new Event('error'))
    await settle()
    expect(document.querySelector('.rows img')).toBeNull()
    expect(document.querySelectorAll('.rows .game-icon--initial')).toHaveLength(2)
  })

  it('show next to the games of a profile', async () => {
    mockApi({
      'GET /api/v1/server-info': json(serverInfo({ sgdb_proxy: true })),
      'GET /api/v1/me': json(social()),
      [`GET /api/v1/users/${BOB_ID}`]: json(
        publicProfile({
          games: [
            {
              ...publicProfile().games[0]!,
              game: { ...publicProfile().games[0]!.game, sgdb_id: 7 },
            },
          ],
        }),
      ),
    })
    await mountApp(`/users/${BOB_ID}`)
    expect(srcs(document.querySelector('tbody')!)).toEqual(['/api/v1/sgdb/games/7/image?kind=icon'])
  })

  it('work as a component with and without the proxy', async () => {
    mockApi({ 'GET /api/v1/server-info': json(serverInfo({ sgdb_proxy: true })) })
    await loadServerInfo()
    expect(
      mount(GameIcon, { props: { name: 'Hades', sgdbId: 5, size: 24 } })
        .get('img')
        .attributes('src'),
    ).toBe('/api/v1/sgdb/games/5/image?kind=icon')
    expect(
      mount(GameIcon, { props: { name: 'Hades', sgdbId: null } })
        .find('img')
        .exists(),
    ).toBe(false)
  })
})

const page = (proxy: boolean, sgdb: number | null) => ({
  'GET /api/v1/server-info': json(serverInfo({ sgdb_proxy: proxy })),
  'GET /api/v1/me': json(social()),
  [`GET /api/v1/user-games/${GAME_A}`]: json({
    user_game: userGame({ sgdb_id: sgdb }),
    totals: totals(),
  }),
  'GET /api/v1/devices': json([device()]),
  'GET /api/v1/sessions': json({ sessions: [] }),
})

describe('the SGDB banner of the game page', () => {
  it('shows the hero and the icon of the game', async () => {
    mockApi(page(true, 123))
    await mountApp(`/games/${GAME_A}`)
    expect(document.querySelector('.game-hero')?.getAttribute('src')).toBe(
      '/api/v1/sgdb/games/123/image?kind=hero',
    )
    expect(document.querySelector('.page-head__title img')?.getAttribute('src')).toBe(
      '/api/v1/sgdb/games/123/image?kind=icon',
    )
  })

  it('shows no banner without the proxy or without an ID, or when the image fails', async () => {
    mockApi(page(false, 123))
    await mountApp(`/games/${GAME_A}`)
    expect(document.querySelector('.game-hero')).toBeNull()
  })

  it('shows no banner without an ID', async () => {
    mockApi(page(true, null))
    await mountApp(`/games/${GAME_A}`)
    expect(document.querySelector('.game-hero')).toBeNull()
  })

  it('hides the banner when the image fails', async () => {
    mockApi(page(true, 123))
    await mountApp(`/games/${GAME_A}`)
    document.querySelector('.game-hero')!.dispatchEvent(new Event('error'))
    await settle()
    expect(document.querySelector('.game-hero')).toBeNull()
  })
})
