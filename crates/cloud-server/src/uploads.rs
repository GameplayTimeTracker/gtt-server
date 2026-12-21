//! The parts of the resumable uploads ([ADR 0061]) that are not HTTP: the limits of the chunk slots
//! ([`crate::slots`]), the SHA-256 state that lives in `upload_sessions.hash_state`, and the upload expiry job. The
//! routes are in [`crate::api::uploads`].
//!
//! [ADR 0061]: ../../../docs/decisions/0061-uploads-the-blob-store-and-quotas.md

use std::{sync::Arc, time::Duration};

use protocol::Sha256;
use sha2::{
    Digest,
    digest::common::hazmat::{SerializableState, SerializedState},
};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{BlobStore, jobs};

/// The chunk slots of one replica ([ADR 0061] § Appending a chunk): at most 32 chunks in memory at once.
///
/// [ADR 0061]: ../../../docs/decisions/0061-uploads-the-blob-store-and-quotas.md
pub const CHUNK_SLOTS: usize = 32;
/// The chunk slots one user may hold at once, on one replica.
pub const CHUNK_SLOTS_PER_USER: usize = 4;
/// How long a `PATCH` waits for a slot before `503 uploads.busy`.
pub const CHUNK_SLOT_WAIT: Duration = Duration::from_secs(5);

/// How long the rows of finished uploads (`completed`, `failed`, `expired`) stay, counted from their creation: 7 days.
/// A desktop whose answer was lost can ask `/complete` again in that time.
pub const FINISHED_UPLOAD_ROWS_KEPT_DAYS: i32 = 7;

// ---------------------------------------------------------------------------------------------------------------------
// The hash state
// ---------------------------------------------------------------------------------------------------------------------

/// The SHA-256 engine. Its state serializes with `digest`'s [`SerializableState`] (the core's state and the partial
/// block), so the state after any number of bytes can be stored in Postgres and resumed by any replica.
type Engine = sha2::Sha256;

/// The serialized state of a SHA-256 that has seen no bytes: a new upload's `hash_state`.
pub fn new_hash_state() -> Vec<u8> {
    Engine::new().serialize().to_vec()
}

fn load(state: &[u8]) -> anyhow::Result<Engine> {
    let serialized = SerializedState::<Engine>::try_from(state)
        .map_err(|_| anyhow::anyhow!("a stored hash state has {} bytes", state.len()))?;
    Engine::deserialize(&serialized).map_err(|_| anyhow::anyhow!("a stored hash state is corrupt"))
}

/// Feeds `chunk` to the stored `state` and returns the new state.
pub fn update_hash_state(state: &[u8], chunk: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut engine = load(state)?;
    engine.update(chunk);
    Ok(engine.serialize().to_vec())
}

/// The hash of every byte that the stored `state` has seen.
pub fn finish_hash_state(state: &[u8]) -> anyhow::Result<Sha256> {
    Ok(Sha256::from_bytes(load(state)?.finalize().into()))
}

/// The SHA-256 of no bytes: the only hash that a size-0 upload can have.
pub const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

// ---------------------------------------------------------------------------------------------------------------------
// The expiry job
// ---------------------------------------------------------------------------------------------------------------------

/// What one run of [`expire`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExpiryReport {
    /// Open uploads past `expires_at`, now `expired`.
    pub expired: u64,
    /// Rows of finished uploads deleted ([`FINISHED_UPLOAD_ROWS_KEPT_DAYS`]).
    pub deleted_rows: u64,
}

/// One run of the upload expiry job ([ADR 0061] § Expiry): marks the open uploads past `expires_at` as `expired` and
/// deletes their temp files, then deletes the rows of uploads that finished (`completed`, `failed`, `expired`) and were
/// created more than [`FINISHED_UPLOAD_ROWS_KEPT_DAYS`] days ago.
///
/// The update waits for a `PATCH` or `/complete` that holds an upload's row lock and then checks the status again, so
/// an upload that completed meanwhile stays `completed`. A temp file that cannot be deleted is logged; the orphan sweep
/// ([ADR 0062]) removes it later, because no open upload has it.
///
/// A `completed` row references its blob (`upload_sessions.blob_id`, NO ACTION), and blob GC may delete a blob within
/// these 7 days: GC deletes the upload rows of each blob that it deletes, in the same transaction
/// ([`crate::gc::delete_unreferenced`]).
///
/// [ADR 0061]: ../../../docs/decisions/0061-uploads-the-blob-store-and-quotas.md
/// [ADR 0062]: ../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md
pub async fn expire(pool: &PgPool, blobs: &dyn BlobStore) -> anyhow::Result<ExpiryReport> {
    let expired: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE upload_sessions SET status = 'expired'
         WHERE status = 'open' AND expires_at <= now()
         RETURNING id",
    )
    .fetch_all(pool)
    .await?;
    for &id in &expired {
        if let Err(error) = blobs.delete_temp(id).await {
            tracing::warn!(upload = %id, error = format!("{error:#}"), "cannot delete the temp file of an expired upload");
        }
    }
    let deleted = sqlx::query(
        "DELETE FROM upload_sessions
         WHERE status IN ('completed', 'failed', 'expired') AND created_at < now() - make_interval(days => $1)",
    )
    .bind(FINISHED_UPLOAD_ROWS_KEPT_DAYS)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(ExpiryReport {
        expired: expired.len() as u64,
        deleted_rows: deleted,
    })
}

