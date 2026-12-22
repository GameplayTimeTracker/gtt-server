import { describe, expect, it } from 'vitest'
import { apiError, json, mockApi, noContent } from '../test/fetch'
import { mountApp, setupApp, where } from '../test/app'
import { alerts, button, field, hasButton, link, settle, statuses, text } from '../test/dom'
import {
  GAME_A,
  GAME_B,
  SNAP_1,
  serverInfo,
  snapshot,
  trashed,
  user,
  userGame,
} from '../test/fixtures'

setupApp()

const SNAP_2 = 'ffffffff-ffff-4fff-8fff-ffffffffffff'
const GIB = 1024 ** 3

const input = (name: RegExp) => field(name).element as HTMLInputElement

const base = () => ({
  'GET /api/v1/server-info': json(serverInfo()),
  'GET /api/v1/me': json(user()),
})

const games = () =>
  json([
    userGame({ snapshot_count: 2, latest_snapshot_at: '2026-12-01T10:00:00Z' }),
    userGame({
      id: GAME_B,
      display_name: 'Celeste',
      snapshot_count: 5,
      latest_snapshot_at: '2026-12-09T10:00:00Z',
    }),
    userGame({ id: 'none', display_name: 'No saves', snapshot_count: 0 }),
    userGame({ id: 'm6', display_name: 'Old server game' }),
  ])

describe('the saves page', () => {
  it('shows the storage bar and the games with snapshots, newest first, with a nav entry', async () => {
    mockApi({
      ...base(),
      'GET /api/v1/user-games': games(),
      'GET /api/v1/me/storage': json({
        used_bytes: GIB,
        reserved_bytes: 2048,
        quota_bytes: 5 * GIB,
      }),
    })
    await mountApp('/saves')
    expect(text()).toContain('1 GiB of 5 GiB used')
    expect(text()).toContain('2 KiB reserved')
    const bar = document.querySelector('progress')!
    expect(bar.max).toBe(5 * GIB)
    expect(bar.value).toBe(GIB)
    const rows = [...document.querySelectorAll('.rows .row')]
    expect(rows).toHaveLength(2)
    expect(rows[0]!.textContent).toContain('Celeste')
    expect(rows[0]!.textContent).toContain('5 snapshots')
    expect(rows[1]!.textContent).toContain('Hollow Knight')
    expect(text()).not.toContain('No saves')
    expect(link('Celeste').attributes('href')).toBe(`/saves/${GAME_B}`)
    expect(link('Trash').attributes('href')).toBe('/saves/trash')
    expect(link('Saves', document.querySelector('nav[aria-label="Main"]')!).exists()).toBe(true)
  })

  it('says Unlimited without a quota, and explains the empty state', async () => {
    mockApi({
      ...base(),
      'GET /api/v1/user-games': json([userGame()]),
      'GET /api/v1/me/storage': json({ used_bytes: 0, reserved_bytes: 0, quota_bytes: null }),
    })
    await mountApp('/saves')
    expect(text()).toContain('Quota: Unlimited')
    expect(document.querySelector('progress')).toBeNull()
    expect(text()).toContain('No saves are stored yet')
  })

  it('shows an error by its code', async () => {
    mockApi({
      ...base(),
      'GET /api/v1/user-games': apiError('internal', 500),
      'GET /api/v1/me/storage': json({ used_bytes: 0, reserved_bytes: 0 }),
    })
    await mountApp('/saves')
    expect(alerts()).toEqual(['The server had an error. Try again later.'])
  })
})

