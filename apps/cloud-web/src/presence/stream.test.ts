import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { FakeChannel, FakeSource, live } from '../test/presence'
import {
  applyEvent,
  createPresenceStream,
  LEASE_KEY,
  LEASE_STALE_MS,
  LEASE_WRITE_MS,
  LOCK_NAME,
  REOPEN_MS,
  type PresenceEnv,
  type PresenceState,
} from './stream'

const A = live({ id: 'a1', started_at: '2026-12-20T10:00:00Z' })
const B = live({ id: 'b1', started_at: '2026-12-20T11:00:00Z' })

class MemoryStorage {
  data = new Map<string, string>()
  getItem = (key: string) => this.data.get(key) ?? null
  setItem = (key: string, value: string) => void this.data.set(key, value)
  removeItem = (key: string) => void this.data.delete(key)
}

/** A `navigator.locks` that grants a lock to one holder at a time, in order, as a browser does. */
function fakeLocks() {
  const held = new Set<string>()
  const queue: { name: string; grant: () => void }[] = []
  const grantNext = (name: string): void => {
    const next = queue.findIndex((q) => q.name === name)
    if (next >= 0 && !held.has(name)) queue.splice(next, 1)[0]!.grant()
  }
  const request = vi.fn<
    (name: string, options: { signal?: AbortSignal }, callback: () => unknown) => Promise<unknown>
  >(
    (name: string, options: { signal?: AbortSignal }, callback: () => unknown): Promise<unknown> =>
      new Promise((resolve, reject) => {
        const run = (): void => {
          held.add(name)
          Promise.resolve(callback())
            .then(resolve, reject)
            .finally(() => {
              held.delete(name)
              grantNext(name)
            })
        }
        const entry = { name, grant: run }
        queue.push(entry)
        options.signal?.addEventListener('abort', () => {
          const at = queue.indexOf(entry)
          if (at >= 0) {
            queue.splice(at, 1)
            reject(new DOMException('aborted', 'AbortError'))
          }
        })
        grantNext(name)
      }),
  )
  return { request: request as unknown as LockManager['request'], spy: request }
}

let pageHandlers: Record<string, (() => void)[]> = {}
const tab = (id: string, extra: Partial<PresenceEnv> = {}) =>
  createPresenceStream({
    locks: null,
    storage: null,
    createChannel: (name) => new FakeChannel(name),
    createSource: (url) => new FakeSource(url),
    tabId: id,
    now: () => Date.now(),
    onPage: (type, listener) => (pageHandlers[type] = [...(pageHandlers[type] ?? []), listener]),
    ...extra,
  })

beforeEach(() => {
  vi.useFakeTimers()
  FakeSource.reset()
  FakeChannel.reset()
  pageHandlers = {}
})
afterEach(() => vi.useRealTimers())

describe('applyEvent', () => {
  it('replaces the list with a snapshot, newest start first', () => {
    expect(applyEvent([B], 'snapshot', { entries: [A, B] }).map((e) => e.id)).toEqual(['b1', 'a1'])
  })

  it('adds a start, and replaces an entry with the same id', () => {
    const added = applyEvent([A], 'start', B)
    expect(added.map((e) => e.id)).toEqual(['b1', 'a1'])
    const changed = { ...B, game: { ...B.game, name: 'Other' } }
    const replaced = applyEvent(added, 'start', changed)
    expect(replaced).toHaveLength(2)
    expect(replaced[0]!.game.name).toBe('Other')
  })

  it('removes an end, and ignores an end of an unknown id', () => {
    expect(applyEvent([A, B], 'end', { id: 'a1', user_id: A.user.id }).map((e) => e.id)).toEqual([
      'b1',
    ])
    expect(applyEvent([A], 'end', { id: 'zz', user_id: 'x' })).toHaveLength(1)
  })

  it('ignores data of the wrong shape', () => {
    expect(applyEvent([A], 'start', null)).toHaveLength(1)
    expect(applyEvent([A], 'snapshot', {})).toHaveLength(1)
  })
})

