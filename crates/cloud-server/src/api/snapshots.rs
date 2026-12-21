//! Snapshots ([ADR 0062], [ADR 0060]): the commit, the reads that a desktop uses, and the trash.
//!
//! - `POST /api/v1/user-games/{id}/snapshots` ([`commit`]): a device with `can_upload`. It first takes a commit slot
//!   ([`crate::slots::Slots::commits`], [ADR 0066]; none within 5 s is `503 snapshots.busy`), and only then reads and
//!   parses the body (up to 16 MiB), so a replica never holds more parsed manifests than it has slots. The checks, in
//!   this order: the user game is the caller's and not deleted (else `404`); [`check_manifest`], on the blocking pool
//!   (`422 snapshots.invalid_manifest`); the idempotency key; then, in one transaction: the user's row is locked and
//!   the quota checked ([`check_commit_quota`], `403 storage.quota_exceeded`), then the blobs: the user's blobs that the
//!   manifest names are locked (`FOR UPDATE`, in ID order), a hash without a locked row is missing
//!   (`422 snapshots.missing_blobs`, every missing hash once, in the order of the manifest), a size other than the
//!   blob's is `snapshots.invalid_manifest` with `size_mismatch` and the index of the first such file. The locked
//!   blobs get `unreferenced_since = NULL`, then the snapshot and its entries are inserted (the entries with one
//!   `INSERT … SELECT FROM UNNEST`). `201` and the [`Snapshot`]. After the commit, retention runs for the game in its
//!   own transaction ([`crate::retention::run_for_game`]); its failure is logged and does not fail the commit.
//!
//!   **Lock order of the commit:** the user's row, then the blob rows. The upload create and completion take the
//!   user's row before they touch a blob row too (completion: upload row, user row, blob row; the commit has no upload
//!   row), and blob GC skips locked blobs (`SKIP LOCKED`) and never locks a user, so the order never inverts.
//! - `GET /api/v1/user-games/{id}/snapshots?before=&limit=` ([`list`]): the session, or a device with
//!   `can_download`. The live snapshots of the game, newest first by `(created_at, id)` (the client's time), keyset
//!   paging with the opaque cursor of the session list ([`super::sessions`]).
//! - `GET /api/v1/snapshots/trash?before=&limit=` ([`trash`]): one page of the trash, the latest deletion first.
//! - `GET /api/v1/snapshots/{id}` ([`manifest`]): the session, or a device with `can_download`. The snapshot and its
//!   files, ordered by path (byte order, `COLLATE "C"`). A snapshot in the trash is `404` here: only the trash list
//!   shows it.
//! - `DELETE /api/v1/snapshots/{id}` ([`delete`]), `POST /api/v1/snapshots/{id}:undelete` and `…:purge` ([`action`]),
//!   `GET /api/v1/snapshots/trash` ([`trash`]): the cookie only. Each action locks the snapshot row first, so a
//!   delete, an undelete, a purge and the purge job on one snapshot take turns.
//!
//! Choices that the ADRs leave open:
//!
//! - **The idempotency key is per device, not per user game.** A retry whose `(device_id, client_snapshot_id)` is
//!   stored answers `200` with the stored snapshot as it is: also when it is in the trash, and also when it belongs to
//!   another user game than the one in the path (a desktop never reuses a key, so this is a client bug, and the
//!   stored row is the truth). The retry still needs a live user game of the caller in the path and a manifest that
//!   passes [`check_manifest`]; it does not check the blobs again.
//! - A concurrent retry (two commits of the same key at once): the second insert waits for the first transaction and
//!   then does nothing (`ON CONFLICT DO NOTHING`); that request answers `200` with the stored snapshot.
//! - A hash that is not 64 lower-case hex digits is `422 validation.failed` with `{ files: validation.sha256_invalid }`,
//!   as `blobs:check` reports a bad hash under its list field.
//! - The manifest is read in one `REPEATABLE READ` transaction, so a purge between the two queries cannot answer a
//!   snapshot without its files (which would read as an empty save folder).
//!
//! [ADR 0060]: ../../../../docs/decisions/0060-save-storage-routes-limits-timeouts-and-error-codes.md
//! [ADR 0062]: ../../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md
//! [ADR 0066]: ../../../../docs/decisions/0066-s1-security-review-decisions.md

