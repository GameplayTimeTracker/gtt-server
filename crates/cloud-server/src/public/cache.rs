//! The per-replica cache of the ranking sums ([ADR 0076] § The cache).
//!
//! - **What it holds**, per key `(window, game)`: the public seconds by source of every user with public time in the
//!   window (or, over every day, an imported offset), **before eligibility**, with the time of the computation. The
//!   callers apply eligibility, the floor of 1 minute and the ranks after it, so a user who turns private, or is
//!   disabled, disappears at once.
//! - **How long**: [`RANKING_CACHE_SECONDS`] from the computation, on the cache's clock. A week entry also expires when
//!   the UTC day changes, because its window moved.
//! - **Single-flight**: each key has an async lock around its entry. The first request that finds the entry missing or
//!   expired computes it while it holds the lock; the others wait for the lock and then read the fresh entry. So one
//!   computation per key runs at a time. A failed computation stores nothing, and the next request tries again. A
//!   request dropped while it computes releases the lock, and the next waiter computes.
//! - One cache per replica, in memory ([ADR 0053]). An entry stays until it is replaced: the keys are the two windows
//!   of the overall ranking and of each verified game that someone looked at.
//!
//! [ADR 0053]: ../../../../docs/decisions/0053-several-replicas-with-limits-per-replica.md
//! [ADR 0076]: ../../../../docs/decisions/0076-public-profiles-shared-game-stats-and-rankings.md

use std::{
    collections::HashMap,
    fmt,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
};

use protocol::{RANKING_CACHE_SECONDS, RankingWindow};
use time::{Date, Duration, OffsetDateTime, UtcOffset};
use uuid::Uuid;

use crate::public::Sums;

/// A cache key: the window, and the catalog game of a per-game ranking (`None`: every game).
pub type Key = (RankingWindow, Option<Uuid>);

/// One user's sums in a cached window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserSums {
    pub user_id: Uuid,
    pub sums: Sums,
}

/// One computed entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Computed {
    /// When the computation started, on the cache's clock.
    pub computed_at: OffsetDateTime,
    /// The UTC day of `computed_at`: the last day of a week window.
    pub today: Date,
    /// Every user with public time in the window, before eligibility, in no particular order.
    pub users: Vec<UserSums>,
}

/// The cache's clock: the system clock, or a test's.
pub type Clock = Arc<dyn Fn() -> OffsetDateTime + Send + Sync>;

type Slot = Arc<tokio::sync::Mutex<Option<Arc<Computed>>>>;

/// The cache. One per replica, in the app state.
pub struct RankingCache {
    ttl: Duration,
    clock: Clock,
    /// By [`Key`], with the window as `true` for the week (the protocol's enum is not `Hash`).
    slots: Mutex<HashMap<(bool, Option<Uuid>), Slot>>,
    /// How many computations started: the tests' view of the single-flight.
    computations: AtomicU64,
}

impl fmt::Debug for RankingCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RankingCache")
            .field("ttl", &self.ttl)
            .field("computations", &self.computations)
            .finish_non_exhaustive()
    }
}

