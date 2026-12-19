//! Resumable uploads and `blobs:check` ([ADR 0061], [ADR 0060]): every route takes only a paired device with
//! `can_upload` ([`RequireDevice<CanUpload>`]). Another user's upload and a malformed upload ID are `404 not_found`.
//!
//! - `POST /api/v1/uploads` `{ sha256, size }` ([`create`]): `200 exists` when the user has the blob (its
//!   `unreferenced_since`, when set, becomes now, [ADR 0062]); a size of 0 stores the empty blob at once and answers
//!   `exists` too. Otherwise, under the user's row lock: the user's open upload of the same hash and size again
//!   (`201` at its offset), or a new one after the limit of 8, the quota and the free space checks. The free space
//!   check counts the bytes still to come of every open upload of every user ([ADR 0066] § Hardening): the free bytes
//!   minus those, minus this size, below `GTT_MIN_FREE_BYTES` is `503 storage.disk_full`.
//! - `PATCH /api/v1/uploads/{id}` ([`append`]): takes a chunk slot ([`crate::slots::Slots`]), reads the
//!   chunk into memory, then writes it under the upload's row lock and stores the new hash state. The chunk that
//!   reaches the declared size completes the upload in the same transaction. The locked part runs in its own spawned
//!   task that owns the transaction, the chunk and the slot, and the request only waits for it ([ADR 0066] § L2): a
//!   dropped request (the 30 s limit, a disconnect) cannot release the row lock in the middle of a write, so a stale
//!   write can never cut off a later chunk.
//! - `HEAD /api/v1/uploads/{id}` ([`head`]): the offset and the length.
//! - `POST /api/v1/uploads/{id}/complete` ([`complete`]): completes an upload whose last answer was lost; idempotent.
//! - `POST /api/v1/blobs:check` `{ hashes }` ([`check`]): the hashes the user has no blob for.
//!
//! Choices that the ADRs leave open:
//!
//! - An `open` upload past `expires_at` counts as expired at once, before the job marks it: it does not count
//!   against the limit of 8 or the quota, a repeated create does not answer it, and a `PATCH` or `/complete` marks it
//!   `expired`, deletes its temp file and answers `409 uploads.not_open`.
//! - `Upload-Offset` missing: `422 validation.failed` with `{ upload_offset: validation.required }`; not a decimal
//!   number: `{ upload_offset: validation.invalid_body }`.
//! - A `PATCH` of a `completed` upload is `409 uploads.not_open` with `status: completed`; `/complete` gives its
//!   `blob_id`. `HEAD` of a completed upload is `200` with `Upload-Offset` equal to `Upload-Length`; of a `failed` or
//!   `expired` one `409` (no body, as every `HEAD` answer).
//! - `/complete` of an upload that has not reached its size is `409 uploads.offset_mismatch` with the current offset.
//! - A size-0 create whose hash is not the SHA-256 of no bytes is `422 uploads.hash_mismatch`: otherwise any hash
//!   could be stored as an empty blob, and a later upload of the real file would be answered with it.
//! - Completion skips the quota check when the user already has the blob (another upload stored it): the upload then
//!   adds nothing.
//! - Completion checks that the temp file's length is the declared size before it promotes the file ([ADR 0066]
//!   § L2). A missing file or another length marks the upload `failed` and answers `422 uploads.hash_mismatch`, as a
//!   wrong hash does: the bytes on disk are not the bytes that were hashed, and the client must upload the file again.
//! - A `PATCH` at offset 0 makes a missing temp file; at a later offset a missing file is a `500`. A create whose
//!   commit failed ambiguously keeps its temp file ([ADR 0066] § L1), but if the row exists without a file, the client
//!   resumes at offset 0 and the upload works.
//!
//! **Crash safety at completion.** The blob row is inserted, the temp file is promoted (fsync, rename, fsync of the
//! folders), and only then the transaction commits. A crash in between leaves a blob file without a row, which the
//! orphan sweep removes ([ADR 0062]). A commit that fails keeps the promoted file too ([ADR 0066] § L1): the error can
//! be ambiguous (the commit may have been applied before the connection dropped), and a file without a row costs space
//! for a day, while a row without a file loses a save. A row without a file never exists.
//!
//! **Locks.** A create locks the user's row; a `PATCH` or `/complete` locks the upload's row and, to complete, then the
//! user's row. Nothing locks an upload row while it holds a user row, so the order never inverts.
//!
//! [ADR 0060]: ../../../../docs/decisions/0060-save-storage-routes-limits-timeouts-and-error-codes.md
//! [ADR 0061]: ../../../../docs/decisions/0061-uploads-the-blob-store-and-quotas.md
//! [ADR 0062]: ../../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md
//! [ADR 0066]: ../../../../docs/decisions/0066-s1-security-review-decisions.md