describe('the stream of one tab', () => {
  it('opens no stream while nobody subscribes', () => {
    tab('a', { storage: new MemoryStorage() })
    vi.advanceTimersByTime(60_000)
    expect(FakeSource.all).toHaveLength(0)
  })

  it('opens one stream for the first subscriber, shares it, and closes it with the last', () => {
    const stream = tab('a', { storage: new MemoryStorage() })
    const first = stream.subscribe(() => {})
    const second = stream.subscribe(() => {})
    expect(FakeSource.open).toHaveLength(1)
    expect(FakeSource.open[0]!.url).toBe('/api/v1/presence/stream')
    first()
    expect(FakeSource.open).toHaveLength(1)
    second()
    expect(FakeSource.open).toHaveLength(0)
  })

  it('applies snapshot, start and end events to the list', () => {
    const states: PresenceState[] = []
    const stream = tab('a', { storage: new MemoryStorage() })
    stream.subscribe((s) => states.push(s))
    expect(stream.state.ready).toBe(false)
    const source = FakeSource.open[0]!
    source.emit('snapshot', { entries: [A] })
    expect(stream.state).toEqual({ entries: [A], ready: true })
    source.emit('start', B)
    expect(stream.state.entries.map((e) => e.id)).toEqual(['b1', 'a1'])
    source.emit('end', { id: 'a1', user_id: A.user.id })
    expect(stream.state.entries.map((e) => e.id)).toEqual(['b1'])
    expect(states.at(-1)!.entries.map((e) => e.id)).toEqual(['b1'])
  })

  it('ignores an event that is not JSON', () => {
    const stream = tab('a', { storage: new MemoryStorage() })
    stream.subscribe(() => {})
    const source = FakeSource.open[0]!
    source.emit('snapshot', { entries: [A] })
    ;(
      source as unknown as { handlers: Map<string, ((e: { data: string }) => void)[]> }
    ).handlers.get('start')![0]!({ data: '{nope' })
    expect(stream.state.entries).toHaveLength(1)
  })

  it('keeps the list when the browser reconnects, and takes the new snapshot', () => {
    const stream = tab('a', { storage: new MemoryStorage() })
    stream.subscribe(() => {})
    const source = FakeSource.open[0]!
    source.emit('snapshot', { entries: [A] })
    source.fail(false)
    expect(FakeSource.open).toHaveLength(1)
    expect(stream.state.entries).toHaveLength(1)
    source.emit('snapshot', { entries: [B] })
    expect(stream.state.entries.map((e) => e.id)).toEqual(['b1'])
  })

  it('opens a new stream after a refusal that the browser does not retry', () => {
    const stream = tab('a', { storage: new MemoryStorage() })
    stream.subscribe(() => {})
    FakeSource.open[0]!.fail(true)
    expect(FakeSource.open).toHaveLength(0)
    vi.advanceTimersByTime(REOPEN_MS)
    expect(FakeSource.open).toHaveLength(1)
    expect(FakeSource.all).toHaveLength(2)
  })

  it('opens no stream and does not fail without EventSource', () => {
    const stream = tab('a', { storage: new MemoryStorage(), createSource: () => null })
    stream.subscribe(() => {})
    expect(stream.state.ready).toBe(false)
  })
})

describe('the lease in localStorage', () => {
  it('writes the tab id and the time every 5 s while it leads', () => {
    vi.setSystemTime(1_000_000)
    const storage = new MemoryStorage()
    const stream = tab('a', { storage })
    stream.subscribe(() => {})
    expect(JSON.parse(storage.getItem(LEASE_KEY)!)).toEqual({ tab: 'a', at: 1_000_000 })
    vi.advanceTimersByTime(LEASE_WRITE_MS)
    expect(JSON.parse(storage.getItem(LEASE_KEY)!)).toEqual({ tab: 'a', at: 1_005_000 })
    expect(stream.isLeader()).toBe(true)
  })

  it('leaves a fresh lease of another tab alone, and takes over when it is older than 15 s', () => {
    vi.setSystemTime(1_000_000)
    const storage = new MemoryStorage()
    storage.setItem(LEASE_KEY, JSON.stringify({ tab: 'other', at: 1_000_000 }))
    const stream = tab('b', { storage })
    stream.subscribe(() => {})
    expect(stream.isLeader()).toBe(false)
    expect(FakeSource.all).toHaveLength(0)
    // 5 s and 10 s: the lease of the other tab is 5 s and 10 s old.
    vi.advanceTimersByTime(LEASE_WRITE_MS * 2)
    expect(stream.isLeader()).toBe(false)
    // 15 s: exactly 15 s old is not older.
    vi.advanceTimersByTime(LEASE_WRITE_MS)
    expect(stream.isLeader()).toBe(false)
    // 20 s: older than 15 s.
    vi.advanceTimersByTime(LEASE_WRITE_MS)
    expect(LEASE_STALE_MS).toBe(15_000)
    expect(stream.isLeader()).toBe(true)
    expect(JSON.parse(storage.getItem(LEASE_KEY)!).tab).toBe('b')
    expect(FakeSource.open).toHaveLength(1)
  })

  it('treats a damaged lease as none', () => {
    const storage = new MemoryStorage()
    storage.setItem(LEASE_KEY, '{not json')
    const stream = tab('a', { storage })
    stream.subscribe(() => {})
    expect(stream.isLeader()).toBe(true)
  })

  it('frees the lease on pagehide, so another tab leads at its next tick', () => {
    vi.setSystemTime(1_000_000)
    const storage = new MemoryStorage()
    const a = tab('a', { storage })
    const b = tab('b', { storage })
    a.subscribe(() => {})
    b.subscribe(() => {})
    expect(a.isLeader()).toBe(true)
    expect(b.isLeader()).toBe(false)
    pageHandlers.pagehide![0]!()
    expect(storage.getItem(LEASE_KEY)).toBeNull()
    expect(FakeSource.open).toHaveLength(0)
    vi.advanceTimersByTime(LEASE_WRITE_MS)
    expect(b.isLeader()).toBe(true)
    expect(FakeSource.open).toHaveLength(1)
  })

  it('removes the lease when the last subscriber goes', () => {
    const storage = new MemoryStorage()
    const stream = tab('a', { storage })
    const stop = stream.subscribe(() => {})
    stop()
    expect(storage.getItem(LEASE_KEY)).toBeNull()
    vi.advanceTimersByTime(60_000)
    expect(storage.getItem(LEASE_KEY)).toBeNull()
    expect(FakeSource.open).toHaveLength(0)
  })
})

