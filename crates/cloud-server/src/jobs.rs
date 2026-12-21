//! The background jobs of save storage ([ADR 0062] § Jobs): every replica starts every job, and each run first takes
//! a Postgres advisory lock for its job, so that with several replicas one of them runs it at a time.
//!
//! - [`run_once`] runs one tick: `pg_try_advisory_lock(<key>)` on one pooled connection; when another replica (or
//!   another tick) holds it, the tick is skipped. The lock is a session lock, held on that connection while the job
//!   runs on any connection of the pool, and released with `pg_advisory_unlock` after it. The connection is closed
//!   instead of going back to the pool, so a job that panics or is aborted mid-run never leaves the lock on a pooled
//!   connection: Postgres drops a session's locks when the session ends.
//! - [`spawn`] runs a job at its interval, the first tick after the job's `first_delay`, with
//!   [`MissedTickBehavior::Delay`]. A failed run is
//!   logged and tried again at the next tick, as the M6 jobs are ([`crate::oauth::spawn_cleanup`]).
//!
//! # Lock keys
//!
//! One fixed `bigint` per job, in one namespace: the high 32 bits spell `GTT` and a zero byte (`0x47545400`), the low
//! 32 bits number the job. A new job takes the next number; a number is never reused for another job. The keys are
//! advisory locks of the whole database, so the prefix keeps them away from any other user of the same database.
//!
//! | Key          | Job                                       |
//! |--------------|-------------------------------------------|
//! | `PREFIX + 1` | [`UPLOAD_EXPIRY`]                         |
//! | `PREFIX + 2` | [`ADMIN_UNLOCK_CLEANUP`]                  |
//! | `PREFIX + 3` | [`TRASH_PURGE_AND_GC`]                    |
//! | `PREFIX + 4` | [`RETENTION`]                             |
//! | `PREFIX + 5` | [`ORPHAN_SWEEP`]                          |
//! | `PREFIX + 6` | [`PRESENCE_STALE`]                        |
//! | `PREFIX + 7` | [`USER_PURGE`]                            |
//! | `PREFIX + 8` | [`SGDB_IMAGE_EVICTION`] (a transaction-level lock, see there) |
//!
//! [ADR 0062]: ../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md

use std::{future::Future, time::Duration};

use sqlx::PgPool;
use tokio::time::MissedTickBehavior;

/// The high 32 bits of every job's lock key: `GTT\0`.
const LOCK_KEY_PREFIX: i64 = 0x4754_5400 << 32;

/// A background job: its name in the log, its advisory lock key, its interval and the wait before its first tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Job {
    pub name: &'static str,
    pub lock_key: i64,
    pub interval: Duration,
    pub first_delay: Duration,
}

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = MINUTE.saturating_mul(60);
const DAY: Duration = HOUR.saturating_mul(24);

/// The upload expiry ([`crate::uploads::expire`]): every 10 minutes, the first at once.
pub const UPLOAD_EXPIRY: Job = Job {
    name: "upload expiry",
    lock_key: LOCK_KEY_PREFIX + 1,
    interval: MINUTE.saturating_mul(10),
    first_delay: Duration::ZERO,
};

/// Deleting the admin save unlocks that expired more than a day ago ([`crate::gc::delete_expired_unlocks`]): every 10
/// minutes, the first at once, as the upload expiry.
pub const ADMIN_UNLOCK_CLEANUP: Job = Job {
    name: "admin unlock cleanup",
    lock_key: LOCK_KEY_PREFIX + 2,
    interval: MINUTE.saturating_mul(10),
    first_delay: Duration::ZERO,
};

/// The trash purge, then blob GC ([`crate::gc::purge_and_collect`]): every hour, the first at once.
pub const TRASH_PURGE_AND_GC: Job = Job {
    name: "trash purge and blob GC",
    lock_key: LOCK_KEY_PREFIX + 3,
    interval: HOUR,
    first_delay: Duration::ZERO,
};