use std::collections::HashSet;

use axum::{
    Json,
    body::Body,
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use protocol::{
    BLOBS_CHECK_MAX_HASHES, BlobsCheckResponse, MAX_OPEN_UPLOADS, QuotaExceededDetails, Sha256,
    TUS_RESUMABLE_HEADER, TUS_VERSION, UPLOAD_CHUNK_SIZE, UPLOAD_CONTENT_TYPE,
    UPLOAD_LENGTH_HEADER, UPLOAD_OFFSET_HEADER, UploadCompleteResponse, UploadCreateResponse,
    UploadStatus, WireTime,
};
use serde::Deserialize;
use sqlx::{PgConnection, Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    AppState, BlobStore,
    api::{ApiJson, body_read_error, storage::used_bytes},
    auth::{CanUpload, RequireDevice},
    error::{ApiError, FieldError},
    hardening::UPLOAD_CHUNK_LIMIT,
    uploads::{EMPTY_SHA256, finish_hash_state, new_hash_state, update_hash_state},
};

/// Locks the user's row: every create, and the quota check of a completion, runs under it ([ADR 0061]).
///
/// [ADR 0061]: ../../../../docs/decisions/0061-uploads-the-blob-store-and-quotas.md
const LOCK_USER: &str = "SELECT storage_quota_bytes FROM users WHERE id = $1 FOR UPDATE";

/// The open uploads that count (not past `expires_at`): their number and their declared sizes.
pub(crate) const OPEN_UPLOADS: &str =
    "SELECT count(*), coalesce(sum(expected_size), 0)::bigint FROM upload_sessions
     WHERE user_id = $1 AND status = 'open' AND expires_at > now()";

/// The bytes still to come of every open upload that counts, of every user: the free space check of a create.
const PENDING_BYTES: &str =
    "SELECT coalesce(sum(expected_size - received_size), 0)::bigint FROM upload_sessions
     WHERE status = 'open' AND expires_at > now()";

/// The tus version check of the upload routes ([ADR 0061] § Expiry and the tus headers), before anything else: a
/// request may leave `Tus-Resumable` out; another value than `1.0.0` is `412 uploads.tus_version`.
///
/// [ADR 0061]: ../../../../docs/decisions/0061-uploads-the-blob-store-and-quotas.md
pub async fn require_tus_version(request: Request, next: Next) -> Response {
    let headers = request.headers().get_all(TUS_RESUMABLE_HEADER);
    if headers
        .iter()
        .any(|value| value.as_bytes() != TUS_VERSION.as_bytes())
    {
        return ApiError::UploadsTusVersion.into_response();
    }
    next.run(request).await
}

// ---------------------------------------------------------------------------------------------------------------------
// Create
// ---------------------------------------------------------------------------------------------------------------------

/// The body of `POST /api/v1/uploads`, with the hash as text, so that a bad one gets its own field code.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateBody {
    sha256: String,
    size: u64,
}

fn parse_sha256(field: &'static str, text: &str) -> Result<Sha256, ApiError> {
    Sha256::parse(text).map_err(|_| ApiError::field(field, FieldError::Sha256Invalid))
}

