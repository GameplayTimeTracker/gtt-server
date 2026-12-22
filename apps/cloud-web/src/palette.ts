// The colors of the chart (ADR 0099 § 3, § 4): the default palette, until the user's own palettes come with the sync
// of S6. `applyChartPalette` follows the theme on the root, so the edges are right in Dark and in Light.
import { applyChartPalette, DEFAULT_PALETTE } from '@gtt/ui/chart'

/** Call it after `startTheme`. Returns a function that stops following the theme. */
export const startPalette = (): (() => void) => applyChartPalette(DEFAULT_PALETTE.colors)
