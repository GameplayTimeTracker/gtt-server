//! Presence ([ADR 0075]): the live sessions that desktops report, the events that relay them between replicas, the
//! stale job, and the Server-Sent Events of the "now playing" feed. The routes are in [`crate::api::presence`]; the
//! read of the feed's entries is [`crate::public::feed`].
//!
//! # Writes and events
//!
//! - **One channel**, [`CHANNEL`] (`gtt_presence`). Every write that changes what the feed shows calls `pg_notify`
//!   **inside its own transaction** ([`notify`]), so the event goes out only if the write commits, and after it. The
//!   payload is an [`Envelope`]: `{ "kind": "start", "entry": LivePresence }` or `{ "kind": "end", "id", "user_id" }`,
//!   at most [`NOTIFY_PAYLOAD_MAX`] bytes (the longest possible start is about half of it, see the tests); a longer one
//!   is logged and not sent.
//! - **Start** events are built by [`crate::public::feed::live_entries`] in the write's transaction, so only an entry
//!   that the feed would show (public, an eligible user who is not private now, an identified game) becomes one.
//! - **End** events go out for every public row that goes away or turns private: the desktop's `DELETE`, a heartbeat
//!   that turns it private, a change of the privacy settings ([`crate::privacy::change`]), the stale job
//!   ([`sweep_stale`]), a revoked device ([`end_device`], from [`crate::devices::revoke`]), a revoked set of devices or
//!   a disabled user ([`end_user`], from [`crate::devices::revoke_all`] and the admin `PATCH`), a mapping that
//!   moves a local game to another user game ([`end_device_game`]), and the catalog merge's fold of two live sessions
//!   of one device ([`end_sessions`]). The merge also sends a `start` for each live session that it moved to another
//!   catalog game ([`announce_sessions`]), so the feed's entry shows the target.
//! - **Lock order** of the presence `PUT` ([`put_live`]): the user row `FOR SHARE` (as `sessions:batch`: a change of
//!   the privacy settings takes `FOR NO KEY UPDATE` on it, so the two serialize), then the device row `FOR SHARE` (a
//!   revoke takes `FOR UPDATE` on it, so a write either commits before the revoke, which then deletes its row, or
//!   waits and sees the device revoked), then the live session row. Every path that deletes or updates several live
//!   rows locks them in ID order.
//!
//! # The relay
//!
//! - Each replica has one [`PresenceHub`]: a `tokio::sync::broadcast` channel of [`HubEvent`]s
//!   ([`BROADCAST_CAPACITY`]) and one listener task ([`PresenceHub::spawn_listener`]) on its own connection, outside
//!   the pool. The listener decodes each payload into the channel. **Every replica, the writer included, publishes
//!   only what its listener receives**: one path for one replica and for several.
//! - When the listener loses its connection, it connects again with a backoff (1 s, doubling, at most 30 s), because
//!   events may have been lost: after each `LISTEN` it reads the feed **once** and publishes it as a
//!   [`HubEvent::Snapshot`], which every stream sends. A notification that arrives between the `LISTEN` and that read
//!   is published after the snapshot: a `start` that repeats an entry of the snapshot (clients replace entries by
//!   ID), or an `end` of an entry that is not in it (clients ignore it). When the read fails, the listener drops its
//!   connection and tries again with the backoff; the streams keep what they have until then.
//!
//! # The stream
//!
//! [`PresenceHub::open_stream`] makes the body of `GET /api/v1/presence/stream`: `retry:`, the snapshot that the
//! handler read, then `start` and `end` events, a comment line every [`StreamSettings::keepalive`], the listener's
//! shared snapshot after a reconnect, a snapshot of its own after a lag, and the end after
//! [`StreamSettings::lifetime`] or when the server shuts down ([`PresenceHub::shutdown`]).
//!
//! A spawned task (the producer) produces the body into a small channel. **The producer holds the stream's
//! [`StreamSlot`]**, not the body: the slot is free when the producer ends (its lifetime, the shutdown, or the client
//! gone), whatever the socket does, so a client that never reads its body cannot hold a slot past the lifetime. The
//! producer's sender goes with it, so the body ends once the producer has finished. A dropped body ends the producer
//! at its next step. The producer holds a pool connection only while it reads a new snapshot.
//!
//! The first `start` events of a stream may repeat entries of its snapshot: a write that committed before the stream
//! subscribed can reach the listener after it. Clients replace an entry by its ID.
//!
//! [ADR 0075]: ../../../docs/decisions/0075-presence-the-sse-feed-and-the-relay-between-replicas.md

