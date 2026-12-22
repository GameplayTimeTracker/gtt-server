import { PlaytimeChart } from '@gtt/ui/chart'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { apiError, json, mockApi, type Answer } from '../test/fetch'
import { mountApp, setupApp } from '../test/app'
import { alerts, button, fill, settle, statuses, text } from '../test/dom'
import { GAME_A, GAME_B, serverInfo, totals, user, userGame } from '../test/fixtures'

setupApp()

// A Tuesday, at noon of the browser's zone.
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] })
  vi.setSystemTime(new Date(2026, 11, 22, 12))
  vi.spyOn(navigator, 'language', 'get').mockReturnValue('en-GB')
  return () => vi.useRealTimers()
})

const query = (call: { url: string }) => new URL(call.url, 'http://x').searchParams

/** One bucket for the whole range, with time for both games. */
const answerFor = (url: string, seconds = [5400, 600], other = 0) => {
  const q = query({ url })
  return json({
    unit: q.get('unit'),
    games: [
      { user_game_id: GAME_A, seconds: seconds[0] },
      { user_game_id: GAME_B, seconds: seconds[1] },
    ],
    other_games: other > 0 ? 3 : 0,
    buckets: [{ from: q.get('from'), to: q.get('to'), values: seconds, other }],
  })
}

const base = () => ({
  'GET /api/v1/server-info': json(serverInfo()),
  'GET /api/v1/me': json(user()),
  'GET /api/v1/user-games': json([userGame(), userGame({ id: GAME_B, display_name: 'Celeste' })]),
  'GET /api/v1/stats/games': json([
    { user_game_id: GAME_B, totals: totals({ total_seconds: 600 }) },
    { user_game_id: GAME_A, totals: totals({ total_seconds: 5400 }) },
  ]),
  'GET /api/v1/stats/daily': (call: { url: string }) => answerFor(call.url),
})

const DAILY = 'GET /api/v1/stats/daily'

async function open(extra: Record<string, Answer> = {}) {
  const api = mockApi({ ...base(), ...extra })
  const app = await mountApp('/stats')
  const last = () => Object.fromEntries(query(api.to(DAILY).at(-1)!))
  return { api, last, ...app }
}

const click = async (name: string | RegExp) => {
  await button(name).trigger('click')
  await settle()
}

const caption = () => document.querySelector('figcaption')?.textContent ?? ''

describe('the range of the stats chart', () => {
  it('opens on the week that holds today, from Monday, in the browser zone', async () => {
    const { api, last } = await open()
    expect(last()).toEqual({
      from: '2026-12-21',
      to: '2026-12-27',
      tz: Intl.DateTimeFormat().resolvedOptions().timeZone,
      unit: 'day',
      week_start: 'monday',
    })
    expect(button('Week').attributes('aria-pressed')).toBe('true')
    expect(button('Next week').attributes('disabled')).toBeDefined()
    expect(button('Today').attributes('disabled')).toBeDefined()
    expect(statuses()).toContain('21 to 27 December 2026')
    expect(api.calls.every((c) => c.method === 'GET')).toBe(true)
  })

  it('starts the week where the locale does', async () => {
    vi.spyOn(navigator, 'language', 'get').mockReturnValue('en-US')
    const { last } = await open()
    expect(last()).toMatchObject({ from: '2026-12-20', week_start: 'sunday' })
  })

  it('steps through weeks, months and years, and back to today', async () => {
    const { last } = await open()
    await click('Previous week')
    expect(last()).toMatchObject({ from: '2026-12-14', to: '2026-12-20' })
    await click('Next week')
    expect(last()).toMatchObject({ from: '2026-12-21' })
    await click('Month')
    expect(last()).toMatchObject({ from: '2026-12-01', to: '2026-12-31', unit: 'day' })
    await click('Previous month')
    expect(last()).toMatchObject({ from: '2026-11-01', to: '2026-11-30' })
    await click('Today')
    expect(last()).toMatchObject({ from: '2026-12-01' })
    await click('Year')
    expect(last()).toMatchObject({ from: '2026-01-01', to: '2026-12-31', unit: 'week' })
    await click('Previous year')
    expect(last()).toMatchObject({ from: '2025-01-01', to: '2025-12-31' })
  })

  it('takes two dates, from a single day to 7320 days, with the unit of the length', async () => {
    const { api, last } = await open()
    await click('Custom')
    await fill('From', '2026-12-10')
    await fill('To', '2026-12-10')
    await settle()
    expect(last()).toMatchObject({ from: '2026-12-10', to: '2026-12-10', unit: 'day' })
    await fill('From', '2022-01-01')
    await settle()
    expect(last()).toMatchObject({ from: '2022-01-01', unit: 'month' })

    const asked = api.to(DAILY).length
    await fill('From', '2026-12-11')
    expect(alerts()).toEqual(['The first date must not be after the last one.'])
    await fill('From', '2000-01-01')
    expect(alerts()).toEqual(['A range can have at most 7320 days (20 years).'])
    await fill('From', '')
    expect(alerts()).toEqual(['Enter both dates.'])
    await settle()
    expect(api.to(DAILY)).toHaveLength(asked)
  })

  it('moves a custom range by its length', async () => {
    const { last } = await open()
    await click('Custom')
    await fill('From', '2026-12-01')
    await fill('To', '2026-12-10')
    await click('Previous range')
    expect(last()).toMatchObject({ from: '2026-11-21', to: '2026-11-30' })
    await click('Today')
    expect(last()).toMatchObject({ from: '2026-12-13', to: '2026-12-22' })
  })
})