/// A database byte count (never below 0) as `u64`.
fn bytes(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// A size in bytes as the database's `bigint`. Every size the server accepts is below 2^53 ([ADR 0059]).
///
/// [ADR 0059]: ../../../../docs/decisions/0059-save-sync-wire-types-their-release-and-the-save-storage-flag.md
fn db_size(value: u64) -> Result<i64, ApiError> {
    i64::try_from(value).map_err(|_| ApiError::UploadsBlobTooLarge)
}

fn wire_time(value: OffsetDateTime) -> Result<WireTime, ApiError> {
    WireTime::try_from(value).map_err(ApiError::internal)
}

fn exists(blob_id: Uuid) -> Response {
    (
        StatusCode::OK,
        Json(UploadCreateResponse::Exists { blob_id }),
    )
        .into_response()
}

fn created(upload_id: Uuid, offset: i64, expires_at: OffsetDateTime) -> Result<Response, ApiError> {
    let body = UploadCreateResponse::Created {
        upload_id,
        offset: bytes(offset),
        chunk_size: UPLOAD_CHUNK_SIZE,
        expires_at: wire_time(expires_at)?,
    };
    Ok((StatusCode::CREATED, Json(body)).into_response())
}

/// `POST /api/v1/uploads` (a device, `can_upload`). See the module docs.
pub async fn create(
    State(state): State<AppState>,
    device: RequireDevice<CanUpload>,
    ApiJson(body): ApiJson<CreateBody>,
) -> Result<Response, ApiError> {
    let sha256 = parse_sha256("sha256", &body.sha256)?;
    let size = body.size;
    if size > state.config().max_blob_bytes {
        return Err(ApiError::UploadsBlobTooLarge);
    }
    let size = db_size(size)?;
    let user_id = device.user.id;

    if let Some(blob_id) = touch_blob(state.db(), user_id, &sha256).await? {
        return Ok(exists(blob_id));
    }
    if size == 0 {
        if sha256.as_str() != EMPTY_SHA256 {
            return Err(ApiError::UploadsHashMismatch);
        }
        let blob_id = store_empty_blob(&state, user_id).await?;
        return Ok(exists(blob_id));
    }

    let mut tx = state.db().begin().await?;
    let quota: Option<i64> = sqlx::query_scalar(LOCK_USER)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
    // A desktop that lost its own upload state resumes the open upload instead of reserving the quota twice.
    let open: Option<(Uuid, i64, OffsetDateTime)> = sqlx::query_as(
        "SELECT id, received_size, expires_at FROM upload_sessions
         WHERE user_id = $1 AND expected_sha256 = $2::bpchar AND expected_size = $3
           AND status = 'open' AND expires_at > now()
         ORDER BY created_at LIMIT 1",
    )
    .bind(user_id)
    .bind(sha256.as_str())
    .bind(size)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((upload_id, offset, expires_at)) = open {
        tx.commit().await?;
        return created(upload_id, offset, expires_at);
    }

    let (open_count, reserved): (i64, i64) = sqlx::query_as(OPEN_UPLOADS)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
    if open_count >= i64::from(MAX_OPEN_UPLOADS) {
        return Err(ApiError::UploadsTooManyOpen);
    }
    if let Some(quota) = quota {
        let used = used_bytes(&mut tx, user_id).await?;
        if used.saturating_add(reserved).saturating_add(size) > quota {
            return Err(ApiError::StorageQuotaExceeded(QuotaExceededDetails {
                quota_bytes: bytes(quota),
                used_bytes: bytes(used),
                reserved_bytes: bytes(reserved),
            }));
        }
    }
    let pending: i64 = sqlx::query_scalar(PENDING_BYTES)
        .fetch_one(&mut *tx)
        .await?;
    let space = state.blobs().space().await.map_err(ApiError::internal)?;
    let left = space
        .free_bytes
        .saturating_sub(bytes(pending))
        .saturating_sub(bytes(size));
    if left < state.config().min_free_bytes {
        return Err(ApiError::StorageDiskFull);
    }

    let upload_id = Uuid::now_v7();
    let expires_at: OffsetDateTime = sqlx::query_scalar(
        "INSERT INTO upload_sessions (id, user_id, device_id, expected_size, expected_sha256, received_size,
                                      hash_state, status, expires_at, created_at)
         VALUES ($1, $2, $3, $4, $5, 0, $6, 'open', now() + interval '24 hours', now())
         RETURNING expires_at",
    )
    .bind(upload_id)
    .bind(user_id)
    .bind(device.device_id)
    .bind(size)
    .bind(sha256.as_str())
    .bind(new_hash_state())
    .fetch_one(&mut *tx)
    .await?;
    state
        .blobs()
        .create_temp(upload_id)
        .await
        .map_err(ApiError::internal)?;
    // A failed commit keeps the temp file ([ADR 0066] § L1): the commit may have been applied. Without a row, the
    // orphan sweep removes the file a day later.
    tx.commit().await?;
    created(upload_id, 0, expires_at)
}

/// The ID of the user's blob with this hash, if there is one. Its `unreferenced_since`, when set, becomes now
/// ([ADR 0062] § Blob GC). The update locks the row, so a blob that GC deletes at this moment is either refreshed
/// first (GC then skips it) or not found.
///
/// [ADR 0062]: ../../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md
async fn touch_blob(
    pool: &sqlx::PgPool,
    user_id: Uuid,
    sha256: &Sha256,
) -> Result<Option<Uuid>, ApiError> {
    let found = existing_blobs(pool, user_id, &[sha256.as_str().to_owned()]).await?;
    Ok(found.into_iter().next().map(|(id, _)| id))
}