use std::collections::{HashMap, HashSet};

use axum::{
    Json,
    extract::{FromRequest, Path, Query, Request, State, rejection::QueryRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use protocol::{
    InvalidManifestDetails, ManifestProblem, MissingBlobsDetails, QuotaExceededDetails,
    SNAPSHOT_LIST_DEFAULT_LIMIT, SNAPSHOT_LIST_MAX_LIMIT, Sha256, Snapshot, SnapshotFile,
    SnapshotListPage, SnapshotListQuery, SnapshotManifest, SnapshotManifestFile, SnapshotTrigger,
    TrashList, TrashListQuery, TrashedSnapshot, WireTime, check_manifest,
};
use serde::Deserialize;
use sqlx::{PgConnection, Row, postgres::PgRow};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    AppState,
    api::{
        ApiJson,
        sessions::{decode_cursor, encode_cursor},
        storage::{SNAPSHOT_ENTRY_QUOTA_BYTES, used_bytes},
        uploads::OPEN_UPLOADS,
    },
    auth::{AuthAnyDownload, AuthUser, CanUpload, RequireDevice},
    error::{ApiError, FieldError},
};

/// `SELECT` the columns of a [`Snapshot`] `FROM save_snapshots s` with the device's name; for
/// [`snapshot_from_row`]. A macro, so `concat!` can build static SQL with it.
macro_rules! select_snapshots {
    () => {
        "SELECT s.id, s.user_game_id, s.device_id, d.name AS device_name, s.trigger, s.file_count, s.total_size,
                s.client_created_at, s.created_at, s.deleted_at, s.kept
         FROM save_snapshots s LEFT JOIN devices d ON d.id = s.device_id"
    };
}
pub(crate) use select_snapshots;

fn wire_time(value: OffsetDateTime) -> Result<WireTime, ApiError> {
    WireTime::try_from(value).map_err(ApiError::internal)
}

/// A database byte count (never below 0, by the columns' `CHECK`s) as `u64`.
fn bytes(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// A [`Snapshot`] from a row of [`select_snapshots`].
pub(crate) fn snapshot_from_row(row: &PgRow) -> Result<Snapshot, ApiError> {
    let trigger: String = row.try_get("trigger")?;
    let file_count: i32 = row.try_get("file_count")?;
    Ok(Snapshot {
        id: row.try_get("id")?,
        user_game_id: row.try_get("user_game_id")?,
        device_id: row.try_get("device_id")?,
        device_name: row.try_get("device_name")?,
        trigger: SnapshotTrigger::parse(&trigger).ok_or_else(|| {
            ApiError::internal(anyhow::anyhow!("unknown snapshot trigger {trigger:?}"))
        })?,
        file_count: u32::try_from(file_count).unwrap_or(0),
        total_size: bytes(row.try_get("total_size")?),
        created_at: wire_time(row.try_get("client_created_at")?)?,
        uploaded_at: wire_time(row.try_get("created_at")?)?,
        deleted_at: row
            .try_get::<Option<OffsetDateTime>, _>("deleted_at")?
            .map(wire_time)
            .transpose()?,
        kept: row.try_get("kept")?,
    })
}

/// A path ID; a malformed one is `404`.
fn parse_id(id: &str) -> Result<Uuid, ApiError> {
    Uuid::try_parse(id).map_err(|_| ApiError::NotFound)
}

/// `404` unless the user game is the user's and not deleted.
async fn require_live_user_game(
    conn: &mut PgConnection,
    user_game_id: Uuid,
    user_id: Uuid,
) -> Result<(), ApiError> {
    let owned: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM user_games WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL)",
    )
    .bind(user_game_id)
    .bind(user_id)
    .fetch_one(conn)
    .await?;
    if owned {
        Ok(())
    } else {
        Err(ApiError::NotFound)
    }
}

