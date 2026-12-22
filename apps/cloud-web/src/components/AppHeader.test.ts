// The header, the side menu and the marks of the current section (ADR 0093 § 4). jsdom has no layout, so the widths at
// which the parts show are checked by the screenshot tests.
import { describe, expect, it } from 'vitest'
import { mountApp, setupApp, where } from '../test/app'
import { alerts, button, settle } from '../test/dom'
import { admin, BOB_ID, serverInfo, user } from '../test/fixtures'
import { apiError, json, mockApi, noContent } from '../test/fetch'

setupApp()

const base = (me = user()) => ({
  'GET /api/v1/server-info': json(serverInfo()),
  'GET /api/v1/me': json(me),
  'GET /api/v1/user-games': json([]),
  'GET /api/v1/stats/games': json([]),
  'GET /api/v1/devices': json([]),
})

const labels = (root: string) =>
  [...document.querySelectorAll(`${root} nav a`)].map((a) => a.textContent?.trim())
const marked = (root: string) =>
  [...document.querySelectorAll(`${root} a[aria-current]`)].map((a) => a.textContent?.trim())
const menu = () => document.querySelector<HTMLElement>('[role="dialog"][aria-label="Menu"]')

const scrollTo = async (y: number) => {
  Object.defineProperty(window, 'scrollY', { value: y, configurable: true })
  window.dispatchEvent(new Event('scroll'))
  await settle()
}
const hidden = () => document.querySelector('.app-header')!.classList.contains('app-header--hidden')

async function openMenu(): Promise<void> {
  button('Open the menu').element.focus()
  await button('Open the menu').trigger('click')
  await settle()
}

describe('the header', () => {
  it('shows an icon and a name for each page the user can open', async () => {
    mockApi(base())
    await mountApp('/games')
    expect(labels('.app-header')).toEqual([
      'Games',
      'Saves',
      'Sessions',
      'Stats',
      'Devices',
      'Privacy',
      'Profile',
    ])
    const links = [...document.querySelectorAll('.app-header nav a')]
    expect(links.every((a) => a.querySelector('svg[aria-hidden="true"]') !== null)).toBe(true)
    expect(marked('.app-header')).toEqual(['Games'])
  })

  it('adds the public pages and Admin with their permissions', async () => {
    mockApi(base(admin({ permissions: ['stats.view_public', 'users.manage'] })))
    await mountApp('/games')
    expect(labels('.app-header')).toContain('Now playing')
    expect(labels('.app-header')).toContain('Rankings')
    expect(labels('.app-header')).toContain('Admin')
  })

  it('marks the section of a page below it', async () => {
    mockApi({
      ...base(user({ permissions: ['stats.view_public'] })),
      [`GET /api/v1/users/${BOB_ID}`]: apiError('not_found', 404),
      'GET /api/v1/snapshots/trash': json({ snapshots: [] }),
    })
    const { router } = await mountApp(`/users/${BOB_ID}`)
    expect(marked('.app-header')).toEqual(['Rankings'])
    await router.push('savesTrash')
    await settle()
    expect(marked('.app-header')).toEqual(['Saves'])
  })
})

describe('the header on a scroll', () => {
  it('leaves on the way down and comes back on the way up or for the focus', async () => {
    mockApi(base())
    await mountApp('/games')
    Object.defineProperty(document.documentElement, 'scrollHeight', {
      value: 5000,
      configurable: true,
    })
    await scrollTo(40)
    expect(hidden()).toBe(false)
    await scrollTo(300)
    expect(hidden()).toBe(true)
    // A tremble is no direction.
    await scrollTo(296)
    expect(hidden()).toBe(true)
    await scrollTo(200)
    expect(hidden()).toBe(false)
    await scrollTo(600)
    expect(hidden()).toBe(true)
    document.querySelector<HTMLElement>('.app-header a')!.focus()
    await settle()
    expect(hidden()).toBe(false)
    await scrollTo(0)
    expect(hidden()).toBe(false)
  })
})

describe('the side menu', () => {
  it('opens with the focus on the current page, and Escape gives the focus back', async () => {
    mockApi(base())
    await mountApp('/devices')
    await openMenu()
    expect(menu()).not.toBeNull()
    expect(labels('.side-menu')).toEqual(labels('.app-header'))
    expect(document.activeElement?.textContent?.trim()).toBe('Devices')
    document.activeElement!.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }),
    )
    await settle()
    expect(menu()).toBeNull()
    expect(document.activeElement?.id).toBe('menu-button')
  })

  it('closes when a page is chosen', async () => {
    mockApi(base())
    await mountApp('/games')
    await openMenu()
    const devices = [...menu()!.querySelectorAll('a')].find(
      (a) => a.textContent?.trim() === 'Devices',
    )!
    devices.click()
    await settle()
    expect(where()).toBe('/devices')
    expect(menu()).toBeNull()
  })

  it('logs out', async () => {
    const api = mockApi({ ...base(), 'POST /api/v1/auth/logout': noContent() })
    await mountApp('/games')
    await openMenu()
    await button('Log out', menu()!).trigger('click')
    await settle()
    expect(api.to('POST /api/v1/auth/logout')).toHaveLength(1)
    expect(where()).toBe('/login')
  })

  it('closes and shows the error when the logout fails', async () => {
    mockApi({ ...base(), 'POST /api/v1/auth/logout': apiError('internal', 500) })
    await mountApp('/games')
    await openMenu()
    await button('Log out', menu()!).trigger('click')
    await settle()
    expect(menu()).toBeNull()
    expect(alerts()).toHaveLength(1)
  })
})
