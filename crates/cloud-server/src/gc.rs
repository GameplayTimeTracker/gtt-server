//! The trash purge, blob GC, the orphan sweep and the cleanup of expired admin unlocks ([ADR 0062] § The trash,
//! § Blob GC, § Jobs).
//!
//! # The purge
//!
//! [`purge_snapshots`] deletes snapshots for good, in the caller's transaction: the `:purge` route and the purge job
//! ([`purge_expired`]) share it. The entries go with their snapshot (`ON DELETE CASCADE`). Then each blob of the purged
//! snapshots that no remaining entry references and that is not a profile picture gets `unreferenced_since = now()`,
//! unless it has one already (so a blob that waits for GC keeps its time). The update's `NOT EXISTS` sees only what was
//! committed when it started: a commit that references the blob at the same time can leave a referenced blob marked.
//! GC clears such a mark (below), as [ADR 0062] accepts.
//!
//! # Blob GC
//!
//! [`collect_garbage`] works in batches of [`BATCH`], one transaction each:
//!
//! 1. [`lock_candidates`]: the blobs whose `unreferenced_since` is older than the grace period (24 h in production),
//!    `FOR UPDATE SKIP LOCKED`. A blob that a snapshot commit has locked is skipped; a commit that comes later waits
//!    for this transaction.
//! 2. [`delete_unreferenced`], with new statements in the same transaction (so they see every commit that finished
//!    before the lock): a candidate that an entry or a profile picture references gets `unreferenced_since = NULL`;
//!    for the others, the upload rows that point at them (`completed` ones; `upload_sessions.blob_id` is NO ACTION)
//!    are deleted, then the blob rows.
//! 3. After the commit, the files are deleted ([`BlobStore::delete_blob`]); a missing file is fine, and a file that
//!    cannot be deleted is logged and left to the orphan sweep.
//!
//! A commit that waited for step 1 finds no row and answers `snapshots.missing_blobs`.
//!
//! # The orphan sweep
//!
//! [`sweep_orphans`]: blob files without a `blobs` row (by storage key) and temp files without an `open` upload (by
//! upload ID), modified longer ago than the minimum age (24 h in production), are deleted.
//!
//! [ADR 0062]: ../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md

use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, SystemTime},
};

use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::{BlobStore, jobs};

/// Rows per transaction of the purge job and of GC, and IDs per query of the sweep.
pub const BATCH: i64 = 100;

/// GC's grace period and the sweep's minimum age: 24 hours ([ADR 0062]).
///
/// [ADR 0062]: ../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md
pub const GRACE: Duration = Duration::from_secs(24 * 60 * 60);

/// A duration as seconds for `make_interval(secs => …)`.
fn seconds(duration: Duration) -> f64 {
    duration.as_secs_f64()
}

// ---------------------------------------------------------------------------------------------------------------------
// The purge
// ---------------------------------------------------------------------------------------------------------------------

/// Deletes these snapshots for good, in the caller's transaction, and marks the blobs that lost their last reference.
/// See the module docs. Returns the number of snapshots deleted.
///
/// # Errors
///
/// A database error.
pub async fn purge_snapshots(
    conn: &mut PgConnection,
    snapshot_ids: &[Uuid],
) -> Result<u64, sqlx::Error> {
    if snapshot_ids.is_empty() {
        return Ok(0);
    }
    let blob_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT blob_id FROM save_snapshot_entries WHERE snapshot_id = ANY($1)",
    )
    .bind(snapshot_ids)
    .fetch_all(&mut *conn)
    .await?;
    let deleted = sqlx::query("DELETE FROM save_snapshots WHERE id = ANY($1)")
        .bind(snapshot_ids)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    if !blob_ids.is_empty() {
        sqlx::query(
            "UPDATE blobs b SET unreferenced_since = now()
             WHERE b.id = ANY($1) AND b.unreferenced_since IS NULL
               AND NOT EXISTS (SELECT 1 FROM save_snapshot_entries e WHERE e.blob_id = b.id)
               AND NOT EXISTS (SELECT 1 FROM users u WHERE u.profile_picture_blob_id = b.id)",
        )
        .bind(&blob_ids)
        .execute(&mut *conn)
        .await?;
    }
    Ok(deleted)
}

