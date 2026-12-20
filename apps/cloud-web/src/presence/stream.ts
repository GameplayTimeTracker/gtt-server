// One presence stream per browser (ADR 0078, cloud.md § Presence and public stats).
//
// The server allows a few streams per user, and a browser allows 6 connections per origin over plain HTTP. So the
// tabs of one browser elect a leader, and only the leader opens the `EventSource`. It keeps the list of public live
// sessions and posts the whole list on a `BroadcastChannel` after every change. The other tabs (the followers) only
// listen.
//
// Election: only a tab that has a subscriber takes part.
//   - With `navigator.locks` (a secure context), a tab requests the lock `gtt-presence-stream`, and the tab that gets
//     it is the leader. The browser frees the lock when the tab closes.
//   - Without it (a LAN over plain HTTP), the leader holds a lease in `localStorage`: `{ tab, at }`, written every 5 s.
//     A tab takes the lease when it is missing or older than 15 s, so a leader change can take up to 15 s (plus one
//     tick). The leader removes its lease on `pagehide`.
//
// Interest: a tab joins the election when its first subscriber comes, and leaves when its last one goes. So the
// stream is open only while some tab shows a page that needs it, and it closes when the last such tab leaves, with
// no message about interest. When the leader tab leaves the feed while another tab still shows it, the leader frees
// the lock or lease, the other tab takes over, and opens a new stream (and gets a new snapshot). A new tab asks the
// channel for the list (`hello`), and the leader answers with it.
import { PRESENCE_STREAM_URL } from '../api/endpoints'
import type { LivePresence, PresenceEnd, PresenceFeed } from '../api/bindings'

export const LOCK_NAME = 'gtt-presence-stream'
export const CHANNEL_NAME = 'gtt-presence'
export const LEASE_KEY = 'gtt.presence.leader'
export const LEASE_WRITE_MS = 5_000
export const LEASE_STALE_MS = 15_000
/** After a stream that the browser gave up (a refusal such as `presence.busy`, with `Retry-After: 30`). */
export const REOPEN_MS = 30_000

export interface PresenceState {
  /** The public live sessions, newest start first. */
  entries: readonly LivePresence[]
  /** `true` once a snapshot has come, from the stream or from the leader. */
  ready: boolean
}

type Message =
  | { type: 'snapshot'; entries: LivePresence[] }
  | { type: 'hello' }
  /** The session is over (logout or 401): every tab drops the list and its stream. */
  | { type: 'logout' }

/** The part of a `BroadcastChannel` that this module uses. */
export interface ChannelLike {
  postMessage(message: unknown): void
  addEventListener(type: 'message', listener: (event: { data: unknown }) => void): void
  close(): void
}

/** The part of an `EventSource` that this module uses. */
export interface SourceLike {
  readonly readyState: number
  addEventListener(type: string, listener: (event: { data?: unknown }) => void): void
  close(): void
}

export interface PresenceEnv {
  locks: Pick<LockManager, 'request'> | null
  storage: Pick<Storage, 'getItem' | 'setItem' | 'removeItem'> | null
  createChannel: (name: string) => ChannelLike | null
  createSource: (url: string) => SourceLike | null
  tabId: string
  now: () => number
  /** Listens for `pagehide` and `pageshow`. */
  onPage: (type: 'pagehide' | 'pageshow', listener: () => void) => void
}

/** The browser's own parts, looked up on each call so a test can replace the globals. */
function browserEnv(): PresenceEnv {
  const g = globalThis as unknown as Record<string, unknown>
  let storage: PresenceEnv['storage'] = null
  try {
    storage = globalThis.localStorage ?? null
  } catch {
    // Storage can be blocked by the browser's settings.
  }
  return {
    locks: typeof navigator !== 'undefined' && navigator.locks ? navigator.locks : null,
    storage,
    createChannel: (name) =>
      typeof g.BroadcastChannel === 'function' ? new BroadcastChannel(name) : null,
    createSource: (url) =>
      typeof g.EventSource === 'function'
        ? (new EventSource(url, { withCredentials: true }) as unknown as SourceLike)
        : null,
    tabId: crypto.randomUUID(),
    now: () => Date.now(),
    onPage: (type, listener) => globalThis.addEventListener?.(type, listener),
  }
}

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null

const isString = (value: unknown): value is string => typeof value === 'string'

/** Whether `value` has the shape of a `LivePresence`. Data of the channel or the stream is not trusted. */
export function isLivePresence(value: unknown): value is LivePresence {
  if (!isRecord(value) || !isString(value.id) || !isString(value.started_at)) return false
  const { user, game } = value
  if (!isRecord(user) || !isString(user.id) || !isString(user.username)) return false
  if (
    user.display_name !== undefined &&
    user.display_name !== null &&
    !isString(user.display_name)
  ) {
    return false
  }
  return (
    isRecord(game) &&
    isString(game.game_id) &&
    isString(game.name) &&
    typeof game.verified === 'boolean'
  )
}

