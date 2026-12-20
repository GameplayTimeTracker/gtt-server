//! Storage use and quotas ([ADR 0064], [ADR 0061]).
//!
//! - `GET /api/v1/me/storage` ([`me`], cookie or any device): the caller's own use and quota.
//! - `GET /api/v1/admin/storage` ([`admin_overview`], `storage.view`): every user, the totals and the data volume.
//! - `PUT /api/v1/admin/users/{id}/quota` ([`set_quota`], `users.manage`): audit `user.quota`; the same value again
//!   writes no row. A lowered quota deletes nothing, it refuses new uploads until the user is under it.
//!
//! "Used" is the sum of the user's blob sizes plus [`SNAPSHOT_ENTRY_QUOTA_BYTES`] for each entry of the user's live
//! and trashed snapshots ([ADR 0066] § M1, from `save_snapshots.file_count`); "reserved" the declared sizes of the open
//! uploads that have not expired: the numbers the quota checks of the upload create, the upload completion and the
//! snapshot commit use. [`usage`] runs those checks' own queries ([`used_bytes`],
//! [`crate::api::uploads::OPEN_UPLOADS`]); the admin overview counts the same rows for all users at once.
//!
//! [ADR 0061]: ../../../../docs/decisions/0061-uploads-the-blob-store-and-quotas.md
//! [ADR 0064]: ../../../../docs/decisions/0064-admin-storage-quotas-and-save-access.md
//! [ADR 0066]: ../../../../docs/decisions/0066-s1-security-review-decisions.md

use axum::{
    Json,
    extract::{Path, State},
};
use protocol::StorageUsage;
use serde_json::json;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::{
    AppState,
    api::{
        ApiJson,
        types::{AdminStorage, SetQuotaRequest, UserStorage},
        uploads::OPEN_UPLOADS,
    },
    audit,
    auth::{AuthAny, RequirePermission, StorageView, UsersManage},
    error::{ApiError, FieldError},
    request_context::RequestContext,
};

/// The largest quota: 2^53 - 1, what a JSON number holds exactly ([ADR 0059]).
///
/// [ADR 0059]: ../../../../docs/decisions/0059-save-sync-wire-types-their-release-and-the-save-storage-flag.md
const MAX_QUOTA: i64 = (1 << 53) - 1;

/// What one entry of a live or trashed snapshot counts against the quota ([ADR 0066] § M1): about the real cost of an
/// entry row with a short path and its index entries.
///
/// [ADR 0066]: ../../../../docs/decisions/0066-s1-security-review-decisions.md
pub const SNAPSHOT_ENTRY_QUOTA_BYTES: i64 = 256;

/// The user's used bytes: the blob sizes plus [`SNAPSHOT_ENTRY_QUOTA_BYTES`] per entry of the user's snapshots (live
/// and in the trash). Every quota check and both storage views use this number.
pub(crate) async fn used_bytes(conn: &mut PgConnection, user_id: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT (coalesce((SELECT sum(size) FROM blobs WHERE user_id = $1), 0)
                 + $2 * coalesce((SELECT sum(file_count) FROM save_snapshots WHERE user_id = $1), 0))::bigint",
    )
    .bind(user_id)
    .bind(SNAPSHOT_ENTRY_QUOTA_BYTES)
    .fetch_one(conn)
    .await
}