/// The purge job: deletes the snapshots whose `deleted_at` is older than `trash_days`, [`BATCH`] per transaction.
/// Returns the number deleted.
///
/// # Errors
///
/// A database error; the batches committed before it stay.
pub async fn purge_expired(pool: &PgPool, trash_days: u32) -> Result<u64, sqlx::Error> {
    let days = i32::try_from(trash_days).unwrap_or(i32::MAX);
    let mut total = 0;
    loop {
        let mut tx = pool.begin().await?;
        // `FOR UPDATE` checks `deleted_at` again on a row that an undelete changed meanwhile.
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM save_snapshots
             WHERE deleted_at < now() - make_interval(days => $1)
             ORDER BY deleted_at, id
             LIMIT $2
             FOR UPDATE SKIP LOCKED",
        )
        .bind(days)
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await?;
        total += purge_snapshots(&mut tx, &ids).await?;
        tx.commit().await?;
        if (ids.len() as i64) < BATCH {
            return Ok(total);
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Blob GC
// ---------------------------------------------------------------------------------------------------------------------

/// A blob that GC locked: its ID and the name of its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GcCandidate {
    pub id: Uuid,
    pub storage_key: Uuid,
}

/// Step 1 of GC, in the caller's transaction: locks at most `limit` blobs whose `unreferenced_since` is older than
/// `grace`, skipping locked ones. See the module docs.
///
/// # Errors
///
/// A database error.
pub async fn lock_candidates(
    conn: &mut PgConnection,
    grace: Duration,
    limit: i64,
) -> Result<Vec<GcCandidate>, sqlx::Error> {
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT id, storage_key FROM blobs
         WHERE unreferenced_since < now() - make_interval(secs => $1)
         ORDER BY unreferenced_since, id
         LIMIT $2
         FOR UPDATE SKIP LOCKED",
    )
    .bind(seconds(grace))
    .bind(limit)
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, storage_key)| GcCandidate { id, storage_key })
        .collect())
}

/// What step 2 of GC did with its candidates.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GcOutcome {
    /// The storage keys of the deleted blob rows: their files go after the commit.
    pub deleted: Vec<Uuid>,
    /// Candidates that turned out to be referenced; their mark is cleared.
    pub cleared: Vec<Uuid>,
}

/// Step 2 of GC, in the transaction of [`lock_candidates`]: checks the references again, clears the mark of the
/// referenced candidates, and deletes the others with their upload rows. See the module docs.
///
/// # Errors
///
/// A database error.
pub async fn delete_unreferenced(
    conn: &mut PgConnection,
    candidates: &[GcCandidate],
) -> Result<GcOutcome, sqlx::Error> {
    if candidates.is_empty() {
        return Ok(GcOutcome::default());
    }
    let ids: Vec<Uuid> = candidates.iter().map(|candidate| candidate.id).collect();
    let cleared: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE blobs b SET unreferenced_since = NULL
         WHERE b.id = ANY($1)
           AND (EXISTS (SELECT 1 FROM save_snapshot_entries e WHERE e.blob_id = b.id)
                OR EXISTS (SELECT 1 FROM users u WHERE u.profile_picture_blob_id = b.id))
         RETURNING b.id",
    )
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await?;
    let cleared_set: HashSet<Uuid> = cleared.iter().copied().collect();
    let doomed: Vec<Uuid> = ids
        .into_iter()
        .filter(|id| !cleared_set.contains(id))
        .collect();
    if doomed.is_empty() {
        return Ok(GcOutcome {
            deleted: Vec::new(),
            cleared,
        });
    }
    // Only completed uploads carry a `blob_id` (`upload_sessions_completed_has_blob`); any row that points at a doomed
    // blob would block its delete.
    sqlx::query("DELETE FROM upload_sessions WHERE blob_id = ANY($1)")
        .bind(&doomed)
        .execute(&mut *conn)
        .await?;
    let deleted: Vec<Uuid> =
        sqlx::query_scalar("DELETE FROM blobs WHERE id = ANY($1) RETURNING storage_key")
            .bind(&doomed)
            .fetch_all(&mut *conn)
            .await?;
    Ok(GcOutcome { deleted, cleared })
}

