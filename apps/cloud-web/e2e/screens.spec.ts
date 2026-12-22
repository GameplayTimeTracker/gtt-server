// Every page of the web UI, in the built-in Dark and Light themes, and the pages at a phone's width (ADR 0092,
// ADR 0094). A test fails when the page logs an error, calls an address that the fake API does not answer, or scrolls
// sideways. With SCREENSHOTS_COMPARE=1 (scripts/screenshots.sh) it also compares each page with the picture in the
// ignored local folder e2e/__screenshots__; CI does not compare, because no picture is in the repository. To take new
// pictures: scripts/screenshots.sh --update.
import { expect, test, type Page } from '@playwright/test'
import {
  answer,
  GAME_ID,
  NOW,
  OTHER_ID,
  picture,
  presenceStream,
  SECOND_GAME_ID,
  UNVERIFIED_GAME_ID,
  type Scenario,
} from './fake-api'

type Scheme = 'dark' | 'light'
type Action = (page: Page) => Promise<void>
type Shot = [name: string, path: string, scenario?: Scenario, action?: Action]

const COMPARE = process.env.SCREENSHOTS_COMPARE === '1'
const PHONE = { width: 390, height: 844 }
const NARROW = { width: 800, height: 800 }

const loggedOut: Scenario = { loggedOut: true, registration: 'open' }
const empty: Scenario = { empty: true }

const PAIRING = `/oauth/authorize?${new URLSearchParams({
  response_type: 'code',
  client_id: 'gtt-desktop',
  redirect_uri: 'http://127.0.0.1:47123/cb',
  code_challenge: 'E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM',
  code_challenge_method: 'S256',
  state: 'af0ifjsldkj3k4l5m6n7o8p9',
  device_name: 'Living room PC',
})}`

const press =
  (name: string | RegExp): Action =>
  async (page) => {
    await page.getByRole('button', { name }).first().click()
  }
const inDialog =
  (name: string | RegExp): Action =>
  async (page) => {
    await press(name)(page)
    await page.getByRole('dialog').waitFor()
  }

/** Chooses a landscape picture for the profile. The browser draws it, so no picture is in the repository. */
const choosePicture: Action = async (page) => {
  const base64 = await page.evaluate(() => {
    const canvas = document.createElement('canvas')
    canvas.width = 1200
    canvas.height = 800
    const context = canvas.getContext('2d')!
    const gradient = context.createLinearGradient(0, 0, 1200, 800)
    gradient.addColorStop(0, 'hsl(160 45% 42%)')
    gradient.addColorStop(1, 'hsl(200 40% 22%)')
    context.fillStyle = gradient
    context.fillRect(0, 0, 1200, 800)
    return canvas.toDataURL('image/png').split(',')[1]!
  })
  await page.locator('input[type=file]').setInputFiles({
    name: 'upload.png',
    mimeType: 'image/png',
    buffer: Buffer.from(base64, 'base64'),
  })
  await page.getByRole('heading', { name: 'Crop your picture' }).waitFor()
  await page.getByText(/^Square of/).waitFor()
}

const many: Scenario = { manyGames: true }

/** The chart draws the range that the page asks for: its caption says when the answer is there. */
const captioned = (page: Page, range: RegExp): Promise<void> =>
  expect(page.locator('figcaption')).toContainText(range)

const kind =
  (name: 'Month' | 'Year', range: RegExp): Action =>
  async (page) => {
    await press(name)(page)
    await captioned(page, range)
  }

const custom =
  (from: string, to: string): Action =>
  async (page) => {
    await press('Custom')(page)
    await page.getByLabel('From', { exact: true }).fill(from)
    await page.getByLabel('To', { exact: true }).fill(to)
  }

const customRange =
  (from: string, to: string, range: RegExp): Action =>
  async (page) => {
    await custom(from, to)(page)
    await captioned(page, range)
  }

