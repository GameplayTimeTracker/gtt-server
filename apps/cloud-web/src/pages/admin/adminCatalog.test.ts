import { describe, expect, it, vi } from 'vitest'
import { alerts, button, field, link, settle, statuses, text } from '../../test/dom'
import { mountApp, setupApp, where } from '../../test/app'
import { admin, serverInfo, user } from '../../test/fixtures'
import { apiError, json, mockApi } from '../../test/fetch'
import type { CatalogGame } from '../../api/bindings'

setupApp()

const game = (over: Partial<CatalogGame> = {}): CatalogGame => ({
  id: 'g1',
  name: 'Hollow Knight',
  release_year: 2017,
  sgdb_ids: [4242],
  verified: true,
  user_game_count: 3,
  merged_into_game_id: null,
  created_at: '2026-01-01T00:00:00Z',
  ...over,
})
const A = game({ id: 'ga', name: 'Hollow Knight', user_game_count: 3 })
const B = game({
  id: 'gb',
  name: 'Hollow Knight (GOG)',
  release_year: null,
  sgdb_ids: [],
  verified: false,
  user_game_count: 1,
})
const LIST = 'GET /api/v1/admin/games'
const merger = () => admin({ permissions: ['catalog.merge'] })
const base = () => ({
  'GET /api/v1/server-info': json(serverInfo()),
  'GET /api/v1/me': json(merger()),
  [LIST]: json({ games: [A, B], next_after: null }),
})
const preview = (
  folds = [
    {
      user_id: 'u1',
      username: 'bob',
      kept_display_name: 'HK',
      folded_display_name: 'Hollow Knight GOG',
    },
  ],
) => json({ from: B, into: A, user_games_moved: 4, folds })
const PREVIEW = 'GET /api/v1/admin/games/gb/merge-preview'
const MERGE = 'POST /api/v1/admin/games/gb/merge'

async function pickTarget() {
  await button('Merge Hollow Knight (GOG) into…').trigger('click')
  await button('Merge Hollow Knight (GOG) into Hollow Knight').trigger('click')
  await settle()
}

describe('the admin catalog page: access', () => {
  it('needs catalog.merge', async () => {
    mockApi({
      'GET /api/v1/server-info': json(serverInfo()),
      'GET /api/v1/me': json(user()),
      'GET /api/v1/me/sessions': json([]),
    })
    await mountApp('/admin/catalog')
    expect(where()).toBe('/profile')
  })

  it('shows the nav entry only with its permission', async () => {
    mockApi({ ...base(), 'GET /api/v1/admin/users': json([]), 'GET /api/v1/admin/roles': json([]) })
    await mountApp('/admin/catalog')
    const nav = document.querySelector('nav[aria-label="Admin"]')!
    expect(link('Catalog', nav).attributes('href')).toBe('/admin/catalog')
    expect(nav.textContent).not.toContain('Audit log')
  })
})

describe('the admin catalog page: list', () => {
  it('lists the games with their facts', async () => {
    mockApi(base())
    await mountApp('/admin/catalog')
    const rows = [...document.querySelectorAll('tbody tr')]
    expect(rows).toHaveLength(2)
    expect(rows[0]!.textContent).toContain('Hollow Knight')
    expect(rows[0]!.textContent).toContain('2017')
    expect(rows[0]!.textContent).toContain('4242')
    expect(rows[0]!.textContent).toContain('Verified')
    expect(rows[0]!.textContent).toContain('3')
    expect(rows[1]!.textContent).toContain('Not verified')
  })

  it('sends the unverified filter at once and the search after a pause', async () => {
    const api = mockApi(base())
    await mountApp('/admin/catalog')
    await field('Unverified only').setValue(true)
    await settle()
    expect(api.calls.at(-1)!.url).toBe('/api/v1/admin/games?unverified=true')

    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    try {
      const before = api.calls.length
      await field('Search games').setValue('hol')
      await field('Search games').setValue('holl')
      await vi.advanceTimersByTimeAsync(100)
      expect(api.calls.length).toBe(before)
      await vi.advanceTimersByTimeAsync(300)
    } finally {
      vi.useRealTimers()
    }
    await settle()
    expect(api.calls.at(-1)!.url).toBe('/api/v1/admin/games?q=holl&unverified=true')
  })

  it('loads more with the cursor', async () => {
    const api = mockApi({
      ...base(),
      [LIST]: (c) =>
        c.url.includes('after=')
          ? json({ games: [game({ id: 'gc', name: 'Zelda' })], next_after: null })
          : json({ games: [A], next_after: 'cursor-1' }),
    })
    await mountApp('/admin/catalog')
    await button('Load more').trigger('click')
    await settle()
    expect(api.calls.at(-1)!.url).toBe('/api/v1/admin/games?after=cursor-1')
    expect(document.querySelectorAll('tbody tr')).toHaveLength(2)
    expect(text()).toContain('Zelda')
    expect(document.body.textContent).not.toContain('Load more')
  })

  it('shows a list error', async () => {
    mockApi({ ...base(), [LIST]: apiError('internal', 500) })
    await mountApp('/admin/catalog')
    expect(alerts()).toEqual(['The server had an error. Try again later.'])
  })
})