use std::{
    collections::HashMap,
    convert::Infallible,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI32, AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use axum::body::Body;
use bytes::Bytes;
use http_body::Frame;
use protocol::{
    LivePresence, PRESENCE_EVENT_END, PRESENCE_EVENT_SNAPSHOT, PRESENCE_EVENT_START,
    PRESENCE_KEEPALIVE_SECONDS, PRESENCE_MAX_LIVE_PER_USER, PRESENCE_RETRY_MS,
    PRESENCE_STALE_SECONDS, PRESENCE_STREAM_LIFETIME_SECONDS, PRESENCE_STREAMS_PER_REPLICA,
    PRESENCE_STREAMS_PER_USER, PresenceEnd, PresenceFeed, PresenceUpdate, Visibility,
};
use serde::{Deserialize, Serialize};
use sqlx::{
    PgConnection, PgPool,
    postgres::{PgConnectOptions, PgListener, PgPoolOptions},
};
use time::OffsetDateTime;
use tokio::{
    sync::{broadcast, mpsc, watch},
    time::{Instant, MissedTickBehavior},
};
use uuid::Uuid;

use crate::{
    error::ApiError,
    jobs,
    public::{
        feed::{self, Scope},
        private_now,
    },
};

/// The NOTIFY channel of presence events.
pub const CHANNEL: &str = "gtt_presence";

/// The capacity of each replica's broadcast channel. A stream that falls further behind gets a new snapshot.
pub const BROADCAST_CAPACITY: usize = 1024;

/// The longest NOTIFY payload that is sent: Postgres refuses 8 000 bytes and more.
pub const NOTIFY_PAYLOAD_MAX: usize = 7999;

/// A live session without a heartbeat for this long is deleted by [`sweep_stale`].
pub const STALE_AFTER: Duration = Duration::from_secs(PRESENCE_STALE_SECONDS as u64);

/// The `Retry-After` of a user's stream over [`StreamSettings::per_user`].
pub const STREAM_RETRY_AFTER_SECS: u64 = 5;

/// The first wait before the listener connects again; it doubles up to [`LISTENER_BACKOFF_MAX`].
const LISTENER_BACKOFF_MIN: Duration = Duration::from_secs(1);
const LISTENER_BACKOFF_MAX: Duration = Duration::from_secs(30);

/// How long the listener waits for its connection.
const LISTENER_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The frames that wait for a slow stream client.
const STREAM_BUFFER: usize = 16;

/// The NOTIFY payload ([`CHANNEL`]): a whole public entry, or the end of one. Internal to the server, between its
/// replicas.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Envelope {
    Start { entry: LivePresence },
    End { id: Uuid, user_id: Uuid },
}

/// What a replica's broadcast channel carries to its streams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubEvent {
    Start(Arc<LivePresence>),
    End(PresenceEnd),
    /// Events may have been lost: every stream sends this snapshot, which the listener read once for all of them.
    Snapshot(Arc<PresenceFeed>),
}