const SHOTS: Shot[] = [
  ['setup', '/setup', { setup: true }],
  ['login', '/login', loggedOut],
  ['login-no-tls', '/login', { ...loggedOut, tls: false, registration: 'closed' }],
  ['register', '/register', loggedOut],
  ['invite', '/invite?token=aW52aXRlLXRva2VuLWZvci10aGUtYXVkaXQ', loggedOut],
  ['change-password', '/change-password', { mustChange: true }],
  ['oauth-authorize', PAIRING],
  ['oauth-authorize-invalid', '/oauth/authorize'],
  ['not-found', '/no/such/page'],
  ['games', '/games'],
  ['game', `/games/${GAME_ID}`],
  ['game-unverified', `/games/${UNVERIFIED_GAME_ID}`],
  ['saves', '/saves'],
  ['save', `/saves/${GAME_ID}`],
  ['save-files-open', `/saves/${GAME_ID}`, {}, press(/^Show the files/)],
  ['save-delete', `/saves/${GAME_ID}`, {}, inDialog(/^Delete/)],
  ['trash', '/saves/trash'],
  ['trash-purge', '/saves/trash', {}, inDialog(/^Delete/)],
  ['sessions', '/sessions'],
  // The fixed "now" is a Monday: the week before it has more to show.
  [
    'stats',
    '/stats',
    many,
    async (page) => {
      await press(/^Previous/)(page)
      await captioned(page, /14 to 20 December 2026/)
    },
  ],
  ['stats-month', '/stats', many, kind('Month', /1 to 31 December 2026/)],
  ['stats-year', '/stats', many, kind('Year', /per week, 1 January to 31 December 2026/)],
  [
    'stats-years',
    '/stats',
    many,
    customRange('2022-01-01', '2026-12-21', /per month, 1 January 2022/),
  ],
  [
    'stats-day',
    '/stats',
    many,
    customRange('2026-12-19', '2026-12-19', /per day, 19 December 2026/),
  ],
  [
    'stats-line',
    '/stats',
    many,
    async (page) => {
      await kind('Month', /1 to 31 December 2026/)(page)
      await press('Line')(page)
    },
  ],
  [
    'stats-table',
    '/stats',
    many,
    async (page) => {
      await press(/^Previous/)(page)
      await captioned(page, /14 to 20 December 2026/)
      await page.getByText('Show as table').click()
    },
  ],
  [
    'stats-range-invalid',
    '/stats',
    many,
    async (page) => {
      await custom('2026-12-20', '2026-12-01')(page)
      await page.getByRole('alert').waitFor()
    },
  ],
  ['devices', '/devices'],
  ['devices-rename', '/devices', {}, press(/^Rename/)],
  ['devices-revoke', '/devices', {}, inDialog(/^Revoke/)],
  ['profile', '/profile'],
  ['profile-picture-crop', '/profile', {}, choosePicture],
  ['profile-picture-delete', '/profile', {}, inDialog('Remove picture')],
  ['privacy', '/privacy'],
  ['feed', '/feed'],
  ['user', `/users/${OTHER_ID}`],
  ['rankings', '/rankings'],
  ['admin-users', '/admin/users'],
  ['admin-users-delete', '/admin/users', {}, inDialog('Delete yuki_h')],
  ['admin-users-reset-password', '/admin/users', {}, inDialog('Reset the password of oskar')],
  ['admin-invites', '/admin/invites'],
  ['admin-invites-created', '/admin/invites', {}, press('Create invite')],
  ['admin-storage', '/admin/storage'],
  ['admin-user-saves', `/admin/users/${OTHER_ID}/saves`],
  [
    'admin-user-saves-unlock',
    `/admin/users/${OTHER_ID}/saves`,
    {},
    (page) => page.locator(`#open-${GAME_ID}`).click(),
  ],
  [
    'admin-user-saves-open',
    `/admin/users/${OTHER_ID}/saves`,
    {},
    (page) => page.locator(`#open-${SECOND_GAME_ID}`).click(),
  ],
  ['admin-settings', '/admin/settings'],
  ['admin-sgdb', '/admin/sgdb'],
  ['admin-catalog', '/admin/catalog'],
  [
    'admin-catalog-merge',
    '/admin/catalog',
    {},
    async (page) => {
      await press('Merge copper tide into…')(page)
      await inDialog('Merge copper tide into Copper Tide Racing')(page)
    },
  ],
  ['admin-audit', '/admin/audit'],
  ['empty-games', '/games', empty],
  ['empty-sessions', '/sessions', empty],
  ['empty-saves', '/saves', empty],
  ['empty-trash', '/saves/trash', empty],
  ['empty-stats', '/stats', empty],
  ['empty-devices', '/devices', empty],
  ['empty-feed', '/feed', empty],
  ['empty-rankings', '/rankings', empty],
]

/** Between a phone and a wide window: the nav items are icons (AppHeader.vue). */
const NARROW_SHOTS: Shot[] = SHOTS.filter(
  ([name]) =>
    name.startsWith('stats') ||
    ['games', 'save', 'empty-stats', 'admin-users', 'admin-audit'].includes(name),
)

/** The phone shots: the states that change at a phone's width. */
const PHONE_SHOTS: Shot[] = [
  ...SHOTS.filter(([name]) => !name.startsWith('empty-') || name === 'empty-stats'),
  ['menu', '/games', {}, press('Open the menu')],
  ['picture-row', '/profile', {}, press(/^Picture from/)],
]

