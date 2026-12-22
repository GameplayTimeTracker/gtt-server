import { describe, expect, it, vi } from 'vitest'
import { alerts, button, field, fill, settle, statuses, text } from '../../test/dom'
import { mountApp, setupApp, where } from '../../test/app'
import { admin, adminUser, roles, serverInfo, user } from '../../test/fixtures'
import { apiError, json, mockApi, noContent } from '../../test/fetch'

setupApp()

const ME = admin()
const BOB = adminUser()
const CAROL = adminUser({
  id: '77777777-7777-4777-8777-777777777777',
  username: 'carol',
  email: 'carol@example.com',
  is_active: false,
  must_change_password: true,
})
const ROOT_ROW = adminUser({ id: ME.id, username: 'root', email: ME.email, roles: ['admin'] })

const base = () => ({
  'GET /api/v1/server-info': json(serverInfo()),
  'GET /api/v1/me': json(ME),
  'GET /api/v1/admin/users': json([ROOT_ROW, BOB, CAROL]),
  'GET /api/v1/admin/roles': json(roles),
})

const row = (username: string): HTMLElement =>
  [...document.querySelectorAll<HTMLElement>('.rows .row')].find(
    (r) => r.querySelector('.user__name strong')?.textContent?.trim() === username,
  )!

describe('the admin users page', () => {
  it('shows the picture of a user who has one and the initials of the others', async () => {
    const PIC = '55555555-5555-4555-8555-555555555555'
    mockApi({
      ...base(),
      'GET /api/v1/admin/users': json([ROOT_ROW, adminUser({ avatar: PIC })]),
    })
    await mountApp('/admin/users')
    expect(row('bob').querySelector('img')?.getAttribute('src')).toBe(`/api/v1/pictures/${PIC}/128`)
    expect(row('root').querySelector('img')).toBeNull()
    expect(row('root').querySelector('.avatar')?.textContent).toBe('RO')
  })

  it('is for admins only: a normal user goes to the profile', async () => {
    mockApi({
      'GET /api/v1/server-info': json(serverInfo()),
      'GET /api/v1/me': json(user()),
      'GET /api/v1/me/sessions': json([]),
    })
    await mountApp('/admin/users')
    expect(where()).toBe('/profile')
    expect(text()).not.toContain('Admin')
  })

  it('lists the users with their state', async () => {
    mockApi(base())
    await mountApp('/admin/users')
    expect(row('root').textContent).toContain('You')
    expect(row('bob').textContent).not.toContain('Disabled')
    expect(row('carol').textContent).toContain('Disabled')
    expect(row('carol').textContent).toContain('Must change password')
    // Nobody can disable their own account here.
    expect(row('root').querySelector('[aria-label="Disable root"]')).toBeNull()
    expect(row('bob').querySelector('[aria-label="Disable bob"]')).not.toBeNull()
    expect(row('carol').querySelector('[aria-label="Enable carol"]')).not.toBeNull()
  })

  it('creates a user with a role and a temporary password', async () => {
    const created = adminUser({
      id: '88888888-8888-4888-8888-888888888888',
      username: 'dave',
      email: 'dave@example.com',
      must_change_password: true,
    })
    const api = mockApi({ ...base(), 'POST /api/v1/admin/users': json(created, 201) })
    await mountApp('/admin/users')
    await fill('Email', 'dave@example.com')
    await fill('Username', 'dave')
    await fill('Temporary password', 'temporary-password-1')
    await field('Role').setValue('admin')
    await button('Create user').trigger('click')
    await settle()
    const posts = api.to('POST /api/v1/admin/users')
    expect(posts).toHaveLength(1)
    expect(posts[0]!.body).toEqual({
      email: 'dave@example.com',
      username: 'dave',
      password: 'temporary-password-1',
      role: 'admin',
    })
    expect(posts[0]!.headers['X-GTT-CSRF']).toBe('1')
    expect(row('dave').textContent).toContain('Must change password')
    expect(statuses().join(' ')).toContain('dave was created.')
  })

  it('shows a taken username next to the field', async () => {
    mockApi({ ...base(), 'POST /api/v1/admin/users': apiError('users.username_taken', 409) })
    await mountApp('/admin/users')
    await fill('Email', 'dave@example.com')
    await fill('Username', 'bob')
    await fill('Temporary password', 'temporary-password-1')
    await button('Create user').trigger('click')
    await settle()
    expect(field('Username').attributes('aria-invalid')).toBe('true')
    expect(alerts()).toEqual(['This username is already taken.'])
  })

  it('disables and enables a user', async () => {
    const api = mockApi({
      ...base(),
      [`PATCH /api/v1/admin/users/${BOB.id}`]: json({ ...BOB, is_active: false }),
      [`PATCH /api/v1/admin/users/${CAROL.id}`]: json({ ...CAROL, is_active: true }),
    })
    await mountApp('/admin/users')
    await button('Disable bob').trigger('click')
    await settle()
    expect(api.to(`PATCH /api/v1/admin/users/${BOB.id}`)[0]!.body).toEqual({ is_active: false })
    expect(row('bob').textContent).toContain('Disabled')
    expect(statuses().join(' ')).toContain('bob was disabled')

    await button('Enable carol').trigger('click')
    await settle()
    expect(api.to(`PATCH /api/v1/admin/users/${CAROL.id}`)[0]!.body).toEqual({ is_active: true })
    expect(row('carol').textContent).not.toContain('Disabled')
  })

  it('sets the role of a user', async () => {
    const api = mockApi({
      ...base(),
      [`PUT /api/v1/admin/users/${BOB.id}/roles`]: json({ ...BOB, roles: ['admin'] }),
    })
    await mountApp('/admin/users')
    expect(button('Set the role of bob').attributes('disabled')).toBeDefined()
    await field('Role of bob').setValue('admin')
    expect(button('Set the role of bob').attributes('disabled')).toBeUndefined()
    await button('Set the role of bob').trigger('click')
    await settle()
    expect(api.to(`PUT /api/v1/admin/users/${BOB.id}/roles`)[0]!.body).toEqual({ roles: ['admin'] })
    expect(statuses().join(' ')).toContain('bob now has the role admin')
  })

  it.each([
    ['users.last_admin', 'This is the last active admin.'],
    ['users.cannot_disable_self', 'You cannot disable your own account.'],
    ['auth.forbidden', 'You are not allowed to do this.'],
  ] as const)('shows %s in plain words, in the row', async (code, words) => {
    mockApi({
      ...base(),
      [`PUT /api/v1/admin/users/${BOB.id}/roles`]: apiError(code, 409),
    })
    await mountApp('/admin/users')
    await field('Role of bob').setValue('admin')
    await button('Set the role of bob').trigger('click')
    await settle()
    expect(row('bob').querySelector('[role="alert"]')?.textContent).toContain(words)
    expect(alerts().filter((a) => a.includes(words))).toHaveLength(1)
  })

  it('resets a password to a temporary one', async () => {
    const api = mockApi({
      ...base(),
      [`POST /api/v1/admin/users/${BOB.id}/password-reset`]: noContent(),
    })
    await mountApp('/admin/users')
    // jsdom does not focus a button on a click, as a browser does.
    button('Reset the password of bob').element.focus()
    await button('Reset the password of bob').trigger('click')
    await settle()
    const input = field('Temporary password for bob')
    expect(document.activeElement).toBe(input.element)

    await input.setValue('short')
    await button('Set temporary password').trigger('click')
    await settle()
    expect(alerts()).toContain('The temporary password needs at least 12 characters.')
    expect(api.to(`POST /api/v1/admin/users/${BOB.id}/password-reset`)).toHaveLength(0)

    await input.setValue('temporary-password-2')
    await button('Set temporary password').trigger('click')
    await settle()
    const posts = api.to(`POST /api/v1/admin/users/${BOB.id}/password-reset`)
    expect(posts).toHaveLength(1)
    expect(posts[0]!.body).toEqual({ temporary_password: 'temporary-password-2' })
    expect(posts[0]!.headers['X-GTT-CSRF']).toBe('1')
    expect(row('bob').textContent).toContain('Must change password')
    // The form is closed, and the focus is back on its button.
    expect(document.querySelector('input[type="password"][autocomplete="new-password"]')).not.toBe(
      input.element,
    )
    await vi.waitFor(() =>
      expect(document.activeElement?.getAttribute('aria-label')).toBe('Reset the password of bob'),
    )
  })
})

