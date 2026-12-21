//! The JSON request and response bodies of the API. Field names are snake_case. Timestamps are RFC 3339 strings.
//!
//! Every type here derives `specta::Type`; `crate::bindings` exports them to `apps/cloud-web/src/api/bindings.ts`.

use serde::{Deserialize, Serialize};
use specta::Type;
use time::OffsetDateTime;
use uuid::Uuid;

/// The caller's own account: the login response and `GET /api/v1/me` ([ADR 0038]).
///
/// [ADR 0038]: ../../../../docs/decisions/0038-web-sessions-csrf-and-permission-checks.md
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct User {
    pub id: Uuid,
    pub email: String,
    pub username: String,
    pub display_name: Option<String>,
    /// Role names, sorted.
    pub roles: Vec<String>,
    /// Permission names from every role, sorted, without duplicates.
    pub permissions: Vec<String>,
    pub must_change_password: bool,
    #[serde(with = "time::serde::rfc3339")]
    #[specta(type = String)]
    pub created_at: OffsetDateTime,
    /// The ID of the current profile picture, or `null` ([ADR 0083]): `GET /api/v1/pictures/{avatar}/{size}`.
    ///
    /// [ADR 0083]: ../../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md
    pub avatar: Option<Uuid>,
}

/// One web session of the caller: `GET /api/v1/me/sessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct SessionInfo {
    pub id: Uuid,
    /// The session of this request.
    pub current: bool,
    #[serde(with = "time::serde::rfc3339")]
    #[specta(type = String)]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    #[specta(type = Option<String>)]
    pub last_used_at: Option<OffsetDateTime>,
    pub last_ip: Option<String>,
    pub user_agent: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    #[specta(type = String)]
    pub expires_at: OffsetDateTime,
}

/// `POST /api/v1/setup`: the first admin, with the token from the server log.
#[derive(Debug, Clone, Deserialize, Type)]
pub struct SetupRequest {
    pub token: String,
    pub email: String,
    pub username: String,
    pub password: String,
}

/// `POST /api/v1/auth/login`.
#[derive(Debug, Clone, Deserialize, Type)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
}

/// `PATCH /api/v1/me`. `null`, a missing field or a blank string clears the display name.
#[derive(Debug, Clone, Deserialize, Type)]
pub struct UpdateMeRequest {
    #[serde(default)]
    pub display_name: Option<String>,
}

/// `POST /api/v1/me/password`.
#[derive(Debug, Clone, Deserialize, Type)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

/// `POST /api/v1/auth/register` ([ADR 0037]). `invite_token` is required in `invite` mode; in `open` mode a given
/// token is still used, and its role applies. An empty string counts as no token.
///
/// [ADR 0037]: ../../../../docs/decisions/0037-accounts-passwords-bootstrap-registration-invites.md
#[derive(Debug, Clone, Deserialize, Type)]
pub struct RegisterRequest {
    pub email: String,
    pub username: String,
    pub password: String,
    #[serde(default)]
    #[specta(optional)]
    pub invite_token: Option<String>,
}

/// A user as the admin pages show it: `GET /api/v1/admin/users` and the answers of the user changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct AdminUser {
    pub id: Uuid,
    pub email: String,
    pub username: String,
    pub display_name: Option<String>,
    /// Role names, sorted.
    pub roles: Vec<String>,
    pub is_active: bool,
    pub must_change_password: bool,
    #[serde(with = "time::serde::rfc3339")]
    #[specta(type = String)]
    pub created_at: OffsetDateTime,
    /// Set while a deletion is pending ([ADR 0077]): the user is disabled until an admin cancels it or the purge runs.
    ///
    /// [ADR 0077]: ../../../../docs/decisions/0077-disabling-and-deleting-users-as-built.md
    #[serde(with = "time::serde::rfc3339::option")]
    #[specta(type = Option<String>)]
    pub deletion_requested_at: Option<OffsetDateTime>,
    /// When the purge is due: `deletion_requested_at` plus `GTT_TRASH_RETENTION_DAYS`, as the setting is now. The purge
    /// runs hourly, so it happens within about an hour after this time.
    #[serde(with = "time::serde::rfc3339::option")]
    #[specta(type = Option<String>)]
    pub purge_after: Option<OffsetDateTime>,
    /// The ID of the current profile picture, or `null` ([ADR 0083]).
    ///
    /// [ADR 0083]: ../../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md
    pub avatar: Option<Uuid>,
}

/// `POST /api/v1/me/delete`: the caller's own account. The password is checked as a login attempt.
#[derive(Debug, Clone, Deserialize, Type)]
pub struct DeleteMeRequest {
    pub current_password: String,
}

/// `POST /api/v1/admin/users`. The user must change the password at the first login.
#[derive(Debug, Clone, Deserialize, Type)]
pub struct CreateUserRequest {
    pub email: String,
    pub username: String,
    pub password: String,
    /// A role name: `user` or `admin`.
    pub role: String,
}