/// Starts the upload expiry job ([`jobs::UPLOAD_EXPIRY`]): every 10 minutes, the first run at once.
pub fn spawn_expiry(pool: PgPool, blobs: Arc<dyn BlobStore>) -> tokio::task::JoinHandle<()> {
    let job_pool = pool.clone();
    jobs::spawn(pool, jobs::UPLOAD_EXPIRY, move || {
        let pool = job_pool.clone();
        let blobs = blobs.clone();
        async move {
            let report = expire(&pool, blobs.as_ref()).await?;
            tracing::debug!(
                expired = report.expired,
                deleted_rows = report.deleted_rows,
                "expired uploads"
            );
            Ok(())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LocalBlobStore, testing::db_test};

    fn data(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

    #[test]
    fn a_stored_hash_state_resumes_to_the_one_shot_hash() {
        let bytes = data(300_000);
        let one_shot = Sha256::from_bytes(Engine::digest(&bytes).into());
        // Cut points inside a block, on a block edge, at the ends.
        for cut in [0, 1, 63, 64, 65, 1000, 299_999, 300_000] {
            let state = update_hash_state(&new_hash_state(), &bytes[..cut]).unwrap();
            let state = update_hash_state(&state, &bytes[cut..]).unwrap();
            assert_eq!(finish_hash_state(&state).unwrap(), one_shot, "cut at {cut}");
        }
        // Many small chunks.
        let mut state = new_hash_state();
        for chunk in bytes.chunks(7777) {
            state = update_hash_state(&state, chunk).unwrap();
        }
        assert_eq!(finish_hash_state(&state).unwrap(), one_shot);
        assert_eq!(
            finish_hash_state(&new_hash_state()).unwrap().as_str(),
            EMPTY_SHA256
        );
    }

    #[test]
    fn a_damaged_hash_state_is_an_error() {
        let state = new_hash_state();
        assert!(finish_hash_state(&state[1..]).is_err());
        assert!(update_hash_state(&[], b"x").is_err());
    }

    /// An upload row of `user` with this status, created and expiring at the given offsets from now (in hours).
    async fn upload(
        pool: &PgPool,
        user: Uuid,
        status: &str,
        created_hours: i32,
        expires_hours: i32,
    ) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO upload_sessions (id, user_id, device_id, expected_size, expected_sha256, hash_state, status,
                                          blob_id, expires_at, created_at)
             VALUES ($1, $2, (SELECT id FROM devices WHERE user_id = $2), 10, repeat('a', 64), '\\x00', $3, NULL,
                     now() + make_interval(hours => $5), now() + make_interval(hours => $4))",
        )
        .bind(id)
        .bind(user)
        .bind(status)
        .bind(created_hours)
        .bind(expires_hours)
        .execute(pool)
        .await
        .unwrap();
        id
    }

    /// A user with a device, which every upload has.
    async fn user(pool: &PgPool) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO users (id, email, username, password_hash, created_at, updated_at)
             VALUES ($1, $2, $2, 'x', now(), now())",
        )
        .bind(id)
        .bind(format!("u{}", id.simple()))
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO devices (id, user_id, name, created_at) VALUES (gen_random_uuid(), $1, 'PC', now())")
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
        id
    }

    async fn status(pool: &PgPool, id: Uuid) -> Option<String> {
        sqlx::query_scalar("SELECT status FROM upload_sessions WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await
            .unwrap()
    }

    db_test! {
        async fn expiry_marks_late_uploads_deletes_their_files_and_old_finished_rows(pool: PgPool) {
            let store = LocalBlobStore::temp();
            let user = user(&pool).await;
            let late = upload(&pool, user, "open", -25, -1).await;
            let live = upload(&pool, user, "open", -1, 23).await;
            let old_failed = upload(&pool, user, "failed", -8 * 24, -7 * 24).await;
            let old_expired = upload(&pool, user, "expired", -8 * 24, -7 * 24).await;
            let new_failed = upload(&pool, user, "failed", -6 * 24, -5 * 24).await;
            for id in [late, live] {
                store.create_temp(id).await.unwrap();
            }

            let report = expire(&pool, &store).await.unwrap();
            assert_eq!(report, ExpiryReport { expired: 1, deleted_rows: 2 });
            assert_eq!(status(&pool, late).await.as_deref(), Some("expired"));
            assert_eq!(status(&pool, live).await.as_deref(), Some("open"));
            assert_eq!(status(&pool, old_failed).await, None);
            assert_eq!(status(&pool, old_expired).await, None);
            assert_eq!(status(&pool, new_failed).await.as_deref(), Some("failed"));
            let temps: Vec<Uuid> = store.list_temps().await.unwrap().into_iter().map(|f| f.id).collect();
            assert_eq!(temps, [live]);

            // Nothing left to do: a second run changes nothing.
            assert_eq!(expire(&pool, &store).await.unwrap(), ExpiryReport::default());
        }
    }
}
