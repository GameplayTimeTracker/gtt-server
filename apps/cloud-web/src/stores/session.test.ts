// @vitest-environment node
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { FakeChannel, FakeSource, stubPresenceGlobals } from '../test/presence'
import { resetSharedPresenceStream, sharedPresenceStream } from '../presence/stream'
import { clearSession, resetSession } from './session'

beforeEach(() => {
  stubPresenceGlobals()
  resetSharedPresenceStream()
  resetSession()
})
afterEach(() => {
  resetSharedPresenceStream()
  vi.unstubAllGlobals()
})

it('clearSession closes the presence stream, clears the list and tells the other tabs', () => {
  const stream = sharedPresenceStream()
  const stop = stream.subscribe(() => {})
  const messages: unknown[] = []
  new FakeChannel('gtt-presence').addEventListener('message', (e) => messages.push(e.data))
  clearSession()
  expect(stream.state).toEqual({ entries: [], ready: false })
  expect(FakeSource.open).toHaveLength(0)
  expect(messages).toContainEqual({ type: 'logout' })
  stop()
})
