// The fake back end of the web UI's screenshot tests (ADR 0092, ADR 0094). Every answer has the shape of
// src/api/bindings.ts. All names (games, players, devices) are invented, and the pictures are generated gradients, so
// no real game art is in the repository. The clock is fixed, so the dates and the relative times never change.
//
// `answer(method, url, scenario)` returns `{ status, body }` (JSON), or `null` for a call that no fixture answers.
import type * as Api from '../src/api/bindings'

/** What the fake server says. Without options: Mira, an admin, with data everywhere. */
export interface Scenario {
  /** No games, sessions, saves, devices, rankings or feed. */
  empty?: boolean
  /** `GET /me` answers 401. */
  loggedOut?: boolean
  /** The server still needs its first admin. */
  setup?: boolean
  /** Mira must choose a new password. */
  mustChange?: boolean
  registration?: Api.RegistrationMode
  tls?: boolean
  /** More games than the chart gives a color of their own, with a few years of history. */
  manyGames?: boolean
}

/** The fixed "now" of every shot; the browser clock is set to it too. */
export const NOW = Date.parse('2026-12-21T18:30:00Z')
const iso = (ms: number): string => new Date(ms).toISOString().replace('.000Z', 'Z')
const MIN = 60_000
const HOUR = 60 * MIN
const DAY = 24 * HOUR
const ago = (ms: number): string => iso(NOW - ms)
const ahead = (ms: number): string => iso(NOW + ms)

/** A small deterministic random generator, so every run gives the same data. */
function rng(seed: number): () => number {
  let s = seed >>> 0 || 1
  return () => {
    s ^= s << 13
    s ^= s >>> 17
    s ^= s << 5
    return ((s >>> 0) % 100000) / 100000
  }
}
const hash = (text: string): number =>
  [...text].reduce((h, c) => (Math.imul(h, 31) + c.charCodeAt(0)) >>> 0, 7)