describe('Web Locks', () => {
  it('leads with the lock, and a second tab waits for it', async () => {
    const locks = fakeLocks()
    const a = tab('a', { locks })
    const b = tab('b', { locks })
    a.subscribe(() => {})
    b.subscribe(() => {})
    expect(locks.spy).toHaveBeenCalledWith(LOCK_NAME, expect.anything(), expect.any(Function))
    expect(a.isLeader()).toBe(true)
    expect(b.isLeader()).toBe(false)
    expect(FakeSource.open).toHaveLength(1)
  })

  it('hands over when the leader leaves', async () => {
    const locks = fakeLocks()
    const a = tab('a', { locks })
    const b = tab('b', { locks })
    const stopA = a.subscribe(() => {})
    b.subscribe(() => {})
    stopA()
    await vi.advanceTimersByTimeAsync(0)
    expect(a.isLeader()).toBe(false)
    expect(b.isLeader()).toBe(true)
    expect(FakeSource.open).toHaveLength(1)
  })

  it('hands over when the page of the leader is hidden', async () => {
    const locks = fakeLocks()
    const a = tab('a', { locks })
    const b = tab('b', { locks })
    a.subscribe(() => {})
    b.subscribe(() => {})
    pageHandlers.pagehide![0]!()
    await vi.advanceTimersByTimeAsync(0)
    expect(b.isLeader()).toBe(true)
  })

  it('does not lead after a tab left before it got the lock', async () => {
    const locks = fakeLocks()
    const a = tab('a', { locks })
    const b = tab('b', { locks })
    a.subscribe(() => {})
    const stopB = b.subscribe(() => {})
    stopB()
    await vi.advanceTimersByTimeAsync(0)
    expect(b.isLeader()).toBe(false)
    expect(FakeSource.open).toHaveLength(1)
  })

  it('opens no stream and requests no lock without a subscriber', () => {
    const locks = fakeLocks()
    tab('a', { locks })
    expect(locks.spy).not.toHaveBeenCalled()
    expect(FakeSource.all).toHaveLength(0)
  })
})

describe('followers', () => {
  it('get the list that the leader posts, and ask for it when they start', async () => {
    const locks = fakeLocks()
    const a = tab('a', { locks })
    const b = tab('b', { locks })
    a.subscribe(() => {})
    FakeSource.open[0]!.emit('snapshot', { entries: [A] })
    // A tab that starts later asks, and the leader answers.
    const states: PresenceState[] = []
    b.subscribe((s) => states.push(s))
    expect(b.state).toEqual({ entries: [A], ready: true })
    // Later events reach the follower.
    FakeSource.open[0]!.emit('start', B)
    expect(b.state.entries.map((e) => e.id)).toEqual(['b1', 'a1'])
    FakeSource.open[0]!.emit('end', { id: 'a1', user_id: A.user.id })
    expect(b.state.entries.map((e) => e.id)).toEqual(['b1'])
    expect(states.at(-1)!.entries.map((e) => e.id)).toEqual(['b1'])
    // Only the leader has a stream.
    expect(FakeSource.open).toHaveLength(1)
  })

  it('keep the list when the leader goes, and the new leader replaces it with its snapshot', async () => {
    const locks = fakeLocks()
    const a = tab('a', { locks })
    const b = tab('b', { locks })
    const stopA = a.subscribe(() => {})
    b.subscribe(() => {})
    FakeSource.open[0]!.emit('snapshot', { entries: [A] })
    stopA()
    await vi.advanceTimersByTimeAsync(0)
    expect(b.state.entries).toHaveLength(1)
    FakeSource.open[0]!.emit('snapshot', { entries: [B] })
    expect(b.state.entries.map((e) => e.id)).toEqual(['b1'])
  })

  it('forget the list when the last subscriber goes', () => {
    const stream = tab('a', { storage: new MemoryStorage() })
    const stop = stream.subscribe(() => {})
    FakeSource.open[0]!.emit('snapshot', { entries: [A] })
    stop()
    expect(stream.state).toEqual({ entries: [], ready: false })
    expect(FakeChannel.all.every((c) => c.closed)).toBe(true)
  })
})