/// The snapshot that this device stored with this idempotency key, as it is (in the trash or not).
async fn stored_by_key(
    conn: &mut PgConnection,
    device_id: Uuid,
    client_snapshot_id: Uuid,
) -> Result<Option<Snapshot>, ApiError> {
    sqlx::query(concat!(
        select_snapshots!(),
        " WHERE s.device_id = $1 AND s.client_snapshot_id = $2"
    ))
    .bind(device_id)
    .bind(client_snapshot_id)
    .fetch_optional(conn)
    .await?
    .as_ref()
    .map(snapshot_from_row)
    .transpose()
}

// ---------------------------------------------------------------------------------------------------------------------
// Commit
// ---------------------------------------------------------------------------------------------------------------------

/// The body of the commit: [`protocol::SnapshotCommitRequest`], with each hash as text, so that a bad one gets its own
/// field code.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitBody {
    client_snapshot_id: Uuid,
    created_at: WireTime,
    trigger: SnapshotTrigger,
    files: Vec<CommitFile>,
}

/// [`SnapshotFile`] with the hash as text.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CommitFile {
    path: String,
    sha256: String,
    size: u64,
    mtime: WireTime,
}

/// The answer of a commit: `201` for a new snapshot, `200` for a retry.
fn committed(status: StatusCode, snapshot: Snapshot) -> Response {
    (status, Json(snapshot)).into_response()
}

/// `POST /api/v1/user-games/{id}/snapshots` (a device, `can_upload`). See the module docs.
///
/// The body is taken as the raw [`Request`], so the commit slot is held before a byte of it is read or parsed. The
/// route's `DefaultBodyLimit` (16 MiB) still applies: [`ApiJson`] reads it through the same extractor.
pub async fn commit(
    State(state): State<AppState>,
    device: RequireDevice<CanUpload>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, ApiError> {
    let user_game_id = parse_id(&id)?;
    let (user_id, device_id) = (device.user.id, device.device_id);

    // The slot first, then the body ([ADR 0066] § H1).
    let _slot = state
        .commit_slots()
        .acquire(user_id)
        .await
        .ok_or(ApiError::SnapshotsBusy)?;
    let ApiJson(body) = ApiJson::<CommitBody>::from_request(request, &state).await?;

    let files = body
        .files
        .into_iter()
        .map(|file| {
            Ok(SnapshotFile {
                path: file.path,
                sha256: Sha256::try_from(file.sha256)
                    .map_err(|_| ApiError::field("files", FieldError::Sha256Invalid))?,
                size: file.size,
                mtime: file.mtime,
            })
        })
        .collect::<Result<Vec<_>, ApiError>>()?;

    let mut conn = state.db().acquire().await?;
    require_live_user_game(&mut conn, user_game_id, user_id).await?;
    // Linear in the path bytes since protocol 0.2.1, but up to 100 000 files: off the async workers.
    let created_at = body.created_at;
    let (files, checked) = tokio::task::spawn_blocking(move || {
        let checked = check_manifest(created_at, &files, WireTime::now());
        (files, checked)
    })
    .await
    .map_err(ApiError::internal)?;
    checked.map_err(ApiError::SnapshotsInvalidManifest)?;
    if let Some(stored) = stored_by_key(&mut conn, device_id, body.client_snapshot_id).await? {
        return Ok(committed(StatusCode::OK, stored));
    }

    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    // The user's row first, then the blobs (see the module docs for the lock order).
    let quota: Option<i64> =
        sqlx::query_scalar("SELECT storage_quota_bytes FROM users WHERE id = $1 FOR UPDATE")
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await?;
    // A concurrent commit of the same key that committed while this one waited for the lock: its entries now count
    // against the quota, so answer it before the quota check.
    if let Some(stored) = stored_by_key(&mut tx, device_id, body.client_snapshot_id).await? {
        tx.rollback().await?;
        return Ok(committed(StatusCode::OK, stored));
    }
    // Again under the user's row lock: a catalog merge that folded this user game while the commit waited for the lock
    // has deleted it (ADR 0085); the desktop finds the surviving user game at its next `games:resolve`.
    require_live_user_game(&mut tx, user_game_id, user_id).await?;
    if let Some(quota) = quota {
        check_commit_quota(&mut tx, user_id, quota, files.len()).await?;
    }
    let inserted = insert_snapshot(
        &mut tx,
        &NewSnapshot {
            user_id,
            user_game_id,
            device_id,
            client_snapshot_id: body.client_snapshot_id,
            trigger: body.trigger,
            created_at: body.created_at,
            files: &files,
        },
    )
    .await?;
    let Some(snapshot) = inserted else {
        // A concurrent commit of the same key won; it has committed, so this statement sees its row.
        tx.rollback().await?;
        let stored = stored_by_key(&mut conn, device_id, body.client_snapshot_id)
            .await?
            .ok_or_else(|| {
                ApiError::internal(anyhow::anyhow!("a conflicting snapshot is not visible"))
            })?;
        return Ok(committed(StatusCode::OK, stored));
    };
    tx.commit().await?;
    drop(conn);

    // Retention for this game, in its own transaction ([ADR 0062] § The commit). Its failure does not fail the commit.
    if let Err(error) = crate::retention::run_for_game(state.db(), user_game_id).await {
        tracing::error!(
            error = format!("{error:#}"),
            %user_game_id,
            "retention after a snapshot commit failed"
        );
    }
    Ok(committed(StatusCode::CREATED, snapshot))
}

/// The quota check of a commit ([ADR 0066] § M1), under the user's row lock: the used bytes
/// ([`crate::api::storage::used_bytes`]), the open uploads' reservations and [`SNAPSHOT_ENTRY_QUOTA_BYTES`] for each
/// entry of the new snapshot must fit in `quota`; else `403 storage.quota_exceeded` with the numbers.
///
/// [ADR 0066]: ../../../../docs/decisions/0066-s1-security-review-decisions.md
async fn check_commit_quota(
    conn: &mut PgConnection,
    user_id: Uuid,
    quota: i64,
    entries: usize,
) -> Result<(), ApiError> {
    let used = used_bytes(conn, user_id).await?;
    let (_, reserved): (i64, i64) = sqlx::query_as(OPEN_UPLOADS)
        .bind(user_id)
        .fetch_one(&mut *conn)
        .await?;
    let cost = i64::try_from(entries)
        .unwrap_or(i64::MAX)
        .saturating_mul(SNAPSHOT_ENTRY_QUOTA_BYTES);
    if used.saturating_add(reserved).saturating_add(cost) > quota {
        return Err(ApiError::StorageQuotaExceeded(QuotaExceededDetails {
            quota_bytes: bytes(quota),
            used_bytes: bytes(used),
            reserved_bytes: bytes(reserved),
        }));
    }
    Ok(())
}

/// A snapshot to insert ([`insert_snapshot`]): the commit's checked input.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NewSnapshot<'a> {
    pub user_id: Uuid,
    pub user_game_id: Uuid,
    pub device_id: Uuid,
    pub client_snapshot_id: Uuid,
    pub trigger: SnapshotTrigger,
    pub created_at: WireTime,
    /// Passed [`check_manifest`].
    pub files: &'a [SnapshotFile],
}

