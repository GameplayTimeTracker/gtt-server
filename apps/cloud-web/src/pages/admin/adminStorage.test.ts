import { describe, expect, it } from 'vitest'
import { alerts, button, field, link, settle, statuses, text } from '../../test/dom'
import { mountApp, setupApp, where } from '../../test/app'
import { admin, adminUser, roles, serverInfo, user, userStorage } from '../../test/fixtures'
import { apiError, json, mockApi } from '../../test/fetch'

setupApp()

const GIB = 1024 ** 3
const viewer = () => admin({ permissions: ['storage.view'] })
const overview = () =>
  json({
    users: [
      userStorage({ username: 'bob', used_bytes: 2 * GIB, reserved_bytes: 1024 ** 2 }),
      userStorage({ user_id: 'u2', username: 'carol', quota_bytes: null, used_bytes: 10 }),
    ],
    total_used_bytes: 2 * GIB + 10,
    total_reserved_bytes: 1024 ** 2,
    volume_free_bytes: 50 * GIB,
    volume_total_bytes: 100 * GIB,
  })
const answers = (me: ReturnType<typeof admin>) => ({
  'GET /api/v1/server-info': json(serverInfo()),
  'GET /api/v1/me': json(me),
  'GET /api/v1/admin/storage': overview(),
})

describe('the admin storage page', () => {
  it('needs storage.view', async () => {
    mockApi({
      'GET /api/v1/server-info': json(serverInfo()),
      'GET /api/v1/me': json(user()),
      'GET /api/v1/me/sessions': json([]),
    })
    await mountApp('/admin/storage')
    expect(where()).toBe('/profile')
  })

  it('lists users in the server order with the volume, and has an admin nav entry', async () => {
    mockApi({
      'GET /api/v1/server-info': json(serverInfo()),
      'GET /api/v1/me': json(viewer()),
      'GET /api/v1/admin/storage': overview(),
    })
    await mountApp('/admin/storage')
    expect(text()).toContain('50 GiB free of 100 GiB')
    const rows = [...document.querySelectorAll('tbody tr')]
    expect(rows).toHaveLength(2)
    expect(rows[0]!.textContent).toContain('bob')
    expect(rows[0]!.textContent).toContain('2 GiB')
    expect(rows[0]!.textContent).toContain('1 MiB')
    expect(rows[0]!.textContent).toContain('5 GiB')
    expect(rows[1]!.textContent).toContain('Unlimited')
    expect(link('Storage', document.querySelector('nav[aria-label="Admin"]')!).exists()).toBe(true)
  })

  it('has no links to the saves without files.read_any', async () => {
    mockApi(answers(viewer()))
    await mountApp('/admin/storage')
    expect(document.querySelectorAll('a[aria-label^="Saves of"]')).toHaveLength(0)
  })

  it('links to the saves of each user with files.read_any, also without users.manage', async () => {
    // This page is then the only way to the saves: the user list needs users.manage.
    mockApi(answers(admin({ permissions: ['storage.view', 'files.read_any'] })))
    await mountApp('/admin/storage')
    expect(link('Saves of bob').attributes('href')).toBe(
      `/admin/users/${userStorage().user_id}/saves`,
    )
    expect(link('Saves of carol').attributes('href')).toBe('/admin/users/u2/saves')
  })

  it('shows an error by its code', async () => {
    mockApi({
      'GET /api/v1/server-info': json(serverInfo()),
      'GET /api/v1/me': json(viewer()),
      'GET /api/v1/admin/storage': apiError('internal', 500),
    })
    await mountApp('/admin/storage')
    expect(alerts()).toEqual(['The server had an error. Try again later.'])
  })
})

describe('the quota editor in the admin user list', () => {
  const ME = admin({ permissions: ['users.manage', 'storage.view'] })
  const BOB = adminUser()
  const put = `PUT /api/v1/admin/users/${BOB.id}/quota`
  const base = () => ({
    'GET /api/v1/server-info': json(serverInfo()),
    'GET /api/v1/me': json(ME),
    'GET /api/v1/admin/users': json([BOB]),
    'GET /api/v1/admin/roles': json(roles),
    'GET /api/v1/admin/storage': overview(),
  })

  it('shows usage and the quota in GiB, with Unlimited unticked', async () => {
    mockApi(base())
    await mountApp('/admin/users')
    expect(text()).toContain('Storage: 2 GiB used')
    expect((field('Quota of bob (GiB)').element as HTMLInputElement).value).toBe('5')
    expect((field('Unlimited for bob').element as HTMLInputElement).checked).toBe(false)
  })

  it('has no editor without storage.view', async () => {
    mockApi({ ...base(), 'GET /api/v1/me': json(admin()) })
    await mountApp('/admin/users')
    expect(text()).not.toContain('Storage:')
  })

  it('saves a new value in bytes, and then Unlimited as null', async () => {
    const api = mockApi({
      ...base(),
      [put]: (c) =>
        json(userStorage({ quota_bytes: (c.body as { quota_bytes: number | null }).quota_bytes })),
    })
    await mountApp('/admin/users')
    expect(button('Save quota').attributes('disabled')).toBeDefined()
    await field('Quota of bob (GiB)').setValue('2.5')
    await button('Save quota').trigger('click')
    await settle()
    expect(api.to(put)[0]!.body).toEqual({ quota_bytes: 2.5 * GIB })
    expect(api.to(put)[0]!.headers['X-GTT-CSRF']).toBe('1')
    expect(statuses()).toContain('The quota was saved.')
    expect((field('Quota of bob (GiB)').element as HTMLInputElement).value).toBe('2.5')

    await field('Unlimited for bob').setValue(true)
    expect((field('Quota of bob (GiB)').element as HTMLInputElement).disabled).toBe(true)
    await button('Save quota').trigger('click')
    await settle()
    expect(api.to(put)[1]!.body).toEqual({ quota_bytes: null })
    expect(statuses()).toContain('The quota is now unlimited.')
  })

  it('goes from Unlimited back to a value', async () => {
    const api = mockApi({
      ...base(),
      'GET /api/v1/admin/storage': json({
        users: [userStorage({ quota_bytes: null })],
        total_used_bytes: 0,
        total_reserved_bytes: 0,
        volume_free_bytes: 1,
        volume_total_bytes: 2,
      }),
      [put]: json(userStorage({ quota_bytes: GIB })),
    })
    await mountApp('/admin/users')
    expect((field('Quota of bob (GiB)').element as HTMLInputElement).disabled).toBe(true)
    await field('Unlimited for bob').setValue(false)
    await field('Quota of bob (GiB)').setValue('1')
    await button('Save quota').trigger('click')
    await settle()
    expect(api.to(put)[0]!.body).toEqual({ quota_bytes: GIB })
  })

  it('rejects text that is not a size without a request', async () => {
    const api = mockApi(base())
    await mountApp('/admin/users')
    await field('Quota of bob (GiB)').setValue('lots')
    await button('Save quota').trigger('click')
    await settle()
    expect(api.to(put)).toHaveLength(0)
    expect(alerts()).toEqual(['Enter the quota in GiB, like 5 or 2.5, or tick Unlimited.'])
  })

  it('shows a server error by its code', async () => {
    mockApi({ ...base(), [put]: apiError('not_found', 404) })
    await mountApp('/admin/users')
    await field('Quota of bob (GiB)').setValue('1')
    await button('Save quota').trigger('click')
    await settle()
    expect(alerts()).toEqual(['That item does not exist any more. Reload the page.'])
  })
})