/// The user's blobs among `hashes`, as `(id, sha256)`, after refreshing the `unreferenced_since` of those that have it
/// set (see [`touch_blob`]).
async fn existing_blobs(
    pool: &sqlx::PgPool,
    user_id: Uuid,
    hashes: &[String],
) -> Result<Vec<(Uuid, String)>, ApiError> {
    Ok(sqlx::query_as(
        "WITH touched AS (
             UPDATE blobs SET unreferenced_since = now()
             WHERE user_id = $1 AND sha256 = ANY($2::bpchar[]) AND unreferenced_since IS NOT NULL
             RETURNING id, sha256
         )
         SELECT id, sha256::text FROM touched
         UNION ALL
         SELECT id, sha256::text FROM blobs
         WHERE user_id = $1 AND sha256 = ANY($2::bpchar[]) AND unreferenced_since IS NULL",
    )
    .bind(user_id)
    .bind(hashes)
    .fetch_all(pool)
    .await?)
}

/// Stores the empty blob of a size-0 create, through a temp file like any upload.
async fn store_empty_blob(state: &AppState, user_id: Uuid) -> Result<Uuid, ApiError> {
    let blobs = state.blobs().as_ref();
    let temp_id = Uuid::now_v7();
    blobs
        .create_temp(temp_id)
        .await
        .map_err(ApiError::internal)?;
    let mut tx = state.db().begin().await?;
    let stored = match store_blob(&mut tx, blobs, user_id, EMPTY_SHA256, 0, temp_id).await {
        Ok(stored) => stored,
        Err(error) => {
            delete_temp_logged(blobs, temp_id).await;
            return Err(error);
        }
    };
    commit_stored(tx, blobs, &stored, temp_id).await?;
    Ok(stored.blob_id)
}

// ---------------------------------------------------------------------------------------------------------------------
// The upload row
// ---------------------------------------------------------------------------------------------------------------------

/// An upload row, locked.
#[derive(Debug, sqlx::FromRow)]
struct UploadRow {
    id: Uuid,
    user_id: Uuid,
    expected_size: i64,
    expected_sha256: String,
    received_size: i64,
    hash_state: Vec<u8>,
    status: String,
    blob_id: Option<Uuid>,
    /// `expires_at` has passed.
    past_expiry: bool,
}

impl UploadRow {
    fn status(&self) -> Result<UploadStatus, ApiError> {
        UploadStatus::parse(&self.status).ok_or_else(|| {
            ApiError::internal(anyhow::anyhow!("unknown upload status {}", self.status))
        })
    }
}

/// An upload ID from the path: a malformed one is `404`, as another user's.
fn parse_upload_id(text: &str) -> Result<Uuid, ApiError> {
    Uuid::try_parse(text).map_err(|_| ApiError::NotFound)
}

/// The columns of an [`UploadRow`].
macro_rules! upload_columns {
    () => {
        "id, user_id, expected_size, expected_sha256::text AS expected_sha256, received_size, hash_state, status, \
         blob_id, expires_at <= now() AS past_expiry"
    };
}

/// Locks the user's upload `id`: `404` when there is none.
async fn lock_upload(
    conn: &mut PgConnection,
    id: Uuid,
    user_id: Uuid,
) -> Result<UploadRow, ApiError> {
    sqlx::query_as(concat!(
        "SELECT ",
        upload_columns!(),
        " FROM upload_sessions WHERE id = $1 AND user_id = $2 FOR UPDATE"
    ))
    .bind(id)
    .bind(user_id)
    .fetch_optional(conn)
    .await?
    .ok_or(ApiError::NotFound)
}

