// One function per API call the UI makes, typed with the generated bindings.
import type {
  AdminStorage,
  AdminUser,
  AdminUserGames,
  AuditPage,
  AuthorizeRequest,
  AuthorizeResponse,
  CatalogMergePreview,
  CatalogMergeResult,
  CatalogPage,
  ChangePasswordRequest,
  CreateInviteRequest,
  CreatedInvite,
  DailyStats,
  Device,
  GameStats,
  GameTotals,
  CreateUserRequest,
  InviteInfo,
  LoginRequest,
  PasswordResetRequest,
  PresenceFeed,
  PrivacySettings,
  ProfilePictures,
  PrivacyUpdate,
  PublicProfile,
  Ranking,
  RankingBy,
  RankingWindow,
  RegisterRequest,
  RegistrationSettings,
  RoleInfo,
  SaveUnlock,
  SaveUnlockRequest,
  ServerInfo,
  SessionInfo,
  SessionListPage,
  SgdbStatus,
  SetQuotaRequest,
  SetRolesRequest,
  SetupRequest,
  StatsUnit,
  StorageUsage,
  UpdateMeRequest,
  UpdateUserRequest,
  User,
  UserGame,
  UserGameDetail,
  UserStorage,
  WeekStart,
} from './bindings'
import type {
  GameRetention,
  RetentionUpdateRequest,
  RetentionUpdateResponse,
  Snapshot,
  SnapshotListPage,
  SnapshotManifest,
  TrashList,
} from './bindings'
import { createApiClient } from './client'

/** The client of the app. `app.ts` sets its handlers. */
export const api = createApiClient()

const API = '/api/v1'
const id = encodeURIComponent

export const getServerInfo = () => api.get<ServerInfo>(`${API}/server-info`)

export const setup = (body: SetupRequest) => api.post<User>(`${API}/setup`, body)
export const login = (body: LoginRequest) => api.post<User>(`${API}/auth/login`, body)
export const register = (body: RegisterRequest) => api.post<User>(`${API}/auth/register`, body)
export const logout = () => api.post(`${API}/auth/logout`)

/** A 401 is no error here: the session store reads it as "logged out", so no handler runs. */
export const getMe = () => api.get<User>(`${API}/me`, { handleAuth: false })
export const updateMe = (body: UpdateMeRequest) => api.patch<User>(`${API}/me`, body)
export const changePassword = (body: ChangePasswordRequest) => api.post(`${API}/me/password`, body)
export const listSessions = () => api.get<SessionInfo[]>(`${API}/me/sessions`)
export const revokeSession = (sessionId: string) =>
  api.delete(`${API}/me/sessions/${id(sessionId)}`)

export const listUsers = () => api.get<AdminUser[]>(`${API}/admin/users`)
export const createUser = (body: CreateUserRequest) =>
  api.post<AdminUser>(`${API}/admin/users`, body)
export const updateUser = (userId: string, body: UpdateUserRequest) =>
  api.patch<AdminUser>(`${API}/admin/users/${id(userId)}`, body)
export const setRoles = (userId: string, body: SetRolesRequest) =>
  api.put<AdminUser>(`${API}/admin/users/${id(userId)}/roles`, body)
export const resetPassword = (userId: string, body: PasswordResetRequest) =>
  api.post(`${API}/admin/users/${id(userId)}/password-reset`, body)
export const listRoles = () => api.get<RoleInfo[]>(`${API}/admin/roles`)

export const listInvites = () => api.get<InviteInfo[]>(`${API}/admin/invites`)
export const createInvite = (body: CreateInviteRequest) =>
  api.post<CreatedInvite>(`${API}/admin/invites`, body)
export const revokeInvite = (inviteId: string) => api.delete(`${API}/admin/invites/${id(inviteId)}`)

export const getRegistration = () =>
  api.get<RegistrationSettings>(`${API}/admin/settings/registration`)
export const setRegistration = (body: RegistrationSettings) =>
  api.put<RegistrationSettings>(`${API}/admin/settings/registration`, body)

export const listUserGames = () => api.get<UserGame[]>(`${API}/user-games`)
export const getUserGame = (gameId: string) =>
  api.get<UserGameDetail>(`${API}/user-games/${id(gameId)}`)

/** One page of sessions, newest first. `before` is the `next_before` of the page before, passed back unchanged. */
export function listSessionPage(
  query: { userGameId?: string | null; before?: string | null } = {},
): Promise<SessionListPage> {
  const params = new URLSearchParams()
  if (query.userGameId) params.set('user_game_id', query.userGameId)
  if (query.before) params.set('before', query.before)
  const text = params.toString()
  return api.get<SessionListPage>(`${API}/sessions${text ? `?${text}` : ''}`)
}

/** `week_start` is required for every unit, but only weeks use it (ADR 0098). */
export const getDailyStats = (
  from: string,
  to: string,
  tz: string,
  unit: StatsUnit,
  weekStart: WeekStart,
) =>
  api.get<DailyStats>(
    `${API}/stats/daily?${new URLSearchParams({ from, to, tz, unit, week_start: weekStart })}`,
  )
