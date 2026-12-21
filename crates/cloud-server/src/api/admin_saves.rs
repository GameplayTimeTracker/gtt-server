//! Admin access to other users' saves ([ADR 0064] § Save access, § Audit). Every route needs `files.read_any` and
//! takes only the session cookie; the extractor checks the permission on each request, so an admin who loses it
//! loses the access at once, a live unlock or not.
//!
//! - `GET /api/v1/admin/users/{id}/user-games` ([`user_games`]): the user's games that are not deleted, with their
//!   snapshot counts, sizes and the calling admin's live unlock, without an unlock. An unknown user is `404`.
//! - `POST /api/v1/admin/user-games/{id}/unlock` ([`unlock`]) with `{ confirmation }`: the string must equal
//!   `<username>/<display name>` byte for byte (no trimming, no case folding, the username as stored). A wrong one is
//!   `422 admin.confirmation_mismatch` and writes nothing. The right one inserts an `admin_save_unlocks` row for this
//!   admin and this user game that lasts [`UNLOCK_LIFETIME`], and the audit row `save.unlock`, in one transaction:
//!   `201 { expires_at }`. At most 10 attempts a minute per admin on this replica, right or wrong
//!   ([`crate::auth::limits::Limits::check_unlock`]), counted before anything else: `429 rate_limited`.
//! - With a live unlock (a row of this admin and this user game whose `expires_at` is in the future):
//!   - `GET /api/v1/admin/user-games/{id}/snapshots?before=&limit=` ([`snapshots`]): every snapshot of the game, the
//!     trash included, newest first, with the paging of the user's own list.
//!   - `GET /api/v1/admin/snapshots/{id}` ([`manifest`]): the manifest, also of a snapshot in the trash.
//!   - `GET /api/v1/admin/snapshots/{id}/archive` ([`archive`]): the zip, also of a snapshot in the trash, with the
//!     headers of the user's archive. It takes the admin's own archive slots ([ADR 0063]). The audit row
//!     `save.download` is committed before the response starts, so a download that the client breaks off is still
//!     in the log.
//!
//!   Without a live unlock: `403 admin.unlock_required`.
//!
//! The routes are read-only: an admin cannot delete, undelete or purge another user's snapshots.
//!
//! Choices that the ADRs leave open:
//!
//! - **404 before 403.** An unknown or deleted user game, or an unknown snapshot or one of a deleted user game, is
//!   `404` whether the admin has an unlock or not; only an existing one gets `403 admin.unlock_required`. A holder of
//!   `files.read_any` can list every user's games anyway, so the `403` reveals only that a snapshot ID exists. "A
//!   snapshot of another game is 404" in ADR 0064 is about the routes that name the user game: the snapshot routes
//!   here name only the snapshot, and its own user game decides, so a snapshot of a game that the admin did not
//!   unlock is `403`, never readable.
//! - A disabled user's saves can be opened like any other: the admin may need them most then.
//! - `total_bytes` in the game list counts each distinct blob that the game's snapshots reference once, the trash
//!   included: what the game's saves hold on the disk. The sum of the snapshots' `total_size` would count a file
//!   that did not change once per snapshot.
//!
//! [ADR 0063]: ../../../../docs/decisions/0063-downloads-the-streamed-zip-range-and-headers.md
//! [ADR 0064]: ../../../../docs/decisions/0064-admin-storage-quotas-and-save-access.md

use axum::{
    Json,
    extract::{Path, Query, State, rejection::QueryRejection},
    http::StatusCode,
    response::Response,
};
use protocol::{SnapshotListPage, SnapshotListQuery, SnapshotManifest};
use serde_json::json;
use sqlx::{PgConnection, Row};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use crate::{
    AppState,
    api::{
        ApiJson,
        downloads::{archive_files, archive_response},
        snapshots::{self, Paging, manifest_files, select_snapshots, snapshot_from_row},
        types::{AdminUserGame, AdminUserGames, SaveUnlock, SaveUnlockRequest},
    },
    audit,
    auth::{FilesReadAny, RequirePermission},
    downloads::ARCHIVE_RETRY_AFTER_SECS,
    error::ApiError,
    request_context::RequestContext,
};

/// How long an unlock lasts ([ADR 0064]).
///
/// [ADR 0064]: ../../../../docs/decisions/0064-admin-storage-quotas-and-save-access.md
pub const UNLOCK_LIFETIME: Duration = Duration::minutes(15);

type Reader = RequirePermission<FilesReadAny>;

/// A path ID; a malformed one is `404`.
fn parse_id(id: &str) -> Result<Uuid, ApiError> {
    Uuid::try_parse(id).map_err(|_| ApiError::NotFound)
}