/// The blob part of the commit and the insert, in the caller's transaction ([ADR 0062] § The commit, § Blob GC ›
/// Locking): locks the user's blobs that the manifest names (`FOR UPDATE`, in ID order), answers
/// `snapshots.missing_blobs` for a hash without a locked row and `snapshots.invalid_manifest` with `size_mismatch` for
/// a size other than the blob's, clears the locked blobs' `unreferenced_since`, and inserts the snapshot and its
/// entries. `None` when a snapshot with the same `(device_id, client_snapshot_id)` exists (the caller rolls back and
/// answers the stored one). The handler and the GC race tests call this function.
pub(crate) async fn insert_snapshot(
    conn: &mut PgConnection,
    new: &NewSnapshot<'_>,
) -> Result<Option<Snapshot>, ApiError> {
    // Every hash once, in the order of the manifest.
    let mut seen = HashSet::new();
    let hashes: Vec<&str> = new
        .files
        .iter()
        .map(|file| file.sha256.as_str())
        .filter(|hash| seen.insert(*hash))
        .collect();

    // The locked rows are the truth ([ADR 0062] § Blob GC › Locking): GC skips a locked blob, and a blob that GC
    // deleted first has no row here.
    let locked: HashMap<String, (Uuid, i64)> = sqlx::query_as::<_, (Uuid, String, i64)>(
        "SELECT id, sha256::text, size FROM blobs WHERE user_id = $1 AND sha256 = ANY($2::bpchar[])
         ORDER BY id FOR UPDATE",
    )
    .bind(new.user_id)
    .bind(&hashes)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|(id, sha256, size)| (sha256, (id, size)))
    .collect();

    let missing: Vec<Sha256> = hashes
        .iter()
        .filter(|hash| !locked.contains_key(**hash))
        .filter_map(|hash| Sha256::parse(hash).ok())
        .collect();
    if !missing.is_empty() {
        return Err(ApiError::SnapshotsMissingBlobs(MissingBlobsDetails {
            missing,
        }));
    }
    let mut blob_ids = Vec::with_capacity(new.files.len());
    let mut total_size: u128 = 0;
    for (index, file) in new.files.iter().enumerate() {
        let &(blob_id, size) = locked
            .get(file.sha256.as_str())
            .ok_or_else(|| ApiError::internal(anyhow::anyhow!("a locked blob went missing")))?;
        if bytes(size) != file.size {
            return Err(ApiError::SnapshotsInvalidManifest(InvalidManifestDetails {
                reason: ManifestProblem::SizeMismatch,
                index: Some(u32::try_from(index).unwrap_or(u32::MAX)),
            }));
        }
        blob_ids.push(blob_id);
        total_size += u128::from(file.size);
    }
    let total_size = i64::try_from(total_size)
        .map_err(|_| ApiError::internal(anyhow::anyhow!("the snapshot's total size overflows")))?;

    let referenced: Vec<Uuid> = locked.values().map(|&(id, _)| id).collect();
    sqlx::query(
        "UPDATE blobs SET unreferenced_since = NULL WHERE id = ANY($1) AND unreferenced_since IS NOT NULL",
    )
    .bind(&referenced)
    .execute(&mut *conn)
    .await?;

    let snapshot_id = Uuid::now_v7();
    let inserted: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO save_snapshots
             (id, user_id, user_game_id, device_id, client_snapshot_id, trigger, file_count, total_size,
              client_created_at, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, now())
         ON CONFLICT (device_id, client_snapshot_id) DO NOTHING
         RETURNING id",
    )
    .bind(snapshot_id)
    .bind(new.user_id)
    .bind(new.user_game_id)
    .bind(new.device_id)
    .bind(new.client_snapshot_id)
    .bind(new.trigger.as_str())
    // At most MANIFEST_MAX_FILES, so it fits.
    .bind(i32::try_from(new.files.len()).unwrap_or(i32::MAX))
    .bind(total_size)
    .bind(OffsetDateTime::from(new.created_at))
    .fetch_optional(&mut *conn)
    .await?;
    if inserted.is_none() {
        return Ok(None);
    }

    if !new.files.is_empty() {
        let paths: Vec<&str> = new.files.iter().map(|file| file.path.as_str()).collect();
        let mtimes: Vec<OffsetDateTime> = new
            .files
            .iter()
            .map(|file| OffsetDateTime::from(file.mtime))
            .collect();
        sqlx::query(
            "INSERT INTO save_snapshot_entries (snapshot_id, path, blob_id, mtime)
             SELECT $1, entry.path, entry.blob_id, entry.mtime
             FROM UNNEST($2::text[], $3::uuid[], $4::timestamptz[]) AS entry (path, blob_id, mtime)",
        )
        .bind(snapshot_id)
        .bind(&paths)
        .bind(&blob_ids)
        .bind(&mtimes)
        .execute(&mut *conn)
        .await?;
    }
    let row = sqlx::query(concat!(select_snapshots!(), " WHERE s.id = $1"))
        .bind(snapshot_id)
        .fetch_one(&mut *conn)
        .await?;
    snapshot_from_row(&row).map(Some)
}

