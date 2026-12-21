import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { mountApp, setupApp, where } from '../test/app'
import { settle, text } from '../test/dom'
import { apiError, json, mockApi } from '../test/fetch'
import { serverInfo, social, user } from '../test/fixtures'
import { FakeSource, live, stubPresenceGlobals } from '../test/presence'
import { resetSharedPresenceStream } from '../presence/stream'

setupApp()

const NOW = Date.parse('2026-12-20T12:00:00Z')
const BOB = live({ id: 'l1', started_at: '2026-12-20T10:00:00Z' })
const EVE = live({
  id: 'l2',
  user: { id: '44444444-4444-4444-8444-444444444444', username: 'eve', display_name: null },
  game: { game_id: 'g2', name: 'Celeste', verified: false },
  started_at: '2026-12-20T11:30:00Z',
})

const base = () => ({
  'GET /api/v1/server-info': json(serverInfo()),
  'GET /api/v1/me': json(social()),
  'GET /api/v1/presence': json({ entries: [EVE, BOB] }),
})

beforeEach(() => {
  localStorage.clear()
  resetSharedPresenceStream()
  stubPresenceGlobals()
  vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'], now: NOW })
})
afterEach(() => vi.useRealTimers())

const rows = () => [...document.querySelectorAll('.now-playing')].map((r) => r.textContent ?? '')

describe('the now playing page', () => {
  it('goes to the profile without the permission, and hides the navigation entry', async () => {
    mockApi({ ...base(), 'GET /api/v1/me': json(user()), 'GET /api/v1/me/sessions': json([]) })
    await mountApp('/feed')
    expect(where()).toBe('/profile')
    expect(document.querySelector('nav a[href="/feed"]')).toBeNull()
    expect(document.querySelector('nav a[href="/rankings"]')).toBeNull()
    expect(FakeSource.all).toHaveLength(0)
  })

  it('is in the navigation for a user with the permission', async () => {
    mockApi(base())
    await mountApp('/feed')
    expect(document.querySelector('nav a[href="/feed"]')).not.toBeNull()
    expect(document.querySelector('nav a[href="/rankings"]')).not.toBeNull()
  })

  it('shows the picture of a player who has one, lazily, and the initials of the others', async () => {
    const PIC = '55555555-5555-4555-8555-555555555555'
    mockApi({
      ...base(),
      'GET /api/v1/presence': json({
        entries: [EVE, live({ id: 'l3', user: { ...BOB.user, avatar: PIC } })],
      }),
    })
    await mountApp('/feed')
    const imgs = document.querySelectorAll('.now-playing img.avatar')
    expect(imgs).toHaveLength(1)
    expect(imgs[0]!.getAttribute('src')).toBe(`/api/v1/pictures/${PIC}/128`)
    expect(imgs[0]!.getAttribute('loading')).toBe('lazy')
    expect(document.querySelectorAll('.now-playing span.avatar')).toHaveLength(1)
  })

  it('shows one read of the feed until the stream sends its list', async () => {
    mockApi(base())
    await mountApp('/feed')
    const [first, second] = rows()
    expect(first).toContain('eve')
    expect(first).toContain('Celeste')
    expect(first).toContain('30 m')
    expect(second).toContain('bob')
    expect(second).toContain('Hades')
    expect(second).toContain('2 h 0 m')
    // The avatar is a circle with initials; the player links to the profile.
    expect(document.querySelector('.page .avatar')?.textContent).toBe('EV')
    expect(document.querySelector('.now-playing a')?.getAttribute('href')).toBe(
      '/users/44444444-4444-4444-8444-444444444444',
    )
    expect(FakeSource.open).toHaveLength(1)
    expect(FakeSource.open[0]!.url).toBe('/api/v1/presence/stream')
  })

  it('updates from the stream: snapshot, start and end', async () => {
    mockApi(base())
    await mountApp('/feed')
    const source = FakeSource.open[0]!
    source.emit('snapshot', { entries: [BOB] })
    await settle()
    expect(rows()).toHaveLength(1)
    source.emit('start', EVE)
    await settle()
    expect(rows().map((r) => r.includes('eve'))).toEqual([true, false])
    source.emit('end', { id: 'l1', user_id: BOB.user.id })
    await settle()
    expect(rows()).toHaveLength(1)
    source.emit('end', { id: 'l2', user_id: EVE.user.id })
    await settle()
    expect(text()).toContain('Nobody is playing right now.')
  })

  it('counts the time played upwards', async () => {
    mockApi(base())
    await mountApp('/feed')
    expect(rows()[1]).toContain('2 h 0 m')
    vi.setSystemTime(NOW + 5 * 60 * 1000)
    vi.advanceTimersByTime(1000)
    await settle()
    expect(rows()[1]).toContain('2 h 5 m')
  })

  it('shows the name of an unverified game as the server sends it', async () => {
    mockApi(base())
    await mountApp('/feed')
    expect(text()).toContain('Celeste')
  })

  it('closes the stream when the page is left', async () => {
    mockApi({ ...base(), 'GET /api/v1/me/sessions': json([]) })
    const { router } = await mountApp('/feed')
    expect(FakeSource.open).toHaveLength(1)
    await router.push('profile')
    await settle()
    expect(FakeSource.open).toHaveLength(0)
  })

  it('shows an error when the feed cannot be read', async () => {
    mockApi({ ...base(), 'GET /api/v1/presence': apiError('internal', 500) })
    await mountApp('/feed')
    expect(document.querySelector('[role="alert"]')?.textContent).toContain(
      'The server had an error',
    )
  })
})
