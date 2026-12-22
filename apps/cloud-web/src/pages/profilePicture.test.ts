import { describe, expect, it } from 'vitest'
import { alerts, button, hasButton, settle, statuses, text } from '../test/dom'
import { mountApp, setupApp } from '../test/app'
import { apiError, json, mockApi } from '../test/fetch'
import { serverInfo, session, user } from '../test/fixtures'

setupApp()

const P1 = '11111111-aaaa-4aaa-8aaa-111111111111'
const P2 = '22222222-aaaa-4aaa-8aaa-222222222222'
const P3 = '33333333-aaaa-4aaa-8aaa-333333333333'

const pictures = (current: string | null, ids: string[] = [P2, P1]) => ({
  current,
  updated_at: null,
  pictures: ids.map((id, i) => ({ id, created_at: `2026-12-0${i + 1}T10:00:00Z` })),
})

const base = (current: string | null = P2) => ({
  'GET /api/v1/server-info': json(serverInfo({ pictures: true })),
  'GET /api/v1/me': json(user({ avatar: current })),
  'GET /api/v1/me/sessions': json([session({ current: true })]),
  'GET /api/v1/me/pictures': json(pictures(current)),
})

const section = () => document.querySelector('[aria-labelledby="picture-title"]')!

/** Chooses a file in the hidden input. */
async function choose(file: File): Promise<void> {
  const input = section().querySelector<HTMLInputElement>('input[type="file"]')!
  Object.defineProperty(input, 'files', { value: [file], configurable: true })
  input.dispatchEvent(new Event('change'))
  await settle()
}

const png = (name = 'me.png', size = 1000) =>
  new File([new Uint8Array(size)], name, { type: 'image/png' })

/** Tells the cropper that the image has loaded with these natural pixels. */
async function loadImage(width: number, height: number): Promise<HTMLImageElement> {
  const img = document.querySelector<HTMLImageElement>('.crop__image')!
  Object.defineProperty(img, 'naturalWidth', { value: width, configurable: true })
  Object.defineProperty(img, 'naturalHeight', { value: height, configurable: true })
  img.dispatchEvent(new Event('load'))
  await settle()
  return img
}

const at = (type: string, x: number, y: number) =>
  frame().dispatchEvent(
    Object.assign(new Event(type, { bubbles: true }), {
      clientX: x,
      clientY: y,
      button: 0,
      pointerId: 1,
    }),
  )
const frame = () => document.querySelector<HTMLElement>('.crop__frame')!
const key = async (name: string, shiftKey = false) => {
  frame().dispatchEvent(new KeyboardEvent('keydown', { key: name, shiftKey, bubbles: true }))
  await settle()
}
const summary = () => text(document.querySelector('.crop__side')!)

function stubObjectUrls() {
  const revoked: string[] = []
  URL.createObjectURL = () => 'blob:test-picture'
  URL.revokeObjectURL = (url: string) => void revoked.push(url)
  return revoked
}