impl From<Envelope> for HubEvent {
    fn from(envelope: Envelope) -> Self {
        match envelope {
            Envelope::Start { entry } => Self::Start(Arc::new(entry)),
            Envelope::End { id, user_id } => Self::End(PresenceEnd { id, user_id }),
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Sending events
// ---------------------------------------------------------------------------------------------------------------------

/// The SQL condition of a `live_sessions` row (not aliased) that the feed may have shown: public, of an identified
/// game. Only such a row gets an `end` when it goes or turns private; a live session of an unidentified game never had
/// a `start`, and its `end` would tell other users that it existed. A macro, so `concat!` builds static SQL with it.
macro_rules! shown {
    () => {
        "(live_sessions.visibility = 'public' AND EXISTS (
             SELECT 1 FROM user_games shown_game
             WHERE shown_game.id = live_sessions.user_game_id AND shown_game.game_id IS NOT NULL))"
    };
}

/// Sends the envelopes with `pg_notify`, in the caller's transaction: they go out when it commits. A payload over
/// [`NOTIFY_PAYLOAD_MAX`] is logged and left out.
pub async fn notify(conn: &mut PgConnection, envelopes: &[Envelope]) -> Result<(), sqlx::Error> {
    let mut payloads = Vec::with_capacity(envelopes.len());
    for envelope in envelopes {
        match serde_json::to_string(envelope) {
            Ok(payload) if payload.len() <= NOTIFY_PAYLOAD_MAX => payloads.push(payload),
            Ok(payload) => {
                tracing::error!(
                    bytes = payload.len(),
                    "a presence event is too long for NOTIFY; not sent"
                );
            }
            Err(error) => tracing::error!(%error, "cannot encode a presence event"),
        }
    }
    if payloads.is_empty() {
        return Ok(());
    }
    // In order: `unnest` keeps the order of the array.
    sqlx::query("SELECT pg_notify($1, payload) FROM unnest($2::text[]) WITH ORDINALITY AS p (payload, n) ORDER BY n")
        .bind(CHANNEL)
        .bind(&payloads)
        .execute(conn)
        .await?;
    Ok(())
}

/// Sends an `end` for each `(id, user_id, shown)` that the feed may have shown (`shown!`).
async fn notify_ends(
    conn: &mut PgConnection,
    rows: &[(Uuid, Uuid, bool)],
) -> Result<(), sqlx::Error> {
    let ends: Vec<Envelope> = rows
        .iter()
        .filter(|(_, _, shown)| *shown)
        .map(|&(id, user_id, _)| Envelope::End { id, user_id })
        .collect();
    notify(conn, &ends).await
}

/// Sends the `end` events of live sessions that turned private ([`crate::privacy::change`]).
pub async fn notify_hidden(
    conn: &mut PgConnection,
    user_id: Uuid,
    ids: &[Uuid],
) -> Result<(), sqlx::Error> {
    let ends: Vec<Envelope> = ids
        .iter()
        .map(|&id| Envelope::End { id, user_id })
        .collect();
    notify(conn, &ends).await
}

// ---------------------------------------------------------------------------------------------------------------------
// Writes
// ---------------------------------------------------------------------------------------------------------------------

/// `PUT /api/v1/presence/{local_game_id}`, in the caller's transaction, which must commit it: starts or refreshes the
/// live session of this device's local game, and sends its event. `update` must have passed
/// [`PresenceUpdate::check`]. Returns the stored visibility. See the module docs for the lock order.
///
/// - `401` when the user or the device is gone or revoked; `409 games.not_mapped` without a mapping to a live user
///   game of the user; `409 presence.too_many` for a new live session of a user with
///   [`PRESENCE_MAX_LIVE_PER_USER`] already.
/// - The stored visibility is `private` when the desktop sent `private`, the user is private now, a private-mode
///   period of the user overlaps `[started_at, now]`, or the row is already `private` ([ADR 0073]).
/// - A `start` goes out for a new public row and for a public row whose `started_at` changed, if the feed shows it; an
///   `end` for a public row of an identified game that turns private. A heartbeat that changes nothing public sends
///   nothing.
///
/// [ADR 0073]: ../../../docs/decisions/0073-effective-visibility-the-private-session-and-private-mode-periods.md
pub async fn put_live(
    conn: &mut PgConnection,
    user_id: Uuid,
    device_id: Uuid,
    local_game_id: Uuid,
    update: &PresenceUpdate,
) -> Result<Visibility, ApiError> {
    // 1. The user row: serializes with a change of the privacy settings.
    let private_now: bool = sqlx::query_scalar(concat!(
        "SELECT ",
        private_now!(),
        " FROM users u WHERE u.id = $1 FOR SHARE"
    ))
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(ApiError::Unauthenticated)?;
    // 2. The device row: serializes with a revoke.
    sqlx::query_scalar::<_, i32>(
        "SELECT 1 FROM devices WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL FOR SHARE",
    )
    .bind(device_id)
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(ApiError::Unauthenticated)?;
    // 3. The mapping, to a live user game of this user.
    let user_game_id: Uuid = sqlx::query_scalar(
        "SELECT m.user_game_id FROM device_game_mappings m
         JOIN user_games ug ON ug.id = m.user_game_id
         WHERE m.device_id = $1 AND m.local_game_id = $2 AND ug.user_id = $3 AND ug.deleted_at IS NULL",
    )
    .bind(device_id)
    .bind(local_game_id)
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(ApiError::GamesNotMapped)?;
    // 4. The row as it was, and whether the feed may have shown it.
    let old: Option<(OffsetDateTime, String, bool)> = sqlx::query_as(concat!(
        "SELECT started_at, visibility, ",
        shown!(),
        " FROM live_sessions WHERE device_id = $1 AND user_game_id = $2 FOR UPDATE"
    ))
    .bind(device_id)
    .bind(user_game_id)
    .fetch_optional(&mut *conn)
    .await?;
    // 5. The limit, for a new row: the user's other rows.
    if old.is_none() {
        let live: i64 = sqlx::query_scalar("SELECT count(*) FROM live_sessions WHERE user_id = $1")
            .bind(user_id)
            .fetch_one(&mut *conn)
            .await?;
        if live >= i64::from(PRESENCE_MAX_LIVE_PER_USER) {
            return Err(ApiError::PresenceTooMany);
        }
    }
    // 6. The stored visibility: once private, private; and private when a period of the user overlaps the session so
    //    far, `[started_at, now]`. A period never starts in the future, so every period that ends after `started_at`
    //    (or has no end) overlaps it. This keeps a session private whose row went away (the stale job, a remap) while
    //    the user was private, and a heartbeat that moves `started_at` back into a period. Read under the user row's
    //    `FOR SHARE`, so a change of the settings is either seen whole or waits.
    let started_at = OffsetDateTime::from(update.started_at);
    let in_a_period: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM private_mode_periods
             WHERE user_id = $1 AND (ended_at IS NULL OR ended_at > $2))",
    )
    .bind(user_id)
    .bind(started_at)
    .fetch_one(&mut *conn)
    .await?;
    let was_public = old
        .as_ref()
        .map(|(_, visibility, _)| visibility == Visibility::Public.as_str());
    let was_shown = old.as_ref().is_some_and(|&(_, _, shown)| shown);
    let visibility = if update.visibility == Visibility::Private
        || private_now
        || in_a_period
        || was_public == Some(false)
    {
        Visibility::Private
    } else {
        Visibility::Public
    };
    // 7. The upsert. A row that a concurrent start inserted after step 4 takes the update, and keeps a `private`.
    let (id, stored): (Uuid, String) = sqlx::query_as(
        "INSERT INTO live_sessions (id, device_id, user_game_id, user_id, started_at, last_heartbeat_at, visibility)
         VALUES ($1, $2, $3, $4, $5, now(), $6)
         ON CONFLICT (device_id, user_game_id) DO UPDATE SET
             started_at = EXCLUDED.started_at,
             last_heartbeat_at = EXCLUDED.last_heartbeat_at,
             visibility = CASE WHEN live_sessions.visibility = 'private' THEN 'private' ELSE EXCLUDED.visibility END
         RETURNING id, visibility",
    )
    .bind(Uuid::now_v7())
    .bind(device_id)
    .bind(user_game_id)
    .bind(user_id)
    .bind(started_at)
    .bind(visibility.as_str())
    .fetch_one(&mut *conn)
    .await?;
    let visibility = Visibility::parse(&stored).unwrap_or(Visibility::Private);

    // 8. The event.
    match (visibility, old) {
        (Visibility::Public, old) => {
            let announce = old.is_none_or(|(old_start, _, _)| old_start != started_at);
            if announce {
                // Only an entry that the feed shows: an eligible user and an identified game.
                let entries = feed::live_entries(conn, Scope::Session(id)).await?;
                let starts: Vec<Envelope> = entries
                    .into_iter()
                    .map(|entry| Envelope::Start { entry })
                    .collect();
                notify(conn, &starts).await?;
            }
        }
        (Visibility::Private, _) => {
            if was_shown {
                notify(conn, &[Envelope::End { id, user_id }]).await?;
            }
        }
    }
    Ok(visibility)
}