/// A `bigint` from the database as bytes. The columns have CHECKs against negative values.
fn bytes(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// The user's use and quota.
async fn usage(
    conn: &mut PgConnection,
    user_id: Uuid,
) -> Result<Option<StorageUsage>, sqlx::Error> {
    let Some(quota) =
        sqlx::query_scalar::<_, Option<i64>>("SELECT storage_quota_bytes FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&mut *conn)
            .await?
    else {
        return Ok(None);
    };
    let used = used_bytes(conn, user_id).await?;
    let (_, reserved): (i64, i64) = sqlx::query_as(OPEN_UPLOADS)
        .bind(user_id)
        .fetch_one(&mut *conn)
        .await?;
    Ok(Some(StorageUsage {
        used_bytes: bytes(used),
        reserved_bytes: bytes(reserved),
        quota_bytes: quota.map(bytes),
    }))
}

/// `GET /api/v1/me/storage`: the caller's use and quota. A device needs no permission flag.
pub async fn me(
    State(state): State<AppState>,
    caller: AuthAny,
) -> Result<Json<StorageUsage>, ApiError> {
    let mut conn = state.db().acquire().await?;
    let usage = usage(&mut conn, caller.user().id)
        .await?
        .ok_or(ApiError::Unauthenticated)?;
    Ok(Json(usage))
}

/// The storage rows of every user, or of one: the same predicates as [`usage`], in one query. Largest use first, then
/// by username. Users without blobs, uploads or snapshots count 0.
async fn rows(
    conn: &mut PgConnection,
    only: Option<Uuid>,
) -> Result<Vec<UserStorage>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT u.id, u.username, u.display_name, u.is_active, u.storage_quota_bytes,
                (coalesce(b.used, 0) + $2 * coalesce(s.entries, 0))::bigint AS used,
                coalesce(r.reserved, 0)::bigint AS reserved,
                coalesce(s.live, 0)::bigint AS live,
                coalesce(s.trashed, 0)::bigint AS trashed
         FROM users u
         LEFT JOIN (SELECT user_id, sum(size) AS used FROM blobs GROUP BY user_id) b ON b.user_id = u.id
         LEFT JOIN (SELECT user_id, sum(expected_size) AS reserved FROM upload_sessions
                    WHERE status = 'open' AND expires_at > now() GROUP BY user_id) r ON r.user_id = u.id
         LEFT JOIN (SELECT user_id, count(*) FILTER (WHERE deleted_at IS NULL) AS live,
                           count(*) FILTER (WHERE deleted_at IS NOT NULL) AS trashed,
                           sum(file_count) AS entries
                    FROM save_snapshots GROUP BY user_id) s ON s.user_id = u.id
         WHERE u.deleted_at IS NULL AND ($1::uuid IS NULL OR u.id = $1)
         ORDER BY used DESC, u.username",
    )
    .bind(only)
    .bind(SNAPSHOT_ENTRY_QUOTA_BYTES)
    .fetch_all(&mut *conn)
    .await?;
    rows.iter()
        .map(|row| {
            Ok(UserStorage {
                user_id: row.try_get("id")?,
                username: row.try_get("username")?,
                display_name: row.try_get("display_name")?,
                is_active: row.try_get("is_active")?,
                quota_bytes: row
                    .try_get::<Option<i64>, _>("storage_quota_bytes")?
                    .map(bytes),
                used_bytes: bytes(row.try_get("used")?),
                reserved_bytes: bytes(row.try_get("reserved")?),
                snapshot_count: bytes(row.try_get("live")?),
                trashed_snapshot_count: bytes(row.try_get("trashed")?),
            })
        })
        .collect()
}

/// `GET /api/v1/admin/storage`: every user, the totals, and the free and total bytes of the data volume.
pub async fn admin_overview(
    State(state): State<AppState>,
    _admin: RequirePermission<StorageView>,
) -> Result<Json<AdminStorage>, ApiError> {
    let users = rows(&mut *state.db().acquire().await?, None).await?;
    let space = state.blobs().space().await.map_err(ApiError::internal)?;
    Ok(Json(AdminStorage {
        total_used_bytes: users.iter().map(|user| user.used_bytes).sum(),
        total_reserved_bytes: users.iter().map(|user| user.reserved_bytes).sum(),
        users,
        volume_free_bytes: space.free_bytes,
        volume_total_bytes: space.total_bytes,
    }))
}

/// `PUT /api/v1/admin/users/{id}/quota {quota_bytes}` → the user's storage row. `422` for a value outside
/// 0 to 2^53 - 1 (`quota_bytes: validation.out_of_range`), `404` for an unknown user. Audit `user.quota` with the old
/// and the new value; the same value writes no row. The user's row stays locked, so an upload create or completion
/// checks either the old or the new quota, never a mix.
pub async fn set_quota(
    State(state): State<AppState>,
    context: RequestContext,
    admin: RequirePermission<UsersManage>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<SetQuotaRequest>,
) -> Result<Json<UserStorage>, ApiError> {
    let id = Uuid::try_parse(&id).map_err(|_| ApiError::NotFound)?;
    if body
        .quota_bytes
        .is_some_and(|quota| !(0..=MAX_QUOTA).contains(&quota))
    {
        return Err(ApiError::field("quota_bytes", FieldError::OutOfRange));
    }

    let mut tx = state.db().begin().await?;
    let old: Option<i64> = sqlx::query_scalar(
        "SELECT storage_quota_bytes FROM users WHERE id = $1 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ApiError::NotFound)?;
    if old != body.quota_bytes {
        sqlx::query("UPDATE users SET storage_quota_bytes = $2, updated_at = now() WHERE id = $1")
            .bind(id)
            .bind(body.quota_bytes)
            .execute(&mut *tx)
            .await?;
        audit::record(
            &mut tx,
            audit::Entry {
                actor_user_id: Some(admin.user.id),
                action: "user.quota",
                target: Some(("user", id)),
                details: Some(json!({ "old": old, "new": body.quota_bytes })),
                ip: context.client_ip,
            },
        )
        .await?;
    }
    let row = rows(&mut tx, Some(id))
        .await?
        .pop()
        .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    Ok(Json(row))
}
