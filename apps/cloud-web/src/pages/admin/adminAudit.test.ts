import { describe, expect, it } from 'vitest'
import { alerts, button, field, link, settle, text } from '../../test/dom'
import { mountApp, setupApp, where } from '../../test/app'
import { admin, serverInfo, user } from '../../test/fixtures'
import { apiError, json, mockApi } from '../../test/fetch'
import type { AuditEntry } from '../../api/bindings'

setupApp()

const LIST = 'GET /api/v1/admin/audit'
const entry = (over: Partial<AuditEntry> = {}): AuditEntry => ({
  id: 'e1',
  created_at: '2026-12-10T12:00:00Z',
  action: 'user.disable',
  actor: { id: 'u-root', username: 'root', deleted: false },
  target_type: 'user',
  target_id: 'u-bob',
  target_user: { id: 'u-bob', username: 'bob', deleted: false },
  details: [{ key: 'reason', value: 'spam' }],
  ip: '203.0.113.7',
  ...over,
})
const reader = () => admin({ permissions: ['audit.read'] })
const base = (page: unknown = { entries: [entry()], next_before: null }) => ({
  'GET /api/v1/server-info': json(serverInfo()),
  'GET /api/v1/me': json(reader()),
  [LIST]: json(page),
})
const localInstant = (y: number, m: number, d: number) => new Date(y, m - 1, d).toISOString()

describe('the admin audit page: access', () => {
  it('needs audit.read', async () => {
    mockApi({
      'GET /api/v1/server-info': json(serverInfo()),
      'GET /api/v1/me': json(user()),
      'GET /api/v1/me/sessions': json([]),
    })
    await mountApp('/admin/audit')
    expect(where()).toBe('/profile')
  })

  it('has a nav entry only with its permission', async () => {
    mockApi(base())
    await mountApp('/admin/audit')
    const nav = document.querySelector('nav[aria-label="Admin"]')!
    expect(link('Audit log', nav).attributes('href')).toBe('/admin/audit')
    expect(nav.textContent).not.toContain('Catalog')
  })
})

describe('the admin audit page: entries', () => {
  it('shows time, action, actor, target, IP and the details list', async () => {
    mockApi(base())
    await mountApp('/admin/audit')
    const li = document.querySelector('ol li')!
    expect(li.querySelector('code')!.textContent).toBe('user.disable')
    expect(li.querySelector('time')!.getAttribute('datetime')).toBe('2026-12-10T12:00:00Z')
    expect(text(li)).toContain('Actor: root')
    expect(text(li)).toContain('Target: bob')
    expect(text(li)).toContain('203.0.113.7')
    expect(li.querySelector('dt')!.textContent).toBe('reason')
    expect(li.querySelector('dd')!.textContent).toBe('spam')
  })

  it('names a purged user and a target that is no user', async () => {
    mockApi(
      base({
        entries: [
          entry({
            actor: { id: 'u-gone', username: null, deleted: true },
            target_user: { id: 'u-gone2', username: null, deleted: true },
          }),
          entry({
            id: 'e2',
            actor: null,
            action: 'catalog.merge',
            target_type: 'game',
            target_id: 'game-1',
            target_user: null,
            details: [],
            ip: null,
          }),
        ],
        next_before: null,
      }),
    )
    await mountApp('/admin/audit')
    const items = [...document.querySelectorAll('ol li')]
    expect(text(items[0]!)).toContain('Actor: deleted user (u-gone)')
    expect(text(items[0]!)).toContain('Target: deleted user (u-gone2)')
    expect(text(items[1]!)).toContain('Actor: system')
    expect(text(items[1]!)).toContain('Target: game game-1')
    expect(items[1]!.querySelector('dl')).toBeNull()
  })

  it('loads more with before', async () => {
    const api = mockApi({
      ...base(),
      [LIST]: (c) =>
        c.url.includes('before=')
          ? json({ entries: [entry({ id: 'e2', action: 'user.enable' })], next_before: null })
          : json({ entries: [entry()], next_before: 'e1' }),
    })
    await mountApp('/admin/audit')
    await button('Load more').trigger('click')
    await settle()
    expect(api.calls.at(-1)!.url).toBe('/api/v1/admin/audit?before=e1')
    expect(document.querySelectorAll('ol li')).toHaveLength(2)
    expect(document.body.textContent).not.toContain('Load more')
  })

  it('shows an error by its code', async () => {
    mockApi({ ...base(), [LIST]: apiError('internal', 500) })
    await mountApp('/admin/audit')
    expect(alerts()).toEqual(['The server had an error. Try again later.'])
  })
})

