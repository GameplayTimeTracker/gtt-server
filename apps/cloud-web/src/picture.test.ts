// @vitest-environment node
import { describe, expect, it } from 'vitest'
import {
  MAX_PICTURE_BYTES,
  clampSquare,
  dragCorner,
  initialSquare,
  moveSquare,
  pictureContentType,
  refusePicture,
  resizeSquare,
} from './picture'

describe('the file of a picture', () => {
  it('maps the extension to the content type, whatever its case', () => {
    expect(pictureContentType('a.jpg')).toBe('image/jpeg')
    expect(pictureContentType('a.JPEG')).toBe('image/jpeg')
    expect(pictureContentType('a.png')).toBe('image/png')
    expect(pictureContentType('a.webp')).toBe('image/webp')
    expect(pictureContentType('a.b.svg')).toBe('image/svg+xml')
    expect(pictureContentType('a.gif')).toBeNull()
    expect(pictureContentType('a.avif')).toBeNull()
    expect(pictureContentType('noextension')).toBeNull()
  })

  it('refuses another type, an empty file and a file over 10 MiB', () => {
    expect(refusePicture({ name: 'a.png', size: 10 })).toBeNull()
    expect(refusePicture({ name: 'a.png', size: MAX_PICTURE_BYTES })).toBeNull()
    expect(refusePicture({ name: 'a.png', size: MAX_PICTURE_BYTES + 1 })).toContain('10 MiB')
    expect(refusePicture({ name: 'a.gif', size: 10 })).toContain('not supported')
    expect(refusePicture({ name: 'a.png', size: 0 })).toContain('empty')
  })
})

describe('the crop square', () => {
  it('starts as the largest square in the middle', () => {
    expect(initialSquare(400, 200)).toEqual({ x: 100, y: 0, size: 200 })
    expect(initialSquare(100, 300)).toEqual({ x: 0, y: 100, size: 100 })
  })

  it('stays inside the image when it moves', () => {
    const s = { x: 10, y: 10, size: 100 }
    expect(moveSquare(s, 20, 5, 400, 300)).toEqual({ x: 30, y: 15, size: 100 })
    expect(moveSquare(s, -50, -50, 400, 300)).toEqual({ x: 0, y: 0, size: 100 })
    expect(moveSquare(s, 1000, 1000, 400, 300)).toEqual({ x: 300, y: 200, size: 100 })
  })

  it('resizes around its centre and stays inside the image', () => {
    const s = { x: 100, y: 100, size: 100 }
    expect(resizeSquare(s, 20, 400, 300)).toEqual({ x: 90, y: 90, size: 120 })
    expect(resizeSquare(s, -20, 400, 300)).toEqual({ x: 110, y: 110, size: 80 })
    // Never smaller than 32 pixels, never larger than the short side.
    expect(resizeSquare(s, -500, 400, 300).size).toBe(32)
    expect(resizeSquare(s, 500, 400, 300)).toEqual({ x: 0, y: 0, size: 300 })
    // Near an edge, the square is pushed back in.
    expect(resizeSquare({ x: 0, y: 0, size: 100 }, 40, 400, 300)).toEqual({ x: 0, y: 0, size: 140 })
  })

  it('resizes by the corner with the top left kept, as far as the image allows', () => {
    const s = { x: 300, y: 100, size: 50 }
    expect(dragCorner(s, 30, 400, 300)).toEqual({ x: 300, y: 100, size: 80 })
    expect(dragCorner(s, 500, 400, 300)).toEqual({ x: 300, y: 100, size: 100 })
  })

  it('clamps a square that is too big or outside, in whole pixels', () => {
    expect(clampSquare({ x: -5, y: 500, size: 900 }, 200, 100)).toEqual({ x: 0, y: 0, size: 100 })
    expect(clampSquare({ x: 1.4, y: 2.6, size: 50.5 }, 200, 100)).toEqual({ x: 1, y: 3, size: 51 })
    // An image smaller than 32 pixels allows its own short side.
    expect(clampSquare({ x: 0, y: 0, size: 1 }, 20, 10).size).toBe(10)
  })
})