/// `PATCH /api/v1/admin/users/{id}`. A missing field stays as it is. `display_name`: `null` or a blank string clears
/// it.
#[derive(Debug, Clone, Default, Deserialize, Type)]
pub struct UpdateUserRequest {
    #[serde(default)]
    #[specta(optional)]
    pub is_active: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    #[specta(optional, type = Option<String>)]
    pub display_name: Option<Option<String>>,
}

/// Tells a missing field (`None`, through `#[serde(default)]`) from a `null` one (`Some(None)`).
fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// `PUT /api/v1/admin/users/{id}/roles`: the user's whole set of roles, by name.
#[derive(Debug, Clone, Deserialize, Type)]
pub struct SetRolesRequest {
    pub roles: Vec<String>,
}

/// `POST /api/v1/admin/users/{id}/password-reset`. The user must change it at the next login.
#[derive(Debug, Clone, Deserialize, Type)]
pub struct PasswordResetRequest {
    pub temporary_password: String,
}

/// A role and its permissions: `GET /api/v1/admin/roles`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct RoleInfo {
    pub name: String,
    pub description: Option<String>,
    /// Permission names, sorted.
    pub permissions: Vec<String>,
}

/// Where an invite stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum InviteStatus {
    /// Unused and not expired: it still works.
    Active,
    Used,
    /// Unused, and past `expires_at`.
    Expired,
}

/// A user named in an invite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct UserRef {
    pub id: Uuid,
    pub username: String,
}

/// An invite, never with its token: `GET /api/v1/admin/invites`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct InviteInfo {
    pub id: Uuid,
    /// The role the new user gets.
    pub role: String,
    pub status: InviteStatus,
    pub created_by: UserRef,
    #[serde(with = "time::serde::rfc3339")]
    #[specta(type = String)]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    #[specta(type = String)]
    pub expires_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    #[specta(type = Option<String>)]
    pub used_at: Option<OffsetDateTime>,
    /// `null` while unused, or when the user who used it was deleted.
    pub used_by: Option<UserRef>,
}

/// `POST /api/v1/admin/invites`. `expires_in_hours`: 1 to 720, default 168 (7 days).
#[derive(Debug, Clone, Deserialize, Type)]
pub struct CreateInviteRequest {
    /// A role name: `user` or `admin`.
    pub role: String,
    #[serde(default)]
    #[specta(optional)]
    pub expires_in_hours: Option<u32>,
}

/// The answer to `POST /api/v1/admin/invites`. The only time the token is shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct CreatedInvite {
    pub id: Uuid,
    pub token: String,
    /// `/invite?token=<token>`: the web UI's invite page. Put the server's address in front.
    pub path: String,
    #[serde(with = "time::serde::rfc3339")]
    #[specta(type = String)]
    pub expires_at: OffsetDateTime,
}

/// `GET|PUT /api/v1/admin/settings/registration`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct RegistrationSettings {
    pub mode: protocol::RegistrationMode,
}

/// One user's storage, for the admin pages: a row of `GET /api/v1/admin/storage`, and the answer of
/// `PUT /api/v1/admin/users/{id}/quota` ([ADR 0064]). Sizes are bytes, below 2^53, so a TypeScript `number`.
///
/// [ADR 0064]: ../../../../docs/decisions/0064-admin-storage-quotas-and-save-access.md
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct UserStorage {
    pub user_id: Uuid,
    pub username: String,
    pub display_name: Option<String>,
    pub is_active: bool,
    /// `null` is unlimited.
    #[specta(type = Option<u32>)]
    pub quota_bytes: Option<u64>,
    /// The sizes of the user's stored blobs.
    #[specta(type = u32)]
    pub used_bytes: u64,
    /// The declared sizes of the user's open uploads that have not expired.
    #[specta(type = u32)]
    pub reserved_bytes: u64,
    /// The user's snapshots that are not in the trash.
    #[specta(type = u32)]
    pub snapshot_count: u64,
    /// The user's snapshots in the trash.
    #[specta(type = u32)]
    pub trashed_snapshot_count: u64,
}

/// `GET /api/v1/admin/storage`: every user, largest use first, the totals, and the data volume.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct AdminStorage {
    /// By `used_bytes`, largest first, then by username.
    pub users: Vec<UserStorage>,
    #[specta(type = u32)]
    pub total_used_bytes: u64,
    #[specta(type = u32)]
    pub total_reserved_bytes: u64,
    #[specta(type = u32)]
    pub volume_free_bytes: u64,
    #[specta(type = u32)]
    pub volume_total_bytes: u64,
}

/// `PUT /api/v1/admin/users/{id}/quota`: 0 to 2^53 - 1 bytes, or `null` for unlimited. The field is required.
#[derive(Debug, Clone, Deserialize, Type)]
pub struct SetQuotaRequest {
    #[serde(deserialize_with = "required_nullable")]
    #[specta(type = Option<u32>)]
    pub quota_bytes: Option<i64>,
}