describe('the saves of a game', () => {
  const retention = {
    auto: { keep_last: null, keep_days: 30, rule: 'or' },
    manual: { keep_last: null, keep_days: null, rule: 'or' },
  }
  const gameBase = () => ({
    ...base(),
    [`GET /api/v1/user-games/${GAME_A}`]: json({
      user_game: userGame(),
      totals: {
        total_seconds: 0,
        sources: { tracked: 0, manual: 0, imported: 0, offset: 0 },
        session_count: 0,
      },
    }),
    [`GET /api/v1/user-games/${GAME_A}/snapshots`]: json({
      snapshots: [
        snapshot({ kept: true }),
        snapshot({
          id: SNAP_2,
          trigger: 'manual',
          device_id: null,
          device_name: null,
          created_at: '2026-12-09T20:00:00Z',
        }),
      ],
      next_before: null,
    }),
    [`GET /api/v1/user-games/${GAME_A}/retention`]: json(retention),
  })

  it('lists snapshots with trigger, device, files, size and the Kept badge', async () => {
    mockApi(gameBase())
    await mountApp(`/saves/${GAME_A}`)
    expect(text()).toContain('Hollow Knight')
    const bodies = [...document.querySelectorAll('tbody.snapshot')]
    expect(bodies).toHaveLength(2)
    expect(bodies[0]!.textContent).toContain('Automatic')
    expect(bodies[0]!.textContent).toContain('Desk PC')
    expect(bodies[0]!.textContent).toContain('3 MiB')
    expect(bodies[0]!.textContent).toContain('Kept')
    expect(bodies[1]!.textContent).toContain('Manual')
    expect(bodies[1]!.textContent).toContain('Deleted device')
    expect(bodies[1]!.textContent).not.toContain('Kept')
  })

  it('links the zip as a plain download link', async () => {
    mockApi(gameBase())
    await mountApp(`/saves/${GAME_A}`)
    const a = document.querySelector<HTMLAnchorElement>('tbody.snapshot a[download]')!
    expect(a.getAttribute('href')).toBe(`/api/v1/snapshots/${SNAP_1}/archive`)
    expect(a.getAttribute('aria-label')).toMatch(/^Download zip of the snapshot of .*Dec 10/)
  })

  it('opens the file list of a row', async () => {
    const api = mockApi({
      ...gameBase(),
      [`GET /api/v1/snapshots/${SNAP_1}`]: json({
        snapshot: snapshot(),
        files: [
          {
            path: 'slot1.sav',
            sha256: 'a'.repeat(64),
            size: 2048,
            mtime: '2026-12-10T19:00:00Z',
            blob_id: 'b1',
          },
        ],
      }),
    })
    await mountApp(`/saves/${GAME_A}`)
    const toggle = document.querySelector<HTMLButtonElement>(
      'tbody.snapshot button[aria-expanded]',
    )!
    toggle.click()
    await settle()
    expect(text()).toContain('slot1.sav')
    expect(text()).toContain('2 KiB')
    expect(api.to(`GET /api/v1/snapshots/${SNAP_1}`)).toHaveLength(1)
  })

  it('loads more with next_before', async () => {
    const api = mockApi({
      ...gameBase(),
      [`GET /api/v1/user-games/${GAME_A}/snapshots`]: (call) =>
        call.url.includes('before=')
          ? json({
              snapshots: [snapshot({ id: 'older', created_at: '2026-11-01T10:00:00Z' })],
              next_before: null,
            })
          : json({ snapshots: [snapshot()], next_before: 'cursor 1' }),
    })
    await mountApp(`/saves/${GAME_A}`)
    expect(document.querySelectorAll('tbody.snapshot')).toHaveLength(1)
    await button('Load more').trigger('click')
    await settle()
    expect(document.querySelectorAll('tbody.snapshot')).toHaveLength(2)
    expect(api.calls.some((c) => c.url.endsWith('snapshots?before=cursor+1'))).toBe(true)
    expect(hasButton('Load more')).toBe(false)
  })

  it('asks before it deletes, then sends DELETE with the CSRF header and drops the row', async () => {
    const api = mockApi({ ...gameBase(), [`DELETE /api/v1/snapshots/${SNAP_1}`]: noContent() })
    await mountApp(`/saves/${GAME_A}`)
    await button(/^Delete the snapshot of .*Dec 10/).trigger('click')
    expect(text()).toContain('moves to the trash. You can restore it')
    expect(api.to(`DELETE /api/v1/snapshots/${SNAP_1}`)).toHaveLength(0)
    await button('Move to the trash').trigger('click')
    await settle()
    const calls = api.to(`DELETE /api/v1/snapshots/${SNAP_1}`)
    expect(calls).toHaveLength(1)
    expect(calls[0]!.headers['X-GTT-CSRF']).toBe('1')
    expect(document.querySelectorAll('tbody.snapshot')).toHaveLength(1)
    expect(statuses()).toContain('The snapshot moved to the trash.')
  })

  it('can keep the snapshot instead', async () => {
    const api = mockApi(gameBase())
    await mountApp(`/saves/${GAME_A}`)
    await button(/^Delete the snapshot of .*Dec 10/).trigger('click')
    await button('Cancel').trigger('click')
    expect(hasButton('Move to the trash')).toBe(false)
    expect(api.calls.every((c) => c.method === 'GET')).toBe(true)
  })

  it('shows the not found page for an unknown game', async () => {
    mockApi({ ...base(), [`GET /api/v1/user-games/${GAME_A}`]: apiError('not_found', 404) })
    await mountApp(`/saves/${GAME_A}`)
    expect(text()).toContain('Page not found')
  })

  describe('retention', () => {
    const put = `PUT /api/v1/user-games/${GAME_A}/retention`

    it('shows the sentence with the stored values, empty for no limit', async () => {
      mockApi(gameBase())
      await mountApp(`/saves/${GAME_A}`)
      expect(input(/Automatic snapshots: number of newest/).value).toBe('')
      expect(input(/Automatic snapshots: age in days/).value).toBe('30')
      expect((field(/Automatic snapshots: how the two/).element as HTMLSelectElement).value).toBe(
        'or',
      )
      expect(input(/Manual snapshots: age in days/).value).toBe('')
    })

    it('saves without a confirmation when nothing moves to the trash, after a dry run', async () => {
      const api = mockApi({
        ...gameBase(),
        [put]: (c) =>
          json({ retention: retention, trashed: 0, dry: (c.body as { dry_run: boolean }).dry_run }),
      })
      await mountApp(`/saves/${GAME_A}`)
      await field(/Automatic snapshots: number of newest/).setValue('10')
      await field(/Manual snapshots: age in days/).setValue('90')
      await button('Save retention').trigger('click')
      await settle()
      const calls = api.to(put)
      expect(calls.map((c) => (c.body as { dry_run: boolean }).dry_run)).toEqual([true, false])
      expect(calls[1]!.body).toEqual({
        auto: { keep_last: 10, keep_days: 30, rule: 'or' },
        manual: { keep_last: null, keep_days: 90, rule: 'or' },
        dry_run: false,
      })
      expect(calls[1]!.headers['X-GTT-CSRF']).toBe('1')
      expect(statuses()).toContain('Retention saved.')
    })

    it('names the number in a confirmation, and saves only after it', async () => {
      const api = mockApi({
        ...gameBase(),
        [put]: json({ retention, trashed: 3 }),
      })
      await mountApp(`/saves/${GAME_A}`)
      await field(/Automatic snapshots: age in days/).setValue('7')
      await button('Save retention').trigger('click')
      await settle()
      expect(api.to(put)).toHaveLength(1)
      expect(text()).toContain('This moves 3 snapshots to the trash.')
      await button('Save and move to the trash').trigger('click')
      await settle()
      expect(api.to(put).map((c) => (c.body as { dry_run: boolean }).dry_run)).toEqual([
        true,
        false,
      ])
      expect(statuses()).toContain('Retention saved. 3 snapshots moved to the trash.')
      // The list loads again, because snapshots moved.
      expect(api.to(`GET /api/v1/user-games/${GAME_A}/snapshots`)).toHaveLength(2)
    })

    it('does not save when the confirmation is cancelled', async () => {
      const api = mockApi({ ...gameBase(), [put]: json({ retention: retention, trashed: 1 }) })
      await mountApp(`/saves/${GAME_A}`)
      await field(/Automatic snapshots: age in days/).setValue('7')
      await button('Save retention').trigger('click')
      await settle()
      expect(text()).toContain('This moves 1 snapshot to the trash.')
      await button('Cancel').trigger('click')
      expect(api.to(put)).toHaveLength(1)
      expect(hasButton('Save retention')).toBe(true)
    })

    it('checks the ranges before any request', async () => {
      const api = mockApi(gameBase())
      await mountApp(`/saves/${GAME_A}`)
      await field(/Automatic snapshots: number of newest/).setValue('0')
      await field(/Manual snapshots: age in days/).setValue('4000')
      await button('Save retention').trigger('click')
      await settle()
      expect(api.to(put)).toHaveLength(0)
      expect(alerts()).toEqual([
        'Automatic snapshots, newest snapshots: Use a number from 1 to 1000, or leave it empty.',
        'Manual snapshots, days: Use a number from 1 to 3650, or leave it empty.',
      ])
    })

    it('shows the server validation error under its field', async () => {
      mockApi({
        ...gameBase(),
        [put]: apiError('validation.failed', 422, {
          details: { 'manual.keep_last': 'validation.out_of_range' },
        }),
      })
      await mountApp(`/saves/${GAME_A}`)
      await button('Save retention').trigger('click')
      await settle()
      expect(alerts()).toEqual([
        'Manual snapshots, newest snapshots: Use a number from 1 to 1000, or leave it empty.',
      ])
    })
  })

  it('links the game page to its saves', async () => {
    mockApi({
      ...base(),
      [`GET /api/v1/user-games/${GAME_A}`]: json({
        user_game: userGame(),
        totals: {
          total_seconds: 0,
          sources: { tracked: 0, manual: 0, imported: 0, offset: 0 },
          session_count: 0,
        },
      }),
      'GET /api/v1/sessions': json({ sessions: [], next_before: null }),
      'GET /api/v1/devices': json([]),
    })
    await mountApp(`/games/${GAME_A}`)
    expect(link('Saves of this game').attributes('href')).toBe(`/saves/${GAME_A}`)
    expect(where()).toBe(`/games/${GAME_A}`)
  })
})

