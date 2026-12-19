import { afterEach, describe, expect, it, vi } from 'vitest'
import type { AdminUserGame, AdminUserGames } from '../../api/bindings'
import { alerts, button, field, hasButton, link, settle, statuses, text } from '../../test/dom'
import { mountApp, setupApp, where } from '../../test/app'
import { GAME_A, SNAP_1, admin, adminUser, roles, serverInfo, snapshot } from '../../test/fixtures'
import { apiError, json, mockApi } from '../../test/fetch'

setupApp()

const BOB = adminUser()
const PAGE = `/admin/users/${BOB.id}/saves`
const SNAP_2 = 'ffffffff-ffff-4fff-8fff-ffffffffffff'
const NOW = Date.parse('2026-12-19T12:00:00Z')
const LATER = '2026-12-19T12:15:00Z'

const reader = () => admin({ permissions: ['files.read_any'] })
const game = (over: Partial<AdminUserGame> = {}): AdminUserGame => ({
  id: GAME_A,
  display_name: 'Hollow Knight',
  snapshot_count: 1,
  trashed_snapshot_count: 1,
  total_bytes: 3 * 1024 * 1024,
  latest_snapshot_at: '2026-12-10T20:00:00Z',
  unlock_expires_at: null,
  ...over,
})
const games = (list: AdminUserGame[] = [game()]): AdminUserGames => ({
  user_id: BOB.id,
  username: 'bob',
  user_games: list,
})

const unlockKey = `POST /api/v1/admin/user-games/${GAME_A}/unlock`
const listKey = `GET /api/v1/admin/user-games/${GAME_A}/snapshots`
const base = () => ({
  'GET /api/v1/server-info': json(serverInfo()),
  'GET /api/v1/me': json(reader()),
  [`GET /api/v1/admin/users/${BOB.id}/user-games`]: json(games()),
  [unlockKey]: json({ expires_at: LATER }, 201),
  [listKey]: json({
    snapshots: [
      snapshot({
        id: SNAP_2,
        deleted_at: '2026-12-11T10:00:00Z',
        created_at: '2026-12-11T09:00:00Z',
      }),
      snapshot(),
    ],
    next_before: null,
  }),
  [`GET /api/v1/admin/snapshots/${SNAP_1}`]: json({
    snapshot: snapshot(),
    files: [
      {
        path: 'user1.dat',
        sha256: 'a'.repeat(64),
        size: 2048,
        mtime: '2026-12-10T19:00:00Z',
        blob_id: 'b1',
      },
    ],
  }),
})

const confirmation = () => field('Confirmation')
const openButton = () => button('Open saves')

async function openDialog(): Promise<void> {
  await button('Open the saves of Hollow Knight').trigger('click')
  await settle()
}

async function unlock(): Promise<void> {
  await openDialog()
  await confirmation().setValue('bob/Hollow Knight')
  await openButton().trigger('click')
  await settle()
}

afterEach(() => {
  vi.useRealTimers()
})

