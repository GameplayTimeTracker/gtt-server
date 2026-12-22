//! Slots that bound how many heavy requests of one kind run at once, on this replica ([ADR 0053]): the chunk slots of the
//! uploads ([ADR 0061]) and the commit slots of the snapshot commit ([ADR 0066]), which hold a large body in memory, and
//! the slots of the stats over a range ([ADR 0098]), which hold a database connection while they read the user's
//! sessions. A request takes a slot before it reads its body or asks for a connection.
//!
//! [ADR 0053]: ../../../docs/decisions/0053-several-replicas-with-limits-per-replica.md
//! [ADR 0061]: ../../../docs/decisions/0061-uploads-the-blob-store-and-quotas.md
//! [ADR 0066]: ../../../docs/decisions/0066-s1-security-review-decisions.md
//! [ADR 0098]: ../../../docs/decisions/0098-stats-over-long-ranges-buckets-and-the-split-per-game.md

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

use crate::uploads::{CHUNK_SLOT_WAIT, CHUNK_SLOTS, CHUNK_SLOTS_PER_USER};

/// The commit slots of one replica ([ADR 0066] § H1): at most 8 parsed manifests in memory at once.
///
/// [ADR 0066]: ../../../docs/decisions/0066-s1-security-review-decisions.md
pub const COMMIT_SLOTS: usize = 8;
/// The commit slots one user may hold at once, on one replica.
pub const COMMIT_SLOTS_PER_USER: usize = 2;
/// How long a commit waits for a slot before `503 snapshots.busy`.
pub const COMMIT_SLOT_WAIT: Duration = Duration::from_secs(5);

/// The most slots of `GET /api/v1/stats/daily` on one replica ([ADR 0098] § 5). A small connection pool gets fewer
/// ([`stats_slots`]), so long histories never keep other requests from the database.
///
/// [ADR 0098]: ../../../docs/decisions/0098-stats-over-long-ranges-buckets-and-the-split-per-game.md
pub const STATS_SLOTS: usize = 4;
/// The stats slots one user may hold at once, on one replica.
pub const STATS_SLOTS_PER_USER: usize = 2;
/// How long a stats request waits for a slot before `429 rate_limited`.
pub const STATS_SLOT_WAIT: Duration = Duration::from_secs(5);

/// The stats slots for a pool of `connections`, and those of one user: at most half of the pool, so that a request for
/// something else always finds a connection. A pool of one connection cannot leave any.
pub fn stats_slots(connections: u32) -> (usize, usize) {
    let half = usize::try_from(connections / 2).unwrap_or(STATS_SLOTS);
    let total = half.clamp(1, STATS_SLOTS);
    (total, total.min(STATS_SLOTS_PER_USER))
}

/// Slots of one kind on this replica: a [`Semaphore`] for the replica and one per user that holds or waits for a
/// slot, kept in memory ([ADR 0053]: a limit per replica).
///
/// [ADR 0053]: ../../../docs/decisions/0053-several-replicas-with-limits-per-replica.md
#[derive(Debug)]
pub struct Slots {
    total: Arc<Semaphore>,
    per_user: usize,
    wait: Duration,
    /// The semaphore of every user that holds or waits for a slot. An entry goes when its last holder drops it.
    users: Arc<Mutex<HashMap<Uuid, Arc<Semaphore>>>>,
}

impl Slots {
    /// `total` slots, `per_user` of them for one user, and a request waits `wait` for one.
    pub fn new(total: usize, per_user: usize, wait: Duration) -> Self {
        Self {
            total: Arc::new(Semaphore::new(total)),
            per_user,
            wait,
            users: Arc::default(),
        }
    }

    /// The chunk slots of the uploads: [`CHUNK_SLOTS`], [`CHUNK_SLOTS_PER_USER`], [`CHUNK_SLOT_WAIT`].
    pub fn chunks() -> Self {
        Self::new(CHUNK_SLOTS, CHUNK_SLOTS_PER_USER, CHUNK_SLOT_WAIT)
    }

    /// The commit slots of the snapshot commit: [`COMMIT_SLOTS`], [`COMMIT_SLOTS_PER_USER`], [`COMMIT_SLOT_WAIT`].
    pub fn commits() -> Self {
        Self::new(COMMIT_SLOTS, COMMIT_SLOTS_PER_USER, COMMIT_SLOT_WAIT)
    }