describe('the picture section of the profile page', () => {
  it('shows the current picture and the history, with the current one marked', async () => {
    mockApi(base())
    await mountApp('/profile')
    const imgs = [...section().querySelectorAll('img')].map((i) => i.getAttribute('src'))
    expect(imgs[0]).toBe(`/api/v1/pictures/${P2}/256`)
    expect(imgs).toContain(`/api/v1/pictures/${P1}/128`)
    const rows = [...section().querySelectorAll('.rows .row')]
    expect(rows).toHaveLength(2)
    expect(rows[0]!.textContent).toContain('(current picture)')
    expect(hasButton('Use picture 1', section())).toBe(false)
    expect(hasButton('Use picture 2', section())).toBe(true)
    // The header shows the avatar of the session too.
    expect(document.querySelector('.app-header img')?.getAttribute('src')).toBe(
      `/api/v1/pictures/${P2}/64`,
    )
    expect(text(section())).toContain('At 5, the next upload deletes the oldest picture')
  })

  it('shows the initials and no remove button without a picture', async () => {
    mockApi({ ...base(null), 'GET /api/v1/me/pictures': json(pictures(null, [])) })
    await mountApp('/profile')
    expect(text(section())).toContain('You have no picture')
    expect(section().querySelector('img')).toBeNull()
    expect(hasButton('Remove picture')).toBe(false)
    expect(section().querySelector('.rows')).toBeNull()
  })

  it('is not there when the server has no pictures', async () => {
    mockApi({ ...base(), 'GET /api/v1/server-info': json(serverInfo()) })
    await mountApp('/profile')
    expect(document.querySelector('[aria-labelledby="picture-title"]')).toBeNull()
  })

  it('says when the history is full', async () => {
    mockApi({
      ...base(),
      'GET /api/v1/me/pictures': json(pictures(P2, [P2, P1, P3, 'p4', 'p5'])),
    })
    await mountApp('/profile')
    expect(text(section())).toContain('You have 5: the next upload deletes the oldest picture')
  })

  it('refuses a file of another type or over 10 MiB before it sends anything', async () => {
    const api = mockApi(base())
    await mountApp('/profile')
    await choose(new File(['x'], 'me.gif', { type: 'image/gif' }))
    expect(alerts(section())[0]).toContain('not supported')
    expect(document.querySelector('.crop')).toBeNull()
    await choose(png('big.png', 10 * 1024 * 1024 + 1))
    expect(alerts(section())[0]).toContain('larger than 10 MiB')
    expect(document.querySelector('.crop')).toBeNull()
    expect(api.calls.filter((c) => c.method === 'POST')).toHaveLength(0)
  })

  it('accepts the five extensions in the file picker', async () => {
    mockApi(base())
    await mountApp('/profile')
    expect(section().querySelector('input[type="file"]')?.getAttribute('accept')).toBe(
      '.jpg,.jpeg,.png,.webp,.svg',
    )
  })

  it('opens the crop step with the largest centred square, and Cancel closes it and revokes the URL', async () => {
    const revoked = stubObjectUrls()
    const api = mockApi(base())
    await mountApp('/profile')
    await choose(png())
    expect(document.querySelector('.crop__image')?.getAttribute('src')).toBe('blob:test-picture')
    await loadImage(400, 300)
    expect(summary()).toContain('Square of 300 by 300 pixels at 50, 0.')
    await button('Cancel').trigger('click')
    expect(document.querySelector('.crop')).toBeNull()
    expect(revoked).toEqual(['blob:test-picture'])
    expect(api.calls.filter((c) => c.method === 'POST')).toHaveLength(0)
  })

  it('moves and resizes the square with the keyboard and keeps it inside the image', async () => {
    stubObjectUrls()
    mockApi(base())
    await mountApp('/profile')
    await choose(png())
    await loadImage(400, 300)
    // Step: 2 % of the short side = 6 pixels.
    await key('ArrowLeft')
    expect(summary()).toContain('at 44, 0')
    await key('ArrowDown') // the square is as high as the image: no room
    expect(summary()).toContain('at 44, 0')
    for (let i = 0; i < 20; i++) await key('ArrowLeft')
    expect(summary()).toContain('at 0, 0')
    await key('ArrowLeft', true) // shrink
    expect(summary()).toContain('Square of 294 by 294')
    await key('ArrowRight', true) // grow again
    await key('ArrowUp', true) // grow beyond the image: stays at 300
    expect(summary()).toContain('Square of 300 by 300')
    for (let i = 0; i < 60; i++) await key('ArrowDown', true)
    expect(summary()).toContain('Square of 32 by 32')
    await key('ArrowRight')
    expect(summary()).toContain('at 140, 134')
  })

  it('moves the square with a pointer drag in natural pixels', async () => {
    stubObjectUrls()
    mockApi(base())
    await mountApp('/profile')
    await choose(png())
    const img = await loadImage(400, 300)
    // The image is shown at half its size: 1 screen pixel is 2 image pixels.
    img.getBoundingClientRect = () => ({ width: 200, height: 150 }) as DOMRect
    for (let i = 0; i < 60; i++) await key('ArrowDown', true) // 32 px square
    expect(summary()).toContain('at 184, 134')
    at('pointerdown', 0, 0)
    at('pointermove', 10, 5)
    await settle()
    expect(summary()).toContain('at 204, 144')
    at('pointermove', 1000, 1000)
    await settle()
    expect(summary()).toContain('at 368, 268')
    at('pointerup', 1000, 1000)
    at('pointermove', 0, 0)
    await settle()
    expect(summary()).toContain('at 368, 268')
  })

  it('sends the file with its content type and the square in natural pixels', async () => {
    stubObjectUrls()
    const api = mockApi({
      ...base(),
      'POST /api/v1/me/pictures': json(pictures(P3, [P3, P2, P1]), 201),
    })
    await mountApp('/profile')
    const file = png('me.PNG')
    await choose(file)
    await loadImage(400, 300)
    await key('ArrowLeft')
    await key('ArrowLeft', true)
    await button('Save').trigger('click')
    await settle()
    const posts = api.to('POST /api/v1/me/pictures')
    expect(posts).toHaveLength(1)
    const url = new URL(posts[0]!.url, 'http://x')
    expect(Object.fromEntries(url.searchParams)).toEqual({ x: '47', y: '3', size: '294' })
    expect(posts[0]!.headers['Content-Type']).toBe('image/png')
    expect(posts[0]!.headers['X-GTT-CSRF']).toBe('1')
    expect(posts[0]!.raw).toBe(file)
    // The section shows the answer, the cropper is gone and the header has the new avatar.
    expect(document.querySelector('.crop')).toBeNull()
    expect(statuses()).toContain('Your picture was saved.')
    expect(section().querySelectorAll('.rows .row')).toHaveLength(3)
    expect(document.querySelector('.app-header img')?.getAttribute('src')).toBe(
      `/api/v1/pictures/${P3}/64`,
    )
  })

  it.each<[number, Parameters<typeof apiError>[0], string]>([
    [415, 'pictures.unsupported_type', 'type is not supported'],
    [422, 'pictures.invalid', 'could not read'],
    [503, 'pictures.busy', 'busy converting'],
    [429, 'rate_limited', 'Too many attempts'],
    [413, 'request.too_large', 'at most 10 MiB'],
  ])(
    'keeps the crop step open and says why when the upload fails with %i',
    async (status, code, words) => {
      stubObjectUrls()
      const api = mockApi({ ...base(), 'POST /api/v1/me/pictures': apiError(code, status) })
      await mountApp('/profile')
      await choose(png())
      await loadImage(100, 100)
      await button('Save').trigger('click')
      await settle()
      expect(alerts(document.querySelector('.crop')!)[0]).toContain(words)
      expect(api.to('POST /api/v1/me/pictures')).toHaveLength(1)
      expect(document.querySelector('.crop')).not.toBeNull()
    },
  )

  it('uploads an image without a size with the centred square', async () => {
    stubObjectUrls()
    const api = mockApi({
      ...base(),
      'POST /api/v1/me/pictures': json(pictures(P3, [P3]), 201),
    })
    await mountApp('/profile')
    await choose(new File(['<svg/>'], 'a.svg', { type: 'image/svg+xml' }))
    await loadImage(0, 0)
    expect(alerts(document.querySelector('.crop')!)[0]).toContain('cannot show the picture')
    await button('Save').trigger('click')
    await settle()
    const post = api.to('POST /api/v1/me/pictures')[0]!
    expect(post.url).toBe('/api/v1/me/pictures')
    expect(post.headers['Content-Type']).toBe('image/svg+xml')
  })

  it('removes the current picture', async () => {
    const api = mockApi({
      ...base(),
      'DELETE /api/v1/me/pictures/current': json(pictures(null)),
    })
    await mountApp('/profile')
    await button('Remove picture').trigger('click')
    // A modal asks first.
    expect(api.to('DELETE /api/v1/me/pictures/current')).toHaveLength(0)
    await button('Remove picture', document.querySelector('[role="dialog"]')!).trigger('click')
    await settle()
    expect(api.to('DELETE /api/v1/me/pictures/current')).toHaveLength(1)
    expect(statuses()).toContain('Your picture was removed.')
    expect(hasButton('Remove picture')).toBe(false)
    expect(document.querySelector('.app-header img')).toBeNull()
    expect(document.querySelector('.app-header .avatar')?.textContent).toBe('AD')
  })

  it('has a chevron on each picture, which shows its buttons on a phone', async () => {
    mockApi(base())
    await mountApp('/profile')
    const toggle = button(/^Picture from /, section().querySelector('.rows .row')!)
    expect(toggle.attributes('aria-expanded')).toBe('false')
    const actions = document.getElementById(toggle.attributes('aria-controls')!)!
    expect(actions.classList.contains('picture-row__actions--open')).toBe(false)
    await toggle.trigger('click')
    expect(toggle.attributes('aria-expanded')).toBe('true')
    expect(actions.classList.contains('picture-row__actions--open')).toBe(true)
  })

  it('picks a picture of the history', async () => {
    const api = mockApi({
      ...base(),
      'PUT /api/v1/me/pictures/current': json(pictures(P1)),
    })
    await mountApp('/profile')
    await button('Use picture 2').trigger('click')
    await settle()
    expect(api.to('PUT /api/v1/me/pictures/current')[0]!.body).toEqual({ picture_id: P1 })
    expect(statuses()).toContain('This picture is now your picture.')
    expect(document.querySelector('.app-header img')?.getAttribute('src')).toBe(
      `/api/v1/pictures/${P1}/64`,
    )
  })

  it('asks before it deletes, and says that deleting the current picture leaves none', async () => {
    const api = mockApi({
      ...base(),
      [`DELETE /api/v1/me/pictures/${P2}`]: json(pictures(null, [P1])),
    })
    await mountApp('/profile')
    await button('Delete picture 1').trigger('click')
    expect(text(document.querySelector('[role="dialog"]')!)).toContain('you have no picture')
    // Cancel changes nothing.
    await button('Cancel').trigger('click')
    expect(document.querySelector('[role="dialog"]')).toBeNull()
    expect(api.calls.filter((c) => c.method === 'DELETE')).toHaveLength(0)
    await button('Delete picture 1').trigger('click')
    await button('Delete picture').trigger('click')
    await settle()
    expect(api.to(`DELETE /api/v1/me/pictures/${P2}`)).toHaveLength(1)
    expect(statuses()).toContain('The picture was deleted. You have no picture now.')
    expect(section().querySelectorAll('.rows .row')).toHaveLength(1)
    expect(document.querySelector('.app-header img')).toBeNull()
  })

  it('deletes a picture that is not current without the warning', async () => {
    mockApi({ ...base(), [`DELETE /api/v1/me/pictures/${P1}`]: json(pictures(P2, [P2])) })
    await mountApp('/profile')
    await button('Delete picture 2').trigger('click')
    expect(text(document.querySelector('[role="dialog"]')!)).not.toContain('no picture')
    await button('Delete picture').trigger('click')
    await settle()
    expect(statuses()).toContain('The picture was deleted.')
  })

  it('shows a failed write and keeps the list', async () => {
    mockApi({
      ...base(),
      'PUT /api/v1/me/pictures/current': apiError('rate_limited', 429, {
        headers: { 'Retry-After': '30' },
      }),
    })
    await mountApp('/profile')
    await button('Use picture 2').trigger('click')
    await settle()
    expect(alerts(section())[0]).toContain('Try again in 30 s')
    expect(section().querySelectorAll('.rows .row')).toHaveLength(2)
  })
})
