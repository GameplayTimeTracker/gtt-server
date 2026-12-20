// Fakes for the browser parts of the presence stream: an `EventSource` that a test drives, and a `BroadcastChannel`
// whose instances of one name hear each other (not themselves), as in a browser.
import { vi } from 'vitest'
import type { LivePresence } from '../api/bindings'
import type { ChannelLike, SourceLike } from '../presence/stream'

export class FakeSource implements SourceLike {
  static all: FakeSource[] = []
  static get open(): FakeSource[] {
    return FakeSource.all.filter((s) => !s.closed)
  }
  readyState = 0
  closed = false
  private handlers = new Map<string, ((event: { data?: unknown }) => void)[]>()

  constructor(readonly url: string) {
    FakeSource.all.push(this)
  }
  addEventListener(type: string, listener: (event: { data?: unknown }) => void): void {
    this.handlers.set(type, [...(this.handlers.get(type) ?? []), listener])
  }
  close(): void {
    this.closed = true
    this.readyState = 2
  }
  /** The server sends an event. */
  emit(type: 'snapshot' | 'start' | 'end', data: unknown): void {
    this.readyState = 1
    for (const handler of this.handlers.get(type) ?? []) handler({ data: JSON.stringify(data) })
  }
  /** The browser reports an error; `closed` is a refusal that it does not retry. */
  fail(closed: boolean): void {
    if (closed) this.readyState = 2
    for (const handler of this.handlers.get('error') ?? []) handler({})
  }
  static reset(): void {
    FakeSource.all = []
  }
}

export class FakeChannel implements ChannelLike {
  static all: FakeChannel[] = []
  private listeners: ((event: { data: unknown }) => void)[] = []
  closed = false

  constructor(readonly name: string) {
    FakeChannel.all.push(this)
  }
  postMessage(message: unknown): void {
    const copy = JSON.parse(JSON.stringify(message)) as unknown
    for (const other of FakeChannel.all) {
      if (other !== this && !other.closed && other.name === this.name) {
        for (const listener of other.listeners) listener({ data: copy })
      }
    }
  }
  addEventListener(_type: 'message', listener: (event: { data: unknown }) => void): void {
    this.listeners.push(listener)
  }
  close(): void {
    this.closed = true
  }
  static reset(): void {
    FakeChannel.all = []
  }
}

/** Installs the fakes as the browser's globals, for the page tests. */
export function stubPresenceGlobals(): void {
  FakeSource.reset()
  FakeChannel.reset()
  vi.stubGlobal('EventSource', FakeSource)
  vi.stubGlobal('BroadcastChannel', FakeChannel)
}

export const live = (over: Partial<LivePresence> = {}): LivePresence => ({
  id: 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa',
  user: { id: '33333333-3333-4333-8333-333333333333', username: 'bob', display_name: null },
  game: { game_id: '99999999-9999-4999-8999-999999999999', name: 'Hades', verified: true },
  started_at: '2026-12-20T10:00:00Z',
  ...over,
})