export const getGameTotals = (tz: string) =>
  api.get<GameTotals[]>(`${API}/stats/games?${new URLSearchParams({ tz })}`)

/** The consent page's decision (ADR 0043). */
export const authorize = (body: AuthorizeRequest) =>
  api.post<AuthorizeResponse>(`${API}/oauth/authorize`, body)

export const listDevices = () => api.get<Device[]>(`${API}/devices`)
export const updateDevice = (
  deviceId: string,
  body: { name?: string; can_upload?: boolean; can_download?: boolean },
) => api.patch<Device>(`${API}/devices/${id(deviceId)}`, body)
export const revokeDevice = (deviceId: string) => api.delete(`${API}/devices/${id(deviceId)}`)

export const getMyStorage = () => api.get<StorageUsage>(`${API}/me/storage`)

/** One page of a game's live snapshots, newest first. `before` is the `next_before` of the page before. */
export function listSnapshotPage(
  userGameId: string,
  before: string | null = null,
): Promise<SnapshotListPage> {
  const query = before ? `?${new URLSearchParams({ before })}` : ''
  return api.get<SnapshotListPage>(`${API}/user-games/${id(userGameId)}/snapshots${query}`)
}
export const getSnapshot = (snapshotId: string) =>
  api.get<SnapshotManifest>(`${API}/snapshots/${id(snapshotId)}`)
export const deleteSnapshot = (snapshotId: string) =>
  api.delete(`${API}/snapshots/${id(snapshotId)}`)
/** The link of the zip. A plain `<a download>` points here; the browser saves the stream (ADR 0065). */
export const archiveUrl = (snapshotId: string) => `${API}/snapshots/${id(snapshotId)}/archive`

/** One page of the trash, the latest deletion first. `before` is the `next_before` of the page before. */
export function getTrash(before: string | null = null): Promise<TrashList> {
  const query = before ? `?${new URLSearchParams({ before })}` : ''
  return api.get<TrashList>(`${API}/snapshots/trash${query}`)
}
export const undeleteSnapshot = (snapshotId: string) =>
  api.post<Snapshot>(`${API}/snapshots/${id(snapshotId)}:undelete`)
export const purgeSnapshot = (snapshotId: string) =>
  api.post(`${API}/snapshots/${id(snapshotId)}:purge`)

export const getRetention = (gameId: string) =>
  api.get<GameRetention>(`${API}/user-games/${id(gameId)}/retention`)
export const putRetention = (gameId: string, body: RetentionUpdateRequest) =>
  api.put<RetentionUpdateResponse>(`${API}/user-games/${id(gameId)}/retention`, body)

export const getAdminStorage = () => api.get<AdminStorage>(`${API}/admin/storage`)
export const setQuota = (userId: string, body: SetQuotaRequest) =>
  api.put<UserStorage>(`${API}/admin/users/${id(userId)}/quota`, body)

// Admin save access (ADR 0064). Every call but the game list needs a live unlock of the game.
export const getAdminUserGames = (userId: string) =>
  api.get<AdminUserGames>(`${API}/admin/users/${id(userId)}/user-games`)
export const unlockSaves = (userGameId: string, body: SaveUnlockRequest) =>
  api.post<SaveUnlock>(`${API}/admin/user-games/${id(userGameId)}/unlock`, body)
/** One page of every snapshot of a game, the trash included, newest first. */
export function listAdminSnapshotPage(
  userGameId: string,
  before: string | null = null,
): Promise<SnapshotListPage> {
  const query = before ? `?${new URLSearchParams({ before })}` : ''
  return api.get<SnapshotListPage>(`${API}/admin/user-games/${id(userGameId)}/snapshots${query}`)
}
export const getAdminSnapshot = (snapshotId: string) =>
  api.get<SnapshotManifest>(`${API}/admin/snapshots/${id(snapshotId)}`)
/** The link of the zip; the server writes an audit entry for each download. */
export const adminArchiveUrl = (snapshotId: string) =>
  `${API}/admin/snapshots/${id(snapshotId)}/archive`

// S2: privacy, presence, public profiles, rankings and account deletion (ADR 0072, ADR 0078).
export const getPrivacy = () => api.get<PrivacySettings>(`${API}/me/privacy`)
export const updatePrivacy = (body: PrivacyUpdate) =>
  api.patch<PrivacySettings>(`${API}/me/privacy`, body)
/** The public live sessions once; the stream (`presence/stream.ts`) keeps them current. */
export const getPresence = () => api.get<PresenceFeed>(`${API}/presence`)
/** The URL of the Server-Sent Events stream of the feed. */
export const PRESENCE_STREAM_URL = `${API}/presence/stream`
export const getPublicProfile = (userId: string) =>
  api.get<PublicProfile>(`${API}/users/${id(userId)}`)