// ---------------------------------------------------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------------------------------------------------

/// `GET /api/v1/user-games/{id}/snapshots?before=&limit=` (either, `can_download` for a device). See the module docs.
/// `limit` outside 1 to [`SNAPSHOT_LIST_MAX_LIMIT`] is `422` with `{ limit: validation.out_of_range }`, a cursor that
/// does not decode `{ before: validation.invalid_body }`, as for the session list.
pub async fn list(
    State(state): State<AppState>,
    caller: AuthAnyDownload,
    Path(id): Path<String>,
    query: Result<Query<SnapshotListQuery>, QueryRejection>,
) -> Result<Json<SnapshotListPage>, ApiError> {
    let user_game_id = parse_id(&id)?;
    let paging = Paging::from_query(query)?;
    let mut conn = state.db().acquire().await?;
    require_live_user_game(&mut conn, user_game_id, caller.user().id).await?;
    Ok(Json(page(&mut conn, user_game_id, paging, false).await?))
}

/// The checked `limit` and `before` of a snapshot list ([`list`], and the admin's list of every snapshot).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Paging {
    limit: u32,
    before: Option<(OffsetDateTime, Uuid)>,
}

impl Paging {
    /// `limit` outside 1 to [`SNAPSHOT_LIST_MAX_LIMIT`] is `422` with `{ limit: validation.out_of_range }`, a cursor
    /// that does not decode `{ before: validation.invalid_body }`, a query that does not parse
    /// `{ query: validation.invalid_body }`.
    pub(crate) fn from_query(
        query: Result<Query<SnapshotListQuery>, QueryRejection>,
    ) -> Result<Self, ApiError> {
        let Query(query) = query.map_err(|_| ApiError::field("query", FieldError::InvalidBody))?;
        Self::from_parts(query.before, query.limit)
    }