describe('the merge flow', () => {
  it('excludes the source from the targets and cancels the pick', async () => {
    mockApi(base())
    await mountApp('/admin/catalog')
    await button('Merge Hollow Knight (GOG) into…').trigger('click')
    expect(text()).toContain('Pick the game to merge Hollow Knight (GOG) into')
    expect(
      document.querySelectorAll('button[aria-label^="Merge Hollow Knight (GOG) into Hollow"]'),
    ).toHaveLength(1)
    await button('Cancel').trigger('click')
    expect(text()).not.toContain('Pick the game')
  })

  it('shows the preview: both games, the count, each fold, and that it cannot be undone', async () => {
    const api = mockApi({ ...base(), [PREVIEW]: preview() })
    await mountApp('/admin/catalog')
    await pickTarget()
    expect(api.to(PREVIEW)[0]!.url).toBe('/api/v1/admin/games/gb/merge-preview?into=ga')
    const dialog = document.querySelector('[role="dialog"]')!
    const t = text(dialog)
    expect(t).toContain('Merge Hollow Knight (GOG) into Hollow Knight')
    expect(t).toContain('4 user games move')
    expect(t).toContain('bob')
    expect(t).toContain('HK stays')
    expect(t).toContain('Hollow Knight GOG is folded')
    expect(t).toContain('cannot be undone')
    expect(t).toContain('trash')
    expect(api.to(MERGE)).toHaveLength(0)
  })

  it('cancels without writing', async () => {
    const api = mockApi({ ...base(), [PREVIEW]: preview([]) })
    await mountApp('/admin/catalog')
    await pickTarget()
    expect(text()).toContain('nothing is folded')
    await button('Cancel', document.querySelector('[role="dialog"]')!).trigger('click')
    expect(document.querySelector('[role="dialog"]')).toBeNull()
    expect(api.to(MERGE)).toHaveLength(0)
  })

  it('merges, shows the counts and reloads the list', async () => {
    const api = mockApi({
      ...base(),
      [PREVIEW]: preview(),
      [MERGE]: json({
        into_game_id: 'ga',
        user_games_moved: 4,
        user_games_folded: 1,
        external_ids_moved: 2,
      }),
    })
    await mountApp('/admin/catalog')
    await pickTarget()
    await button('Merge').trigger('click')
    await settle()
    expect(api.to(MERGE)[0]!.body).toEqual({ into_game_id: 'ga' })
    expect(api.to(MERGE)[0]!.headers['X-GTT-CSRF']).toBe('1')
    expect(statuses().join(' ')).toContain('4 user games moved, 1 folded, 2 external IDs moved')
    expect(document.querySelector('[role="dialog"]')).toBeNull()
    expect(api.to(LIST)).toHaveLength(2)
  })

  it('shows a merge error in the dialog and keeps it open', async () => {
    mockApi({ ...base(), [PREVIEW]: preview(), [MERGE]: apiError('catalog.already_merged', 409) })
    await mountApp('/admin/catalog')
    await pickTarget()
    await button('Merge').trigger('click')
    await settle()
    expect(document.querySelector('[role="dialog"]')).not.toBeNull()
    expect(alerts()).toHaveLength(1)
    expect(alerts()[0]).not.toBe('')
  })

  it('shows a preview error and no dialog', async () => {
    mockApi({ ...base(), [PREVIEW]: apiError('not_found', 404) })
    await mountApp('/admin/catalog')
    await pickTarget()
    expect(document.querySelector('[role="dialog"]')).toBeNull()
    expect(alerts()).toEqual(['That item does not exist any more. Reload the page.'])
  })

  it('shows a 403 on the merge', async () => {
    mockApi({ ...base(), [PREVIEW]: preview(), [MERGE]: apiError('auth.forbidden', 403) })
    await mountApp('/admin/catalog')
    await pickTarget()
    await button('Merge').trigger('click')
    await settle()
    expect(alerts()).toEqual(['You are not allowed to do this.'])
  })
})