/// `DELETE /api/v1/presence/{local_game_id}`, in the caller's transaction: deletes the live session of this device's
/// local game, if there is one, and sends its `end` if the feed may have shown it (`shown!`). Whatever the user
/// game's state.
pub async fn delete_live(
    conn: &mut PgConnection,
    user_id: Uuid,
    device_id: Uuid,
    local_game_id: Uuid,
) -> Result<(), sqlx::Error> {
    let rows: Vec<(Uuid, Uuid, bool)> = sqlx::query_as(concat!(
        "DELETE FROM live_sessions
         WHERE device_id = $1 AND user_id = $3
           AND user_game_id IN (SELECT user_game_id FROM device_game_mappings WHERE device_id = $1 AND local_game_id = $2)
         RETURNING id, user_id, ",
        shown!()
    ))
    .bind(device_id)
    .bind(local_game_id)
    .bind(user_id)
    .fetch_all(&mut *conn)
    .await?;
    notify_ends(conn, &rows).await
}

/// Deletes every live session of a device, with their `end` events: the device is revoked. In the caller's
/// transaction. Returns how many.
pub async fn end_device(conn: &mut PgConnection, device_id: Uuid) -> Result<u64, sqlx::Error> {
    let rows: Vec<(Uuid, Uuid, bool)> = sqlx::query_as(concat!(
        "DELETE FROM live_sessions
         WHERE id IN (SELECT id FROM live_sessions WHERE device_id = $1 ORDER BY id FOR UPDATE)
         RETURNING id, user_id, ",
        shown!()
    ))
    .bind(device_id)
    .fetch_all(&mut *conn)
    .await?;
    notify_ends(conn, &rows).await?;
    Ok(rows.len() as u64)
}

/// Deletes every live session of a user, with their `end` events: every device is revoked, or the user is disabled
/// or deleted ([ADR 0077]). In the caller's transaction. Returns how many.
///
/// [ADR 0077]: ../../../docs/decisions/0077-disabling-and-deleting-users-as-built.md
pub async fn end_user(conn: &mut PgConnection, user_id: Uuid) -> Result<u64, sqlx::Error> {
    let rows: Vec<(Uuid, Uuid, bool)> = sqlx::query_as(concat!(
        "DELETE FROM live_sessions
         WHERE id IN (SELECT id FROM live_sessions WHERE user_id = $1 ORDER BY id FOR UPDATE)
         RETURNING id, user_id, ",
        shown!()
    ))
    .bind(user_id)
    .fetch_all(&mut *conn)
    .await?;
    notify_ends(conn, &rows).await?;
    Ok(rows.len() as u64)
}

/// A local game of the device moved from `old_user_game` to another user game ([`crate::games::apply_mapping`]):
/// deletes the device's live session of `old_user_game`, with its `end`, unless another local game of the device still
/// maps to it. The desktop's next heartbeat starts the new one. In the caller's transaction.
pub async fn end_device_game(
    conn: &mut PgConnection,
    device_id: Uuid,
    old_user_game: Uuid,
) -> Result<(), sqlx::Error> {
    let rows: Vec<(Uuid, Uuid, bool)> = sqlx::query_as(concat!(
        "DELETE FROM live_sessions
         WHERE device_id = $1 AND user_game_id = $2
           AND NOT EXISTS (
               SELECT 1 FROM device_game_mappings WHERE device_id = $1 AND user_game_id = $2)
         RETURNING id, user_id, ",
        shown!()
    ))
    .bind(device_id)
    .bind(old_user_game)
    .fetch_all(&mut *conn)
    .await?;
    notify_ends(conn, &rows).await
}