/// A database count or byte sum (never below 0) as `u64`.
fn count(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// `403 admin.unlock_required` unless the admin has a live unlock of the user game: a row whose `expires_at` is
/// later than the database's `now()`.
pub(crate) async fn require_unlock(
    conn: &mut PgConnection,
    admin_id: Uuid,
    user_game_id: Uuid,
) -> Result<(), ApiError> {
    let live: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM admin_save_unlocks
                        WHERE admin_user_id = $1 AND user_game_id = $2 AND expires_at > now())",
    )
    .bind(admin_id)
    .bind(user_game_id)
    .fetch_one(conn)
    .await?;
    if live {
        Ok(())
    } else {
        Err(ApiError::AdminUnlockRequired)
    }
}

/// `GET /api/v1/admin/users/{id}/user-games` (`files.read_any`, no unlock). See the module docs.
pub async fn user_games(
    State(state): State<AppState>,
    admin: Reader,
    Path(id): Path<String>,
) -> Result<Json<AdminUserGames>, ApiError> {
    let user_id = parse_id(&id)?;
    let mut conn = state.db().acquire().await?;
    // A tombstone is `404` (ADR 0077); it has no username.
    let username: String =
        sqlx::query_scalar("SELECT username FROM users WHERE id = $1 AND deleted_at IS NULL")
            .bind(user_id)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(ApiError::NotFound)?;
    let rows = sqlx::query(
        "SELECT ug.id, ug.display_name,
                coalesce(s.live, 0)::bigint AS live,
                coalesce(s.trashed, 0)::bigint AS trashed,
                s.latest,
                coalesce((SELECT sum(b.size) FROM blobs b
                          WHERE b.id IN (SELECT e.blob_id FROM save_snapshot_entries e
                                         JOIN save_snapshots es ON es.id = e.snapshot_id
                                         WHERE es.user_game_id = ug.id)), 0)::bigint AS total_bytes,
                (SELECT max(u.expires_at) FROM admin_save_unlocks u
                 WHERE u.admin_user_id = $2 AND u.user_game_id = ug.id AND u.expires_at > now()) AS unlock_expires_at
         FROM user_games ug
         LEFT JOIN (SELECT user_game_id,
                           count(*) FILTER (WHERE deleted_at IS NULL) AS live,
                           count(*) FILTER (WHERE deleted_at IS NOT NULL) AS trashed,
                           max(client_created_at) FILTER (WHERE deleted_at IS NULL) AS latest
                    FROM save_snapshots WHERE user_id = $1 GROUP BY user_game_id) s ON s.user_game_id = ug.id
         WHERE ug.user_id = $1 AND ug.deleted_at IS NULL
         ORDER BY lower(ug.display_name), ug.display_name, ug.id",
    )
    .bind(user_id)
    .bind(admin.user.id)
    .fetch_all(&mut *conn)
    .await?;
    let user_games = rows
        .iter()
        .map(|row| {
            Ok(AdminUserGame {
                id: row.try_get("id")?,
                display_name: row.try_get("display_name")?,
                snapshot_count: count(row.try_get("live")?),
                trashed_snapshot_count: count(row.try_get("trashed")?),
                total_bytes: count(row.try_get("total_bytes")?),
                latest_snapshot_at: row.try_get("latest")?,
                unlock_expires_at: row.try_get("unlock_expires_at")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    Ok(Json(AdminUserGames {
        user_id,
        username,
        user_games,
    }))
}

/// `POST /api/v1/admin/user-games/{id}/unlock {confirmation}` (`files.read_any`) → `201 { expires_at }`. See the
/// module docs. The user game is read `FOR KEY SHARE`: a catalog merge that folds it holds its row, so the unlock
/// either commits first (and the merge deletes it: a fold ends the unlocks of the folded and of the surviving user
/// game) or waits and then finds no user game (`404`), or the surviving one with the folded snapshots in it.
pub async fn unlock(
    State(state): State<AppState>,
    context: RequestContext,
    admin: Reader,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<SaveUnlockRequest>,
) -> Result<(StatusCode, Json<SaveUnlock>), ApiError> {
    state.limits().check_unlock(admin.user.id)?;
    let user_game_id = parse_id(&id)?;

    let mut tx = state.db().begin().await?;
    let (user_id, username, display_name): (Uuid, String, String) = sqlx::query_as(
        "SELECT u.id, u.username, ug.display_name
         FROM user_games ug JOIN users u ON u.id = ug.user_id
         WHERE ug.id = $1 AND ug.deleted_at IS NULL AND u.deleted_at IS NULL
         FOR KEY SHARE OF ug",
    )
    .bind(user_game_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ApiError::NotFound)?;
    if body.confirmation != format!("{username}/{display_name}") {
        return Err(ApiError::AdminConfirmationMismatch);
    }

    let expires_at: OffsetDateTime = sqlx::query_scalar(
        "INSERT INTO admin_save_unlocks (id, admin_user_id, user_game_id, expires_at, created_at)
         VALUES ($1, $2, $3, now() + $4, now())
         RETURNING expires_at",
    )
    .bind(Uuid::now_v7())
    .bind(admin.user.id)
    .bind(user_game_id)
    .bind(UNLOCK_LIFETIME)
    .fetch_one(&mut *tx)
    .await?;
    audit::record(
        &mut tx,
        audit::Entry {
            actor_user_id: Some(admin.user.id),
            action: "save.unlock",
            target: Some(("user_game", user_game_id)),
            details: Some(json!({
                "user_id": user_id,
                "expires_at": expires_at.format(&Rfc3339).map_err(ApiError::internal)?,
            })),
            ip: context.client_ip,
        },
    )
    .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(SaveUnlock { expires_at })))
}

/// `GET /api/v1/admin/user-games/{id}/snapshots?before=&limit=` (`files.read_any`, unlock). See the module docs.
pub async fn snapshots(
    State(state): State<AppState>,
    admin: Reader,
    Path(id): Path<String>,
    query: Result<Query<SnapshotListQuery>, QueryRejection>,
) -> Result<Json<SnapshotListPage>, ApiError> {
    let user_game_id = parse_id(&id)?;
    let paging = Paging::from_query(query)?;
    let mut conn = state.db().acquire().await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM user_games WHERE id = $1 AND deleted_at IS NULL)",
    )
    .bind(user_game_id)
    .fetch_one(&mut *conn)
    .await?;
    if !exists {
        return Err(ApiError::NotFound);
    }
    require_unlock(&mut conn, admin.user.id, user_game_id).await?;
    Ok(Json(
        snapshots::page(&mut conn, user_game_id, paging, true).await?,
    ))
}

