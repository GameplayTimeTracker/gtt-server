import { describe, expect, it, vi } from 'vitest'
import { alerts, button, field, fill, settle, statuses, text } from '../test/dom'
import { mountApp, setupApp, where } from '../test/app'
import { serverInfo, session, user } from '../test/fixtures'
import { apiError, json, mockApi, noContent } from '../test/fetch'

setupApp()

const CURRENT = '55555555-5555-4555-8555-555555555555'
const OTHER = '66666666-6666-4666-8666-666666666666'

const sessionsList = () => [
  session({ id: OTHER, user_agent: 'Chrome on Windows', created_at: '2026-12-05T10:00:00Z' }),
  session({ id: CURRENT, current: true, user_agent: 'Firefox on Linux', last_ip: '10.0.0.7' }),
]

const base = () => ({
  'GET /api/v1/server-info': json(serverInfo()),
  'GET /api/v1/me': json(user()),
  'GET /api/v1/me/sessions': json(sessionsList()),
})

describe('the profile page', () => {
  it('shows the account and the active sessions, with this session marked and first', async () => {
    mockApi(base())
    await mountApp('/profile')
    expect(text()).toContain('ada@example.com')
    const rows = [...document.querySelectorAll('.rows .row')].map((r) => r.textContent ?? '')
    expect(rows).toHaveLength(2)
    expect(rows[0]).toContain('Firefox on Linux')
    expect(rows[0]).toContain('This session')
    expect(rows[0]).toContain('10.0.0.7')
    expect(rows[1]).toContain('Chrome on Windows')
    expect(rows[1]).not.toContain('This session')
  })

  it('revokes another session', async () => {
    const api = mockApi({
      ...base(),
      [`DELETE /api/v1/me/sessions/${OTHER}`]: noContent(),
    })
    await mountApp('/profile')
    const revokeButtons = [...document.querySelectorAll('button')].filter((b) =>
      (b.getAttribute('aria-label') ?? '').startsWith('Revoke the session'),
    )
    expect(revokeButtons).toHaveLength(2)
    // The second row is the other session.
    api.set('GET /api/v1/me/sessions', json([sessionsList()[1]]))
    revokeButtons[1]!.click()
    await settle()
    const deletes = api.to(`DELETE /api/v1/me/sessions/${OTHER}`)
    expect(deletes).toHaveLength(1)
    expect(deletes[0]!.headers['X-GTT-CSRF']).toBe('1')
    expect(document.querySelectorAll('.rows .row')).toHaveLength(1)
    expect(statuses()).toContain('The session was revoked.')
    expect(where()).toBe('/profile')
  })

  it('logs out when the user revokes the current session', async () => {
    const api = mockApi({
      ...base(),
      [`DELETE /api/v1/me/sessions/${CURRENT}`]: noContent(),
    })
    await mountApp('/profile')
    const current = [...document.querySelectorAll('button')].find((b) =>
      (b.getAttribute('aria-label') ?? '').includes('(this session)'),
    )!
    current.click()
    await settle()
    expect(api.to(`DELETE /api/v1/me/sessions/${CURRENT}`)).toHaveLength(1)
    expect(where()).toBe('/login')
    // The header shows no user any more.
    expect(document.querySelector('nav[aria-label="Main"]')).toBeNull()
  })

  it('saves the display name, and removes it when the field is empty', async () => {
    const api = mockApi({
      ...base(),
      'PATCH /api/v1/me': (call) =>
        json(user({ display_name: (call.body as { display_name: string | null }).display_name })),
    })
    await mountApp('/profile')
    await fill('Display name', 'Ada L.')
    await button('Save display name').trigger('click')
    await settle()
    expect(api.to('PATCH /api/v1/me')[0]!.body).toEqual({ display_name: 'Ada L.' })
    expect(api.to('PATCH /api/v1/me')[0]!.headers['X-GTT-CSRF']).toBe('1')
    expect(statuses()).toContain('Display name saved.')
    // The header shows the display name now.
    expect(document.querySelector('.app-header__user')!.textContent).toContain('Ada L.')

    await fill('Display name', '   ')
    await button('Save display name').trigger('click')
    await settle()
    expect(api.to('PATCH /api/v1/me')[1]!.body).toEqual({ display_name: null })
    expect(statuses()).toContain('Display name removed.')
  })

  it('shows a refused display name next to the field', async () => {
    mockApi({
      ...base(),
      'PATCH /api/v1/me': apiError('validation.failed', 422, {
        details: { display_name: 'validation.display_name_too_long' },
      }),
    })
    await mountApp('/profile')
    await fill('Display name', 'x'.repeat(80))
    await button('Save display name').trigger('click')
    await settle()
    expect(field('Display name').attributes('aria-invalid')).toBe('true')
    expect(alerts()).toEqual(['The display name can have at most 64 characters.'])
  })
})