    /// The slots of the stats over a range, for a pool of `connections`: [`stats_slots`], [`STATS_SLOT_WAIT`].
    pub fn stats(connections: u32) -> Self {
        let (total, per_user) = stats_slots(connections);
        Self::new(total, per_user, STATS_SLOT_WAIT)
    }

    /// Takes a slot for `user`: first one of the user's, then one of the replica's, both within the wait. `None`
    /// when there was none in time.
    pub async fn acquire(&self, user: Uuid) -> Option<Slot> {
        let entry = {
            let mut users = self.users.lock().expect("the slot map is not poisoned");
            let semaphore = users
                .entry(user)
                .or_insert_with(|| Arc::new(Semaphore::new(self.per_user)))
                .clone();
            UserEntry {
                user,
                semaphore,
                users: self.users.clone(),
            }
        };
        let permits = tokio::time::timeout(self.wait, async {
            let user_permit = entry.semaphore.clone().acquire_owned().await.ok()?;
            let total_permit = self.total.clone().acquire_owned().await.ok()?;
            Some((user_permit, total_permit))
        })
        .await
        .ok()
        .flatten()?;
        Some(Slot {
            _user_permit: permits.0,
            _total_permit: permits.1,
            _entry: entry,
        })
    }
}

/// A held slot; dropping it frees the slot.
#[derive(Debug)]
pub struct Slot {
    // Dropped in this order: the permits first, so the entry sees only the other holders' references.
    _user_permit: OwnedSemaphorePermit,
    _total_permit: OwnedSemaphorePermit,
    _entry: UserEntry,
}

/// One holder's (or waiter's) reference to a user's semaphore. The last one removes the map entry.
#[derive(Debug)]
struct UserEntry {
    user: Uuid,
    semaphore: Arc<Semaphore>,
    users: Arc<Mutex<HashMap<Uuid, Arc<Semaphore>>>>,
}

impl Drop for UserEntry {
    fn drop(&mut self) {
        let Ok(mut users) = self.users.lock() else {
            return;
        };
        // References are only cloned under this lock: the map's own and this one mean no one else holds or waits.
        if Arc::strong_count(&self.semaphore) == 2 {
            users.remove(&self.user);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stats_slots_leave_half_of_the_pool() {
        for (connections, slots) in [
            (0, (1, 1)),
            (1, (1, 1)),
            (2, (1, 1)),
            (3, (1, 1)),
            (4, (2, 2)),
            (7, (3, 2)),
            (crate::config::DEFAULT_DB_MAX_CONNECTIONS, (4, 2)),
            (u32::MAX, (4, 2)),
        ] {
            assert_eq!(stats_slots(connections), slots, "{connections}");
        }
    }

    #[tokio::test]
    async fn slots_limit_each_user_and_the_replica() {
        let slots = Slots::new(3, 2, Duration::from_millis(50));
        let (alice, bob, carol) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let a1 = slots.acquire(alice).await.unwrap();
        let _a2 = slots.acquire(alice).await.unwrap();
        assert!(slots.acquire(alice).await.is_none(), "the user limit");
        let _b1 = slots.acquire(bob).await.unwrap();
        assert!(slots.acquire(carol).await.is_none(), "the replica limit");
        drop(a1);
        let _c1 = slots.acquire(carol).await.unwrap();
        assert_eq!(slots.users.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn a_user_entry_goes_with_its_last_slot() {
        let slots = Slots::new(4, 1, Duration::from_millis(50));
        let user = Uuid::new_v4();
        let first = slots.acquire(user).await.unwrap();
        // A waiter that gives up leaves the entry to the holder.
        assert!(slots.acquire(user).await.is_none());
        assert_eq!(slots.users.lock().unwrap().len(), 1);
        drop(first);
        assert!(slots.users.lock().unwrap().is_empty());
        // A waiter that gets the slot when the holder drops it.
        let first = slots.acquire(user).await.unwrap();
        let slots = Arc::new(slots);
        let waiter = tokio::spawn({
            let slots = slots.clone();
            async move { slots.acquire(user).await.is_some() }
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        drop(first);
        assert!(waiter.await.unwrap());
        assert!(slots.users.lock().unwrap().is_empty());
    }
}