/// Step 3 of GC: deletes the files of blobs whose rows are gone. A missing file is fine; a failure is logged and
/// left to the orphan sweep. Returns the number of files deleted.
pub async fn delete_files(store: &dyn BlobStore, storage_keys: &[Uuid]) -> u64 {
    let mut deleted = 0;
    for &key in storage_keys {
        match store.delete_blob(key).await {
            Ok(true) => deleted += 1,
            Ok(false) => {}
            Err(error) => tracing::warn!(
                storage_key = %key,
                error = format!("{error:#}"),
                "cannot delete the file of a collected blob"
            ),
        }
    }
    deleted
}

/// What one run of [`collect_garbage`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GcReport {
    /// Blob rows deleted.
    pub deleted: u64,
    /// Candidates that were referenced after all; their mark was cleared.
    pub cleared: u64,
}

/// One run of blob GC: [`lock_candidates`], [`delete_unreferenced`], commit, [`delete_files`], [`BATCH`] blobs at a
/// time until no candidate is left. `grace` is 24 hours in production ([`GRACE`]).
///
/// # Errors
///
/// A database error; the batches committed before it stay.
pub async fn collect_garbage(
    pool: &PgPool,
    store: &dyn BlobStore,
    grace: Duration,
) -> Result<GcReport, sqlx::Error> {
    let mut report = GcReport::default();
    loop {
        let mut tx = pool.begin().await?;
        let candidates = lock_candidates(&mut tx, grace, BATCH).await?;
        let outcome = delete_unreferenced(&mut tx, &candidates).await?;
        tx.commit().await?;
        delete_files(store, &outcome.deleted).await;
        report.deleted += outcome.deleted.len() as u64;
        report.cleared += outcome.cleared.len() as u64;
        if (candidates.len() as i64) < BATCH {
            return Ok(report);
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The orphan sweep
// ---------------------------------------------------------------------------------------------------------------------

/// What one run of [`sweep_orphans`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// Blob files without a row, deleted.
    pub blobs: u64,
    /// Temp files without an open upload, deleted.
    pub temps: u64,
}

/// The IDs among `ids` that `sql` (`… WHERE <column> = ANY($1)`) answers, [`BATCH`] per query.
async fn known(
    pool: &PgPool,
    sql: &'static str,
    ids: &[Uuid],
) -> Result<HashSet<Uuid>, sqlx::Error> {
    let mut found = HashSet::new();
    for chunk in ids.chunks(usize::try_from(BATCH).unwrap_or(100)) {
        let rows: Vec<Uuid> = sqlx::query_scalar(sql).bind(chunk).fetch_all(pool).await?;
        found.extend(rows);
    }
    Ok(found)
}

/// The orphan sweep: deletes blob files that have no `blobs` row and temp files that have no `open` upload, when they
/// were modified more than `min_age` ago (24 hours in production, [`GRACE`]). See the module docs.
///
/// # Errors
///
/// A database error or a failed folder listing. A file that cannot be deleted is logged and counted out.
pub async fn sweep_orphans(
    pool: &PgPool,
    store: &dyn BlobStore,
    min_age: Duration,
) -> anyhow::Result<SweepReport> {
    let cutoff = SystemTime::now()
        .checked_sub(min_age)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut report = SweepReport::default();

    let old_blobs: Vec<Uuid> = store
        .list_blobs()
        .await?
        .into_iter()
        .filter(|file| file.modified < cutoff)
        .map(|file| file.id)
        .collect();
    let with_row = known(
        pool,
        "SELECT storage_key FROM blobs WHERE storage_key = ANY($1)",
        &old_blobs,
    )
    .await?;
    for key in old_blobs.into_iter().filter(|key| !with_row.contains(key)) {
        match store.delete_blob(key).await {
            Ok(true) => report.blobs += 1,
            Ok(false) => {}
            Err(error) => tracing::warn!(
                storage_key = %key,
                error = format!("{error:#}"),
                "cannot delete an orphan blob file"
            ),
        }
    }

    let old_temps: Vec<Uuid> = store
        .list_temps()
        .await?
        .into_iter()
        .filter(|file| file.modified < cutoff)
        .map(|file| file.id)
        .collect();
    let open = known(
        pool,
        "SELECT id FROM upload_sessions WHERE id = ANY($1) AND status = 'open'",
        &old_temps,
    )
    .await?;
    for id in old_temps.into_iter().filter(|id| !open.contains(id)) {
        match store.delete_temp(id).await {
            Ok(true) => report.temps += 1,
            Ok(false) => {}
            Err(error) => tracing::warn!(
                upload = %id,
                error = format!("{error:#}"),
                "cannot delete an orphan temp file"
            ),
        }
    }
    Ok(report)
}

// ---------------------------------------------------------------------------------------------------------------------
// Admin unlocks
// ---------------------------------------------------------------------------------------------------------------------

/// Deletes the admin save unlocks that expired more than a day ago. Returns the count.
///
/// # Errors
///
/// A database error.
pub async fn delete_expired_unlocks(pool: &PgPool) -> Result<u64, sqlx::Error> {
    Ok(
        sqlx::query("DELETE FROM admin_save_unlocks WHERE expires_at < now() - interval '1 day'")
            .execute(pool)
            .await?
            .rows_affected(),
    )
}

// ---------------------------------------------------------------------------------------------------------------------
// Jobs
// ---------------------------------------------------------------------------------------------------------------------

/// One run of the hourly job: the trash purge, then blob GC with the 24-hour grace period.
///
/// # Errors
///
/// A database error of either step; GC does not run after a failed purge.
pub async fn purge_and_collect(
    pool: &PgPool,
    store: &dyn BlobStore,
    trash_days: u32,
) -> anyhow::Result<(u64, GcReport)> {
    let purged = purge_expired(pool, trash_days).await?;
    let gc = collect_garbage(pool, store, GRACE).await?;
    Ok((purged, gc))
}

/// Starts the hourly trash purge and blob GC ([`jobs::TRASH_PURGE_AND_GC`]).
pub fn spawn_purge_and_gc(
    pool: PgPool,
    store: Arc<dyn BlobStore>,
    trash_days: u32,
) -> tokio::task::JoinHandle<()> {
    let job_pool = pool.clone();
    jobs::spawn(pool, jobs::TRASH_PURGE_AND_GC, move || {
        let pool = job_pool.clone();
        let store = store.clone();
        async move {
            let (purged, gc) = purge_and_collect(&pool, store.as_ref(), trash_days).await?;
            tracing::debug!(
                purged,
                deleted_blobs = gc.deleted,
                cleared_blobs = gc.cleared,
                "purged the trash and collected blobs"
            );
            Ok(())
        }
    })
}

/// Starts the daily orphan sweep ([`jobs::ORPHAN_SWEEP`]).
pub fn spawn_orphan_sweep(pool: PgPool, store: Arc<dyn BlobStore>) -> tokio::task::JoinHandle<()> {
    let job_pool = pool.clone();
    jobs::spawn(pool, jobs::ORPHAN_SWEEP, move || {
        let pool = job_pool.clone();
        let store = store.clone();
        async move {
            let report = sweep_orphans(&pool, store.as_ref(), GRACE).await?;
            tracing::info!(
                blobs = report.blobs,
                temps = report.temps,
                "swept orphan files"
            );
            Ok(())
        }
    })
}

/// Starts the cleanup of expired admin unlocks ([`jobs::ADMIN_UNLOCK_CLEANUP`]).
pub fn spawn_unlock_cleanup(pool: PgPool) -> tokio::task::JoinHandle<()> {
    let job_pool = pool.clone();
    jobs::spawn(pool, jobs::ADMIN_UNLOCK_CLEANUP, move || {
        let pool = job_pool.clone();
        async move {
            let deleted = delete_expired_unlocks(&pool).await?;
            tracing::debug!(deleted, "deleted expired admin unlocks");
            Ok(())
        }
    })
}