/// Deletes these live sessions (locked in ID order), with the `end` of each one that the feed may have shown
/// (`shown!`): the catalog merge's fold of two live sessions of one device ([`crate::catalog`]). In the caller's
/// transaction. Returns how many.
pub async fn end_sessions(conn: &mut PgConnection, ids: &[Uuid]) -> Result<u64, sqlx::Error> {
    if ids.is_empty() {
        return Ok(0);
    }
    let rows: Vec<(Uuid, Uuid, bool)> = sqlx::query_as(concat!(
        "DELETE FROM live_sessions
         WHERE id IN (SELECT id FROM live_sessions WHERE id = ANY($1) ORDER BY id FOR UPDATE)
         RETURNING id, user_id, ",
        shown!()
    ))
    .bind(ids)
    .fetch_all(&mut *conn)
    .await?;
    notify_ends(conn, &rows).await?;
    Ok(rows.len() as u64)
}

/// Sends a `start` for each of these live sessions that the feed shows now ([`feed::live_entries`]), so a client
/// replaces its entry (by ID) with the current one: the catalog merge moved them to another catalog game
/// ([`crate::catalog`]). In the caller's transaction, after the change.
pub async fn announce_sessions(conn: &mut PgConnection, ids: &[Uuid]) -> Result<(), sqlx::Error> {
    let mut starts = Vec::new();
    for &id in ids {
        starts.extend(
            feed::live_entries(conn, Scope::Session(id))
                .await?
                .into_iter()
                .map(|entry| Envelope::Start { entry }),
        );
    }
    notify(conn, &starts).await
}

/// The stale job's work: deletes every live session without a heartbeat for [`STALE_AFTER`], with the `end` of each
/// one that the feed may have shown (`shown!`), in one transaction. A row that a heartbeat holds is skipped. Returns how many.
pub async fn sweep_stale(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let rows: Vec<(Uuid, Uuid, bool)> = sqlx::query_as(concat!(
        "DELETE FROM live_sessions
         WHERE id IN (
             SELECT id FROM live_sessions WHERE last_heartbeat_at < now() - make_interval(secs => $1)
             ORDER BY id FOR UPDATE SKIP LOCKED)
           AND last_heartbeat_at < now() - make_interval(secs => $1)
         RETURNING id, user_id, ",
        shown!()
    ))
    .bind(STALE_AFTER.as_secs_f64())
    .fetch_all(&mut *tx)
    .await?;
    notify_ends(&mut tx, &rows).await?;
    tx.commit().await?;
    Ok(rows.len() as u64)
}

/// Runs [`sweep_stale`] every minute under its job lock ([`jobs::PRESENCE_STALE`]).
pub fn spawn_stale(pool: PgPool) -> tokio::task::JoinHandle<()> {
    let job_pool = pool.clone();
    jobs::spawn(pool, jobs::PRESENCE_STALE, move || {
        let pool = job_pool.clone();
        async move {
            let deleted = sweep_stale(&pool).await?;
            if deleted > 0 {
                tracing::debug!(deleted, "deleted stale live sessions");
            }
            Ok(())
        }
    })
}

/// The whole feed: one read of the database.
pub async fn read_feed(pool: &PgPool) -> Result<PresenceFeed, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    Ok(PresenceFeed {
        entries: feed::live_entries(&mut conn, Scope::Everyone).await?,
    })
}

// ---------------------------------------------------------------------------------------------------------------------
// The hub
// ---------------------------------------------------------------------------------------------------------------------

/// The timings and limits of the streams of one replica. [`Default`] has the values of [ADR 0075]; tests shorten
/// them.
///
/// [ADR 0075]: ../../../docs/decisions/0075-presence-the-sse-feed-and-the-relay-between-replicas.md
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamSettings {
    /// The interval of the comment line.
    pub keepalive: Duration,
    /// How long a stream lives.
    pub lifetime: Duration,
    /// The most streams of one user. One more is `429 rate_limited`.
    pub per_user: usize,
    /// The most streams in all. One more is `503 presence.busy`.
    pub total: usize,
}

impl Default for StreamSettings {
    fn default() -> Self {
        Self {
            keepalive: Duration::from_secs(PRESENCE_KEEPALIVE_SECONDS.into()),
            lifetime: Duration::from_secs(PRESENCE_STREAM_LIFETIME_SECONDS.into()),
            per_user: PRESENCE_STREAMS_PER_USER as usize,
            total: PRESENCE_STREAMS_PER_REPLICA as usize,
        }
    }
}

/// The presence state of one replica: the broadcast channel, the listener's state, the stream slots and the shutdown
/// signal. Cheap to clone. See the module docs.
#[derive(Clone)]
pub struct PresenceHub(Arc<Inner>);

struct Inner {
    events: broadcast::Sender<HubEvent>,
    shutdown: watch::Sender<bool>,
    listening: watch::Sender<bool>,
    /// The backend PID of the listener's connection while it listens, else 0.
    listener_pid: AtomicI32,
    settings: StreamSettings,
    slots: Mutex<SlotCounts>,
    /// The snapshots that this hub has read ([`PresenceHub::read_feed`]). For tests.
    snapshot_reads: AtomicU64,
}

#[derive(Default)]
struct SlotCounts {
    total: usize,
    users: HashMap<Uuid, usize>,
}

