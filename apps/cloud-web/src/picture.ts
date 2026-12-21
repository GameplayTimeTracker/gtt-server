// The rules of the profile picture upload that the page checks before it sends anything (ADR 0083, ADR 0087), and the
// geometry of the crop square. The square is in the image's own pixels (`naturalWidth` and `naturalHeight`); the
// server clamps it again, so this code only keeps the frame inside the image the user sees.

/** The server's limit of an upload: 10 MiB. */
export const MAX_PICTURE_BYTES = 10 * 1024 * 1024
/** The history keeps at most this many pictures. */
export const PICTURE_HISTORY_MAX = 5

const TYPES: Record<string, string> = {
  jpg: 'image/jpeg',
  jpeg: 'image/jpeg',
  png: 'image/png',
  webp: 'image/webp',
  svg: 'image/svg+xml',
}

/** The `accept` of the file input. */
export const PICTURE_ACCEPT = '.jpg,.jpeg,.png,.webp,.svg'

/** The `Content-Type` for a file name by its extension, or `null` for a type that the server does not take. */
export function pictureContentType(fileName: string): string | null {
  const dot = fileName.lastIndexOf('.')
  if (dot < 0) return null
  return TYPES[fileName.slice(dot + 1).toLowerCase()] ?? null
}

/** The sentence for a file that must not be sent, or `null` when it may be. */
export function refusePicture(file: { name: string; size: number }): string | null {
  if (pictureContentType(file.name) === null) {
    return 'This file type is not supported. Use a JPEG, PNG, WebP or SVG file.'
  }
  if (file.size === 0) return 'This file is empty.'
  if (file.size > MAX_PICTURE_BYTES) return 'This file is larger than 10 MiB. Use a smaller one.'
  return null
}

export interface Square {
  x: number
  y: number
  size: number
}

/** The smallest square: 32 pixels, or the whole short side of a smaller image. */
export const minSize = (width: number, height: number): number =>
  Math.min(32, Math.min(width, height))

/** The largest square in the middle of the image. */
export function initialSquare(width: number, height: number): Square {
  const size = Math.min(width, height)
  return { x: Math.round((width - size) / 2), y: Math.round((height - size) / 2), size }
}

/** The square, moved and resized the least that is needed to lie inside the image. Whole pixels. */
export function clampSquare(square: Square, width: number, height: number): Square {
  const size = Math.round(
    Math.min(Math.max(square.size, minSize(width, height)), Math.min(width, height)),
  )
  const x = Math.round(Math.min(Math.max(square.x, 0), width - size))
  const y = Math.round(Math.min(Math.max(square.y, 0), height - size))
  return { x, y, size }
}

export const moveSquare = (
  square: Square,
  dx: number,
  dy: number,
  width: number,
  height: number,
): Square => clampSquare({ ...square, x: square.x + dx, y: square.y + dy }, width, height)

/** Grows (or, when `delta` is negative, shrinks) the square around its centre, as far as the image allows. */
export function resizeSquare(square: Square, delta: number, width: number, height: number): Square {
  const centreX = square.x + square.size / 2
  const centreY = square.y + square.size / 2
  const size = Math.round(
    Math.min(Math.max(square.size + delta, minSize(width, height)), Math.min(width, height)),
  )
  return clampSquare({ x: centreX - size / 2, y: centreY - size / 2, size }, width, height)
}

/** Resizes by the bottom-right corner: the top-left corner stays, as far as the image allows. */
export function dragCorner(square: Square, delta: number, width: number, height: number): Square {
  const size = Math.round(
    Math.min(
      Math.max(square.size + delta, minSize(width, height)),
      width - square.x,
      height - square.y,
    ),
  )
  return clampSquare({ ...square, size }, width, height)
}