/// `GET /api/v1/admin/users/{id}/user-games`: a user's games for the admin save access page ([ADR 0064]), without an
/// unlock. The username is here so that the page can show the confirmation string `<username>/<display name>`.
///
/// [ADR 0064]: ../../../../docs/decisions/0064-admin-storage-quotas-and-save-access.md
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct AdminUserGames {
    pub user_id: Uuid,
    /// As stored: the confirmation string uses it exactly.
    pub username: String,
    /// The user's games that are not deleted, by display name.
    pub user_games: Vec<AdminUserGame>,
}

/// One game of [`AdminUserGames`]. Sizes are bytes, below 2^53, so a TypeScript `number`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct AdminUserGame {
    pub id: Uuid,
    pub display_name: String,
    /// The game's snapshots that are not in the trash.
    #[specta(type = u32)]
    pub snapshot_count: u64,
    /// The game's snapshots in the trash.
    #[specta(type = u32)]
    pub trashed_snapshot_count: u64,
    /// The sizes of the distinct blobs that the game's snapshots (the trash included) reference: what the game's saves
    /// hold on the disk. A blob that another game of the user shares counts for both games.
    #[specta(type = u32)]
    pub total_bytes: u64,
    /// The desktop's time of the newest snapshot that is not in the trash.
    #[serde(with = "time::serde::rfc3339::option")]
    #[specta(type = Option<String>)]
    pub latest_snapshot_at: Option<OffsetDateTime>,
    /// When the calling admin's live unlock of this game ends; `null` without one.
    #[serde(with = "time::serde::rfc3339::option")]
    #[specta(type = Option<String>)]
    pub unlock_expires_at: Option<OffsetDateTime>,
}

/// `POST /api/v1/admin/user-games/{id}/unlock`: the string `<username>/<game display name>`, exactly.
#[derive(Debug, Clone, Deserialize, Type)]
pub struct SaveUnlockRequest {
    pub confirmation: String,
}

/// The answer of `POST /api/v1/admin/user-games/{id}/unlock`: `201`, the unlock lasts until `expires_at`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct SaveUnlock {
    #[serde(with = "time::serde::rfc3339")]
    #[specta(type = String)]
    pub expires_at: OffsetDateTime,
}

/// `GET /api/v1/admin/sgdb` (`server.settings`): the SGDB proxy's status ([ADR 0084]). Local to the server: no
/// desktop reads it.
///
/// [ADR 0084]: ../../../../docs/decisions/0084-sgdb-asset-and-image-routes-the-image-cache-and-the-admin-status.md
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct SgdbStatus {
    /// Whether the server has `GTT_SGDB_API_KEY`: the proxy is on.
    pub key_set: bool,
    /// The rows of the answer cache, by kind.
    pub cache: SgdbCacheRows,
    pub images: SgdbImageCacheStatus,
    /// This replica's counters since its start. With several replicas each one has its own ([ADR 0053]).
    ///
    /// [ADR 0053]: ../../../../docs/decisions/0053-several-replicas-with-limits-per-replica.md
    pub replica: SgdbReplicaCounters,
    /// Catalog games that are not merged, with `verified_at` set.
    #[specta(type = u32)]
    pub verified_games: u64,
    /// Catalog games that are not merged and wait for the verifier.
    #[specta(type = u32)]
    pub unverified_games: u64,
}

/// The rows of `sgdb_cache`, also those past their TTL that the daily cleanup has not deleted yet. A "SGDB does not
/// know this ID" row counts as `not_found` only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub struct SgdbCacheRows {
    #[specta(type = u32)]
    pub search: u64,
    #[specta(type = u32)]
    pub game: u64,
    #[specta(type = u32)]
    pub assets: u64,
    #[specta(type = u32)]
    pub not_found: u64,
}

/// The image cache on the data volume.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct SgdbImageCacheStatus {
    #[specta(type = u32)]
    pub files: u64,
    #[specta(type = u32)]
    pub bytes: u64,
    /// `GTT_SGDB_CACHE_MAX_BYTES`.
    #[specta(type = u32)]
    pub cap_bytes: u64,
    /// The least recently used image's last use; `null` when the cache is empty.
    #[serde(with = "time::serde::rfc3339::option")]
    #[specta(type = Option<String>)]
    pub oldest_used_at: Option<OffsetDateTime>,
}

/// One replica's upstream counters since its start. All zero and `null` without a key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct SgdbReplicaCounters {
    /// Requests sent to SGDB.
    #[specta(type = u32)]
    pub upstream_requests: u64,
    /// Requests that failed (no answer, an error, SGDB's own rate limit, a body that is not allowed).
    #[specta(type = u32)]
    pub upstream_failures: u64,
    /// Requests refused with `503 sgdb.busy` because the global upstream limit was full.
    #[specta(type = u32)]
    pub busy_refusals: u64,
    #[serde(with = "time::serde::rfc3339::option")]
    #[specta(type = Option<String>)]
    pub last_failure_at: Option<OffsetDateTime>,
}

/// Makes a missing field an error, where a plain `Option` would read it as `null` (unlimited).
fn required_nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}