    /// The same checks for the trash list ([`trash`]).
    fn from_trash_query(
        query: Result<Query<TrashListQuery>, QueryRejection>,
    ) -> Result<Self, ApiError> {
        let Query(query) = query.map_err(|_| ApiError::field("query", FieldError::InvalidBody))?;
        Self::from_parts(query.before, query.limit)
    }

    fn from_parts(before: Option<String>, limit: Option<u32>) -> Result<Self, ApiError> {
        let limit = limit.unwrap_or(SNAPSHOT_LIST_DEFAULT_LIMIT);
        if !(1..=SNAPSHOT_LIST_MAX_LIMIT).contains(&limit) {
            return Err(ApiError::field("limit", FieldError::OutOfRange));
        }
        let before = before
            .as_deref()
            .map(|cursor| {
                decode_cursor(cursor).ok_or(ApiError::field("before", FieldError::InvalidBody))
            })
            .transpose()?;
        Ok(Self { limit, before })
    }
}

/// One page of a user game's snapshots, newest first by `(created_at, id)` (the client's time), with the trash or
/// without it. The caller has checked that it may see the game.
pub(crate) async fn page(
    conn: &mut PgConnection,
    user_game_id: Uuid,
    paging: Paging,
    with_trash: bool,
) -> Result<SnapshotListPage, ApiError> {
    let Paging { limit, before } = paging;
    let rows = sqlx::query(concat!(
        select_snapshots!(),
        " WHERE s.user_game_id = $1 AND ($5 OR s.deleted_at IS NULL)
           AND ($2::timestamptz IS NULL OR (s.client_created_at, s.id) < ($2, $3))
         ORDER BY s.client_created_at DESC, s.id DESC
         LIMIT $4"
    ))
    .bind(user_game_id)
    .bind(before.map(|(at, _)| at))
    .bind(before.map(|(_, id)| id))
    .bind(i64::from(limit) + 1)
    .bind(with_trash)
    .fetch_all(&mut *conn)
    .await?;

    let limit = limit as usize;
    let more = rows.len() > limit;
    let mut snapshots = Vec::with_capacity(rows.len().min(limit));
    let mut last = None;
    for row in rows.iter().take(limit) {
        let snapshot = snapshot_from_row(row)?;
        last = Some((
            row.try_get::<OffsetDateTime, _>("client_created_at")?,
            snapshot.id,
        ));
        snapshots.push(snapshot);
    }
    Ok(SnapshotListPage {
        snapshots,
        next_before: last.filter(|_| more).map(|(at, id)| encode_cursor(at, id)),
    })
}