describe('the admin save access page', () => {
  it('needs files.read_any', async () => {
    mockApi({ ...base(), 'GET /api/v1/me': json(admin()), 'GET /api/v1/me/sessions': json([]) })
    await mountApp(PAGE)
    expect(where()).toBe('/profile')
  })

  it('lists the games with counts and sizes, without an unlock', async () => {
    const api = mockApi(base())
    await mountApp(PAGE)
    expect(text()).toContain('Saves of bob')
    const row = document.querySelector('tbody tr')!
    expect(row.textContent).toContain('Hollow Knight')
    expect(row.textContent).toContain('3 MiB')
    expect(api.to(listKey)).toHaveLength(0)
    expect(api.unhandled).toEqual([])
  })

  it('shows the exact text to type, and enables the button only for an exact match', async () => {
    mockApi(base())
    await mountApp(PAGE)
    await openDialog()
    const dialog = document.querySelector('[role="dialog"]')!
    expect(dialog.textContent).toContain('audit log')
    expect(dialog.textContent).toContain('15 minutes')
    expect(dialog.querySelector('code')!.textContent).toBe('bob/Hollow Knight')
    expect(document.activeElement).toBe(confirmation().element)
    expect(openButton().attributes('disabled')).toBeDefined()
    for (const wrong of [
      'bob/hollow knight',
      'bob/Hollow Knight ',
      ' bob/Hollow Knight',
      'Bob/Hollow Knight',
    ]) {
      await confirmation().setValue(wrong)
      expect(openButton().attributes('disabled')).toBeDefined()
    }
    await confirmation().setValue('bob/Hollow Knight')
    expect(openButton().attributes('disabled')).toBeUndefined()
    await button('Cancel').trigger('click')
    expect(document.querySelector('[role="dialog"]')).toBeNull()
  })

  it('unlocks, then lists every snapshot with the trash marked, the files and the zip link', async () => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'], now: NOW })
    const api = mockApi(base())
    await mountApp(PAGE)
    await unlock()
    expect(api.to(unlockKey)[0]!.body).toEqual({ confirmation: 'bob/Hollow Knight' })
    expect(api.to(unlockKey)[0]!.headers['X-GTT-CSRF']).toBe('1')
    expect(document.querySelector('[role="dialog"]')).toBeNull()
    expect(text()).toContain('Time left: 15:00')

    const rows = [...document.querySelectorAll('tbody.snapshot')]
    expect(rows).toHaveLength(2)
    expect(rows[0]!.textContent).toContain('In the trash')
    expect(rows[1]!.textContent).not.toContain('In the trash')
    expect(hasButton(/^Delete/)).toBe(false)

    const zips = [...document.querySelectorAll('a[download]')].map((a) => a.getAttribute('href'))
    expect(zips).toEqual([
      `/api/v1/admin/snapshots/${SNAP_2}/archive`,
      `/api/v1/admin/snapshots/${SNAP_1}/archive`,
    ])

    await button(/^Show the files of the snapshot of/, rows[1]!).trigger('click')
    await settle()
    expect(rows[1]!.textContent).toContain('user1.dat')

    vi.advanceTimersByTime(61_000)
    await settle()
    expect(text()).toContain('Time left: 13:59')
    expect(api.unhandled).toEqual([])
  })

  it('goes back to the dialog when the unlock runs out', async () => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'], now: NOW })
    mockApi(base())
    await mountApp(PAGE)
    await unlock()
    expect(document.querySelectorAll('tbody.snapshot')).toHaveLength(2)

    vi.advanceTimersByTime(15 * 60 * 1000)
    await settle()
    expect(document.querySelectorAll('tbody.snapshot')).toHaveLength(0)
    expect(document.querySelector('[role="dialog"]')).not.toBeNull()
    expect((confirmation().element as HTMLInputElement).value).toBe('')
    expect(statuses().join(' ')).toContain('has ended')
  })

  it('goes back to the dialog when the server says the unlock has ended', async () => {
    mockApi({ ...base(), [listKey]: apiError('admin.unlock_required', 403) })
    await mountApp(PAGE)
    await unlock()
    expect(document.querySelector('[role="dialog"]')).not.toBeNull()
    expect(statuses().join(' ')).toContain('has ended')
  })

  it('opens a live unlock from the list without the dialog', async () => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'], now: NOW })
    const api = mockApi({
      ...base(),
      [`GET /api/v1/admin/users/${BOB.id}/user-games`]: json(
        games([game({ unlock_expires_at: '2026-12-19T12:05:00Z' })]),
      ),
    })
    await mountApp(PAGE)
    await openDialog()
    expect(document.querySelector('[role="dialog"]')).toBeNull()
    expect(api.to(unlockKey)).toHaveLength(0)
    expect(text()).toContain('Time left: 5:00')
  })

  it('shows the mismatch and the rate limit in plain words', async () => {
    const api = mockApi({ ...base(), [unlockKey]: apiError('admin.confirmation_mismatch', 422) })
    await mountApp(PAGE)
    await unlock()
    expect(alerts()).toEqual([
      'The text does not match. Type the username and the game name exactly as shown, with the same capital letters and spaces.',
    ])
    expect(document.querySelector('[role="dialog"]')).not.toBeNull()

    api.set(unlockKey, apiError('rate_limited', 429, { headers: { 'Retry-After': '6' } }))
    await openButton().trigger('click')
    await settle()
    expect(alerts()).toEqual(['Too many attempts. Try again in 6 s.'])
  })

  it('shows the page for an unknown user as not found', async () => {
    mockApi({
      ...base(),
      [`GET /api/v1/admin/users/${BOB.id}/user-games`]: apiError('not_found', 404),
    })
    await mountApp(PAGE)
    expect(text()).not.toContain('Saves of')
  })
})

const userList = (permissions: string[]) => ({
  'GET /api/v1/server-info': json(serverInfo()),
  'GET /api/v1/me': json(admin({ permissions })),
  'GET /api/v1/admin/users': json([BOB]),
  'GET /api/v1/admin/roles': json(roles),
})

describe('the Saves link in the admin user list', () => {
  it('shows with files.read_any and leads to the page', async () => {
    mockApi({ ...base(), ...userList(['users.manage', 'files.read_any']) })
    await mountApp('/admin/users')
    const saves = link('Saves of bob')
    expect(saves.attributes('href')).toBe(PAGE)
    await saves.trigger('click')
    await settle()
    expect(where()).toBe(PAGE)
    expect(text()).toContain('Saves of bob')
  })

  it('does not show without files.read_any', async () => {
    mockApi(userList(['users.manage']))
    await mountApp('/admin/users')
    expect(document.querySelectorAll('a[aria-label="Saves of bob"]')).toHaveLength(0)
  })
})
