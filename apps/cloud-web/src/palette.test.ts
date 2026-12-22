import { chartCssVars, DEFAULT_PALETTE, panelColor } from '@gtt/ui/chart'
import { DARK_THEME, LIGHT_THEME } from '@gtt/ui/theme'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { startPalette } from './palette'
import { startTheme } from './theme'

const root = document.documentElement
const read = (name: string) => root.style.getPropertyValue(name)

const expected = (theme: typeof DARK_THEME) =>
  new Map(
    chartCssVars(DEFAULT_PALETTE.colors, panelColor(theme.colors.surface, theme.colors.background)),
  )

afterEach(() => {
  vi.unstubAllGlobals()
  root.removeAttribute('style')
})

describe('the chart palette of the web UI', () => {
  it('is the built-in Pastel', () => {
    expect(DEFAULT_PALETTE.name).toBe('Pastel')
  })

  it('follows the switch between Dark and Light', async () => {
    const listeners: (() => void)[] = []
    const query = {
      matches: false,
      addEventListener: (_: string, listener: () => void) => listeners.push(listener),
      removeEventListener: () => {},
    }
    vi.stubGlobal('matchMedia', () => query)
    const stopTheme = startTheme()
    const stopPalette = startPalette()

    expect(read('--chart-1')).toBe(expected(DARK_THEME).get('--chart-1'))
    for (const [name, value] of expected(DARK_THEME)) expect(read(name)).toBe(value)

    query.matches = true
    listeners.forEach((listener) => listener())
    await vi.waitFor(() => {
      for (const [name, value] of expected(LIGHT_THEME)) expect(read(name)).toBe(value)
    })
    // The palette has another edge on white than on the dark panel, so the switch was seen.
    expect(expected(LIGHT_THEME).get('--chart-edge-1')).not.toBe(
      expected(DARK_THEME).get('--chart-edge-1'),
    )

    stopPalette()
    stopTheme()
  })
})