/** Whether `value` has the shape of a `PresenceEnd`. */
export function isPresenceEnd(value: unknown): value is PresenceEnd {
  return isRecord(value) && isString(value.id) && isString(value.user_id)
}

/** The valid entries of `value`, or `null` when it is not a list. */
const validEntries = (value: unknown): LivePresence[] | null =>
  Array.isArray(value) ? value.filter(isLivePresence) : null

/** Newest start first; the order of the server, kept after a `start`. */
const byStart = (a: LivePresence, b: LivePresence): number =>
  Date.parse(b.started_at) - Date.parse(a.started_at)

/** Applies one event of the stream. A `start` with a known `id` replaces the entry. */
export function applyEvent(
  entries: readonly LivePresence[],
  type: 'snapshot' | 'start' | 'end',
  data: unknown,
): LivePresence[] {
  if (type === 'snapshot') {
    const valid = isRecord(data) ? validEntries((data as Partial<PresenceFeed>).entries) : null
    return valid ? valid.toSorted(byStart) : [...entries]
  }
  if (type === 'start') {
    if (!isLivePresence(data)) return [...entries]
    return [...entries.filter((e) => e.id !== data.id), data].toSorted(byStart)
  }
  if (!isPresenceEnd(data)) return [...entries]
  return entries.filter((e) => e.id !== data.id)
}

export interface PresenceStream {
  /** Calls `listener` at once and after each change. The result stops it. */
  subscribe(listener: (state: PresenceState) => void): () => void
  readonly state: PresenceState
  /** Whether this tab holds the stream. */
  isLeader(): boolean
  /**
   * The session is over: closes the stream, clears the list, and tells the other tabs to do the same. A tab does
   * not take part in the election again until a new subscriber comes.
   */
  endSession(): void
}

