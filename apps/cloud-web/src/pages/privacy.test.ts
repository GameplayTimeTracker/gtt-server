import { describe, expect, it } from 'vitest'
import { alerts, button, settle, statuses, text } from '../test/dom'
import { mountApp, setupApp } from '../test/app'
import { privacy, serverInfo, user } from '../test/fixtures'
import { apiError, json, mockApi } from '../test/fetch'

setupApp()

const base = () => ({
  'GET /api/v1/server-info': json(serverInfo()),
  'GET /api/v1/me': json(user()),
})

const radio = (value: string): HTMLInputElement =>
  document.querySelector<HTMLInputElement>(`input[name="default-visibility"][value="${value}"]`)!

describe('the privacy page', () => {
  it('shows the default visibility with what it means, and the private session as off', async () => {
    mockApi({ ...base(), 'GET /api/v1/me/privacy': json(privacy()) })
    await mountApp('/privacy')
    expect(radio('public').checked).toBe(true)
    expect(radio('private').checked).toBe(false)
    expect(text()).toContain('Other people on this server can see')
    expect(text()).toContain('Other people see nothing of you')
    expect(text()).toContain('State: Off')
    // Nothing to turn off.
    expect(button('Turn off').attributes('disabled')).toBeDefined()
  })

  it('is in the navigation', async () => {
    mockApi({ ...base(), 'GET /api/v1/me/privacy': json(privacy()) })
    await mountApp('/privacy')
    expect(document.querySelector('nav a[href="/privacy"]')).not.toBeNull()
  })

  it('saves the default visibility at once', async () => {
    const api = mockApi({
      ...base(),
      'GET /api/v1/me/privacy': json(privacy()),
      'PATCH /api/v1/me/privacy': json(
        privacy({ default_visibility: 'private', effective_visibility: 'private' }),
      ),
    })
    await mountApp('/privacy')
    radio('private').dispatchEvent(new Event('change'))
    await settle()
    const patches = api.to('PATCH /api/v1/me/privacy')
    expect(patches).toHaveLength(1)
    expect(patches[0]!.body).toEqual({ default_visibility: 'private' })
    expect(patches[0]!.headers['X-GTT-CSRF']).toBe('1')
    expect(radio('private').checked).toBe(true)
    expect(statuses().join(' ')).toContain('default visibility is now private')
  })

  it.each([
    ['For 1 hour', { mode: 'for', hours: 1 }],
    ['For 4 hours', { mode: 'for', hours: 4 }],
    ['Until I turn it off', { mode: 'on' }],
  ])('starts a private session: %s', async (name, request) => {
    const api = mockApi({
      ...base(),
      'GET /api/v1/me/privacy': json(privacy()),
      'PATCH /api/v1/me/privacy': json(
        privacy({ private_session: { mode: 'on' }, effective_visibility: 'private' }),
      ),
    })
    await mountApp('/privacy')
    await button(name).trigger('click')
    await settle()
    expect(api.to('PATCH /api/v1/me/privacy')[0]!.body).toEqual({ private_session: request })
    expect(text()).toContain('State: On until you turn it off')
    expect(button('Turn off').attributes('disabled')).toBeUndefined()
  })

  it('shows a timed session with its end in local time, and turns it off', async () => {
    // Same local day as now, so that the page shows the time only.
    const sameDay = new Date()
    sameDay.setHours(23, 30, 0, 0)
    const api = mockApi({
      ...base(),
      'GET /api/v1/me/privacy': json(
        privacy({
          private_session: { mode: 'until', until: sameDay.toISOString() },
          effective_visibility: 'private',
        }),
      ),
      'PATCH /api/v1/me/privacy': json(privacy()),
    })
    await mountApp('/privacy')
    expect(text()).toContain('State: On until 23:30')
    await button('Turn off').trigger('click')
    await settle()
    expect(api.to('PATCH /api/v1/me/privacy')[0]!.body).toEqual({
      private_session: { mode: 'off' },
    })
    expect(text()).toContain('State: Off')
  })

  it('says so when the default is private', async () => {
    mockApi({
      ...base(),
      'GET /api/v1/me/privacy': json(
        privacy({ default_visibility: 'private', effective_visibility: 'private' }),
      ),
    })
    await mountApp('/privacy')
    expect(text()).toContain('you are hidden whatever this says')
  })

  it('shows a failed change in words, and keeps the old state', async () => {
    mockApi({
      ...base(),
      'GET /api/v1/me/privacy': json(privacy()),
      'PATCH /api/v1/me/privacy': apiError('auth.busy', 503),
    })
    await mountApp('/privacy')
    await button('For 1 hour').trigger('click')
    await settle()
    expect(alerts()).toEqual(['The server is busy. Try again in a moment.'])
    expect(text()).toContain('State: Off')
  })

  it('shows a load error with a retry', async () => {
    mockApi({ ...base(), 'GET /api/v1/me/privacy': apiError('internal', 500) })
    await mountApp('/privacy')
    expect(alerts()[0]).toContain('The server had an error.')
    expect(button('Try again')).toBeDefined()
  })
})