describe('the filters', () => {
  it('sends them as instants of local days and writes them to the address', async () => {
    const api = mockApi(base())
    await mountApp('/admin/audit')
    expect(api.calls.at(-1)!.url).toBe('/api/v1/admin/audit')
    await field('User').setValue(' bob ')
    await field('From').setValue('2026-12-01')
    await field('To').setValue('2026-12-31')
    await field('Action').setValue('user.disable')
    await field('Target type').setValue('user')
    await button('Apply filters').trigger('submit')
    await settle()
    const params = new URL(api.calls.at(-1)!.url, 'http://x').searchParams
    expect(params.get('user')).toBe('bob')
    expect(params.get('from')).toBe(localInstant(2026, 12, 1))
    // The to day is included: the filter is the start of the next day.
    expect(params.get('to')).toBe(localInstant(2026, 12, 32))
    expect(params.get('action')).toBe('user.disable')
    expect(params.get('target_type')).toBe('user')
    expect(where()).toBe(
      '/admin/audit?user=bob&from=2026-12-01&to=2026-12-31&action=user.disable&target_type=user',
    )
  })

  it('reads the address on load and fills the form', async () => {
    const api = mockApi(base())
    await mountApp('/admin/audit?user=bob&from=2026-12-01&action=save.unlock&to=bad&action2=x')
    const params = new URL(api.calls.at(-1)!.url, 'http://x').searchParams
    expect(params.get('user')).toBe('bob')
    expect(params.get('from')).toBe(localInstant(2026, 12, 1))
    expect(params.has('to')).toBe(false)
    expect(params.get('action')).toBe('save.unlock')
    expect((field('User').element as HTMLInputElement).value).toBe('bob')
    expect((field('From').element as HTMLInputElement).value).toBe('2026-12-01')
    expect((field('To').element as HTMLInputElement).value).toBe('')
    expect((field('Action').element as HTMLSelectElement).value).toBe('save.unlock')
  })

  it('ignores an action that is not in the list', async () => {
    const api = mockApi(base())
    await mountApp('/admin/audit?action=nope')
    expect(api.calls.at(-1)!.url).toBe('/api/v1/admin/audit')
  })

  it('clears the filters and the address', async () => {
    const api = mockApi(base())
    await mountApp('/admin/audit?user=bob')
    await button('Clear filters').trigger('click')
    await settle()
    expect(api.calls.at(-1)!.url).toBe('/api/v1/admin/audit')
    expect(where()).toBe('/admin/audit')
  })

  it('links Export CSV with the applied filters, without paging', async () => {
    mockApi(base({ entries: [entry()], next_before: 'e1' }))
    await mountApp('/admin/audit?user=bob&action=user.disable')
    const href = link('Export CSV').attributes('href')!
    expect(href).toBe('/api/v1/admin/audit/export?user=bob&action=user.disable')
    expect(link('Export CSV').attributes('download')).toBeDefined()
    // Typing alone does not change the link: it follows the filters of the list.
    await field('User').setValue('carol')
    expect(link('Export CSV').attributes('href')).toBe(href)
    await button('Apply filters').trigger('submit')
    await settle()
    expect(link('Export CSV').attributes('href')).toBe(
      '/api/v1/admin/audit/export?user=carol&action=user.disable',
    )
  })

  it('lists every action of the protocol and Any', async () => {
    mockApi(base())
    await mountApp('/admin/audit')
    const options = [...(field('Action').element as HTMLSelectElement).options].map((o) => o.text)
    expect(options[0]).toBe('Any')
    expect(options).toContain('catalog.merge')
    expect(options).toHaveLength(24)
  })
})