describe('the chart on the stats page', () => {
  it('draws a bar for each game, with a legend and a table, and lines on request', async () => {
    const { wrapper } = await open()
    expect(caption()).toContain('Playtime per day, 21 to 27 December 2026: 1 h 40 m')
    expect(document.querySelectorAll('svg.chart path.bar')).toHaveLength(2)
    const legend = [...document.querySelectorAll('.legend li')].map((li) => li.textContent)
    expect(legend[0]).toContain('Hollow Knight')
    expect(legend[0]).toContain('1 h 30 m')
    expect(legend[1]).toContain('Celeste')
    expect(document.querySelector('figure table')?.textContent).toContain('Hollow Knight')

    await click('Line')
    expect(wrapper.findComponent(PlaytimeChart).props('type')).toBe('line')
    expect(document.querySelectorAll('svg.chart path.bar')).toHaveLength(0)
    expect(document.querySelectorAll('svg.chart g.marker').length).toBeGreaterThan(0)
  })

  it('has one series for the other games', async () => {
    await open({ [DAILY]: (call) => answerFor(call.url, [5400, 600], 60) })
    expect(text(document.querySelector('.legend')!)).toContain('Other games')
  })

  it('shows the empty state for a range without playtime, and no picture to save', async () => {
    await open({ [DAILY]: (call) => answerFor(call.url, [0, 0]) })
    expect(text()).toContain('No playtime in 21 to 27 December 2026')
    expect(document.querySelector('figure')).toBeNull()
    expect(button('Save as image').attributes('disabled')).toBeDefined()
  })

  it('drops the late answer of an older range', async () => {
    mockApi(base())
    const real = globalThis.fetch
    const held: (() => void)[] = []
    let hold = false
    vi.stubGlobal('fetch', async (input: RequestInfo | URL, init?: RequestInit) => {
      const answer = await real(input, init)
      if (hold && String(input).includes('from=2026-12-14')) {
        await new Promise<void>((resolve) => held.push(resolve))
      }
      return answer
    })
    await mountApp('/stats')
    hold = true
    await click('Previous week')
    // The week before is on its way; the chart still shows this one.
    expect(caption()).toContain('21 to 27 December 2026')
    await click('Previous week')
    expect(caption()).toContain('7 to 13 December 2026')
    held.forEach((release) => release())
    await settle()
    expect(caption()).toContain('7 to 13 December 2026')
  })

  it.each([
    ['rate_limited', 429, 'The server is busy with other statistics. Try again in a moment.'],
    [
      'request.timeout',
      408,
      'The server took too long to add up this range. Try again, or choose a shorter range.',
    ],
    ['validation.failed', 422, 'Some fields are not valid.'],
  ] as const)('says %s and asks again with Try again', async (code, status, sentence) => {
    const { api } = await open({ [DAILY]: apiError(code, status) })
    expect(alerts()).toEqual([`${sentence} Try again`])
    expect(document.querySelector('figure')).toBeNull()
    api.set(DAILY, (call) => answerFor(call.url))
    await click('Try again')
    expect(alerts()).toEqual([])
    expect(document.querySelector('figure')).not.toBeNull()
  })

  it('saves the chart as a picture that is named by its range', async () => {
    const { wrapper } = await open()
    const names: string[] = []
    vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (
      this: HTMLAnchorElement,
    ) {
      names.push(this.download)
    })
    URL.createObjectURL = () => 'blob:x'
    URL.revokeObjectURL = () => {}
    const exposed = wrapper.findComponent(PlaytimeChart).vm.$.exposed!
    exposed.toPng = async () => new Uint8Array([1])
    await click('Save as image')
    expect(names).toEqual(['gtt-playtime-2026-12-21-to-2026-12-27.png'])
    expect(alerts()).toEqual([])

    exposed.toPng = async () => Promise.reject(new Error('no canvas'))
    vi.spyOn(console, 'error').mockImplementation(() => {})
    await click('Save as image')
    expect(alerts()).toEqual(['The picture of the chart could not be made. Try again.'])
    // The message belongs to the chart that was there.
    await click('Line')
    expect(alerts()).toEqual([])
  })
})

describe('the totals on the stats page', () => {
  it('lists the games, most played first', async () => {
    await open()
    const rows = [...document.querySelectorAll('.rows .row')].map((r) => r.textContent ?? '')
    expect(rows[0]).toContain('Hollow Knight')
    expect(rows[0]).toContain('1 h 30 m')
    expect(rows[1]).toContain('Celeste')
  })

  it('shows an error and asks again, and the chart does not wait for the names', async () => {
    const { api } = await open({ 'GET /api/v1/user-games': apiError('internal', 500) })
    expect(alerts()).toEqual(['The server had an error. Try again later. Try again'])
    expect(text(document.querySelector('.legend')!)).toContain('Unknown game')
    api.set('GET /api/v1/user-games', base()['GET /api/v1/user-games'])
    await click('Try again')
    expect(alerts()).toEqual([])
    expect(text(document.querySelector('.legend')!)).toContain('Hollow Knight')
  })
})