export function createPresenceStream(overrides: Partial<PresenceEnv> = {}): PresenceStream {
  const env: PresenceEnv = { ...browserEnv(), ...overrides }
  const listeners = new Set<(state: PresenceState) => void>()
  let state: PresenceState = { entries: [], ready: false }

  let channel: ChannelLike | null = null
  let source: SourceLike | null = null
  let reopenTimer: ReturnType<typeof setTimeout> | null = null
  let leader = false
  /** Ends this tab's part in the election; `null` while it is not in it. */
  let leave: (() => void) | null = null
  let pageHooked = false
  /** Counts the tab's elections, so the end of an old one cannot stop a new one. */
  let epoch = 0

  const emit = (next: PresenceState): void => {
    state = next
    for (const listener of listeners) listener(state)
  }

  function post(message: Message): void {
    // A `BroadcastChannel` has no target origin.
    // oxlint-disable-next-line unicorn/require-post-message-target-origin
    channel?.postMessage(message)
  }

  // ---- the stream (the leader)

  function setEntries(entries: LivePresence[]): void {
    emit({ entries, ready: true })
    post({ type: 'snapshot', entries })
  }

  function openStream(): void {
    if (source !== null) return
    const opened = env.createSource(PRESENCE_STREAM_URL)
    if (opened === null) return
    source = opened
    for (const type of ['snapshot', 'start', 'end'] as const) {
      opened.addEventListener(type, (event) => {
        if (source !== opened || typeof event.data !== 'string') return
        let data: unknown
        try {
          data = JSON.parse(event.data)
        } catch {
          return
        }
        setEntries(applyEvent(state.entries, type, data))
      })
    }
    opened.addEventListener('error', () => {
      // The browser reconnects by itself while the state is CONNECTING (the stream ended after 5 minutes, or the
      // network dropped). A refusal (`presence.busy`, a 429, a 401) closes it for good: try again later.
      if (source !== opened || opened.readyState !== 2) return
      opened.close()
      source = null
      reopenTimer = setTimeout(() => {
        reopenTimer = null
        if (leader) openStream()
      }, REOPEN_MS)
    })
  }

  function closeStream(): void {
    if (reopenTimer !== null) clearTimeout(reopenTimer)
    reopenTimer = null
    source?.close()
    source = null
  }

  function startLeading(): void {
    if (leader) return
    leader = true
    openStream()
  }

  function stopLeading(): void {
    leader = false
    closeStream()
  }

  // ---- the election

  /** The leader is the tab that holds the Web Lock. */
  function joinWithLocks(locks: Pick<LockManager, 'request'>): () => void {
    const mine = epoch
    const controller = new AbortController()
    let release: (() => void) | null = null
    locks
      .request(LOCK_NAME, { signal: controller.signal }, () => {
        if (controller.signal.aborted) return
        startLeading()
        return new Promise<void>((resolve) => {
          release = resolve
        })
      })
      .catch(() => {
        // Aborted while waiting: this tab left before it got the lock.
      })
      .finally(() => {
        if (mine === epoch) stopLeading()
      })
    return () => {
      controller.abort()
      release?.()
    }
  }

  const readLease = (storage: NonNullable<PresenceEnv['storage']>) => {
    try {
      const value: unknown = JSON.parse(storage.getItem(LEASE_KEY) ?? 'null')
      if (isRecord(value) && typeof value.tab === 'string' && typeof value.at === 'number') {
        return { tab: value.tab, at: value.at }
      }
    } catch {
      // A damaged lease counts as none.
    }
    return null
  }

  /** The leader is the tab that holds a fresh lease in `localStorage`. */
  function joinWithLease(storage: NonNullable<PresenceEnv['storage']>): () => void {
    const tick = (): void => {
      const lease = readLease(storage)
      const mine = lease?.tab === env.tabId
      if (mine || lease === null || env.now() - lease.at > LEASE_STALE_MS) {
        try {
          storage.setItem(LEASE_KEY, JSON.stringify({ tab: env.tabId, at: env.now() }))
        } catch {
          // Storage is full or blocked: this tab cannot lead.
          stopLeading()
          return
        }
        // Two tabs may write together: the last write wins, and the read shows who.
        if (readLease(storage)?.tab === env.tabId) startLeading()
        else stopLeading()
      } else {
        stopLeading()
      }
    }
    tick()
    const timer = setInterval(tick, LEASE_WRITE_MS)
    return () => {
      clearInterval(timer)
      if (readLease(storage)?.tab === env.tabId) storage.removeItem(LEASE_KEY)
      stopLeading()
    }
  }

  function join(): void {
    if (leave !== null) return
    if (channel === null) {
      channel = env.createChannel(CHANNEL_NAME)
      channel?.addEventListener('message', (event) => {
        const message = event.data
        if (!isRecord(message)) return
        const entries = message.type === 'snapshot' ? validEntries(message.entries) : null
        if (entries !== null) {
          if (!leader) emit({ entries: entries.toSorted(byStart), ready: true })
        } else if (message.type === 'logout') {
          clearForLogout()
        } else if (message.type === 'hello' && leader && state.ready) {
          post({ type: 'snapshot', entries: [...state.entries] })
        }
      })
    }
    if (env.locks !== null) leave = joinWithLocks(env.locks)
    else if (env.storage !== null) leave = joinWithLease(env.storage)
    else leave = () => stopLeading()
    // The leader answers from its own list; a tab that leads later gets its own snapshot from the stream.
    post({ type: 'hello' })
  }

  function leaveElection(): void {
    epoch += 1
    leave?.()
    leave = null
    stopLeading()
  }

  /** Leaves the election and drops the list, without a message. */
  function clearForLogout(): void {
    leaveElection()
    emit({ entries: [], ready: false })
  }

  function hookPage(): void {
    if (pageHooked) return
    pageHooked = true
    // A leaving tab frees the lease or lock at once, so a follower need not wait for the lease to age.
    env.onPage('pagehide', leaveElection)
    // A page that comes back from the back/forward cache joins again if something still needs it.
    env.onPage('pageshow', () => {
      if (listeners.size > 0) join()
    })
  }

  return {
    subscribe(listener: (state: PresenceState) => void) {
      listeners.add(listener)
      hookPage()
      join()
      listener(state)
      return () => {
        listeners.delete(listener)
        if (listeners.size === 0) {
          leaveElection()
          channel?.close()
          channel = null
          // The list would be old at the next subscriber.
          state = { entries: [], ready: false }
        }
      }
    },
    get state() {
      return state
    },
    isLeader: () => leader,
    endSession() {
      clearForLogout()
      if (channel !== null) {
        post({ type: 'logout' })
        return
      }
      // A tab without a subscriber has no channel, but the other tabs must still hear it.
      const temporary = env.createChannel(CHANNEL_NAME)
      // oxlint-disable-next-line unicorn/require-post-message-target-origin
      temporary?.postMessage({ type: 'logout' } satisfies Message)
      temporary?.close()
    },
  }
}

let shared: PresenceStream | null = null

/** The one stream of this tab. */
export function sharedPresenceStream(): PresenceStream {
  shared ??= createPresenceStream()
  return shared
}

/** The session is over (logout, revoked session, 401): closes the stream of every tab of the browser. */
export function endPresenceSession(): void {
  sharedPresenceStream().endSession()
}

/** For tests. */
export function resetSharedPresenceStream(): void {
  shared = null
}