const uuid = (prefix: string, n: number): string => {
  const hex = (prefix + String(n).padStart(4, '0')).padEnd(12, '0').slice(0, 12)
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-4000-8000-${hex.padEnd(12, '0')}`
}

// ---------------------------------------------------------------- users

export const ME_ID = '0a11ce00-0000-4000-8000-000000000001'
export const ALL_PERMISSIONS = [
  'audit.read',
  'catalog.merge',
  'files.read_any',
  'server.settings',
  'stats.view_public',
  'storage.view',
  'users.manage',
]

interface Player {
  id: string
  username: string
  display_name: string | null
  avatar: string | null
  email: string
  roles: string[]
}
const PLAYERS: Player[] = [
  {
    id: ME_ID,
    username: 'mira',
    display_name: 'Mira Lindqvist',
    avatar: 'f1c00000-0000-4000-8000-000000000001',
    email: 'mira@example.net',
    roles: ['admin'],
  },
  {
    id: uuid('b0b0', 2),
    username: 'tomasz',
    display_name: 'Tomasz Brenner',
    avatar: 'f1c00000-0000-4000-8000-000000000002',
    email: 'tomasz@example.net',
    roles: ['user'],
  },
  {
    id: uuid('b0b0', 3),
    username: 'yuki_h',
    display_name: 'Yuki Hanamura',
    avatar: 'f1c00000-0000-4000-8000-000000000003',
    email: 'yuki@example.net',
    roles: ['user'],
  },
  {
    id: uuid('b0b0', 4),
    username: 'oskar',
    display_name: 'Oskar Vale',
    avatar: null,
    email: 'oskar@example.net',
    roles: ['user'],
  },
  {
    id: uuid('b0b0', 5),
    username: 'lena.a',
    display_name: 'Lena Aurel',
    avatar: 'f1c00000-0000-4000-8000-000000000005',
    email: 'lena@example.net',
    roles: ['moderator'],
  },
  {
    id: uuid('b0b0', 6),
    username: 'dario',
    display_name: null,
    avatar: null,
    email: 'dario@example.net',
    roles: ['user'],
  },
  {
    id: uuid('b0b0', 7),
    username: 'nadia_k',
    display_name: 'Nadia Kerr',
    avatar: 'f1c00000-0000-4000-8000-000000000007',
    email: 'nadia@example.net',
    roles: ['user'],
  },
  {
    id: uuid('b0b0', 8),
    username: 'felix',
    display_name: 'Felix Ombra',
    avatar: null,
    email: 'felix@example.net',
    roles: ['user'],
  },
]
const player = (i: number): Player => PLAYERS[i]!
const byId = (id: string): Player | undefined => PLAYERS.find((p) => p.id === id)
const publicUser = (p: Player): Api.PublicUser => ({
  id: p.id,
  username: p.username,
  display_name: p.display_name,
  avatar: p.avatar,
})
export const OTHER_ID = player(1).id

const MY_OLD_PICTURES = [
  'f1c00000-0000-4000-8000-0000000000a1',
  'f1c00000-0000-4000-8000-0000000000a2',
] as const

/** The profile pictures: id → [initials, hue]. */
const AVATARS: Record<string, [string, number]> = {
  [MY_OLD_PICTURES[0]]: ['ML', 30],
  [MY_OLD_PICTURES[1]]: ['M', 150],
}
PLAYERS.filter((p) => p.avatar).forEach((p, i) => {
  const words = (p.display_name ?? p.username).split(' ')
  AVATARS[p.avatar!] = [words.map((word) => word[0]).join(''), (i * 67 + 200) % 360]
})

const me = (scenario: Scenario): Api.User => ({
  id: ME_ID,
  email: player(0).email,
  username: player(0).username,
  display_name: player(0).display_name,
  roles: ['admin'],
  permissions: ALL_PERMISSIONS,
  must_change_password: scenario.mustChange === true,
  created_at: '2026-03-14T09:12:00Z',
  avatar: player(0).avatar,
})

// ---------------------------------------------------------------- games

/** [name, release year, verified, sgdb id or null, hue] */
const GAME_DEFS: [string, number | null, boolean, number | null, number][] = [
  ['Lantern Reach', 2023, true, 910001, 28],
  ['Copper Tide Racing', 2021, true, 910002, 190],
  ['Moss and Meridian', 2024, true, 910003, 110],
  ['Glasswing Tactics', 2022, true, 910004, 265],
  ['The Quiet Orbit', 2025, true, 910005, 220],
  ['Ironbark Farmstead', 2020, true, 910006, 45],
  ['Pixel Ferry', 2019, true, 910007, 330],
  ['Velvet Dungeon (beta build)', null, false, null, 0],
]
export const GAMES = GAME_DEFS.map(([name, year, verified, sgdb, hue], i) => ({
  ug: uuid('9a3e', i + 1),
  game: uuid('ca7a', i + 1),
  name,
  year,
  verified,
  sgdb,
  hue,
}))
const gameByCatalog = (id: string) => GAMES.find((g) => g.game === id)
type Game = (typeof GAMES)[number]
const game = (i: number): Game => GAMES[i]!
const publicGame = (g: Game): Api.PublicGame => ({
  game_id: g.game,
  name: g.name,
  verified: g.verified,
  sgdb_id: g.sgdb,
})
const snapshotCounts = [14, 6, 22, 3, 9, 0, 1, 0]

const userGame = (g: Game, i: number): Api.UserGame => ({
  id: g.ug,
  display_name: g.name,
  game_id: g.verified ? g.game : null,
  sgdb_id: g.sgdb,
  verified: g.verified,
  created_at: iso(Date.parse('2026-04-02T10:00:00Z') + i * 9 * DAY),
  snapshot_count: snapshotCounts[i]!,
  latest_snapshot_at: snapshotCounts[i] ? snapshots(g.ug)[0]!.created_at : null,
})

// ---------------------------------------------------------------- devices

const DEVICES: Api.Device[] = [
  {
    id: uuid('de40', 1),
    name: 'Living room PC',
    platform: 'windows',
    client_version: '3.0.0',
    can_upload: true,
    can_download: true,
    last_seen: ago(25 * MIN),
    revoked_at: null,
    created_at: '2026-03-14T09:30:00Z',
  },
  {
    id: uuid('de40', 2),
    name: 'Steam Deck',
    platform: 'linux',
    client_version: '3.0.0',
    can_upload: true,
    can_download: false,
    last_seen: ago(2 * DAY + 3 * HOUR),
    revoked_at: null,
    created_at: '2026-05-02T18:00:00Z',
  },
  {
    id: uuid('de40', 3),
    name: 'Work laptop',
    platform: 'linux',
    client_version: '2.9.1',
    can_upload: false,
    can_download: true,
    last_seen: ago(19 * DAY),
    revoked_at: null,
    created_at: '2026-07-21T07:45:00Z',
  },
  {
    id: uuid('de40', 4),
    name: 'Old desktop',
    platform: 'windows',
    client_version: '2.8.0',
    can_upload: true,
    can_download: true,
    last_seen: ago(80 * DAY),
    revoked_at: ago(60 * DAY),
    created_at: '2026-03-20T12:00:00Z',
  },
]

// ---------------------------------------------------------------- sessions and stats

/** Every play session of the last 6 weeks, newest first. */
const SESSIONS: Api.SessionListItem[] = (() => {
  const r = rng(42)
  const list: Api.SessionListItem[] = []
  let n = 0
  // Evenings (Berlin time) and some weekend afternoons, newest first.
  const today = Date.parse('2026-12-21T00:00:00Z') - HOUR
  for (let d = 0; d < 42; d++) {
    const day = today - d * DAY
    if (r() < 0.3) continue
    const starts = [day + (17 + Math.floor(r() * 4)) * HOUR + Math.floor(r() * 50) * MIN]
    if (r() < 0.3) starts.unshift(day + (12 + Math.floor(r() * 3)) * HOUR)
    for (const start of starts.toReversed()) {
      const gi = r() < 0.05 ? 7 : Math.floor(Math.pow(r(), 1.6) * 7) // favour the first games
      const len = (25 + Math.floor(r() * 150)) * MIN
      if (start + len > NOW - 2 * HOUR) continue
      const source = r() < 0.8 ? 'tracked' : r() < 0.6 ? 'manual' : 'imported'
      list.push({
        id: uuid('5e55', ++n),
        user_game_id: game(gi).ug,
        device_id: source === 'tracked' ? DEVICES[Math.floor(r() * 3)]!.id : null,
        started_at: iso(start),
        ended_at: iso(start + len),
        source,
        visibility: r() < 0.85 ? 'public' : 'private',
      })
    }
  }
  return list
})()

const sourceSplit = (seconds: number, seed: number): Api.SourceSeconds => {
  const r = rng(seed)
  const tracked = Math.round(seconds * (0.6 + r() * 0.3))
  const manual = Math.round((seconds - tracked) * 0.6)
  const imported = seconds - tracked - manual
  return { tracked, manual, imported, offset: 0 }
}

function totalsOf(ug: string): Api.Totals {
  const list = SESSIONS.filter((s) => s.user_game_id === ug)
  const extra = ug === game(0).ug ? 52 * 3600 : ug === game(2).ug ? 11 * 3600 : 0 // imported history
  const sources = {
    tracked: 0,
    manual: 0,
    imported: extra,
    offset: ug === game(1).ug ? 3 * 3600 : 0,
  }
  for (const s of list)
    sources[s.source] += (Date.parse(s.ended_at) - Date.parse(s.started_at)) / 1000
  const total = sources.tracked + sources.manual + sources.imported + sources.offset
  return {
    total_seconds: total,
    sources,
    session_count: list.length + (extra ? 30 : 0),
    last_played: list[0]?.ended_at ?? (extra ? '2026-02-10T21:00:00Z' : null),
  }
}

/** Games that only the stats page knows, so that the chart has "Other games". */
const STATS_GAMES = [
  'Saltmarsh Signal',
  'Tin Kingdom',
  'Afterglow Alley',
  'The Cartographer of Very Long Winter Evenings: Definitive Edition',
  'Kestrel Run',
  'Nine Lamps',
].map((name, i) => ({ ug: uuid('57a7', i + 1), name }))

const STATS_USER_GAMES: Api.UserGame[] = STATS_GAMES.map((g) => ({
  id: g.ug,
  display_name: g.name,
  game_id: uuid('ca7b', 1),
  sgdb_id: null,
  verified: false,
  created_at: '2026-04-01T12:00:00Z',
}))

const STATS_TOTALS: Api.GameTotals[] = STATS_GAMES.map((g, i) => {
  const seconds = (STATS_GAMES.length - i) * 5 * 3600
  return {
    user_game_id: g.ug,
    totals: {
      total_seconds: seconds,
      sources: { tracked: seconds, manual: 0, imported: 0, offset: 0 },
      session_count: 10,
      last_played: '2026-11-02T21:00:00Z',
    },
  }
})

/** The first day with playtime of the invented history. */
const FIRST_PLAY = '2023-03-04'

/** The seconds of each game on one day. The same day always gets the same ones. */
function playOn(date: string, scenario: Scenario): [id: string, seconds: number][] {
  if (scenario.empty || date < FIRST_PLAY || date > iso(NOW).slice(0, 10)) return []
  const ids = [
    ...GAMES.map((g) => g.ug),
    ...(scenario.manyGames ? STATS_GAMES.map((g) => g.ug) : []),
  ]
  const r = rng(hash(date))
  const games: [string, number][] = []
  const count = r() < 0.15 ? 0 : 1 + Math.floor(r() * 3)
  for (let i = 0; i < count; i++) {
    // The first games are played the most.
    const id = ids[Math.floor(r() * r() * ids.length)]!
    games.push([id, Math.floor(600 + r() * 7200)])
  }
  return games
}

/** The first day of the bucket that holds `date`. */
function bucketStart(date: string, unit: Api.StatsUnit, weekStart: Api.WeekStart): string {
  if (unit === 'day') return date
  if (unit === 'month') return `${date.slice(0, 8)}01`
  const day = Date.parse(`${date}T12:00:00Z`)
  const first = { sunday: 0, monday: 1, saturday: 6 }[weekStart]
  return iso(day - ((new Date(day).getUTCDay() - first + 7) % 7) * DAY).slice(0, 10)
}

function dailyStats(query: URLSearchParams, scenario: Scenario): Api.DailyStats {
  const [from, to] = [query.get('from')!, query.get('to')!]
  const unit = query.get('unit') as Api.StatsUnit
  const weekStart = query.get('week_start') as Api.WeekStart
  const buckets: { from: string; to: string; games: Map<string, number> }[] = []
  const totals = new Map<string, number>()
  let key = ''
  for (let d = Date.parse(`${from}T12:00:00Z`); d <= Date.parse(`${to}T12:00:00Z`); d += DAY) {
    const date = iso(d).slice(0, 10)
    if (bucketStart(date, unit, weekStart) !== key) {
      key = bucketStart(date, unit, weekStart)
      buckets.push({ from: date, to: date, games: new Map() })
    }
    const bucket = buckets.at(-1)!
    bucket.to = date
    for (const [id, seconds] of playOn(date, scenario)) {
      bucket.games.set(id, (bucket.games.get(id) ?? 0) + seconds)
      totals.set(id, (totals.get(id) ?? 0) + seconds)
    }
  }
  const ranked = [...totals].toSorted((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
  const top = ranked.slice(0, 10).map(([user_game_id, seconds]) => ({ user_game_id, seconds }))
  const rest = ranked.slice(10).map(([id]) => id)
  return {
    unit,
    games: top,
    other_games: rest.length,
    buckets: buckets.map((bucket) => ({
      from: bucket.from,
      to: bucket.to,
      values: top.map((g) => bucket.games.get(g.user_game_id) ?? 0),
      other: rest.reduce((sum, id) => sum + (bucket.games.get(id) ?? 0), 0),
    })),
  }
}

// ---------------------------------------------------------------- social

const LIVE: Api.LivePresence[] = [
  {
    id: uuid('11fe', 1),
    user: publicUser(player(1)),
    game: publicGame(game(1)),
    started_at: ago(47 * MIN),
  },
  {
    id: uuid('11fe', 2),
    user: publicUser(player(2)),
    game: publicGame(game(0)),
    started_at: ago(2 * HOUR + 12 * MIN),
  },
  {
    id: uuid('11fe', 3),
    user: publicUser(player(3)),
    game: publicGame(game(4)),
    started_at: ago(6 * MIN),
  },
]

function ranking(query: URLSearchParams): Api.Ranking {
  const window = query.get('window') === 'all_time' ? 'all_time' : 'week'
  const by = query.get('by') === 'tracked' ? 'tracked' : 'total'
  const gameId = query.get('game_id')
  const ranked = gameId ? gameByCatalog(gameId) : null
  const scale = window === 'week' ? 1 : 14
  const r = rng(hash(`${window}${by}${gameId}`))
  const base = PLAYERS.map((p, i) => {
    const total = Math.round(
      ([21, 31, 27, 24, 15, 18, 12, 9][i]! + r() * 2) * 3600 * scale * (ranked ? 0.4 : 1),
    )
    const sources = sourceSplit(total, i + 3)
    return {
      user: publicUser(p),
      total_seconds: by === 'tracked' ? sources.tracked : total,
      sources,
    }
  })
  base.sort((a, b) => b.total_seconds - a.total_seconds)
  const entries = base.map((e, i) => ({ rank: i + 1, ...e }))
  return {
    window,
    by,
    game: ranked ? publicGame(ranked) : null,
    from_day: window === 'week' ? '2026-12-15' : null,
    to_day: window === 'week' ? '2026-12-21' : null,
    computed_at: ago(4 * MIN),
    entries,
    me: entries.find((e) => e.user.id === ME_ID) ?? null,
  }
}

function publicProfile(userId: string): Api.PublicProfile {
  const p = byId(userId) ?? player(1)
  const r = rng(hash(userId))
  const games = GAMES.slice(0, 5).map((g, i) => {
    const week = Math.round((r() * 8 + (i === 0 ? 6 : 0)) * 3600)
    const all = week + Math.round((20 + r() * 120) * 3600)
    return {
      game: publicGame(g),
      week: { total_seconds: week, sources: sourceSplit(week, i) },
      all_time: { total_seconds: all, sources: sourceSplit(all, i + 9) },
    }
  })
  const sum = (k: 'week' | 'all_time') => games.reduce((a, g) => a + g[k].total_seconds, 0)
  return {
    user: publicUser(p),
    member_since: '2026-04-11T16:20:00Z',
    visible_to_others: true,
    now_playing: LIVE.filter((l) => l.user.id === p.id),
    totals: {
      week: { total_seconds: sum('week'), sources: sourceSplit(sum('week'), 1) },
      all_time: { total_seconds: sum('all_time'), sources: sourceSplit(sum('all_time'), 2) },
    },
    games,
  }
}

function gameStats(gameId: string): Api.GameStats {
  const g = gameByCatalog(gameId) ?? game(0)
  return {
    game: publicGame(g),
    week: {
      players: 4,
      total_seconds: 31 * 3600 + 1200,
      sources: sourceSplit(31 * 3600 + 1200, 4),
    },
    all_time: {
      players: 7,
      total_seconds: 412 * 3600,
      sources: { ...sourceSplit(412 * 3600, 5), offset: 3600 },
    },
  }
}

// ---------------------------------------------------------------- saves

const FILE_NAMES = [
  'profile.sav',
  'slot1/world.dat',
  'slot1/player.json',
  'slot2/world.dat',
  'settings.ini',
  'screens/thumb.png',
]

function snapshots(ug: string, { admin = false } = {}): Api.Snapshot[] {
  const gi = GAMES.findIndex((g) => g.ug === ug)
  const count = snapshotCounts[gi] || 0
  const r = rng(gi + 100)
  const triggers: Api.SnapshotTrigger[] = [
    'auto',
    'auto',
    'auto',
    'manual',
    'pre_restore',
    'cloud_restore',
  ]
  const list: Api.Snapshot[] = []
  let dayOffset = gi % 3
  for (let i = 0; i < Math.min(count, 12); i++) {
    dayOffset += i === 0 ? 0 : 1 + Math.floor(r() * 3)
    const created =
      Date.parse('2026-12-21T00:00:00Z') -
      dayOffset * DAY +
      (17 + Math.floor(r() * 5)) * HOUR +
      Math.floor(r() * 59) * MIN -
      HOUR
    const dev = DEVICES[Math.floor(r() * 3)]!
    list.push({
      id: uuid(`5a${gi}0`, i + 1),
      user_game_id: ug,
      device_id: dev.id,
      device_name: dev.name,
      trigger: i === 0 ? 'auto' : triggers[Math.floor(r() * triggers.length)]!,
      file_count: 2 + Math.floor(r() * 4),
      total_size: Math.round((0.4 + r() * 18) * 1024 * 1024),
      created_at: iso(created),
      uploaded_at: iso(created + 6000),
      deleted_at: admin && i === 3 ? ago(2 * DAY) : null,
      kept: i === 2 || i === 7,
    })
  }
  return list
}
const allSnapshots = () => GAMES.flatMap((g) => snapshots(g.ug, { admin: true }))

function manifest(snapshotId: string): Api.SnapshotManifest {
  const snap = allSnapshots().find((s) => s.id === snapshotId) ?? allSnapshots()[0]!
  const r = rng(hash(snapshotId))
  const files = FILE_NAMES.slice(0, snap.file_count).map((path, i) => ({
    path,
    sha256: hash(path + snapshotId)
      .toString(16)
      .padStart(8, '0')
      .repeat(8),
    size: Math.round((snap.total_size / snap.file_count) * (0.5 + r())),
    mtime: iso(Date.parse(snap.created_at) - i * 7 * MIN),
    blob_id: uuid('b10b', i + 1),
  }))
  return { snapshot: snap, files }
}

const TRASH: Api.TrashedSnapshot[] = [
  {
    snapshot: { ...snapshots(game(0).ug)[5]!, deleted_at: ago(3 * DAY) },
    game_display_name: game(0).name,
    purge_at: ahead(27 * DAY),
  },
  {
    snapshot: { ...snapshots(game(2).ug)[8]!, deleted_at: ago(9 * DAY) },
    game_display_name: game(2).name,
    purge_at: ahead(21 * DAY),
  },
  {
    snapshot: { ...snapshots(game(1).ug)[4]!, deleted_at: ago(5 * DAY) },
    game_display_name: game(1).name,
    purge_at: ahead(2 * DAY),
  },
]

// ---------------------------------------------------------------- admin

const adminUsers = (): Api.AdminUser[] =>
  PLAYERS.map((p, i) => ({
    id: p.id,
    email: p.email,
    username: p.username,
    display_name: p.display_name,
    roles: p.roles,
    is_active: i !== 7,
    must_change_password: i === 6,
    created_at: iso(Date.parse('2026-03-14T09:12:00Z') + i * 11 * DAY),
    deletion_requested_at: i === 5 ? ago(2 * DAY) : null,
    purge_after: i === 5 ? ahead(28 * DAY) : null,
    avatar: p.avatar,
  }))

const ROLES: Api.RoleInfo[] = [
  { name: 'admin', description: 'Full control of the server', permissions: ALL_PERMISSIONS },
  {
    name: 'moderator',
    description: 'Merges catalog games and reads the audit log',
    permissions: ['audit.read', 'catalog.merge', 'stats.view_public'],
  },
  { name: 'user', description: 'A player', permissions: ['stats.view_public'] },
]

const userRef = (p: Player): Api.UserRef => ({ id: p.id, username: p.username })
const INVITES: Api.InviteInfo[] = [
  {
    id: uuid('1471', 1),
    role: 'user',
    status: 'active',
    created_by: userRef(player(0)),
    created_at: ago(1 * DAY),
    expires_at: ahead(6 * DAY),
    used_at: null,
    used_by: null,
  },
  {
    id: uuid('1471', 2),
    role: 'moderator',
    status: 'active',
    created_by: userRef(player(0)),
    created_at: ago(3 * HOUR),
    expires_at: ahead(2 * DAY),
    used_at: null,
    used_by: null,
  },
  {
    id: uuid('1471', 3),
    role: 'user',
    status: 'used',
    created_by: userRef(player(0)),
    created_at: ago(20 * DAY),
    expires_at: ago(13 * DAY),
    used_at: ago(19 * DAY),
    used_by: userRef(player(6)),
  },
  {
    id: uuid('1471', 4),
    role: 'user',
    status: 'expired',
    created_by: userRef(player(4)),
    created_at: ago(40 * DAY),
    expires_at: ago(33 * DAY),
    used_at: null,
    used_by: null,
  },
]

const GiB = 1024 ** 3
const MiB = 1024 ** 2
const adminStorage = (): Api.AdminStorage => {
  const users = PLAYERS.map((p, i) => ({
    user_id: p.id,
    username: p.username,
    display_name: p.display_name,
    is_active: i !== 7,
    quota_bytes: i === 0 ? null : i === 2 ? 2 * GiB : 5 * GiB,
    used_bytes: Math.round(
      [3.4 * GiB, 1.1 * GiB, 1.86 * GiB, 640 * MiB, 220 * MiB, 95 * MiB, 12 * MiB, 0][i]!,
    ),
    reserved_bytes: i === 1 ? 48 * MiB : 0,
    snapshot_count: [55, 21, 40, 12, 6, 3, 1, 0][i]!,
    trashed_snapshot_count: [3, 1, 0, 2, 0, 0, 0, 0][i]!,
  }))
  return {
    users,
    total_used_bytes: users.reduce((a, u) => a + u.used_bytes, 0),
    total_reserved_bytes: 48 * MiB,
    volume_free_bytes: 412 * GiB,
    volume_total_bytes: 931 * GiB,
  }
}

const catalog = (): Api.CatalogGame[] =>
  [
    ...GAMES.map((g, i) => ({
      id: g.game,
      name: g.name,
      release_year: g.year,
      sgdb_ids: g.sgdb ? [g.sgdb] : [],
      verified: g.verified,
      user_game_count: [6, 4, 5, 2, 3, 1, 1, 1][i]!,
      merged_into_game_id: null,
      created_at: iso(Date.parse('2026-04-02T10:00:00Z') + i * 9 * DAY),
    })),
    {
      id: uuid('ca7a', 21),
      name: 'Lantern Reach - Definitive',
      release_year: null,
      sgdb_ids: [],
      verified: false,
      user_game_count: 1,
      merged_into_game_id: null,
      created_at: ago(5 * DAY),
    },
    {
      id: uuid('ca7a', 22),
      name: 'copper tide',
      release_year: null,
      sgdb_ids: [],
      verified: false,
      user_game_count: 2,
      merged_into_game_id: null,
      created_at: ago(12 * DAY),
    },
  ].toSorted((a, b) => a.name.localeCompare(b.name))

const AUDIT: [string, string, number | null, [string, string][]][] = [
  ['user.create', 'user', 4, [['role', 'user']]],
  ['user.password_reset', 'user', 6, []],
  [
    'save.unlock',
    'user_game',
    2,
    [
      ['game', 'Copper Tide Racing'],
      ['expires_in', '15 min'],
    ],
  ],
  [
    'catalog.merge',
    'game',
    null,
    [
      ['from', 'copper tide'],
      ['into', 'Copper Tide Racing'],
      ['moved', '2'],
    ],
  ],
  ['user.delete_request', 'user', 5, []],
  ['user.disable', 'user', 7, []],
  ['user.quota', 'user', 2, [['quota', '2 GiB']]],
  ['settings.registration_mode', 'setting', null, [['mode', 'invite']]],
  ['invite.create', 'invite', null, [['role', 'moderator']]],
  ['user.update', 'user', 3, [['display_name', 'Oskar Vale']]],
  ['user.enable', 'user', 1, []],
  ['user.register', 'user', 6, [['invite', 'yes']]],
]
const auditPage = (): Api.AuditPage => ({
  entries: AUDIT.map(([action, type, target, details], i) => ({
    id: uuid('a0d1', i + 1),
    created_at: ago((i * 7 + 1) * HOUR + i * 13 * MIN),
    action,
    actor:
      i === 11
        ? { id: player(6).id, username: player(6).username, deleted: false }
        : { id: ME_ID, username: 'mira', deleted: false },
    target_type: type,
    target_id: target !== null ? player(target).id : uuid('7a6e', i),
    target_user:
      target !== null
        ? { id: player(target).id, username: player(target).username, deleted: false }
        : null,
    details: details.map(([key, value]) => ({ key, value })),
    ip: i % 3 === 0 ? '192.168.1.24' : '10.0.0.7',
  })),
  next_before: null,
})

// ---------------------------------------------------------------- the router

interface Answer {
  status: number
  body?: unknown
}
const ok = (body: unknown): Answer => ({ status: 200, body })
const none = (): Answer => ({ status: 204 })
const err = (status: number, code: Api.ErrorCode, message: string): Answer => ({
  status,
  body: { code, message },
})

export function answer(method: string, rawUrl: string, scenario: Scenario = {}): Answer | null {
  const url = new URL(rawUrl)
  const path = url.pathname.replace(/^\/api\/v1/, '')
  const q = url.searchParams
  const key = `${method} ${path}`
  const empty = scenario.empty === true
  let m: RegExpMatchArray | null

  if (key === 'GET /server-info')
    return ok({
      version: '0.9.0',
      min_desktop_version: '3.0.0',
      registration_mode: scenario.registration ?? 'invite',
      tls: scenario.tls ?? true,
      sgdb_proxy: true,
      setup_required: scenario.setup === true,
      api_version: 1,
      save_storage: true,
      social: true,
      pictures: true,
    })
  if (key === 'GET /me')
    return scenario.loggedOut || scenario.setup
      ? err(401, 'auth.unauthenticated', 'Not logged in')
      : ok(me(scenario))
  if (key === 'PATCH /me') return ok(me(scenario))
  if (key === 'GET /me/sessions')
    return ok([
      {
        id: uuid('5e5a', 1),
        current: true,
        created_at: ago(3 * DAY),
        last_used_at: ago(1 * MIN),
        last_ip: '192.168.1.24',
        user_agent: 'Firefox 133 on Linux',
        expires_at: ahead(27 * DAY),
      },
      {
        id: uuid('5e5a', 2),
        current: false,
        created_at: ago(12 * DAY),
        last_used_at: ago(2 * DAY),
        last_ip: '10.0.0.7',
        user_agent: 'Safari on iPhone',
        expires_at: ahead(18 * DAY),
      },
      {
        id: uuid('5e5a', 3),
        current: false,
        created_at: ago(25 * DAY),
        last_used_at: null,
        last_ip: null,
        user_agent: 'Chrome 131 on Windows',
        expires_at: ahead(5 * DAY),
      },
    ])
  if (key === 'GET /me/storage')
    return ok({
      used_bytes: empty ? 0 : Math.round(3.4 * GiB),
      reserved_bytes: 0,
      quota_bytes: 10 * GiB,
    })
  if (key === 'GET /me/privacy')
    return ok({
      default_visibility: 'public',
      private_session: { mode: 'until', until: ahead(2 * HOUR) },
      effective_visibility: 'private',
    })
  if (key === 'PATCH /me/privacy')
    return ok({
      default_visibility: 'public',
      private_session: { mode: 'off' },
      effective_visibility: 'public',
    })
  if (key === 'GET /me/pictures')
    return ok({
      current: player(0).avatar,
      updated_at: ago(10 * DAY),
      pictures: [
        { id: player(0).avatar, created_at: ago(10 * DAY) },
        { id: MY_OLD_PICTURES[0], created_at: ago(90 * DAY) },
        { id: MY_OLD_PICTURES[1], created_at: ago(200 * DAY) },
      ],
    })

  if (key === 'GET /user-games')
    return ok(
      empty ? [] : [...GAMES.map(userGame), ...(scenario.manyGames ? STATS_USER_GAMES : [])],
    )
  if ((m = path.match(/^\/user-games\/([^/]+)$/)) && method === 'GET') {
    const i = GAMES.findIndex((g) => g.ug === m?.[1])
    if (i < 0) return err(404, 'not_found', 'No such game')
    return ok({ user_game: userGame(game(i), i), totals: totalsOf(game(i).ug) })
  }
  if ((m = path.match(/^\/user-games\/([^/]+)\/snapshots$/)))
    return ok({ snapshots: empty ? [] : snapshots(m[1]!), next_before: null })
  if ((m = path.match(/^\/user-games\/([^/]+)\/retention$/)))
    return ok({
      auto: { keep_last: 10, keep_days: 30, rule: 'or' },
      manual: { keep_last: null, keep_days: null, rule: 'and' },
    })

  if (key === 'GET /sessions') {
    let list = empty ? [] : SESSIONS
    const ug = q.get('user_game_id')
    if (ug) list = list.filter((s) => s.user_game_id === ug)
    return ok({
      sessions: list.slice(0, 30),
      next_before: list.length > 30 ? list[29]!.started_at : null,
    })
  }
  if (key === 'GET /stats/daily') return ok(dailyStats(q, scenario))
  if (key === 'GET /stats/games')
    return ok(
      empty
        ? []
        : [
            ...GAMES.map((g) => ({ user_game_id: g.ug, totals: totalsOf(g.ug) })).filter(
              (t) => t.totals.total_seconds > 0,
            ),
            ...(scenario.manyGames ? STATS_TOTALS : []),
          ],
    )

  if (key === 'GET /devices') return ok(empty ? [] : DEVICES)

  if ((m = path.match(/^\/snapshots\/([^/:]+)$/)) && method === 'GET') {
    if (m[1] === 'trash') return ok({ snapshots: empty ? [] : TRASH, next_before: null })
    return ok(manifest(m[1]!))
  }

  if (key === 'GET /presence') return ok({ entries: empty ? [] : LIVE })
  if ((m = path.match(/^\/users\/([^/]+)$/))) return ok(publicProfile(m[1]!))
  if ((m = path.match(/^\/games\/([^/]+)\/stats$/))) return ok(gameStats(m[1]!))
  if (key === 'GET /rankings')
    return ok(empty ? { ...ranking(q), entries: [], me: null } : ranking(q))

  if (key === 'GET /admin/users') return ok(adminUsers())
  if (key === 'GET /admin/roles') return ok(ROLES)
  if (key === 'GET /admin/invites') return ok(INVITES)
  if (key === 'POST /admin/invites')
    return ok({
      id: uuid('1471', 9),
      token: 'Qm9vdHN0cmFwLWludml0ZS10b2tlbi0xMjM0',
      path: '/invite?token=Qm9vdHN0cmFwLWludml0ZS10b2tlbi0xMjM0',
      expires_at: ahead(7 * DAY),
    })
  if (key === 'GET /admin/settings/registration') return ok({ mode: 'invite' })
  if (key === 'GET /admin/storage') return ok(adminStorage())
  if ((m = path.match(/^\/admin\/users\/([^/]+)\/user-games$/))) {
    const p = byId(m[1]!) ?? player(1)
    return ok({
      user_id: p.id,
      username: p.username,
      user_games: GAMES.slice(0, 6).map((g, i) => ({
        id: g.ug,
        display_name: g.name,
        snapshot_count: snapshotCounts[i],
        trashed_snapshot_count: i === 0 ? 1 : 0,
        total_bytes: snapshotCounts[i]! * 7.3 * MiB,
        latest_snapshot_at: snapshotCounts[i] ? snapshots(g.ug)[0]!.created_at : null,
        unlock_expires_at: i === 1 ? ahead(12 * MIN) : null,
      })),
    })
  }
  if ((m = path.match(/^\/admin\/user-games\/([^/]+)\/unlock$/)))
    return ok({ expires_at: ahead(15 * MIN) })
  if ((m = path.match(/^\/admin\/user-games\/([^/]+)\/snapshots$/)))
    return ok({ snapshots: snapshots(m[1]!, { admin: true }), next_before: null })
  if ((m = path.match(/^\/admin\/snapshots\/([^/]+)$/))) return ok(manifest(m[1]!))
  if (key === 'GET /admin/sgdb')
    return ok({
      key_set: true,
      cache: { search: 184, game: 96, assets: 212, not_found: 7 },
      images: {
        files: 341,
        bytes: Math.round(212 * MiB),
        cap_bytes: 1 * GiB,
        oldest_used_at: ago(41 * DAY),
      },
      replica: {
        upstream_requests: 1290,
        upstream_failures: 4,
        busy_refusals: 1,
        last_failure_at: ago(6 * DAY),
      },
      verified_games: 7,
      unverified_games: 3,
    })
  if (key === 'GET /admin/games') {
    let games = catalog()
    if (q.get('unverified') === 'true') games = games.filter((g) => !g.verified)
    if (q.get('q'))
      games = games.filter((g) => g.name.toLowerCase().includes(q.get('q')!.toLowerCase()))
    return ok({ games, next_after: null })
  }
  if ((m = path.match(/^\/admin\/games\/([^/]+)\/merge-preview$/))) {
    const all = catalog()
    const from = all.find((g) => g.id === m?.[1]) ?? all[0]!
    const into = all.find((g) => g.id === q.get('into')) ?? all[1]!
    return ok({
      from,
      into,
      user_games_moved: 2,
      folds: [
        {
          user_id: player(3).id,
          username: player(3).username,
          kept_display_name: into.name,
          folded_display_name: from.name,
        },
      ],
    })
  }
  if (key === 'GET /admin/audit') return ok(auditPage())

  if (method !== 'GET') return none()
  return null
}

/** The body of the presence stream: one snapshot, and a long retry so the browser does not reconnect. */
export function presenceStream(scenario: Scenario = {}): string {
  return `retry: 86400000\nevent: snapshot\ndata: ${JSON.stringify({ entries: scenario.empty ? [] : LIVE })}\n\n`
}

/** The user game with the most data, the one with a few snapshots, and the one that is not identified. */
export const GAME_ID = game(0).ug
export const SECOND_GAME_ID = game(1).ug
export const UNVERIFIED_GAME_ID = game(7).ug

/** A placeholder picture as SVG: a gradient and the initials of what it shows. */
function svg(width: number, height: number, hue: number, text: string): string {
  const size = Math.round(height * (width > height ? 0.16 : 0.42))
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${width} ${height}">
<defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="hsl(${hue},45%,42%)"/><stop offset="1" stop-color="hsl(${(hue + 40) % 360},40%,22%)"/></linearGradient></defs>
<rect width="${width}" height="${height}" fill="url(#g)"/>
<text x="${width / 2}" y="${height / 2 + size * 0.35}" text-anchor="middle" font-family="sans-serif" font-size="${size}" font-weight="600" fill="white" opacity=".85">${text}</text></svg>`
}

/** The picture at an image path of the API, or `null` when there is none. */
export function picture(rawUrl: string): string | null {
  const url = new URL(rawUrl)
  const image = url.pathname.match(/\/sgdb\/games\/(\d+)\/image$/)
  if (image) {
    const found = GAMES.find((g) => String(g.sgdb) === image[1])
    if (!found) return null
    if (url.searchParams.get('kind') === 'hero') return svg(1600, 520, found.hue, found.name)
    const initials = found.name
      .split(/\s+/)
      .filter((word) => /^[A-Z]/.test(word) && word !== 'The')
      .map((word) => word[0])
      .join('')
    return svg(256, 256, found.hue, initials.slice(0, 2))
  }
  const avatar = AVATARS[url.pathname.match(/\/pictures\/([^/]+)\/\d+$/)?.[1] ?? '']
  return avatar ? svg(512, 512, avatar[1], avatar[0]) : null
}