impl Default for RankingCache {
    /// [`RANKING_CACHE_SECONDS`] on the system clock.
    fn default() -> Self {
        Self::new(
            Duration::seconds(i64::from(RANKING_CACHE_SECONDS)),
            Arc::new(OffsetDateTime::now_utc),
        )
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The UTC date of an instant.
pub fn utc_day(time: OffsetDateTime) -> Date {
    time.to_offset(UtcOffset::UTC).date()
}

impl RankingCache {
    /// A cache with this lifetime and clock; tests move the clock.
    pub fn new(ttl: Duration, clock: Clock) -> Self {
        Self {
            ttl,
            clock,
            slots: Mutex::default(),
            computations: AtomicU64::new(0),
        }
    }

    /// The time on the cache's clock. The profiles read their week from it too, so every public read agrees on today.
    pub fn now(&self) -> OffsetDateTime {
        (self.clock)()
    }

    /// Today (UTC) on the cache's clock.
    pub fn today(&self) -> Date {
        utc_day(self.now())
    }

    /// How many computations started since the cache was made.
    pub fn computations(&self) -> u64 {
        self.computations.load(Ordering::Relaxed)
    }

    fn is_fresh(&self, window: RankingWindow, entry: &Computed, now: OffsetDateTime) -> bool {
        now - entry.computed_at < self.ttl
            && (window != RankingWindow::Week || utc_day(now) == entry.today)
    }

    /// The entry of `key`: the cached one while it is fresh, or else a new one from `compute`, which gets today's
    /// UTC date. See the module docs for the single-flight. An error of `compute` is returned and not cached.
    pub async fn get_or_compute<F, Fut, E>(&self, key: Key, compute: F) -> Result<Arc<Computed>, E>
    where
        F: FnOnce(Date) -> Fut,
        Fut: Future<Output = Result<Vec<UserSums>, E>>,
    {
        let slot = lock(&self.slots)
            .entry((key.0 == RankingWindow::Week, key.1))
            .or_default()
            .clone();
        let mut entry = slot.lock().await;
        let now = self.now();
        if let Some(current) = Option::as_ref(&*entry)
            && self.is_fresh(key.0, current, now)
        {
            return Ok(current.clone());
        }
        self.computations.fetch_add(1, Ordering::Relaxed);
        let today = utc_day(now);
        let users = compute(today).await?;
        let computed = Arc::new(Computed {
            computed_at: now,
            today,
            users,
        });
        *entry = Some(computed.clone());
        Ok(computed)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicI64;

    use super::*;

    /// A clock that the test moves, in seconds from a start.
    fn manual_clock(start: OffsetDateTime) -> (Clock, Arc<AtomicI64>) {
        let offset = Arc::new(AtomicI64::new(0));
        let seconds = offset.clone();
        let clock: Clock =
            Arc::new(move || start + Duration::seconds(seconds.load(Ordering::SeqCst)));
        (clock, offset)
    }

    fn user(n: u8, tracked: i64) -> UserSums {
        UserSums {
            user_id: Uuid::from_bytes([n; 16]),
            sums: Sums {
                tracked,
                ..Sums::default()
            },
        }
    }

    const KEY: Key = (RankingWindow::AllTime, None);

    #[tokio::test]
    async fn an_entry_lives_for_its_ttl_and_a_failure_is_not_kept() {
        let start = "2026-06-01T12:00:00Z"
            .parse::<protocol::WireTime>()
            .unwrap();
        let (clock, offset) = manual_clock(start.into());
        let cache = RankingCache::new(Duration::seconds(300), clock);
        let first = cache
            .get_or_compute(KEY, |_| async { Ok::<_, ()>(vec![user(1, 10)]) })
            .await
            .unwrap();
        offset.store(299, Ordering::SeqCst);
        let again = cache
            .get_or_compute(KEY, |_| async { Ok::<_, ()>(vec![user(2, 20)]) })
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(cache.computations(), 1);

        offset.store(300, Ordering::SeqCst);
        let failed = cache
            .get_or_compute(KEY, |_| async { Err::<Vec<UserSums>, _>("down") })
            .await;
        assert_eq!(failed, Err("down"));
        let fresh = cache
            .get_or_compute(KEY, |_| async { Ok::<_, ()>(vec![user(3, 30)]) })
            .await
            .unwrap();
        assert_eq!(fresh.users, vec![user(3, 30)]);
        assert_eq!(
            fresh.computed_at,
            OffsetDateTime::from(start) + Duration::seconds(300)
        );
        assert_eq!(cache.computations(), 3);
    }

    #[tokio::test]
    async fn a_week_entry_expires_at_midnight() {
        let start = "2026-06-01T23:59:00Z"
            .parse::<protocol::WireTime>()
            .unwrap();
        let (clock, offset) = manual_clock(start.into());
        let cache = RankingCache::new(Duration::seconds(300), clock);
        let key = (RankingWindow::Week, None);
        let first = cache
            .get_or_compute(key, |today| async move {
                assert_eq!(
                    today,
                    Date::from_calendar_date(2026, time::Month::June, 1).unwrap()
                );
                Ok::<_, ()>(vec![])
            })
            .await
            .unwrap();
        // The same day: cached. Every day: also cached.
        offset.store(59, Ordering::SeqCst);
        cache
            .get_or_compute(KEY, |_| async { Ok::<_, ()>(vec![]) })
            .await
            .unwrap();
        offset.store(61, Ordering::SeqCst);
        cache
            .get_or_compute(KEY, |_| async { Ok::<_, ()>(vec![]) })
            .await
            .unwrap();
        assert_eq!(cache.computations(), 2);
        let next = cache
            .get_or_compute(key, |today| async move {
                assert_eq!(
                    today,
                    Date::from_calendar_date(2026, time::Month::June, 2).unwrap()
                );
                Ok::<_, ()>(vec![])
            })
            .await
            .unwrap();
        assert!(!Arc::ptr_eq(&first, &next));
        assert_eq!(cache.computations(), 3);
    }

    #[tokio::test]
    async fn concurrent_requests_share_one_computation() {
        let cache = Arc::new(RankingCache::default());
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        let first = {
            let cache = cache.clone();
            tokio::spawn(async move {
                cache
                    .get_or_compute(KEY, |_| async move {
                        wait.await.unwrap();
                        Ok::<_, ()>(vec![user(1, 10)])
                    })
                    .await
            })
        };
        // Let the first one take the lock.
        while cache.computations() == 0 {
            tokio::task::yield_now().await;
        }
        let waiters: Vec<_> = (0..8)
            .map(|_| {
                let cache = cache.clone();
                tokio::spawn(async move {
                    cache
                        .get_or_compute(KEY, |_| async { Ok::<_, ()>(vec![user(9, 99)]) })
                        .await
                })
            })
            .collect();
        tokio::task::yield_now().await;
        release.send(()).unwrap();
        let first = first.await.unwrap().unwrap();
        for waiter in waiters {
            assert!(Arc::ptr_eq(&waiter.await.unwrap().unwrap(), &first));
        }
        assert_eq!(cache.computations(), 1);
    }
}
