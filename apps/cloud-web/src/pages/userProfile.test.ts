import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { mountApp, setupApp } from '../test/app'
import { link, settle, text } from '../test/dom'
import { apiError, json, mockApi } from '../test/fetch'
import { BOB_ID, publicProfile, serverInfo, social } from '../test/fixtures'
import { FakeSource, live, stubPresenceGlobals } from '../test/presence'
import { resetSharedPresenceStream } from '../presence/stream'

setupApp()

const ME = social()
const base = () => ({
  'GET /api/v1/server-info': json(serverInfo()),
  'GET /api/v1/me': json(ME),
})

beforeEach(() => {
  localStorage.clear()
  resetSharedPresenceStream()
  stubPresenceGlobals()
})
afterEach(() => vi.useRealTimers())

describe('the profile of a user', () => {
  it('shows the name, the time on the server, the totals with their breakdown and the games', async () => {
    mockApi({ ...base(), [`GET /api/v1/users/${BOB_ID}`]: json(publicProfile()) })
    await mountApp(`/users/${BOB_ID}`)
    expect(document.querySelector('h1')?.textContent).toBe('Bob Builder')
    expect(document.querySelector('.page .avatar')?.textContent).toBe('BB')
    expect(text()).toContain('@bob')
    expect(text()).toContain('Member since')
    expect(text()).toContain('Not playing right now.')
    const facts = [...document.querySelectorAll('dl.totals dt, dl.totals dd')].map((e) =>
      e.textContent?.trim(),
    )
    expect(facts[0]).toBe('Last 7 days')
    expect(facts[1]).toContain('1 h 40 m')
    expect(facts[2]).toBe('All time')
    expect(facts[3]).toContain('2 h 0 m')
    // The breakdown is the tooltip and text for screen readers.
    const weekTotal = document.querySelector('dl.totals .source-total')!
    expect(weekTotal.getAttribute('title')).toBe(
      'Tracked 1 h 0 m, manual 10 m, imported 30 m, imported offset 0 m',
    )
    expect(weekTotal.querySelector('.visually-hidden')?.textContent).toContain('Tracked 1 h 0 m')
    const allTime = document.querySelectorAll('dl.totals .source-total')[1]!
    expect(allTime.getAttribute('title')).toContain('imported offset 20 m')
    // The games.
    const cells = [...document.querySelectorAll('tbody tr td')].map((c) => c.textContent?.trim())
    expect(document.querySelector('tbody tr td .game-cell')?.lastChild?.textContent?.trim()).toBe(
      'Hades',
    )
    expect(cells[1]).toContain('1 h 40 m')
    expect(cells[2]).toContain('2 h 0 m')
    expect(document.querySelector('.notice')).toBeNull()
  })

  it('shows now playing from the profile, then from the stream', async () => {
    const playing = live({ user: { id: BOB_ID, username: 'bob', display_name: 'Bob Builder' } })
    mockApi({
      ...base(),
      [`GET /api/v1/users/${BOB_ID}`]: json(publicProfile({ now_playing: [playing] })),
    })
    await mountApp(`/users/${BOB_ID}`)
    expect(text()).toContain('Hades')
    expect(document.querySelectorAll('.now-playing')).toHaveLength(1)
    // The stream sends a list in which the user no longer plays, and one in which another user plays.
    FakeSource.open[0]!.emit('snapshot', {
      entries: [live({ id: 'x', user: { id: 'other', username: 'eve', display_name: null } })],
    })
    await settle()
    expect(document.querySelectorAll('.now-playing')).toHaveLength(0)
    expect(text()).toContain('Not playing right now.')
    FakeSource.open[0]!.emit('start', playing)
    await settle()
    expect(document.querySelectorAll('.now-playing')).toHaveLength(1)
  })

  it('names a user without a display name by the username', async () => {
    mockApi({
      ...base(),
      [`GET /api/v1/users/${BOB_ID}`]: json(
        publicProfile({ user: { id: BOB_ID, username: 'bob', display_name: null }, games: [] }),
      ),
    })
    await mountApp(`/users/${BOB_ID}`)
    expect(document.querySelector('h1')?.textContent).toBe('bob')
    expect(text()).toContain('No games with public time yet.')
  })

  it('shows the not-found page for an unknown or hidden user', async () => {
    mockApi({ ...base(), [`GET /api/v1/users/${BOB_ID}`]: apiError('not_found', 404) })
    await mountApp(`/users/${BOB_ID}`)
    expect(document.querySelector('h1')?.textContent).toBe('Page not found')
  })

  it('tells the user on their own hidden profile, with a link to the privacy page', async () => {
    mockApi({
      ...base(),
      [`GET /api/v1/users/${ME.id}`]: json(
        publicProfile({
          user: { id: ME.id, username: 'ada', display_name: null },
          visible_to_others: false,
        }),
      ),
    })
    await mountApp(`/users/${ME.id}`)
    expect(document.querySelector('.notice')?.textContent).toContain('Other people cannot see')
    expect(link('privacy page').attributes('href')).toBe('/privacy')
  })

  it('shows a load error with a retry', async () => {
    mockApi({ ...base(), [`GET /api/v1/users/${BOB_ID}`]: apiError('internal', 500) })
    await mountApp(`/users/${BOB_ID}`)
    expect(document.querySelector('[role="alert"]')?.textContent).toContain(
      'The server had an error',
    )
  })
})
