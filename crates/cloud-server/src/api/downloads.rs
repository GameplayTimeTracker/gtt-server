//! The downloads of [ADR 0063]: a single blob, and a snapshot as a zip. The body channel, the zip writer, `Range`
//! parsing and the headers are in [`crate::downloads`].
//!
//! - `GET /api/v1/blobs/{id}` ([`blob`]): the session, or a device with `can_download`. The caller's blob, whole or one
//!   `Range`; another user's blob and a malformed ID are `404`. `200` (or `206` with `Content-Range`) with
//!   `Content-Length`, `Accept-Ranges: bytes` and an `ETag` that is the quoted SHA-256; a range outside the file is
//!   `416 request.range_not_satisfiable` with `Content-Range: bytes */<size>`.
//!   A user who runs [`crate::downloads::BLOBS_PER_USER`] blob downloads on this replica gets `429 rate_limited` with
//!   `Retry-After: 5` ([ADR 0066]); the slot is taken before the database is read and lives in the producer task, so
//!   a client that reads nothing frees it at the stall timeout.
//! - `GET /api/v1/snapshots/{id}/archive` ([`archive`]): the session, or a device with `can_download`. The caller's
//!   live snapshot (one in the trash, or of a deleted user game, is `404`) as a zip, chunked. A user who runs
//!   [`crate::downloads::ARCHIVES_PER_USER`] archive downloads on this replica gets `429 rate_limited` with
//!   `Retry-After: 5`; the slot is taken before the database is read, so a refused request costs nothing.
//!
//! Both read the database before the response head, within the 30 s request limit (the blob route also opens its
//! file then); the body then streams with the stall timeout ([`crate::hardening::DOWNLOAD_STALL_TIMEOUT`]).
//!
//! Choices that the ADRs leave open:
//!
//! - **Ownership is the only rule for a blob.** A blob that no live snapshot references (only snapshots in the trash,
//!   or none, until GC deletes it) still downloads for its owner: the user can only know its ID from their own
//!   manifests, and the bytes are theirs. A restore from the trash needs exactly this.
//! - A blob file that is missing, or whose length differs from the row, before the head is a `500` (and a log line):
//!   the row says the file exists, so this is a fault of the server, not a missing resource.
//! - The manifest of an archive is read in one `REPEATABLE READ` transaction, as in [`super::snapshots::manifest`].
//!   The game's display name and the snapshot's time (`created_at`, the desktop's time, in UTC) name the file.
//!
//! [ADR 0063]: ../../../../docs/decisions/0063-downloads-the-streamed-zip-range-and-headers.md
//! [ADR 0066]: ../../../../docs/decisions/0066-s1-security-review-decisions.md

use axum::{
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use sqlx::PgConnection;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    AppState,
    auth::AuthAnyDownload,
    downloads::{
        ARCHIVE_RETRY_AFTER_SECS, ArchiveFile, DownloadSlot, RangeRequest, archive_body,
        archive_filenames, blob_body, content_disposition, download_headers, parse_range,
    },
    error::ApiError,
    hardening::DOWNLOAD_STALL_TIMEOUT,
};

/// A path ID; a malformed one is `404`.
fn parse_id(id: &str) -> Result<Uuid, ApiError> {
    Uuid::try_parse(id).map_err(|_| ApiError::NotFound)
}

/// A database byte count (never below 0, by the columns' `CHECK`s) as `u64`.
fn bytes(value: i64) -> Result<u64, ApiError> {
    u64::try_from(value).map_err(ApiError::internal)
}