impl Default for PresenceHub {
    fn default() -> Self {
        Self::new(StreamSettings::default())
    }
}

impl PresenceHub {
    /// A hub without a listener: [`PresenceHub::spawn_listener`] starts it.
    pub fn new(settings: StreamSettings) -> Self {
        let (events, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self(Arc::new(Inner {
            events,
            shutdown: watch::Sender::new(false),
            listening: watch::Sender::new(false),
            listener_pid: AtomicI32::new(0),
            settings,
            slots: Mutex::default(),
            snapshot_reads: AtomicU64::new(0),
        }))
    }

    pub fn settings(&self) -> &StreamSettings {
        &self.0.settings
    }

    /// A receiver of the events that the listener publishes from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<HubEvent> {
        self.0.events.subscribe()
    }

    /// Ends every stream, now and of any later request: the server starts its graceful shutdown.
    pub fn shutdown(&self) {
        self.0.shutdown.send_replace(true);
    }

    /// Completes once the listener listens. For tests, which must not write before it does.
    pub async fn wait_listening(&self) {
        let mut listening = self.0.listening.subscribe();
        // The sender lives in `self`.
        let _ = listening.wait_for(|&on| on).await;
    }

    /// The backend PID of the listener's connection while it listens. For tests that cut it.
    pub fn listener_pid(&self) -> Option<i32> {
        match self.0.listener_pid.load(Ordering::Acquire) {
            0 => None,
            pid => Some(pid),
        }
    }

    /// Publishes one event to this replica's streams. Only the listener calls it (and tests).
    pub(crate) fn publish(&self, event: HubEvent) {
        // No receiver is not an error.
        let _ = self.0.events.send(event);
    }

    /// Starts the listener task on its own connection to the database of `pool`, outside the pool. It reads its
    /// snapshots through `pool`. Abort the handle to stop it.
    pub fn spawn_listener(&self, pool: &PgPool) -> tokio::task::JoinHandle<()> {
        let options = (*pool.connect_options())
            .clone()
            .application_name("gtt-presence-listener");
        tokio::spawn(listen(self.clone(), options, pool.clone()))
    }

    /// The whole feed ([`read_feed`]), counted in [`PresenceHub::snapshot_reads`]: the snapshot of a new stream, of
    /// a stream that lagged, and the listener's shared one.
    pub async fn read_feed(&self, pool: &PgPool) -> Result<PresenceFeed, sqlx::Error> {
        self.0.snapshot_reads.fetch_add(1, Ordering::Relaxed);
        read_feed(pool).await
    }

    /// How many snapshots this hub has read. For tests.
    pub fn snapshot_reads(&self) -> u64 {
        self.0.snapshot_reads.load(Ordering::Relaxed)
    }

    /// A stream slot for `user`: `429 rate_limited` (`Retry-After: 5`) when the user holds
    /// [`StreamSettings::per_user`], `503 presence.busy` when the replica holds [`StreamSettings::total`].
    pub fn try_stream_slot(&self, user: Uuid) -> Result<StreamSlot, ApiError> {
        let mut slots = self
            .0
            .slots
            .lock()
            .expect("the stream slots are not poisoned");
        let held = slots.users.get(&user).copied().unwrap_or(0);
        if held >= self.0.settings.per_user {
            return Err(ApiError::RateLimited {
                retry_after_secs: STREAM_RETRY_AFTER_SECS,
            });
        }
        if slots.total >= self.0.settings.total {
            return Err(ApiError::PresenceBusy);
        }
        slots.total += 1;
        *slots.users.entry(user).or_insert(0) += 1;
        Ok(StreamSlot {
            hub: self.0.clone(),
            user,
        })
    }

    /// The streams that this replica holds.
    pub fn open_streams(&self) -> usize {
        self.0
            .slots
            .lock()
            .expect("the stream slots are not poisoned")
            .total
    }

    /// The body of a stream: see the module docs. `events` must have subscribed before `snapshot` was read, so no event
    /// falls between them. `pool` serves the snapshot after a lag. The producer task holds `slot` until it ends.
    pub fn open_stream(
        &self,
        pool: PgPool,
        events: broadcast::Receiver<HubEvent>,
        snapshot: PresenceFeed,
        slot: StreamSlot,
    ) -> Body {
        let (tx, rx) = mpsc::channel(STREAM_BUFFER);
        tokio::spawn(produce(self.clone(), pool, events, snapshot, tx, slot));
        Body::new(StreamBody { rx })
    }
}

/// One stream's slot ([`PresenceHub::try_stream_slot`]); free when dropped.
pub struct StreamSlot {
    hub: Arc<Inner>,
    user: Uuid,
}

