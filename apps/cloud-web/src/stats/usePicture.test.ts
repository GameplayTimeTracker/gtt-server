import { afterEach, describe, expect, it, vi } from 'vitest'
import { pictureName, usePicture } from './usePicture'

afterEach(() => {
  vi.useRealTimers()
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

function stubDownload() {
  const created: Blob[] = []
  const revoked: string[] = []
  vi.stubGlobal(
    'URL',
    Object.assign(class extends URL {}, {
      createObjectURL: (blob: Blob) => {
        created.push(blob)
        return `blob:${created.length}`
      },
      revokeObjectURL: (url: string) => revoked.push(url),
    }),
  )
  const clicked: { href: string; download: string }[] = []
  vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (
    this: HTMLAnchorElement,
  ) {
    clicked.push({ href: this.href, download: this.download })
  })
  return { created, revoked, clicked }
}

describe('saving the chart as a picture', () => {
  it('downloads a PNG named by the range and revokes the URL afterwards', async () => {
    vi.useFakeTimers()
    const { created, revoked, clicked } = stubDownload()
    const picture = usePicture()
    await picture.save(async () => new Uint8Array([1, 2]), '2026-12-01', '2026-12-31')
    expect(clicked).toEqual([
      { href: 'blob:1', download: 'gtt-playtime-2026-12-01-to-2026-12-31.png' },
    ])
    expect(created[0]!.type).toBe('image/png')
    expect(revoked).toEqual([])
    vi.runAllTimers()
    expect(revoked).toEqual(['blob:1'])
    expect(picture.error.value).toBeNull()
    expect(picture.saving.value).toBe(false)
  })

  it('says so when the picture cannot be made, and downloads nothing', async () => {
    const { clicked } = stubDownload()
    vi.spyOn(console, 'error').mockImplementation(() => {})
    const picture = usePicture()
    await picture.save(
      async () => Promise.reject(new Error('no canvas')),
      '2026-12-01',
      '2026-12-31',
    )
    expect(picture.error.value).toContain('could not be made')
    expect(clicked).toEqual([])
    expect(picture.saving.value).toBe(false)
  })

  it('names the file', () => {
    expect(pictureName('2026-01-01', '2026-01-01')).toBe(
      'gtt-playtime-2026-01-01-to-2026-01-01.png',
    )
  })
})
