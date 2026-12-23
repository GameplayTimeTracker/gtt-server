// @vitest-environment node
import { afterEach, describe, expect, it, vi } from 'vitest'
import { browserWeekStart } from './weekStart'

/** An `Intl.Locale` whose week info is `info`, as an engine with the property or the method has it. */
const stubLocale = (info: object) =>
  vi.stubGlobal('Intl', {
    ...Intl,
    // A constructor that returns an object gives that object.
    Locale: function Locale() {
      return info
    },
  })

afterEach(() => vi.unstubAllGlobals())

describe('the first day of the week', () => {
  it.each([
    [1, 'monday'],
    [6, 'saturday'],
    [7, 'sunday'],
    [5, 'monday'],
  ])('takes day %i of the locale as %s', (firstDay, expected) => {
    stubLocale({ getWeekInfo: () => ({ firstDay }) })
    expect(browserWeekStart('xx')).toBe(expected)
    stubLocale({ weekInfo: { firstDay } })
    expect(browserWeekStart('xx')).toBe(expected)
  })

  it('is Monday without week info, and for a tag that Intl refuses', () => {
    stubLocale({})
    expect(browserWeekStart('en-US')).toBe('monday')
    vi.unstubAllGlobals()
    expect(browserWeekStart('!')).toBe('monday')
  })
})
