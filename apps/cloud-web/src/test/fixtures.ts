import type {
  AdminUser,
  PrivacySettings,
  PublicProfile,
  Ranking,
  RankingEntry,
  SourceSeconds,
  Device,
  InviteInfo,
  ServerInfo,
  SessionInfo,
  SessionListItem,
  Totals,
  User,
  UserGame,
  UserStorage,
} from '../api/bindings'
import type { Snapshot, TrashedSnapshot } from '../api/bindings'

export const serverInfo = (over: Partial<ServerInfo> = {}): ServerInfo => ({
  version: '3.0.0',
  min_desktop_version: '3.0.0',
  registration_mode: 'closed',
  tls: true,
  sgdb_proxy: false,
  setup_required: false,
  ...over,
})

export const user = (over: Partial<User> = {}): User => ({
  id: '11111111-1111-4111-8111-111111111111',
  email: 'ada@example.com',
  username: 'ada',
  display_name: null,
  roles: ['user'],
  permissions: [],
  must_change_password: false,
  created_at: '2026-12-01T10:00:00Z',
  ...over,
})

export const admin = (over: Partial<User> = {}): User =>
  user({
    id: '22222222-2222-4222-8222-222222222222',
    email: 'root@example.com',
    username: 'root',
    roles: ['admin'],
    permissions: ['server.settings', 'users.manage'],
    ...over,
  })

export const adminUser = (over: Partial<AdminUser> = {}): AdminUser => ({
  id: '33333333-3333-4333-8333-333333333333',
  email: 'bob@example.com',
  username: 'bob',
  display_name: null,
  roles: ['user'],
  is_active: true,
  must_change_password: false,
  created_at: '2026-12-02T10:00:00Z',
  deletion_requested_at: null,
  purge_after: null,
  ...over,
})

export const roles = [
  { name: 'admin', description: null, permissions: ['server.settings', 'users.manage'] },
  { name: 'user', description: null, permissions: [] },
]

export const invite = (over: Partial<InviteInfo> = {}): InviteInfo => ({
  id: '44444444-4444-4444-8444-444444444444',
  role: 'user',
  status: 'active',
  created_by: { id: '22222222-2222-4222-8222-222222222222', username: 'root' },
  created_at: '2026-12-03T10:00:00Z',
  expires_at: '2026-12-10T10:00:00Z',
  used_at: null,
  used_by: null,
  ...over,
})

export const session = (over: Partial<SessionInfo> = {}): SessionInfo => ({
  id: '55555555-5555-4555-8555-555555555555',
  current: false,
  created_at: '2026-12-04T10:00:00Z',
  last_used_at: null,
  last_ip: null,
  user_agent: 'Firefox on Linux',
  expires_at: '2027-01-03T10:00:00Z',
  ...over,
})

export const GAME_A = 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa'
export const GAME_B = 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb'
export const DEVICE_1 = 'dddddddd-dddd-4ddd-8ddd-dddddddddddd'

export const userGame = (over: Partial<UserGame> = {}): UserGame => ({
  id: GAME_A,
  display_name: 'Hollow Knight',
  game_id: 'cccccccc-cccc-4ccc-8ccc-cccccccccccc',
  sgdb_id: 123,
  verified: true,
  created_at: '2026-12-01T10:00:00Z',
  ...over,
})

export const totals = (over: Partial<Totals> = {}): Totals => ({
  total_seconds: 7500,
  sources: { tracked: 3600, manual: 600, imported: 1800, offset: 1500 },
  session_count: 3,
  last_played: '2026-12-10T20:00:00Z',
  ...over,
})

export const sessionItem = (over: Partial<SessionListItem> = {}): SessionListItem => ({
  id: '77777777-7777-4777-8777-777777777777',
  user_game_id: GAME_A,
  device_id: DEVICE_1,
  started_at: '2026-12-10T19:00:00Z',
  ended_at: '2026-12-10T20:30:00Z',
  source: 'tracked',
  visibility: 'public',
  ...over,
})

export const device = (over: Partial<Device> = {}): Device => ({
  id: DEVICE_1,
  name: 'Desk PC',
  platform: 'windows',
  client_version: '3.0.0',
  can_upload: true,
  can_download: false,
  last_seen: '2026-12-10T20:00:00Z',
  revoked_at: null,
  created_at: '2026-12-02T10:00:00Z',
  ...over,
})

export const SNAP_1 = 'eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee'

export const snapshot = (over: Partial<Snapshot> = {}): Snapshot => ({
  id: SNAP_1,
  user_game_id: GAME_A,
  device_id: DEVICE_1,
  device_name: 'Desk PC',
  trigger: 'auto',
  file_count: 2,
  total_size: 3 * 1024 * 1024,
  created_at: '2026-12-10T20:00:00Z',
  uploaded_at: '2026-12-10T20:00:05Z',
  deleted_at: null,
  kept: false,
  ...over,
})

export const trashed = (over: Partial<Snapshot> = {}, game = 'Hollow Knight'): TrashedSnapshot => ({
  snapshot: snapshot({ deleted_at: '2026-12-11T10:00:00Z', ...over }),
  game_display_name: game,
  purge_at: '2027-01-10T10:00:00Z',
})

export const userStorage = (over: Partial<UserStorage> = {}): UserStorage => ({
  user_id: '33333333-3333-4333-8333-333333333333',
  username: 'bob',
  display_name: null,
  is_active: true,
  quota_bytes: 5 * 1024 ** 3,
  used_bytes: 1024 ** 3,
  reserved_bytes: 0,
  snapshot_count: 4,
  trashed_snapshot_count: 1,
  ...over,
})

/** A user who may see the social pages. */
export const social = (over: Partial<User> = {}): User =>
  user({ permissions: ['stats.view_public'], ...over })

export const sources = (over: Partial<SourceSeconds> = {}): SourceSeconds => ({
  tracked: 3600,
  manual: 600,
  imported: 1800,
  offset: 0,
  ...over,
})

export const privacy = (over: Partial<PrivacySettings> = {}): PrivacySettings => ({
  default_visibility: 'public',
  private_session: { mode: 'off' },
  effective_visibility: 'public',
  ...over,
})

export const BOB_ID = '33333333-3333-4333-8333-333333333333'

export const publicProfile = (over: Partial<PublicProfile> = {}): PublicProfile => ({
  user: { id: BOB_ID, username: 'bob', display_name: 'Bob Builder' },
  member_since: '2026-12-02T10:00:00Z',
  visible_to_others: true,
  now_playing: [],
  totals: {
    week: { total_seconds: 6000, sources: sources() },
    all_time: { total_seconds: 7200, sources: sources({ offset: 1200 }) },
  },
  games: [
    {
      game: { game_id: 'cccccccc-cccc-4ccc-8ccc-cccccccccccc', name: 'Hades', verified: true },
      week: { total_seconds: 6000, sources: sources() },
      all_time: { total_seconds: 7200, sources: sources({ offset: 1200 }) },
    },
  ],
  ...over,
})

export const rankingEntry = (over: Partial<RankingEntry> = {}): RankingEntry => ({
  rank: 1,
  user: { id: BOB_ID, username: 'bob', display_name: 'Bob Builder' },
  total_seconds: 6000,
  sources: sources(),
  ...over,
})

export const ranking = (over: Partial<Ranking> = {}): Ranking => ({
  window: 'week',
  by: 'total',
  game: null,
  from_day: '2026-12-14',
  to_day: '2026-12-20',
  computed_at: '2026-12-20T10:00:00Z',
  entries: [rankingEntry()],
  me: null,
  ...over,
})