describe('data that is not trusted', () => {
  const bad = [
    null,
    'x',
    {},
    { ...A, id: 5 },
    { ...A, started_at: 1 },
    { ...A, user: null },
    { ...A, user: { ...A.user, username: 7 } },
    { ...A, user: { ...A.user, display_name: 3 } },
    { ...A, game: { ...A.game, verified: 'yes' } },
    { ...A, game: { ...A.game, name: null } },
    { ...A, game: undefined },
  ]

  it('drops invalid entries of a snapshot and a start, and never throws', () => {
    expect(applyEvent([], 'snapshot', { entries: [...bad, A] })).toEqual([A])
    expect(applyEvent([], 'snapshot', { entries: 'x' })).toEqual([])
    for (const entry of bad) expect(applyEvent([A], 'start', entry)).toEqual([A])
  })

  it('ignores an end of the wrong shape', () => {
    expect(applyEvent([A], 'end', { id: 'a1' })).toHaveLength(1)
    expect(applyEvent([A], 'end', { id: 'a1', user_id: 4 })).toHaveLength(1)
    expect(applyEvent([A], 'end', 'a1')).toHaveLength(1)
  })

  it('keeps a user with no display_name field', () => {
    const { display_name: _omit, ...user } = A.user
    expect(applyEvent([], 'start', { ...A, user })).toHaveLength(1)
  })

  it('drops malformed messages of the channel', () => {
    const locks = fakeLocks()
    tab('a', { locks }).subscribe(() => {})
    const follower = tab('b', { locks })
    follower.subscribe(() => {})
    const foreign = new FakeChannel('gtt-presence')
    // oxlint-disable unicorn/require-post-message-target-origin
    foreign.postMessage({ type: 'snapshot', entries: [...bad, B] })
    expect(follower.state.entries.map((e) => e.id)).toEqual(['b1'])
    foreign.postMessage({ type: 'snapshot', entries: 'x' })
    foreign.postMessage({ type: 'snapshot' })
    foreign.postMessage(null)
    foreign.postMessage('snapshot')
    // oxlint-enable unicorn/require-post-message-target-origin
    expect(follower.state.entries.map((e) => e.id)).toEqual(['b1'])
  })

  it('drops malformed events of the stream', () => {
    const stream = tab('a', { storage: new MemoryStorage() })
    stream.subscribe(() => {})
    FakeSource.open[0]!.emit('snapshot', { entries: [A] })
    FakeSource.open[0]!.emit('start', { ...A, id: 'x', game: null })
    FakeSource.open[0]!.emit('snapshot', null)
    FakeSource.open[0]!.emit('end', { id: 'a1' })
    expect(stream.state.entries).toEqual([A])
  })
})

describe('the end of the session', () => {
  it('closes the stream and clears the list of this tab, and tells the other tabs', async () => {
    const locks = fakeLocks()
    const a = tab('a', { locks })
    const b = tab('b', { locks })
    a.subscribe(() => {})
    b.subscribe(() => {})
    FakeSource.open[0]!.emit('snapshot', { entries: [A] })
    expect(b.state.entries).toHaveLength(1)
    a.endSession()
    await vi.advanceTimersByTimeAsync(0)
    expect(a.state).toEqual({ entries: [], ready: false })
    expect(a.isLeader()).toBe(false)
    expect(b.state).toEqual({ entries: [], ready: false })
    // The follower does not take over the stream of the old session.
    expect(FakeSource.open).toHaveLength(0)
    expect(b.isLeader()).toBe(false)
  })

  it('also tells the other tabs from a tab that has no subscriber', () => {
    const a = tab('a', { storage: new MemoryStorage() })
    const other = tab('other', { locks: fakeLocks() })
    other.subscribe(() => {})
    a.endSession()
    expect(other.state).toEqual({ entries: [], ready: false })
  })

  it('opens a stream again for the next subscriber', async () => {
    const locks = fakeLocks()
    const a = tab('a', { locks })
    a.subscribe(() => {})
    a.endSession()
    await vi.advanceTimersByTimeAsync(0)
    expect(FakeSource.open).toHaveLength(0)
    a.subscribe(() => {})
    await vi.advanceTimersByTimeAsync(0)
    expect(FakeSource.open).toHaveLength(1)
  })
})