/// Retention for every game ([`crate::retention::run_all`]): daily, the first about 10 minutes after the start.
pub const RETENTION: Job = Job {
    name: "retention",
    lock_key: LOCK_KEY_PREFIX + 4,
    interval: DAY,
    first_delay: MINUTE.saturating_mul(10),
};

/// The orphan sweep ([`crate::gc::sweep_orphans`]): daily, the first about 20 minutes after the start.
pub const ORPHAN_SWEEP: Job = Job {
    name: "orphan sweep",
    lock_key: LOCK_KEY_PREFIX + 5,
    interval: DAY,
    first_delay: MINUTE.saturating_mul(20),
};

/// Deleting stale live sessions ([`crate::presence::sweep_stale`], [ADR 0075]): every minute, the first at once.
///
/// [ADR 0075]: ../../../docs/decisions/0075-presence-the-sse-feed-and-the-relay-between-replicas.md
pub const PRESENCE_STALE: Job = Job {
    name: "presence stale",
    lock_key: LOCK_KEY_PREFIX + 6,
    interval: MINUTE,
    first_delay: Duration::ZERO,
};

/// The purge of deleted users ([`crate::deletion::purge_due`], [ADR 0077]): every hour, the first about 10 minutes
/// after the start.
///
/// [ADR 0077]: ../../../docs/decisions/0077-disabling-and-deleting-users-as-built.md
pub const USER_PURGE: Job = Job {
    name: "user purge",
    lock_key: LOCK_KEY_PREFIX + 7,
    interval: HOUR,
    first_delay: MINUTE.saturating_mul(10),
};

/// The SGDB image eviction ([`crate::sgdb_images::evict`], [ADR 0084]): every hour, the first about 5 minutes after
/// the start. Its key is a transaction-level lock that every eviction takes, also the one after an insert, so the job
/// does not run under [`run_once`] ([`crate::sgdb_images::spawn_eviction`]).
///
/// [ADR 0084]: ../../../docs/decisions/0084-sgdb-asset-and-image-routes-the-image-cache-and-the-admin-status.md
pub const SGDB_IMAGE_EVICTION: Job = Job {
    name: "SGDB image eviction",
    lock_key: LOCK_KEY_PREFIX + 8,
    interval: HOUR,
    first_delay: MINUTE.saturating_mul(5),
};

/// Runs `work` once under the job's advisory lock. `Ok(None)` when another holder had the lock and `work` did not
/// run; `Ok(Some(_))` with its result when it ran.
pub async fn run_once<F, Fut, T>(pool: &PgPool, job: &Job, work: F) -> anyhow::Result<Option<T>>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = anyhow::Result<T>>,
{
    let mut conn = pool.acquire().await?;
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(job.lock_key)
        .fetch_one(&mut *conn)
        .await?;
    if !locked {
        return Ok(None);
    }
    // From here on the connection holds the lock: never give it back to the pool (see the module docs).
    conn.close_on_drop();
    let result = work().await;
    let unlocked = sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock($1)")
        .bind(job.lock_key)
        .fetch_one(&mut *conn)
        .await;
    if let Err(error) = unlocked {
        // Closing the connection releases it.
        tracing::warn!(
            job = job.name,
            error = format!("{error:#}"),
            "cannot release a job lock"
        );
    }
    result.map(Some)
}

