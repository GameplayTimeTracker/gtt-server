// @vitest-environment node
// ADR 0017: the web UI draws text and marks on the theme's surfaces, and every pair that it draws is a row of the
// contrast table (frontend.md § Accessibility baseline). This test keeps it that way, as the desktop's contrast tests
// do. Every color token that a style of the web UI uses must be one of the tokens below, and every pair of them
// that the UI draws is in the table and passes in both built-in themes.
import { chartCssVars, contrastOfColors, DEFAULT_PALETTE, panelColor } from '@gtt/ui/chart'
import {
  checkContrast,
  CONTRAST_PAIRS,
  DARK_THEME,
  LIGHT_THEME,
  TOKENS,
  type TokenPath,
} from '@gtt/ui/theme'
import { readdirSync, readFileSync, statSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'

const HERE = import.meta.dirname

/** What the pages draw, and where. The shared classes (`@gtt/ui/styles/components.css`) draw the same pairs. */
const DRAWN: readonly (readonly [foreground: TokenPath, background: TokenPath, drawn: string])[] = [
  ['colors.text', 'colors.background', 'page text, fields, messages'],
  ['colors.text', 'colors.surface', 'header, panels'],
  ['colors.textMuted', 'colors.background', 'hints and tags in rows and messages'],
  ['colors.textMuted', 'colors.surface', 'hints in panels and the header'],
  ['colors.link', 'colors.background', 'links on the page'],
  ['colors.link', 'colors.surface', 'links in panels and the header'],
  ['colors.text', 'colors.input', 'rows under the pointer, chosen tabs, initials of a game'],
  ['colors.buttonText', 'colors.button', 'buttons'],
  ['colors.buttonText', 'colors.buttonNegative', 'the plain-HTTP banner'],
  ['colors.buttonText', 'colors.buttonPositive', 'the tick of the current picture'],
  ['colors.buttonPositive', 'colors.surface', 'the outline of the current picture'],
  ['colors.focusRing', 'colors.background', 'the focus ring'],
  ['colors.focusRing', 'colors.surface', 'the focus ring in panels'],
]

/**
 * Colors that carry no information that the text does not carry too: outlines, the bar of an error message, and the
 * shade over the part of a picture that a crop leaves out.
 */
const DECORATIVE: readonly TokenPath[] = ['colors.border', 'colors.buttonNegative', 'colors.shadow']

const TOKEN_OF_VAR = new Map<string, TokenPath>([
  ...TOKENS.flatMap((t) => (t.cssVar === null ? [] : [[t.cssVar, t.path] as const])),
  // The scrim is the shadow color, made translucent (css.ts of `@gtt/ui`).
  ['--color-scrim', 'colors.shadow'],
])
const drawn = new Set<TokenPath>([...DRAWN.flatMap(([fg, bg]) => [fg, bg]), ...DECORATIVE])

function* files(dir: string): Generator<string> {
  for (const name of readdirSync(dir)) {
    const path = join(dir, name)
    if (statSync(path).isDirectory()) yield* files(path)
    else if (/\.(?:vue|css)$/.test(name)) yield path
  }
}

/** The CSS of a file: a style file whole, a component's style blocks, without comments. */
function cssOf(path: string): string {
  const source = readFileSync(path, 'utf8')
  const css = path.endsWith('.css')
    ? source
    : [...source.matchAll(/<style[^>]*>([\s\S]*?)<\/style>/g)].map((m) => m[1]).join('\n')
  return css.replace(/\/\*[\s\S]*?\*\//g, '')
}

const SOURCES = [...files(HERE)]

describe('the colors the web UI draws', () => {
  it('finds the sources', () => {
    expect(SOURCES.length).toBeGreaterThan(10)
  })

  it.each(SOURCES.map((path) => [path.slice(HERE.length + 1), path]))(
    '%s uses only colors that a listed pair covers, and no literal color',
    (_, path) => {
      const css = cssOf(path!)
      for (const [, cssVar] of css.matchAll(/var\((--color-[\w-]+)\)/g)) {
        const token = TOKEN_OF_VAR.get(cssVar!)
        expect(token, `${cssVar} is no theme token`).toBeDefined()
        expect(drawn.has(token!), `${path} draws ${token}, which no listed pair covers`).toBe(true)
      }
      expect(css).not.toMatch(/#[0-9a-fA-F]{3,8}\b|\b(?:rgba?|hsla?|oklch|oklab)\(/)
      expect(css).not.toMatch(/filter\s*:/)
    },
  )

  it.each(DRAWN)('%s on %s (%s) is in the contrast table', (foreground, background) => {
    const found = CONTRAST_PAIRS.find(
      (p) => p.foreground === foreground && p.background === background,
    )
    expect(found).toBeDefined()
  })

  it.each([
    ['Dark', DARK_THEME],
    ['Light', LIGHT_THEME],
  ])('every listed pair passes in %s, at any text size', (_, theme) => {
    const results = checkContrast(theme)
    for (const [foreground, background] of DRAWN) {
      const result = results.find((r) => r.foreground === foreground && r.background === background)
      expect(result?.passes, `${foreground} on ${background}: ${result?.ratio}`).toBe(true)
    }
  })
})

// The chart's colors come from the palette, not from the theme. What the web UI applies must be seen on its panels.
describe.each([
  ['Dark', DARK_THEME],
  ['Light', LIGHT_THEME],
])('the default chart palette on %s', (_, theme) => {
  it('gives every mark an edge of 3:1 on a panel', () => {
    const panel = panelColor(theme.colors.surface, theme.colors.background)
    const edges = chartCssVars(DEFAULT_PALETTE.colors, panel).filter(([name]) =>
      name.startsWith('--chart-edge-'),
    )
    expect(edges).toHaveLength(11)
    for (const [, edge] of edges) {
      expect(contrastOfColors(edge, panel)).toBeGreaterThanOrEqual(3)
    }
  })
})