/// `GET /api/v1/snapshots/{id}` (either, `can_download` for a device): the manifest. The path is registered as
/// `{target}`, which the `:undelete` and `:purge` actions share; a `GET` of a target with a `:` is `404`. See the
/// module docs.
pub async fn manifest(
    State(state): State<AppState>,
    caller: AuthAnyDownload,
    Path(target): Path<String>,
) -> Result<Json<SnapshotManifest>, ApiError> {
    if target.contains(':') {
        return Err(ApiError::NotFound);
    }
    let snapshot_id = parse_id(&target)?;

    let mut tx = state.db().begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let row = sqlx::query(concat!(
        select_snapshots!(),
        " JOIN user_games ug ON ug.id = s.user_game_id AND ug.deleted_at IS NULL
         WHERE s.id = $1 AND s.user_id = $2 AND s.deleted_at IS NULL"
    ))
    .bind(snapshot_id)
    .bind(caller.user().id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ApiError::NotFound)?;
    let snapshot = snapshot_from_row(&row)?;
    let files = manifest_files(&mut tx, snapshot_id).await?;
    tx.commit().await?;
    Ok(Json(SnapshotManifest { snapshot, files }))
}

/// The files of a snapshot, ordered by path (byte order). The caller reads them in the `REPEATABLE READ` transaction
/// that found the snapshot, so a purge between the two queries cannot answer a snapshot without its files.
pub(crate) async fn manifest_files(
    conn: &mut PgConnection,
    snapshot_id: Uuid,
) -> Result<Vec<SnapshotManifestFile>, ApiError> {
    sqlx::query_as::<_, (String, String, i64, OffsetDateTime, Uuid)>(
        "SELECT e.path, b.sha256::text, b.size, e.mtime, e.blob_id
         FROM save_snapshot_entries e JOIN blobs b ON b.id = e.blob_id
         WHERE e.snapshot_id = $1
         ORDER BY e.path COLLATE \"C\"",
    )
    .bind(snapshot_id)
    .fetch_all(conn)
    .await?
    .into_iter()
    .map(|(path, sha256, size, mtime, blob_id)| {
        Ok(SnapshotManifestFile {
            path,
            sha256: Sha256::try_from(sha256).map_err(ApiError::internal)?,
            size: bytes(size),
            mtime: wire_time(mtime)?,
            blob_id,
        })
    })
    .collect()
}

// ---------------------------------------------------------------------------------------------------------------------
// The trash
// ---------------------------------------------------------------------------------------------------------------------

/// What the trash actions know of a snapshot of the caller: whether it is in the trash. The row is locked for the
/// rest of the transaction. `None` (answered `404`) when the snapshot is not the user's, or its user game is deleted.
async fn lock_own_snapshot(
    conn: &mut PgConnection,
    snapshot_id: Uuid,
    user_id: Uuid,
) -> Result<Option<bool>, ApiError> {
    Ok(sqlx::query_scalar(
        "SELECT s.deleted_at IS NOT NULL FROM save_snapshots s
         JOIN user_games ug ON ug.id = s.user_game_id AND ug.deleted_at IS NULL
         WHERE s.id = $1 AND s.user_id = $2
         FOR UPDATE OF s",
    )
    .bind(snapshot_id)
    .bind(user_id)
    .fetch_optional(conn)
    .await?)
}