/// `GET /api/v1/blobs/{id}` (either, `can_download` for a device). See the module docs.
pub async fn blob(
    State(state): State<AppState>,
    caller: AuthAnyDownload,
    Path(id): Path<String>,
    request_headers: HeaderMap,
) -> Result<Response, ApiError> {
    let blob_id = parse_id(&id)?;
    let slot = state
        .blob_download_slots()
        .try_acquire(caller.user().id)
        .ok_or(ApiError::RateLimited {
            retry_after_secs: ARCHIVE_RETRY_AFTER_SECS,
        })?;
    let (sha256, size, storage_key): (String, i64, Uuid) = sqlx::query_as(
        "SELECT sha256::text, size, storage_key FROM blobs WHERE id = $1 AND user_id = $2",
    )
    .bind(blob_id)
    .bind(caller.user().id)
    .fetch_optional(state.db())
    .await?
    .ok_or(ApiError::NotFound)?;
    let size = bytes(size)?;

    let (status, start, len) = match parse_range(&request_headers, size) {
        RangeRequest::Full => (StatusCode::OK, 0, size),
        RangeRequest::Partial { start, len } => (StatusCode::PARTIAL_CONTENT, start, len),
        RangeRequest::Unsatisfiable => return Err(ApiError::RangeNotSatisfiable { size }),
    };
    let read = state
        .blobs()
        .open_blob(storage_key, start, Some(len))
        .await
        .map_err(|error| {
            ApiError::internal(
                anyhow::Error::new(error)
                    .context(format!("open the file of blob {blob_id} for a download")),
            )
        })?;
    if read.len != size {
        return Err(ApiError::internal(anyhow::anyhow!(
            "the file of blob {blob_id} has {} bytes, its row says {size}",
            read.len
        )));
    }

    let mut headers = download_headers(
        "application/octet-stream",
        content_disposition(&sha256, &sha256),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(
        header::ETAG,
        HeaderValue::try_from(format!("\"{sha256}\"")).map_err(ApiError::internal)?,
    );
    if status == StatusCode::PARTIAL_CONTENT {
        let end = start + len - 1;
        headers.insert(
            header::CONTENT_RANGE,
            HeaderValue::try_from(format!("bytes {start}-{end}/{size}"))
                .map_err(ApiError::internal)?,
        );
    }
    let body = blob_body(DOWNLOAD_STALL_TIMEOUT, read.reader, len, slot, blob_id);
    Ok((status, headers, body).into_response())
}

/// `GET /api/v1/snapshots/{id}/archive` (either, `can_download` for a device). See the module docs.
pub async fn archive(
    State(state): State<AppState>,
    caller: AuthAnyDownload,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let snapshot_id = parse_id(&id)?;
    let user_id = caller.user().id;
    let slot = state
        .download_slots()
        .try_acquire(user_id)
        .ok_or(ApiError::RateLimited {
            retry_after_secs: ARCHIVE_RETRY_AFTER_SECS,
        })?;

    let mut tx = state.db().begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let (game, created_at): (String, OffsetDateTime) = sqlx::query_as(
        "SELECT ug.display_name, s.client_created_at
         FROM save_snapshots s JOIN user_games ug ON ug.id = s.user_game_id AND ug.deleted_at IS NULL
         WHERE s.id = $1 AND s.user_id = $2 AND s.deleted_at IS NULL",
    )
    .bind(snapshot_id)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ApiError::NotFound)?;
    let files = archive_files(&mut tx, snapshot_id).await?;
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

/// The files of a snapshot for its archive, ordered by path (byte order). The caller reads them in the
/// `REPEATABLE READ` transaction that found the snapshot.
pub(crate) async fn archive_files(
    conn: &mut PgConnection,
    snapshot_id: Uuid,
) -> Result<Vec<ArchiveFile>, ApiError> {
    sqlx::query_as::<_, (String, OffsetDateTime, Uuid, i64, Uuid)>(
        "SELECT e.path, e.mtime, e.blob_id, b.size, b.storage_key
         FROM save_snapshot_entries e JOIN blobs b ON b.id = e.blob_id
         WHERE e.snapshot_id = $1
         ORDER BY e.path COLLATE \"C\"",
    )
    .bind(snapshot_id)
    .fetch_all(conn)
    .await?
    .into_iter()
    .map(|(path, mtime, blob_id, size, storage_key)| {
        Ok(ArchiveFile {
            path,
            blob_id,
            storage_key,
            size: bytes(size)?,
            mtime,
        })
    })
    .collect()
}

/// The `200` of an archive download: the headers of [ADR 0063] with the file name from the game's display name and
/// the snapshot's time (`created_at`, the desktop's time), and the streamed zip, which holds `slot` until it ends.
///
/// [ADR 0063]: ../../../../docs/decisions/0063-downloads-the-streamed-zip-range-and-headers.md
pub(crate) fn archive_response(
    state: &AppState,
    game: &str,
    created_at: OffsetDateTime,
    files: Vec<ArchiveFile>,
    slot: DownloadSlot,
    snapshot_id: Uuid,
) -> Response {
    let (fallback, name) = archive_filenames(game, created_at);
    let headers = download_headers("application/zip", content_disposition(&fallback, &name));
    let body = archive_body(
        DOWNLOAD_STALL_TIMEOUT,
        state.blobs().clone(),
        files,
        slot,
        snapshot_id,
    );
    (StatusCode::OK, headers, body).into_response()
}