/// The locked upload must be `open` and not past `expires_at`. One past it is marked `expired` and its temp file
/// deleted (this commits the transaction). A `completed` upload returns its blob, for `/complete`.
async fn check_open(
    state: &AppState,
    mut tx: Transaction<'static, Postgres>,
    row: &UploadRow,
) -> Result<Result<Transaction<'static, Postgres>, Uuid>, ApiError> {
    match row.status()? {
        UploadStatus::Open if row.past_expiry => {
            sqlx::query("UPDATE upload_sessions SET status = 'expired' WHERE id = $1")
                .bind(row.id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            delete_temp_logged(state.blobs().as_ref(), row.id).await;
            Err(ApiError::UploadsNotOpen {
                status: UploadStatus::Expired,
            })
        }
        UploadStatus::Open => Ok(Ok(tx)),
        UploadStatus::Completed => row.blob_id.map(Err).ok_or_else(|| {
            ApiError::internal(anyhow::anyhow!("a completed upload without a blob"))
        }),
        status @ (UploadStatus::Failed | UploadStatus::Expired) => {
            Err(ApiError::UploadsNotOpen { status })
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Append
// ---------------------------------------------------------------------------------------------------------------------

/// `true` for `Content-Type: application/offset+octet-stream` (parameters allowed, case-insensitive).
fn is_chunk_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|essence| essence.trim().eq_ignore_ascii_case(UPLOAD_CONTENT_TYPE))
}

/// `Upload-Offset`: a decimal number. See the module docs for the errors.
fn upload_offset(headers: &HeaderMap) -> Result<u64, ApiError> {
    let Some(value) = headers.get(UPLOAD_OFFSET_HEADER) else {
        return Err(ApiError::field("upload_offset", FieldError::Required));
    };
    value
        .to_str()
        .ok()
        .filter(|text| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| ApiError::field("upload_offset", FieldError::InvalidBody))
}

fn offset_answer(status: StatusCode, offset: i64) -> Response {
    let mut response = status.into_response();
    response
        .headers_mut()
        .insert(UPLOAD_OFFSET_HEADER, HeaderValue::from(bytes(offset)));
    response
}

/// Reads a chunk into memory: over [`UPLOAD_CHUNK_SIZE`] `413 request.too_large`, stalled `408 request.timeout`.
async fn read_chunk(body: Body) -> Result<Bytes, ApiError> {
    axum::body::to_bytes(body, UPLOAD_CHUNK_LIMIT)
        .await
        .map_err(|error| body_read_error(&error))
}

/// `PATCH /api/v1/uploads/{id}` (a device, `can_upload`). See the module docs.
pub async fn append(
    State(state): State<AppState>,
    device: RequireDevice<CanUpload>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    if !is_chunk_content_type(&headers) {
        return Err(ApiError::UploadsContentType);
    }
    let offset = upload_offset(&headers)?;
    let id = parse_upload_id(&id)?;
    let user_id = device.user.id;

    // The slot first, then the body: so the chunks in memory never exceed the slots.
    let slot = state
        .chunk_slots()
        .acquire(user_id)
        .await
        .ok_or(ApiError::UploadsBusy)?;
    let chunk = read_chunk(body).await?;

    // The locked part in its own task, which a dropped request does not cancel ([ADR 0066] § L2). It owns the slot,
    // since it owns the chunk.
    let task = tokio::spawn(async move {
        let _slot = slot;
        append_locked(&state, id, user_id, offset, chunk).await
    });
    task.await.map_err(ApiError::internal)?
}

/// The part of a `PATCH` under the upload's row lock: the checks, the write, the hash state, and the completion when
/// the chunk reaches the declared size. Runs in its own task ([`append`]).
async fn append_locked(
    state: &AppState,
    id: Uuid,
    user_id: Uuid,
    offset: u64,
    chunk: Bytes,
) -> Result<Response, ApiError> {
    let mut tx = state.db().begin().await?;
    let mut row = lock_upload(&mut tx, id, user_id).await?;
    let mut tx = match check_open(state, tx, &row).await? {
        Ok(tx) => tx,
        Err(_) => {
            return Err(ApiError::UploadsNotOpen {
                status: UploadStatus::Completed,
            });
        }
    };
    if offset != bytes(row.received_size) {
        return Err(ApiError::UploadsOffsetMismatch {
            offset: bytes(row.received_size),
        });
    }
    let end = row
        .received_size
        .saturating_add(db_size(chunk.len() as u64)?);
    if end > row.expected_size {
        return Err(ApiError::UploadsSizeExceeded);
    }

    state
        .blobs()
        .write_temp(id, offset, chunk.clone())
        .await
        .map_err(ApiError::internal)?;
    let old_state = std::mem::take(&mut row.hash_state);
    row.hash_state = tokio::task::spawn_blocking(move || update_hash_state(&old_state, &chunk))
        .await
        .map_err(ApiError::internal)??;
    row.received_size = end;
    sqlx::query("UPDATE upload_sessions SET received_size = $2, hash_state = $3 WHERE id = $1")
        .bind(id)
        .bind(end)
        .bind(&row.hash_state)
        .execute(&mut *tx)
        .await?;

    if end == row.expected_size {
        complete_locked(state, tx, &row).await?;
    } else {
        tx.commit().await?;
    }
    Ok(offset_answer(StatusCode::NO_CONTENT, end))
}

// ---------------------------------------------------------------------------------------------------------------------
// Head
// ---------------------------------------------------------------------------------------------------------------------

/// `HEAD /api/v1/uploads/{id}` (a device, `can_upload`): `200` with `Upload-Offset`, `Upload-Length` and
/// `Cache-Control: no-store`. See the module docs for uploads that are not open.
pub async fn head(
    State(state): State<AppState>,
    device: RequireDevice<CanUpload>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_upload_id(&id)?;
    let row: UploadRow = sqlx::query_as(concat!(
        "SELECT ",
        upload_columns!(),
        " FROM upload_sessions WHERE id = $1 AND user_id = $2"
    ))
    .bind(id)
    .bind(device.user.id)
    .fetch_optional(state.db())
    .await?
    .ok_or(ApiError::NotFound)?;
    match row.status()? {
        UploadStatus::Open if row.past_expiry => {
            return Err(ApiError::UploadsNotOpen {
                status: UploadStatus::Expired,
            });
        }
        UploadStatus::Open | UploadStatus::Completed => {}
        status @ (UploadStatus::Failed | UploadStatus::Expired) => {
            return Err(ApiError::UploadsNotOpen { status });
        }
    }
    let mut response = offset_answer(StatusCode::OK, row.received_size);
    let headers = response.headers_mut();
    headers.insert(
        UPLOAD_LENGTH_HEADER,
        HeaderValue::from(bytes(row.expected_size)),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

// ---------------------------------------------------------------------------------------------------------------------
// Complete
// ---------------------------------------------------------------------------------------------------------------------

/// `POST /api/v1/uploads/{id}/complete` (a device, `can_upload`): `200 { blob_id }`; idempotent. The body is ignored.
pub async fn complete(
    State(state): State<AppState>,
    device: RequireDevice<CanUpload>,
    Path(id): Path<String>,
) -> Result<Json<UploadCompleteResponse>, ApiError> {
    let id = parse_upload_id(&id)?;
    let mut tx = state.db().begin().await?;
    let row = lock_upload(&mut tx, id, device.user.id).await?;
    let tx = match check_open(&state, tx, &row).await? {
        Ok(tx) => tx,
        Err(blob_id) => return Ok(Json(UploadCompleteResponse { blob_id })),
    };
    if row.received_size != row.expected_size {
        return Err(ApiError::UploadsOffsetMismatch {
            offset: bytes(row.received_size),
        });
    }
    let blob_id = complete_locked(&state, tx, &row).await?;
    Ok(Json(UploadCompleteResponse { blob_id }))
}

/// Completes the locked, open upload `row`, which has all its bytes ([ADR 0061] § Completing): the hash check, the
/// quota check, then the blob. Commits the transaction, also when the upload fails.
///
/// [ADR 0061]: ../../../../docs/decisions/0061-uploads-the-blob-store-and-quotas.md
async fn complete_locked(
    state: &AppState,
    mut tx: Transaction<'static, Postgres>,
    row: &UploadRow,
) -> Result<Uuid, ApiError> {
    let blobs = state.blobs().as_ref();
    let digest = finish_hash_state(&row.hash_state)?;
    if digest.as_str() != row.expected_sha256 {
        fail(state, tx, row.id).await?;
        return Err(ApiError::UploadsHashMismatch);
    }
    // The file must hold exactly the bytes that were hashed ([ADR 0066] § L2).
    let file_len = match blobs.temp_len(row.id).await {
        Ok(len) => Some(len),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(ApiError::internal(error)),
    };
    if file_len != Some(bytes(row.expected_size)) {
        tracing::error!(
            upload = %row.id,
            ?file_len,
            expected = row.expected_size,
            "the temp file of a complete upload has the wrong length; the upload fails"
        );
        fail(state, tx, row.id).await?;
        return Err(ApiError::UploadsHashMismatch);
    }

    let quota: Option<i64> = sqlx::query_scalar(LOCK_USER)
        .bind(row.user_id)
        .fetch_one(&mut *tx)
        .await?;
    if let Some(quota) = quota {
        let has_blob: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM blobs WHERE user_id = $1 AND sha256 = $2::bpchar)",
        )
        .bind(row.user_id)
        .bind(&row.expected_sha256)
        .fetch_one(&mut *tx)
        .await?;
        if !has_blob {
            let used = used_bytes(&mut tx, row.user_id).await?;
            // This upload is still open, so `reserved` holds its size once.
            let (_, reserved): (i64, i64) = sqlx::query_as(OPEN_UPLOADS)
                .bind(row.user_id)
                .fetch_one(&mut *tx)
                .await?;
            if used.saturating_add(reserved) > quota {
                fail(state, tx, row.id).await?;
                return Err(ApiError::StorageQuotaExceeded(QuotaExceededDetails {
                    quota_bytes: bytes(quota),
                    used_bytes: bytes(used),
                    reserved_bytes: bytes(reserved),
                }));
            }
        }
    }

    let stored = store_blob(
        &mut tx,
        blobs,
        row.user_id,
        &row.expected_sha256,
        row.expected_size,
        row.id,
    )
    .await?;
    sqlx::query(
        "UPDATE upload_sessions SET status = 'completed', blob_id = $2, received_size = expected_size
         WHERE id = $1",
    )
    .bind(row.id)
    .bind(stored.blob_id)
    .execute(&mut *tx)
    .await?;
    commit_stored(tx, blobs, &stored, row.id).await?;
    Ok(stored.blob_id)
}

/// Marks the upload `failed`, commits, and deletes its temp file.
async fn fail(
    state: &AppState,
    mut tx: Transaction<'static, Postgres>,
    id: Uuid,
) -> Result<(), ApiError> {
    sqlx::query("UPDATE upload_sessions SET status = 'failed' WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    delete_temp_logged(state.blobs().as_ref(), id).await;
    Ok(())
}

/// The outcome of [`store_blob`].
struct StoredBlob {
    blob_id: Uuid,
    /// The storage key of the file that this call promoted; `None` when the user had the blob already.
    promoted: Option<Uuid>,
}

/// Inserts the blob row of a verified temp file and promotes the file, in the transaction. When the user stored the
/// same hash meanwhile, the existing row wins (its `unreferenced_since`, when set, becomes now, as for any client
/// that learns that a blob exists) and nothing is promoted. The insert waits for a concurrent insert of the same
/// hash, so of two completions one stores the blob and the other points at it.
async fn store_blob(
    conn: &mut PgConnection,
    blobs: &dyn BlobStore,
    user_id: Uuid,
    sha256: &str,
    size: i64,
    temp_id: Uuid,
) -> Result<StoredBlob, ApiError> {
    let storage_key = Uuid::new_v4();
    let (blob_id, stored_key): (Uuid, Uuid) = sqlx::query_as(
        "INSERT INTO blobs (id, user_id, sha256, size, storage_key, unreferenced_since, created_at)
         VALUES ($1, $2, $3, $4, $5, now(), now())
         ON CONFLICT (user_id, sha256) DO UPDATE
             SET unreferenced_since = CASE WHEN blobs.unreferenced_since IS NULL THEN NULL ELSE now() END
         RETURNING id, storage_key",
    )
    .bind(Uuid::now_v7())
    .bind(user_id)
    .bind(sha256)
    .bind(size)
    .bind(storage_key)
    .fetch_one(&mut *conn)
    .await?;
    if stored_key != storage_key {
        return Ok(StoredBlob {
            blob_id,
            promoted: None,
        });
    }
    blobs
        .promote(temp_id, storage_key)
        .await
        .map_err(ApiError::internal)?;
    Ok(StoredBlob {
        blob_id,
        promoted: Some(storage_key),
    })
}

/// Commits a [`store_blob`]; after a commit that pointed at an existing blob, the temp file is deleted. A failed
/// commit keeps the promoted file ([ADR 0066] § L1): the commit may have been applied, and a row without a file would
/// lose a save. Without a row, the orphan sweep removes the file a day later.
///
/// [ADR 0066]: ../../../../docs/decisions/0066-s1-security-review-decisions.md
async fn commit_stored(
    tx: Transaction<'static, Postgres>,
    blobs: &dyn BlobStore,
    stored: &StoredBlob,
    temp_id: Uuid,
) -> Result<(), ApiError> {
    if let Err(error) = tx.commit().await {
        if let Some(key) = stored.promoted {
            tracing::warn!(
                storage_key = %key,
                "a commit after a promotion failed; the blob file stays for the orphan sweep"
            );
        }
        return Err(error.into());
    }
    if stored.promoted.is_none() {
        delete_temp_logged(blobs, temp_id).await;
    }
    Ok(())
}

/// Deletes a temp file; a failure is logged, and the orphan sweep removes the file later ([ADR 0062]).
///
/// [ADR 0062]: ../../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md
async fn delete_temp_logged(blobs: &dyn BlobStore, id: Uuid) {
    if let Err(error) = blobs.delete_temp(id).await {
        tracing::warn!(upload = %id, error = format!("{error:#}"), "cannot delete the temp file of an upload");
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// blobs:check
// ---------------------------------------------------------------------------------------------------------------------

/// The body of `POST /api/v1/blobs:check`, with the hashes as text, so that a bad one gets its own field code.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckBody {
    hashes: Vec<String>,
}

/// `POST /api/v1/blobs:check` (a device, `can_upload`): at most [`BLOBS_CHECK_MAX_HASHES`] hashes (more is
/// `422 validation.failed` with `{ hashes: validation.out_of_range }`); `missing` has each hash that the user has no
/// blob for once, in the order of the request. Every blob found gets its `unreferenced_since` refreshed when it is set
/// ([ADR 0062] § Blob GC).
///
/// [ADR 0062]: ../../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md
pub async fn check(
    State(state): State<AppState>,
    device: RequireDevice<CanUpload>,
    ApiJson(body): ApiJson<CheckBody>,
) -> Result<Json<BlobsCheckResponse>, ApiError> {
    if body.hashes.len() > BLOBS_CHECK_MAX_HASHES {
        return Err(ApiError::field("hashes", FieldError::OutOfRange));
    }
    let mut seen = HashSet::new();
    let mut hashes = Vec::new();
    for text in &body.hashes {
        let hash = parse_sha256("hashes", text)?;
        if seen.insert(hash.clone()) {
            hashes.push(hash);
        }
    }
    let texts: Vec<String> = hashes.iter().map(|hash| hash.as_str().to_owned()).collect();
    let found: HashSet<String> = existing_blobs(state.db(), device.user.id, &texts)
        .await?
        .into_iter()
        .map(|(_, sha256)| sha256)
        .collect();
    let missing = hashes
        .into_iter()
        .filter(|hash| !found.contains(hash.as_str()))
        .collect();
    Ok(Json(BlobsCheckResponse { missing }))
}

#[cfg(test)]
mod tests {
    use std::{
        pin::Pin,
        task::{Context, Poll},
        time::Duration,
    };

    use tower_http::timeout::TimeoutBody;

    use super::*;
    use crate::hardening::REQUEST_BODY_TIMEOUT;

    /// A body that never sends anything.
    struct Silent;

    impl http_body::Body for Silent {
        type Data = Bytes;
        type Error = std::convert::Infallible;

        fn poll_frame(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
            Poll::Pending
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_chunk_is_a_timeout() {
        let start = tokio::time::Instant::now();
        let body = Body::new(TimeoutBody::new(REQUEST_BODY_TIMEOUT, Silent));
        assert!(matches!(read_chunk(body).await, Err(ApiError::Timeout)));
        assert_eq!(start.elapsed(), Duration::from_secs(10));
    }

    #[tokio::test]
    async fn a_chunk_over_the_chunk_size_is_too_large() {
        let chunk = vec![7u8; UPLOAD_CHUNK_LIMIT];
        assert_eq!(read_chunk(Body::from(chunk.clone())).await.unwrap(), chunk);
        let over = vec![7u8; UPLOAD_CHUNK_LIMIT + 1];
        assert!(matches!(
            read_chunk(Body::from(over)).await,
            Err(ApiError::TooLarge)
        ));
    }

    #[test]
    fn the_chunk_content_type_ignores_case_and_parameters() {
        let headers = |value: &'static str| {
            let mut map = HeaderMap::new();
            map.insert(header::CONTENT_TYPE, HeaderValue::from_static(value));
            map
        };
        assert!(is_chunk_content_type(&headers(
            "application/offset+octet-stream"
        )));
        assert!(is_chunk_content_type(&headers(
            "Application/Offset+Octet-Stream ; q=1"
        )));
        assert!(!is_chunk_content_type(&headers("application/octet-stream")));
        assert!(!is_chunk_content_type(&headers(
            "application/offset+octet-streamx"
        )));
        assert!(!is_chunk_content_type(&HeaderMap::new()));
    }
}