impl Drop for StreamSlot {
    fn drop(&mut self) {
        let mut slots = self
            .hub
            .slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        slots.total = slots.total.saturating_sub(1);
        if let Some(held) = slots.users.get_mut(&self.user) {
            *held -= 1;
            if *held == 0 {
                slots.users.remove(&self.user);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The listener
// ---------------------------------------------------------------------------------------------------------------------

async fn listen(hub: PresenceHub, options: PgConnectOptions, pool: PgPool) {
    let mut backoff = LISTENER_BACKOFF_MIN;
    loop {
        match connect(&options).await {
            Ok((mut listener, pid)) => {
                // Events may have been lost while nothing listened: one snapshot, read after the `LISTEN`, for every
                // stream of the replica.
                let snapshot = match hub.read_feed(&pool).await {
                    Ok(snapshot) => snapshot,
                    Err(error) => {
                        tracing::warn!(%error, "the presence listener cannot read a snapshot");
                        drop(listener);
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(LISTENER_BACKOFF_MAX);
                        continue;
                    }
                };
                backoff = LISTENER_BACKOFF_MIN;
                hub.0.listener_pid.store(pid, Ordering::Release);
                hub.publish(HubEvent::Snapshot(Arc::new(snapshot)));
                hub.0.listening.send_replace(true);
                tracing::debug!(pid, "the presence listener listens");
                loop {
                    match listener.try_recv().await {
                        Ok(Some(notification)) => relay(&hub, notification.payload()),
                        Ok(None) => {
                            tracing::warn!("the presence listener lost its connection");
                            break;
                        }
                        Err(error) => {
                            tracing::warn!(%error, "the presence listener failed");
                            break;
                        }
                    }
                }
                hub.0.listening.send_replace(false);
                hub.0.listener_pid.store(0, Ordering::Release);
            }
            Err(error) => {
                tracing::warn!(%error, "the presence listener cannot connect");
            }
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(LISTENER_BACKOFF_MAX);
    }
}

/// A listener on its own connection: a pool of one, apart from the server's pool, which only reconnects.
async fn connect(options: &PgConnectOptions) -> Result<(PgListener, i32), sqlx::Error> {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .min_connections(0)
        .max_lifetime(None)
        .idle_timeout(None)
        .acquire_timeout(LISTENER_CONNECT_TIMEOUT)
        .connect_lazy_with(options.clone());
    let mut listener = PgListener::connect_with(&pool).await?;
    listener.ignore_pool_close_event(true);
    // A lost connection ends `try_recv` with `Ok(None)`; [`listen`] connects again with its backoff.
    listener.eager_reconnect(false);
    listener.listen(CHANNEL).await?;
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut listener)
        .await?;
    Ok((listener, pid))
}

fn relay(hub: &PresenceHub, payload: &str) {
    match serde_json::from_str::<Envelope>(payload) {
        Ok(envelope) => hub.publish(envelope.into()),
        Err(error) => tracing::warn!(%error, "an unreadable presence event; ignored"),
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The stream
// ---------------------------------------------------------------------------------------------------------------------

/// The body of a stream: the frames of its producer. It ends when the producer has ended and every frame is taken.
struct StreamBody {
    rx: mpsc::Receiver<Bytes>,
}

impl http_body::Body for StreamBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        self.get_mut()
            .rx
            .poll_recv(cx)
            .map(|frame| frame.map(|bytes| Ok(Frame::data(bytes))))
    }
}

/// One SSE event with a JSON data line.
fn event_frame(name: &str, data: &impl Serialize) -> Option<Bytes> {
    match serde_json::to_string(data) {
        Ok(json) => Some(Bytes::from(format!("event: {name}\ndata: {json}\n\n"))),
        Err(error) => {
            tracing::error!(%error, "cannot encode a presence stream event");
            None
        }
    }
}

const KEEPALIVE_FRAME: &[u8] = b": keep-alive\n\n";

/// Completes when the server shuts down ([`PresenceHub::shutdown`]).
async fn shut_down(shutdown: &mut watch::Receiver<bool>) {
    // The sender lives in the hub, which the producer holds; the guard is dropped at once.
    let _ = shutdown.wait_for(|&down| down).await;
}

/// Where a producer sends its frames, and when it must stop. Holds the stream's slot.
struct Out {
    /// Before `tx`: fields drop in order, so the slot is free by the time the body sees its end.
    _slot: StreamSlot,
    tx: mpsc::Sender<Bytes>,
    deadline: Instant,
    shutdown: watch::Receiver<bool>,
}

impl Out {
    /// Sends one frame; `false` when the stream must end: the client is gone, the lifetime is over, or the server
    /// shuts down.
    async fn send(&mut self, frame: Bytes) -> bool {
        tokio::select! {
            biased;
            () = shut_down(&mut self.shutdown) => false,
            () = tokio::time::sleep_until(self.deadline) => false,
            sent = self.tx.send(frame) => sent.is_ok(),
        }
    }
}

async fn produce(
    hub: PresenceHub,
    pool: PgPool,
    mut events: broadcast::Receiver<HubEvent>,
    snapshot: PresenceFeed,
    tx: mpsc::Sender<Bytes>,
    slot: StreamSlot,
) {
    let settings = *hub.settings();
    let mut out = Out {
        _slot: slot,
        tx,
        deadline: Instant::now() + settings.lifetime,
        shutdown: hub.0.shutdown.subscribe(),
    };
    let mut shutdown = out.shutdown.clone();
    let retry = Bytes::from(format!("retry: {PRESENCE_RETRY_MS}\n\n"));
    if !out.send(retry).await {
        return;
    }
    let Some(first) = event_frame(PRESENCE_EVENT_SNAPSHOT, &snapshot) else {
        return;
    };
    if !out.send(first).await {
        return;
    }
    let mut keepalive =
        tokio::time::interval_at(Instant::now() + settings.keepalive, settings.keepalive);
    keepalive.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let frame = tokio::select! {
            biased;
            () = shut_down(&mut shutdown) => break,
            () = tokio::time::sleep_until(out.deadline) => break,
            () = out.tx.closed() => break,
            event = events.recv() => match event {
                Ok(HubEvent::Start(entry)) => event_frame(PRESENCE_EVENT_START, entry.as_ref()),
                Ok(HubEvent::End(end)) => event_frame(PRESENCE_EVENT_END, &end),
                Ok(HubEvent::Snapshot(feed)) => event_frame(PRESENCE_EVENT_SNAPSHOT, feed.as_ref()),
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    // Its own read: the events it missed are its alone.
                    match hub.read_feed(&pool).await {
                        Ok(feed) => event_frame(PRESENCE_EVENT_SNAPSHOT, &feed),
                        Err(error) => {
                            // The browser reconnects and reads a snapshot then.
                            tracing::warn!(%error, "cannot read a presence snapshot; the stream ends");
                            break;
                        }
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
            _ = keepalive.tick() => Some(Bytes::from_static(KEEPALIVE_FRAME)),
        };
        if let Some(frame) = frame
            && !out.send(frame).await
        {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use protocol::{PublicGame, PublicUser, WireTime};
    use serde_json::json;

    use super::*;

    fn entry(name_char: char) -> LivePresence {
        LivePresence {
            id: Uuid::from_bytes([7; 16]),
            user: PublicUser {
                id: Uuid::from_bytes([1; 16]),
                username: name_char
                    .to_string()
                    .repeat(crate::auth::validate::USERNAME_MAX_CHARS),
                display_name: Some(
                    name_char
                        .to_string()
                        .repeat(crate::auth::validate::DISPLAY_NAME_MAX_CHARS),
                ),
                avatar: Some(Uuid::from_bytes([3; 16])),
            },
            game: PublicGame {
                game_id: Uuid::from_bytes([2; 16]),
                // The catalog's limit, longer than any user game's display name.
                name: name_char.to_string().repeat(500),
                verified: true,
                sgdb_id: Some(protocol::MAX_SGDB_ID),
            },
            started_at: "2026-12-20T10:00:00Z".parse::<WireTime>().unwrap(),
        }
    }

    #[test]
    fn the_envelope_has_the_documented_shape() {
        let start = Envelope::Start { entry: entry('a') };
        let value = serde_json::to_value(&start).unwrap();
        assert_eq!(value["kind"], "start");
        assert_eq!(value["entry"]["id"], Uuid::from_bytes([7; 16]).to_string());
        assert_eq!(serde_json::from_value::<Envelope>(value).unwrap(), start);

        let id = Uuid::from_bytes([7; 16]);
        let user_id = Uuid::from_bytes([1; 16]);
        let end = Envelope::End { id, user_id };
        let value = json!({ "kind": "end", "id": id, "user_id": user_id });
        assert_eq!(serde_json::to_value(&end).unwrap(), value);
        assert_eq!(serde_json::from_value::<Envelope>(value).unwrap(), end);
        assert_eq!(
            HubEvent::from(end),
            HubEvent::End(PresenceEnd { id, user_id })
        );
    }

    #[test]
    fn the_longest_start_fits_a_notify_payload() {
        // A 4-byte character, and a control character that JSON writes as `\u001f` (6 bytes), at every limit.
        for name_char in ['\u{1F3AE}', '\u{1F}', '"'] {
            let payload = serde_json::to_string(&Envelope::Start {
                entry: entry(name_char),
            })
            .unwrap();
            assert!(
                payload.len() <= NOTIFY_PAYLOAD_MAX,
                "{name_char:?}: {} bytes",
                payload.len()
            );
        }
    }

    #[test]
    fn stream_slots_are_counted_per_user_and_in_all() {
        let hub = PresenceHub::new(StreamSettings {
            per_user: 2,
            total: 3,
            ..StreamSettings::default()
        });
        let (alice, bob, carol) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let a1 = hub.try_stream_slot(alice).unwrap();
        let _a2 = hub.try_stream_slot(alice).unwrap();
        assert!(matches!(
            hub.try_stream_slot(alice),
            Err(ApiError::RateLimited {
                retry_after_secs: 5
            })
        ));
        let _b1 = hub.try_stream_slot(bob).unwrap();
        assert!(matches!(
            hub.try_stream_slot(carol),
            Err(ApiError::PresenceBusy)
        ));
        assert_eq!(hub.open_streams(), 3);
        drop(a1);
        assert_eq!(hub.open_streams(), 2);
        let _c1 = hub.try_stream_slot(carol).unwrap();
        // Alice is under her own limit, but the replica is full.
        assert!(matches!(
            hub.try_stream_slot(alice),
            Err(ApiError::PresenceBusy)
        ));
    }
}
