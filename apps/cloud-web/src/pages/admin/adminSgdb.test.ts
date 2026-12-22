import { describe, expect, it } from 'vitest'
import { button, link, settle, text } from '../../test/dom'
import { mountApp, setupApp, where } from '../../test/app'
import { admin, serverInfo, user } from '../../test/fixtures'
import { apiError, json, mockApi } from '../../test/fetch'
import type { SgdbStatus } from '../../api/bindings'

setupApp()

const status = (over: Partial<SgdbStatus> = {}): SgdbStatus => ({
  key_set: true,
  cache: { search: 4, game: 3, assets: 2, not_found: 1 },
  images: {
    files: 12,
    bytes: 3 * 1024 ** 2,
    cap_bytes: 1024 ** 3,
    oldest_used_at: '2026-12-01T10:00:00Z',
  },
  replica: { upstream_requests: 20, upstream_failures: 2, busy_refusals: 1, last_failure_at: null },
  verified_games: 7,
  unverified_games: 5,
  ...over,
})

const answers = (me = admin(), body = status()) => ({
  'GET /api/v1/server-info': json(serverInfo()),
  'GET /api/v1/me': json(me),
  'GET /api/v1/admin/sgdb': json(body),
})

const facts = (): Record<string, string> => {
  const out: Record<string, string> = {}
  for (const dl of document.querySelectorAll('dl.facts')) {
    const cells = [...dl.children].map((c) => c.textContent?.trim() ?? '')
    for (let i = 0; i < cells.length; i += 2) out[cells[i]!] = cells[i + 1]!
  }
  return out
}

describe('the admin SGDB page', () => {
  it('needs server.settings', async () => {
    mockApi({
      'GET /api/v1/server-info': json(serverInfo()),
      'GET /api/v1/me': json(user()),
      'GET /api/v1/me/sessions': json([]),
    })
    await mountApp('/admin/sgdb')
    expect(where()).toBe('/profile')
  })

  it('shows the status, with the replica note, and an entry in the admin nav', async () => {
    mockApi(answers())
    await mountApp('/admin/sgdb')
    expect(facts()).toMatchObject({
      'API key': 'Set',
      Searches: '4',
      Games: '3',
      'Asset lists': '2',
      'Unknown IDs': '1',
      Files: '12',
      Size: '3 MiB',
      Limit: '1 GiB',
      'Requests to SGDB': '20',
      'Failed requests': '2',
      'Refused as busy': '1',
      'Last failure': 'Never',
      'Verified games': '7',
      'Unverified games': '5',
    })
    expect(facts()['Oldest use']).not.toBe('Never')
    expect(text()).toContain('of the replica that answered, since its start')
    expect(
      link('SGDB', document.querySelector('nav[aria-label="Admin"]')!).attributes('href'),
    ).toBe('/admin/sgdb')
  })

  it('says when no key is set', async () => {
    mockApi(
      answers(
        admin(),
        status({
          key_set: false,
          images: { files: 0, bytes: 0, cap_bytes: 1024, oldest_used_at: null },
        }),
      ),
    )
    await mountApp('/admin/sgdb')
    expect(facts()['API key']).toBe('Not set')
    expect(facts()['Oldest use']).toBe('Never')
    expect(text()).toContain('Without an API key')
  })

  it('reads the status again on Refresh', async () => {
    const api = mockApi(answers())
    await mountApp('/admin/sgdb')
    api.set('GET /api/v1/admin/sgdb', json(status({ verified_games: 8 })))
    await button('Refresh').trigger('click')
    await settle()
    expect(api.to('GET /api/v1/admin/sgdb')).toHaveLength(2)
    expect(facts()['Verified games']).toBe('8')
  })

  it('shows an error and keeps Refresh', async () => {
    mockApi({ ...answers(), 'GET /api/v1/admin/sgdb': apiError('internal', 500) })
    await mountApp('/admin/sgdb')
    expect(text()).toContain('The server had an error')
    expect(button('Refresh').exists()).toBe(true)
  })

  it('has no SGDB link in the nav without server.settings', async () => {
    mockApi({
      'GET /api/v1/server-info': json(serverInfo()),
      'GET /api/v1/me': json(admin({ permissions: ['users.manage'] })),
      'GET /api/v1/admin/users': json([]),
      'GET /api/v1/admin/roles': json([]),
    })
    await mountApp('/admin/users')
    expect(document.querySelector('nav[aria-label="Admin"] a[href="/admin/sgdb"]')).toBeNull()
  })
})