export const getGameStats = (gameId: string) =>
  api.get<GameStats>(`${API}/games/${id(gameId)}/stats`)
/** A ranking: overall, or of one verified catalog game with `gameId`. */
export function getRanking(query: {
  window: RankingWindow
  by: RankingBy
  gameId?: string | null
}): Promise<Ranking> {
  const params = new URLSearchParams({ window: query.window, by: query.by })
  if (query.gameId) params.set('game_id', query.gameId)
  return api.get<Ranking>(`${API}/rankings?${params}`)
}
/** `POST /me/delete`: the account is disabled at once and purged later. A wrong password is a 401. */
export const deleteMyAccount = (currentPassword: string) =>
  api.post(`${API}/me/delete`, { current_password: currentPassword })
export const deleteUser = (userId: string) =>
  api.delete<AdminUser>(`${API}/admin/users/${id(userId)}`)
export const cancelUserDeletion = (userId: string) =>
  api.post<AdminUser>(`${API}/admin/users/${id(userId)}/cancel-deletion`)

// S3: profile pictures, SGDB images and the SGDB status (ADR 0083, ADR 0084, ADR 0087).
export const getMyPictures = () => api.get<ProfilePictures>(`${API}/me/pictures`)
/** Uploads a file as the raw body; the square (`x`, `y`, `size`) is in the image's own pixels; without one the server takes the centred square. */
export const uploadPicture = (
  file: Blob,
  contentType: string,
  crop: { x: number; y: number; size: number } | null,
) =>
  api.postRaw<ProfilePictures>(
    crop
      ? `${API}/me/pictures?${new URLSearchParams({
          x: String(crop.x),
          y: String(crop.y),
          size: String(crop.size),
        })}`
      : `${API}/me/pictures`,
    file,
    contentType,
  )
export const selectPicture = (pictureId: string) =>
  api.put<ProfilePictures>(`${API}/me/pictures/current`, { picture_id: pictureId })
export const removeCurrentPicture = () => api.delete<ProfilePictures>(`${API}/me/pictures/current`)
export const deletePicture = (pictureId: string) =>
  api.delete<ProfilePictures>(`${API}/me/pictures/${id(pictureId)}`)
/** The URL of a stored picture; `size` is 64, 128, 256 or 512. */
export const pictureUrl = (pictureId: string, size: number) =>
  `${API}/pictures/${id(pictureId)}/${size}`
/** The URL of the best SGDB image of a game, through the server's proxy. */
export const sgdbImageUrl = (sgdbId: number, kind: 'icon' | 'hero') =>
  `${API}/sgdb/games/${sgdbId}/image?kind=${kind}`
export const getAdminSgdb = () => api.get<SgdbStatus>(`${API}/admin/sgdb`)
// S3: the catalog merge and the audit log (ADR 0085, ADR 0086, ADR 0087).
/** One page of the catalog, by name. `after` is the `next_after` of the page before, passed back unchanged. */
export function listCatalogPage(
  query: { q?: string; unverified?: boolean; after?: string | null } = {},
): Promise<CatalogPage> {
  const params = new URLSearchParams()
  if (query.q) params.set('q', query.q)
  if (query.unverified) params.set('unverified', 'true')
  if (query.after) params.set('after', query.after)
  const text = params.toString()
  return api.get<CatalogPage>(`${API}/admin/games${text ? `?${text}` : ''}`)
}
export const getMergePreview = (fromGameId: string, intoGameId: string) =>
  api.get<CatalogMergePreview>(
    `${API}/admin/games/${id(fromGameId)}/merge-preview?${new URLSearchParams({ into: intoGameId })}`,
  )
export const mergeGames = (fromGameId: string, intoGameId: string) =>
  api.post<CatalogMergeResult>(`${API}/admin/games/${id(fromGameId)}/merge`, {
    into_game_id: intoGameId,
  })

/** The filters of the audit log, as the server takes them (`from` and `to` are RFC 3339 instants). */
export interface AuditFilters {
  user?: string
  from?: string
  to?: string
  action?: string
  target_type?: string
}
const auditParams = (filters: AuditFilters): URLSearchParams => {
  const params = new URLSearchParams()
  for (const [key, value] of Object.entries(filters)) if (value) params.set(key, value)
  return params
}
/** One page of the audit log, newest first. `before` is the `next_before` of the page before. */
export function listAuditPage(
  filters: AuditFilters,
  before: string | null = null,
): Promise<AuditPage> {
  const params = auditParams(filters)
  if (before) params.set('before', before)
  const text = params.toString()
  return api.get<AuditPage>(`${API}/admin/audit${text ? `?${text}` : ''}`)
}
/** The link of the CSV: a plain `<a href>`; the browser saves the attachment. */
export function auditExportUrl(filters: AuditFilters): string {
  const text = auditParams(filters).toString()
  return `${API}/admin/audit/export${text ? `?${text}` : ''}`
}