/// `DELETE /api/v1/snapshots/{id}` (cookie): moves the snapshot to the trash. `204`, also when it is in the trash
/// already (its `deleted_at` stays).
pub async fn delete(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(target): Path<String>,
) -> Result<StatusCode, ApiError> {
    if target.contains(':') {
        return Err(ApiError::NotFound);
    }
    let snapshot_id = parse_id(&target)?;
    let mut tx = state.db().begin().await?;
    let in_trash = lock_own_snapshot(&mut tx, snapshot_id, user.user.id)
        .await?
        .ok_or(ApiError::NotFound)?;
    if !in_trash {
        sqlx::query("UPDATE save_snapshots SET deleted_at = now() WHERE id = $1")
            .bind(snapshot_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/snapshots/{id}:undelete` and `POST /api/v1/snapshots/{id}:purge` (cookie). Any other suffix is
/// `404`.
///
/// - `:undelete`: clears `deleted_at` and sets `kept`, so retention never expires it again ([ADR 0062] § The trash).
///   `200` and the [`Snapshot`].
/// - `:purge`: deletes it for good ([`crate::gc::purge_snapshots`]). `204`.
///
/// A live snapshot is `409 snapshots.not_in_trash` for both.
pub async fn action(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(target): Path<String>,
) -> Result<Response, ApiError> {
    let (id, undelete) = if let Some(id) = target.strip_suffix(":undelete") {
        (id, true)
    } else if let Some(id) = target.strip_suffix(":purge") {
        (id, false)
    } else {
        return Err(ApiError::NotFound);
    };
    let snapshot_id = parse_id(id)?;
    let mut tx = state.db().begin().await?;
    let in_trash = lock_own_snapshot(&mut tx, snapshot_id, user.user.id)
        .await?
        .ok_or(ApiError::NotFound)?;
    if !in_trash {
        return Err(ApiError::SnapshotsNotInTrash);
    }
    if undelete {
        sqlx::query("UPDATE save_snapshots SET deleted_at = NULL, kept = true WHERE id = $1")
            .bind(snapshot_id)
            .execute(&mut *tx)
            .await?;
        let row = sqlx::query(concat!(select_snapshots!(), " WHERE s.id = $1"))
            .bind(snapshot_id)
            .fetch_one(&mut *tx)
            .await?;
        let snapshot = snapshot_from_row(&row)?;
        tx.commit().await?;
        Ok(Json(snapshot).into_response())
    } else {
        crate::gc::purge_snapshots(&mut tx, &[snapshot_id]).await?;
        tx.commit().await?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
}

/// `GET /api/v1/snapshots/trash?before=&limit=` (cookie): one page of the user's trash ([ADR 0066]), the latest
/// deletion first (ties by ID, newest first), keyset paging by `(deleted_at, id)` with the cursor of the snapshot list
/// and its `limit` rules ([`Paging`]). Each snapshot comes with its game's display name and its purge time
/// (`deleted_at` plus `GTT_TRASH_RETENTION_DAYS`). Snapshots of a deleted user game are left out, as every route
/// answers them `404`.
///
/// [ADR 0066]: ../../../../docs/decisions/0066-s1-security-review-decisions.md
pub async fn trash(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    query: Result<Query<TrashListQuery>, QueryRejection>,
) -> Result<Json<TrashList>, ApiError> {
    let Paging { limit, before } = Paging::from_trash_query(query)?;
    let rows = sqlx::query(
        "SELECT s.id, s.user_game_id, s.device_id, d.name AS device_name, s.trigger, s.file_count, s.total_size,
                s.client_created_at, s.created_at, s.deleted_at, s.kept, ug.display_name AS game_display_name
         FROM save_snapshots s LEFT JOIN devices d ON d.id = s.device_id
         JOIN user_games ug ON ug.id = s.user_game_id AND ug.deleted_at IS NULL
         WHERE s.user_id = $1 AND s.deleted_at IS NOT NULL
           AND ($2::timestamptz IS NULL OR (s.deleted_at, s.id) < ($2, $3))
         ORDER BY s.deleted_at DESC, s.id DESC
         LIMIT $4",
    )
    .bind(user.user.id)
    .bind(before.map(|(at, _)| at))
    .bind(before.map(|(_, id)| id))
    .bind(i64::from(limit) + 1)
    .fetch_all(state.db())
    .await?;

    let keep_for = time::Duration::days(i64::from(state.config().trash_retention_days));
    let limit = limit as usize;
    let more = rows.len() > limit;
    let mut snapshots = Vec::with_capacity(rows.len().min(limit));
    let mut last = None;
    for row in rows.iter().take(limit) {
        let snapshot = snapshot_from_row(row)?;
        let deleted_at: OffsetDateTime = row.try_get("deleted_at")?;
        last = Some((deleted_at, snapshot.id));
        snapshots.push(TrashedSnapshot {
            game_display_name: row.try_get("game_display_name")?,
            purge_at: wire_time(deleted_at + keep_for)?,
            snapshot,
        });
    }
    Ok(Json(TrashList {
        snapshots,
        next_before: last.filter(|_| more).map(|(at, id)| encode_cursor(at, id)),
    }))
}
