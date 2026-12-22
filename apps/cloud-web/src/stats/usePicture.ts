// "Save as image" (ADR 0099 § 5): the chart draws itself as a PNG, and the browser downloads it. The file is a Blob
// URL of this page, so nothing leaves the browser.
import type { CivilDate } from '@gtt/ui/chart'
import { ref } from 'vue'

export const pictureName = (from: CivilDate, to: CivilDate): string =>
  `gtt-playtime-${from}-to-${to}.png`

/** How long the Blob URL lives after the click: a browser may read it a moment later. */
const REVOKE_AFTER_MS = 1000

function download(bytes: Uint8Array<ArrayBuffer>, name: string): void {
  const url = URL.createObjectURL(new Blob([bytes], { type: 'image/png' }))
  const link = document.createElement('a')
  link.href = url
  link.download = name
  link.click()
  setTimeout(() => URL.revokeObjectURL(url), REVOKE_AFTER_MS)
}

export function usePicture() {
  const saving = ref(false)
  const error = ref<string | null>(null)

  /** `png` draws the chart of the range from `from` to `to`. */
  async function save(
    png: () => Promise<Uint8Array<ArrayBuffer>>,
    from: CivilDate,
    to: CivilDate,
  ): Promise<void> {
    if (saving.value) return
    saving.value = true
    error.value = null
    try {
      download(await png(), pictureName(from, to))
    } catch (thrown) {
      console.error('Cannot save the picture of the chart', thrown)
      error.value = 'The picture of the chart could not be made. Try again.'
    } finally {
      saving.value = false
    }
  }

  return { saving, error, save }
}