async function open(
  page: Page,
  scheme: Scheme,
  path: string,
  scenario: Scenario,
): Promise<string[]> {
  const problems: string[] = []
  // The browser logs the 401 of `GET /me` on the logged-out pages; that answer is the scenario itself.
  const expected401 = scenario.loggedOut || scenario.setup
  page.on('console', (message) => {
    if (message.type() !== 'error' && message.type() !== 'warning') return
    if (expected401 && message.text().includes('401')) return
    problems.push(message.text())
  })
  page.on('pageerror', (error) => problems.push(error.message))
  await page.route('**/api/v1/**', async (route) => {
    const request = route.request()
    const url = request.url()
    if (new URL(url).pathname === '/api/v1/presence/stream') {
      await route.fulfill({ contentType: 'text/event-stream', body: presenceStream(scenario) })
      return
    }
    const image = picture(url)
    if (image) {
      await route.fulfill({ contentType: 'image/svg+xml', body: image })
      return
    }
    const reply = answer(request.method(), url, scenario)
    if (reply === null) problems.push(`no answer for ${request.method()} ${url}`)
    await route.fulfill({
      status: reply?.status ?? 404,
      contentType: 'application/json',
      body: reply?.body === undefined ? '' : JSON.stringify(reply.body),
    })
  })
  await page.clock.setFixedTime(NOW)
  await page.emulateMedia({ colorScheme: scheme })
  await page.goto(path)
  await page.locator('#page-heading').waitFor()
  await expect(page.getByText('Loading…')).toHaveCount(0)
  return problems
}

async function shoot(page: Page, problems: string[], name: string): Promise<void> {
  // The pictures load lazily: a full-page shot needs all of them.
  await page.evaluate(async () => {
    for (const image of document.images) image.loading = 'eager'
    await document.fonts.ready
  })
  await page.waitForFunction(() => [...document.images].every((image) => image.complete))
  const sideways = await page.evaluate(
    () => document.documentElement.scrollWidth - document.documentElement.clientWidth,
  )
  expect(sideways, 'the page scrolls sideways').toBe(0)
  if (COMPARE) {
    // A modal covers the window, not the page behind it.
    const fullPage = (await page.locator('[aria-modal="true"]').count()) === 0
    await expect(page).toHaveScreenshot(`${name}.png`, { fullPage })
  }
  expect(problems).toEqual([])
}

for (const scheme of ['dark', 'light'] as const) {
  test.describe(scheme, () => {
    for (const [name, path, scenario = {}, action] of SHOTS) {
      test(name, async ({ page }) => {
        const problems = await open(page, scheme, path, scenario)
        await action?.(page)
        await shoot(page, problems, `${scheme}/${name}`)
      })
    }
  })
}

test.describe('phone', () => {
  test.use({ viewport: PHONE, isMobile: true, hasTouch: true })
  for (const [name, path, scenario = {}, action] of PHONE_SHOTS) {
    test(name, async ({ page }) => {
      const problems = await open(page, 'dark', path, scenario)
      await action?.(page)
      await shoot(page, problems, `phone/${name}`)
    })
  }
})

test.describe('narrow', () => {
  test.use({ viewport: NARROW })
  for (const [name, path, scenario = {}, action] of NARROW_SHOTS) {
    test(name, async ({ page }) => {
      const problems = await open(page, 'light', path, scenario)
      await action?.(page)
      await shoot(page, problems, `narrow/${name}`)
    })
  }
})

for (const [name, viewport] of [
  ['wide', { width: 1280, height: 800 }],
  ['phone', PHONE],
] as const) {
  test(`the scroll position after a link, back, forward and a reload, ${name}`, async ({
    page,
  }) => {
    await page.setViewportSize(viewport)
    const problems = await open(page, 'dark', '/games', many)
    const position = () => page.evaluate(() => Math.round(window.scrollY))
    await page.evaluate(() => window.scrollTo(0, 400))
    await expect.poll(position).toBe(400)
    // A click by script: Playwright's own click would scroll to the link first.
    const game = page.locator(`main a[href="/games/${GAME_ID}"]`).first()
    await game.evaluate((link: HTMLElement) => link.click())
    await expect(page).toHaveURL(/\/games\/./)
    await expect(page.locator('#page-heading')).toBeFocused()
    await expect.poll(position).toBe(0)

    await page.goBack()
    await expect.poll(position).toBe(400)
    await expect(page.locator('#page-heading')).toBeFocused()
    await page.reload()
    await expect.poll(position).toBe(400)

    await page.goForward()
    await expect(page).toHaveURL(/\/games\/./)
    await expect.poll(position).toBe(0)
    await page.goBack()
    await expect.poll(position).toBe(400)
    expect(problems).toEqual([])
  })
}