/// Runs `work` at the job's interval under its lock ([`run_once`]), the first tick after `first_delay`. Every failure
/// is logged and waits for the next tick.
pub fn spawn<F, Fut>(pool: PgPool, job: Job, mut work: F) -> tokio::task::JoinHandle<()>
where
    F: FnMut() -> Fut + Send + 'static,
    Fut: Future<Output = anyhow::Result<()>> + Send,
{
    tokio::spawn(async move {
        let start = tokio::time::Instant::now() + job.first_delay;
        let mut interval = tokio::time::interval_at(start, job.interval);
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            match run_once(&pool, &job, &mut work).await {
                Ok(Some(())) => {}
                Ok(None) => {
                    tracing::debug!(job = job.name, "another replica runs the job, skipped")
                }
                Err(error) => {
                    tracing::warn!(
                        job = job.name,
                        error = format!("{error:#}"),
                        "a job run failed"
                    );
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use tokio::sync::oneshot;

    use super::*;
    use crate::testing::db_test;

    const TEST_JOB: Job = Job {
        name: "test",
        lock_key: LOCK_KEY_PREFIX + 1000,
        interval: Duration::from_secs(1),
        first_delay: Duration::ZERO,
    };

    #[test]
    fn the_lock_keys_have_the_gtt_prefix() {
        assert_eq!(UPLOAD_EXPIRY.lock_key, 0x4754_5400_0000_0001);
        let jobs = [
            UPLOAD_EXPIRY,
            ADMIN_UNLOCK_CLEANUP,
            TRASH_PURGE_AND_GC,
            RETENTION,
            ORPHAN_SWEEP,
            PRESENCE_STALE,
            USER_PURGE,
            SGDB_IMAGE_EVICTION,
        ];
        for (number, job) in (1..).zip(jobs) {
            assert_eq!(job.lock_key, LOCK_KEY_PREFIX + number, "{}", job.name);
        }
    }

    db_test! {
        async fn a_tick_that_finds_the_lock_held_skips(pool: PgPool) {
            let (started_tx, started_rx) = oneshot::channel();
            let (release_tx, release_rx) = oneshot::channel::<()>();
            let first = tokio::spawn({
                let pool = pool.clone();
                async move {
                    run_once(&pool, &TEST_JOB, || async move {
                        started_tx.send(()).unwrap();
                        release_rx.await.unwrap();
                        Ok(1)
                    })
                    .await
                    .unwrap()
                }
            });
            started_rx.await.unwrap();

            // The first tick holds the lock: the second one skips, and its work never runs.
            let mut ran = false;
            let second = run_once(&pool, &TEST_JOB, || async {
                ran = true;
                Ok(2)
            })
            .await
            .unwrap();
            assert_eq!(second, None);
            assert!(!ran);

            // Another job's key is free.
            let other = Job { lock_key: TEST_JOB.lock_key + 1, ..TEST_JOB };
            assert_eq!(run_once(&pool, &other, || async { Ok(3) }).await.unwrap(), Some(3));

            release_tx.send(()).unwrap();
            assert_eq!(first.await.unwrap(), Some(1));
            // Released: the next tick runs.
            assert_eq!(run_once(&pool, &TEST_JOB, || async { Ok(4) }).await.unwrap(), Some(4));
        }
    }

    db_test! {
        async fn a_failed_run_releases_the_lock(pool: PgPool) {
            let failed = run_once(&pool, &TEST_JOB, || async { Err::<(), _>(anyhow::anyhow!("boom")) }).await;
            assert!(failed.is_err());
            assert_eq!(run_once(&pool, &TEST_JOB, || async { Ok(()) }).await.unwrap(), Some(()));
        }
    }

    db_test! {
        async fn an_aborted_run_releases_the_lock(pool: PgPool) {
            let (started_tx, started_rx) = oneshot::channel();
            let task = tokio::spawn({
                let pool = pool.clone();
                async move {
                    run_once(&pool, &TEST_JOB, || async move {
                        started_tx.send(()).unwrap();
                        std::future::pending::<anyhow::Result<()>>().await
                    })
                    .await
                }
            });
            started_rx.await.unwrap();
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            // The connection closes in the background; the lock goes with it.
            let mut ran = None;
            for _ in 0..100 {
                ran = run_once(&pool, &TEST_JOB, || async { Ok(()) }).await.unwrap();
                if ran.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(ran, Some(()));
        }
    }
}