describe('the session of the page', () => {
  it('forgets the user and goes to the login page when a call answers 401 auth.unauthenticated', async () => {
    mockApi({
      ...base(),
      'GET /api/v1/me/sessions': apiError('auth.unauthenticated', 401),
    })
    await mountApp('/profile')
    await vi.waitFor(() => expect(where()).toBe('/login'))
    expect(document.querySelector('nav[aria-label="Main"]')).toBeNull()
    expect(text()).toContain('Sign in')
  })

  it('logs out through the header and shows the login page', async () => {
    const api = mockApi({ ...base(), 'POST /api/v1/auth/logout': noContent() })
    await mountApp('/profile')
    await button('Log out').trigger('click')
    await settle()
    const posts = api.to('POST /api/v1/auth/logout')
    expect(posts).toHaveLength(1)
    expect(posts[0]!.headers['X-GTT-CSRF']).toBe('1')
    expect(where()).toBe('/login')
    expect(text()).not.toContain('Log out')
  })

  it('moves the focus to the page heading after a navigation, and sets the tab title', async () => {
    mockApi({
      'GET /api/v1/server-info': json(serverInfo()),
      'GET /api/v1/me': apiError('auth.unauthenticated', 401),
    })
    const { router } = await mountApp('/login')
    expect(document.title).toBe('Sign in – GTT Cloud')
    await router.push('register')
    await settle()
    expect(document.activeElement?.id).toBe('page-heading')
    expect(document.activeElement?.tagName).toBe('H1')
    expect(document.title).toBe('Create an account – GTT Cloud')
  })
})

const DELETE_FIELD = 'Current password, to delete the account'

describe('the profile page: public profile link and account deletion', () => {
  const ME = user({ permissions: ['stats.view_public'] })
  const withMe = () => ({ ...base(), 'GET /api/v1/me': json(ME) })

  it('links to the own public profile', async () => {
    mockApi(withMe())
    await mountApp('/profile')
    const a = [...document.querySelectorAll('a')].find(
      (x) => x.textContent === 'View your public profile',
    )
    expect(a?.getAttribute('href')).toBe(`/users/${ME.id}`)
  })

  it('offers no link without the permission to see public pages', async () => {
    mockApi(base())
    await mountApp('/profile')
    expect(text()).not.toContain('View your public profile')
  })

  it('explains the deletion, and asks for the password and a second confirmation', async () => {
    const api = mockApi({ ...withMe(), 'POST /api/v1/me/delete': noContent() })
    await mountApp('/profile')
    expect(text()).toContain('disables it at once')
    expect(text()).toContain('After 30 days')
    expect(text()).toContain('an administrator can stop the deletion')
    // An empty password does not even ask for the confirmation.
    await button('Delete account').trigger('click')
    await settle()
    expect(alerts()).toEqual(['Enter your current password to delete the account.'])
    expect(api.to('POST /api/v1/me/delete')).toHaveLength(0)

    await fill(DELETE_FIELD, 'correct horse battery')
    await button('Delete account').trigger('click')
    await settle()
    // Nothing is sent before the second step.
    expect(api.to('POST /api/v1/me/delete')).toHaveLength(0)
    await button('Yes, delete my account').trigger('click')
    await settle()
    const posts = api.to('POST /api/v1/me/delete')
    expect(posts).toHaveLength(1)
    expect(posts[0]!.body).toEqual({ current_password: 'correct horse battery' })
    expect(posts[0]!.headers['X-GTT-CSRF']).toBe('1')
    // The page forgets the user and goes to the login page.
    expect(where()).toBe('/login')
  })

  it('lets the user cancel at the second step', async () => {
    const api = mockApi({ ...withMe(), 'POST /api/v1/me/delete': noContent() })
    await mountApp('/profile')
    await fill(DELETE_FIELD, 'correct horse battery')
    await button('Delete account').trigger('click')
    await settle()
    await button('Cancel').trigger('click')
    await settle()
    expect(api.to('POST /api/v1/me/delete')).toHaveLength(0)
    expect(document.body.textContent).not.toContain('Yes, delete my account')
    expect(where()).toBe('/profile')
  })

  it('says that the password is wrong (401) and stays on the page', async () => {
    mockApi({ ...withMe(), 'POST /api/v1/me/delete': apiError('auth.invalid_credentials', 401) })
    await mountApp('/profile')
    await fill(DELETE_FIELD, 'wrong password!!')
    await button('Delete account').trigger('click')
    await settle()
    await button('Yes, delete my account').trigger('click')
    await settle()
    expect(where()).toBe('/profile')
    expect(alerts()).toEqual(['This is not your current password.'])
    expect(field(DELETE_FIELD).attributes('aria-invalid')).toBe('true')
    expect(document.body.textContent).not.toContain('Yes, delete my account')
  })

  it('shows another error in words', async () => {
    mockApi({ ...withMe(), 'POST /api/v1/me/delete': apiError('users.last_admin', 409) })
    await mountApp('/profile')
    await fill(DELETE_FIELD, 'correct horse battery')
    await button('Delete account').trigger('click')
    await settle()
    await button('Yes, delete my account').trigger('click')
    await settle()
    expect(alerts()[0]).toContain('last active admin')
    expect(where()).toBe('/profile')
  })
})