/// `GET /api/v1/admin/snapshots/{id}` (`files.read_any`, unlock of the snapshot's user game): the manifest, also of a
/// snapshot in the trash. See the module docs.
pub async fn manifest(
    State(state): State<AppState>,
    admin: Reader,
    Path(id): Path<String>,
) -> Result<Json<SnapshotManifest>, ApiError> {
    let snapshot_id = parse_id(&id)?;
    let mut tx = state.db().begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let row = sqlx::query(concat!(
        select_snapshots!(),
        " JOIN user_games ug ON ug.id = s.user_game_id AND ug.deleted_at IS NULL
         WHERE s.id = $1"
    ))
    .bind(snapshot_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ApiError::NotFound)?;
    let snapshot = snapshot_from_row(&row)?;
    require_unlock(&mut tx, admin.user.id, snapshot.user_game_id).await?;
    let files = manifest_files(&mut tx, snapshot_id).await?;
    tx.commit().await?;
    Ok(Json(SnapshotManifest { snapshot, files }))
}

/// `GET /api/v1/admin/snapshots/{id}/archive` (`files.read_any`, unlock of the snapshot's user game): the zip, also of
/// a snapshot in the trash, after the audit row `save.download` is committed. See the module docs.
pub async fn archive(
    State(state): State<AppState>,
    context: RequestContext,
    admin: Reader,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let snapshot_id = parse_id(&id)?;
    // The admin's own slots ([ADR 0063]); taken before the database is read, so a refused request costs nothing.
    let slot = state
        .download_slots()
        .try_acquire(admin.user.id)
        .ok_or(ApiError::RateLimited {
            retry_after_secs: ARCHIVE_RETRY_AFTER_SECS,
        })?;

    // One `REPEATABLE READ` transaction: the snapshot, the unlock, the files and the audit row. An insert cannot fail
    // with a serialization error here, and the audit row is committed before the body starts.
    let mut tx = state.db().begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await?;
    let (user_game_id, user_id, game, created_at): (Uuid, Uuid, String, OffsetDateTime) =
        sqlx::query_as(
            "SELECT s.user_game_id, s.user_id, ug.display_name, s.client_created_at
             FROM save_snapshots s JOIN user_games ug ON ug.id = s.user_game_id AND ug.deleted_at IS NULL
             WHERE s.id = $1",
        )
        .bind(snapshot_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(ApiError::NotFound)?;
    require_unlock(&mut tx, admin.user.id, user_game_id).await?;
    let files = archive_files(&mut tx, snapshot_id).await?;
    audit::record(
        &mut tx,
        audit::Entry {
            actor_user_id: Some(admin.user.id),
            action: "save.download",
            target: Some(("user_game", user_game_id)),
            details: Some(json!({ "user_id": user_id, "snapshot_id": snapshot_id })),
            ip: context.client_ip,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(archive_response(
        &state,
        &game,
        created_at,
        files,
        slot,
        snapshot_id,
    ))
}