const openDialog = async (name: string) => {
  await button(`Delete ${name}`).trigger('click')
  await settle()
}
const dialogButton = () => button('Delete user')

describe('the admin users page: deletion', () => {
  const PENDING = adminUser({
    id: '99999999-9999-4999-8999-999999999999',
    username: 'frank',
    email: 'frank@example.com',
    is_active: false,
    deletion_requested_at: '2026-12-10T10:00:00Z',
    purge_after: '2027-01-09T12:00:00Z',
  })
  const withPending = () => ({
    ...base(),
    'GET /api/v1/admin/users': json([ROOT_ROW, BOB, CAROL, PENDING]),
  })
  it('offers Delete for others but not for the own row', async () => {
    mockApi(base())
    await mountApp('/admin/users')
    expect(row('root').querySelector('[aria-label="Delete root"]')).toBeNull()
    expect(row('bob').querySelector('[aria-label="Delete bob"]')).not.toBeNull()
  })

  it('keeps the button disabled until the username matches exactly', async () => {
    const api = mockApi({ ...base(), [`DELETE /api/v1/admin/users/${BOB.id}`]: json(BOB) })
    await mountApp('/admin/users')
    await openDialog('bob')
    expect(document.querySelector('[role="dialog"]')?.textContent).toContain('After 30 days')
    // The field has the focus.
    expect(document.activeElement?.tagName).toBe('INPUT')
    expect(dialogButton().attributes('disabled')).toBeDefined()
    for (const typed of ['bo', 'Bob', 'bob ', 'bobb']) {
      await fill('Type the username to confirm', typed)
      expect(dialogButton().attributes('disabled')).toBeDefined()
    }
    await dialogButton().trigger('submit')
    await settle()
    expect(api.to(`DELETE /api/v1/admin/users/${BOB.id}`)).toHaveLength(0)
    await fill('Type the username to confirm', 'bob')
    expect(dialogButton().attributes('disabled')).toBeUndefined()
  })

  it('deletes the user and shows the pending state without Enable', async () => {
    const api = mockApi({
      ...base(),
      [`DELETE /api/v1/admin/users/${BOB.id}`]: json({
        ...BOB,
        is_active: false,
        deletion_requested_at: '2026-12-20T10:00:00Z',
        purge_after: '2027-01-19T12:00:00Z',
      }),
    })
    await mountApp('/admin/users')
    await openDialog('bob')
    await fill('Type the username to confirm', 'bob')
    await dialogButton().trigger('click')
    await settle()
    const calls = api.to(`DELETE /api/v1/admin/users/${BOB.id}`)
    expect(calls).toHaveLength(1)
    expect(calls[0]!.headers['X-GTT-CSRF']).toBe('1')
    expect(document.querySelector('[role="dialog"]')).toBeNull()
    expect(row('bob').textContent).toContain('Deletion pending, purged on')
    expect(row('bob').querySelector('[aria-label="Enable bob"]')).toBeNull()
    expect(row('bob').querySelector('[aria-label="Delete bob"]')).toBeNull()
    expect(row('bob').querySelector('[aria-label="Cancel the deletion of bob"]')).not.toBeNull()
    expect(statuses().join(' ')).toContain('bob was disabled and will be deleted')
  })

  it('closes the dialog with Cancel and sends nothing', async () => {
    const api = mockApi(base())
    await mountApp('/admin/users')
    await openDialog('bob')
    await button('Cancel').trigger('click')
    await settle()
    expect(document.querySelector('[role="dialog"]')).toBeNull()
    expect(api.calls.filter((c) => c.method === 'DELETE')).toHaveLength(0)
  })

  it('shows the last-admin error in the dialog and keeps it', async () => {
    mockApi({
      ...base(),
      [`DELETE /api/v1/admin/users/${BOB.id}`]: apiError('users.last_admin', 409),
    })
    await mountApp('/admin/users')
    await openDialog('bob')
    await fill('Type the username to confirm', 'bob')
    await dialogButton().trigger('click')
    await settle()
    expect(alerts(document.querySelector('[role="dialog"]')!)[0]).toContain('last active admin')
    expect(alerts()).toHaveLength(1)
    expect(row('bob').textContent).not.toContain('Deletion pending')
  })

  it('shows a pending deletion with its date, Cancel deletion and no Enable', async () => {
    mockApi(withPending())
    await mountApp('/admin/users')
    const frank = row('frank')
    expect(frank.textContent).toContain('Deletion pending, purged on')
    expect(frank.textContent).toMatch(/purged on \w+ \d+, 2027|purged on .*2027/)
    expect(frank.querySelector('[aria-label="Enable frank"]')).toBeNull()
    expect(frank.querySelector('[aria-label="Cancel the deletion of frank"]')).not.toBeNull()
  })

  it('cancels a deletion', async () => {
    const api = mockApi({
      ...withPending(),
      [`POST /api/v1/admin/users/${PENDING.id}/cancel-deletion`]: json({
        ...PENDING,
        is_active: true,
        deletion_requested_at: null,
        purge_after: null,
      }),
    })
    await mountApp('/admin/users')
    await button('Cancel the deletion of frank').trigger('click')
    await settle()
    const calls = api.to(`POST /api/v1/admin/users/${PENDING.id}/cancel-deletion`)
    expect(calls).toHaveLength(1)
    expect(calls[0]!.headers['X-GTT-CSRF']).toBe('1')
    expect(row('frank').textContent).not.toContain('Deletion pending')
    expect(row('frank').querySelector('[aria-label="Disable frank"]')).not.toBeNull()
    expect(statuses().join(' ')).toContain('The deletion of frank was cancelled')
  })

  it('shows 409 users.deletion_not_pending when the deletion is already gone', async () => {
    mockApi({
      ...withPending(),
      [`POST /api/v1/admin/users/${PENDING.id}/cancel-deletion`]: apiError(
        'users.deletion_not_pending',
        409,
      ),
    })
    await mountApp('/admin/users')
    await button('Cancel the deletion of frank').trigger('click')
    await settle()
    expect(alerts()).toEqual(['This user is not waiting to be deleted. Reload the page.'])
  })

  it('explains users.deletion_pending in words', async () => {
    mockApi({
      ...base(),
      [`PATCH /api/v1/admin/users/${CAROL.id}`]: apiError('users.deletion_pending', 409),
    })
    await mountApp('/admin/users')
    await button('Enable carol').trigger('click')
    await settle()
    expect(alerts()[0]).toContain('Cancel the deletion first')
  })
})