const list = () => ({
  ...base(),
  'GET /api/v1/snapshots/trash': json({
    snapshots: [
      trashed(),
      trashed({ id: 'second', created_at: '2026-12-01T10:00:00Z' }, 'Celeste'),
    ],
  }),
})

describe('the trash page', () => {
  it('lists the snapshots with game, deleted and purge times', async () => {
    mockApi(list())
    await mountApp('/saves/trash')
    const rows = document.querySelectorAll('tbody tr')
    expect(rows).toHaveLength(2)
    expect(rows[0]!.textContent).toContain('Hollow Knight')
    expect(rows[0]!.textContent).toContain('3 MiB')
    expect(rows[0]!.textContent).toContain('Dec 11, 2026')
    expect(rows[0]!.textContent).toContain('Jan 10, 2027')
  })

  it('loads more with next_before', async () => {
    const api = mockApi({
      ...base(),
      'GET /api/v1/snapshots/trash': (call) =>
        call.url.includes('before=')
          ? json({
              snapshots: [trashed({ id: 'older', created_at: '2026-11-01T10:00:00Z' }, 'Celeste')],
            })
          : json({ snapshots: [trashed()], next_before: 'cursor 1' }),
    })
    await mountApp('/saves/trash')
    expect(document.querySelectorAll('tbody tr')).toHaveLength(1)
    await button('Load more').trigger('click')
    await settle()
    const rows = document.querySelectorAll('tbody tr')
    expect(rows).toHaveLength(2)
    expect(rows[1]!.textContent).toContain('Celeste')
    expect(api.calls.some((c) => c.url.endsWith('trash?before=cursor+1'))).toBe(true)
    expect(hasButton('Load more')).toBe(false)
  })

  it('explains the empty trash', async () => {
    mockApi({ ...base(), 'GET /api/v1/snapshots/trash': json({ snapshots: [] }) })
    await mountApp('/saves/trash')
    expect(text()).toContain('The trash is empty.')
  })

  it('restores with a POST and removes the row', async () => {
    const api = mockApi({
      ...list(),
      [`POST /api/v1/snapshots/${SNAP_1}:undelete`]: json(snapshot({ kept: true })),
    })
    await mountApp('/saves/trash')
    await button(/^Restore the snapshot of Hollow Knight/).trigger('click')
    await settle()
    const calls = api.to(`POST /api/v1/snapshots/${SNAP_1}:undelete`)
    expect(calls).toHaveLength(1)
    expect(calls[0]!.headers['X-GTT-CSRF']).toBe('1')
    expect(document.querySelectorAll('tbody tr')).toHaveLength(1)
    expect(statuses()).toContain('The snapshot was restored.')
  })

  it('confirms before it purges, and says it cannot be undone', async () => {
    const api = mockApi({ ...list(), [`POST /api/v1/snapshots/${SNAP_1}:purge`]: noContent() })
    await mountApp('/saves/trash')
    await button(/^Delete the snapshot of Hollow Knight .* permanently$/).trigger('click')
    expect(text()).toContain('This cannot be undone.')
    expect(api.to(`POST /api/v1/snapshots/${SNAP_1}:purge`)).toHaveLength(0)
    await button('Delete permanently').trigger('click')
    await settle()
    expect(api.to(`POST /api/v1/snapshots/${SNAP_1}:purge`)).toHaveLength(1)
    expect(document.querySelectorAll('tbody tr')).toHaveLength(1)
    expect(statuses()).toContain('The snapshot was deleted permanently.')
  })

  it('reloads the list on snapshots.not_in_trash', async () => {
    const api = mockApi({
      ...list(),
      [`POST /api/v1/snapshots/${SNAP_1}:undelete`]: apiError('snapshots.not_in_trash', 409),
    })
    await mountApp('/saves/trash')
    api.set('GET /api/v1/snapshots/trash', json({ snapshots: [] }))
    await button(/^Restore the snapshot of Hollow Knight/).trigger('click')
    await settle()
    expect(alerts()).toContain('This snapshot is not in the trash any more. Reload the page.')
    expect(text()).toContain('The trash is empty.')
  })
})
