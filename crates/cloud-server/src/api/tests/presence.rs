//! Presence ([ADR 0072], [ADR 0075]): the writes, the feed, the stream, every path that ends a live session, and the
//! relay between two replicas on one database.
//!
//! A test that needs events starts a [`Replica`]: a server whose presence listener runs. Every replica publishes only
//! what its listener receives, so a single replica exercises the relay too. A stream's body is read frame by frame
//! ([`Sse`]); a test that checks that nothing was sent makes a later, visible write and checks that its event comes
//! first.
//!
//! A write that committed before a stream subscribed can reach the listener after it: its `start` then repeats an
//! entry of the stream's snapshot (a client replaces it by ID). A test that writes before it opens a stream, or that
//! gets a snapshot while writes go on, skips such repeats ([`Sse::next_new`]) and checks the rest as before.
//!
//! [ADR 0072]: ../../../../../docs/decisions/0072-c2-social-wire-types-their-release-and-the-s2-routes.md
//! [ADR 0075]: ../../../../../docs/decisions/0075-presence-the-sse-feed-and-the-relay-between-replicas.md

use std::{ops::Deref, sync::Arc, time::Duration as StdDuration};

use axum::{
    body::Body,
    http::{StatusCode, header},
};
use http_body_util::BodyExt;
use protocol::{PresenceUpdate, Visibility, WireTime};
use serde_json::{Value, json};
use sqlx::PgPool;
use time::{Duration, OffsetDateTime};
use tokio::{sync::broadcast, task::JoinHandle};
use uuid::Uuid;

use super::{NoAssets, PASSWORD, Reply, Server, pairing::Tokens};
use crate::{
    auth::limits::PRESENCE_PER_DEVICE_BURST,
    error::ApiError,
    presence::{self, HubEvent, StreamSettings},
    testing::{config, db_test, hasher, state_with_config},
};

const FEED: &str = "/api/v1/presence";
const STREAM: &str = "/api/v1/presence/stream";
/// How long a test waits for something that must happen.
const WAIT: StdDuration = StdDuration::from_secs(10);

fn wire(time: OffsetDateTime) -> String {
    WireTime::try_from(time).unwrap().to_string()
}

/// A `started_at` 2 s from now: after a private-mode period that ended just now.
fn after_now() -> String {
    wire(OffsetDateTime::now_utc().replace_millisecond(0).unwrap() + Duration::seconds(2))
}

/// A `started_at` this many minutes ago.
fn minutes_ago(minutes: i64) -> String {
    let now = OffsetDateTime::now_utc().replace_millisecond(0).unwrap();
    wire(now - Duration::minutes(minutes))
}

fn presence_path(local_game: impl std::fmt::Display) -> String {
    format!("{FEED}/{local_game}")
}

/// A user with a paired device.
struct Player {
    id: Uuid,
    cookie: String,
    device: Tokens,
}

impl Server {
    async fn player(&self, name: &str) -> Player {
        let (id, cookie) = self.logged_in(&format!("{name}@example.com"), name).await;
        let device = self.pair(&cookie, None).await;
        Player { id, cookie, device }
    }

    /// Maps a new local game of the device: to the catalog game of `sgdb_id` (unverified: no SGDB key), or
    /// unidentified. Returns the local game and the user game.
    async fn presence_game(&self, access: &str, sgdb_id: Option<u64>, name: &str) -> (Uuid, Uuid) {
        let local = Uuid::now_v7();
        let body = match sgdb_id {
            Some(id) => json!({ "sgdb_id": id, "name": name }),
            None => json!({ "unidentified": true, "name": name }),
        };
        let reply = self
            .post(&format!("/api/v1/devices/me/games/{local}:map"), body)
            .bearer(access)
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        (
            local,
            reply.json["user_game"]["id"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap(),
        )
    }

    async fn put_presence(
        &self,
        access: &str,
        local: Uuid,
        started_at: &str,
        visibility: &str,
    ) -> Reply {
        self.put(
            &presence_path(local),
            json!({ "started_at": started_at, "visibility": visibility }),
        )
        .bearer(access)
        .send()
        .await
    }

    /// A `PUT` that must succeed. Returns the acknowledged visibility.
    async fn go_live(
        &self,
        access: &str,
        local: Uuid,
        started_at: &str,
        visibility: &str,
    ) -> String {
        let reply = self
            .put_presence(access, local, started_at, visibility)
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        reply.json["visibility"].as_str().unwrap().to_owned()
    }

    async fn end_live(&self, access: &str, local: Uuid) {
        let reply = self
            .delete(&presence_path(local))
            .bearer(access)
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
    }

    /// The live session of a user game: its ID, `started_at` and visibility.
    async fn live_row(&self, user_game: Uuid) -> Option<(Uuid, OffsetDateTime, String)> {
        sqlx::query_as(
            "SELECT id, started_at, visibility FROM live_sessions WHERE user_game_id = $1",
        )
        .bind(user_game)
        .fetch_optional(self.pool())
        .await
        .unwrap()
    }

    /// `GET /api/v1/presence`, which must succeed: the entries.
    async fn feed(&self, cookie: &str) -> Vec<Value> {
        let reply = self.get(FEED).session(cookie).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        reply.json["entries"].as_array().unwrap().clone()
    }

    /// Opens a stream, which must succeed, and reads its `retry:` and first snapshot. Returns the stream and the
    /// snapshot's entries.
    async fn stream(&self, cookie: &str) -> (Sse, Vec<Value>) {
        let response = self.get(STREAM).session(cookie).send_raw().await;
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert_eq!(headers[header::CONTENT_TYPE], "text/event-stream");
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(headers["x-accel-buffering"], "no");
        let mut sse = Sse::new(response.into_body());
        assert_eq!(sse.next().await, Frame::Retry(5000));
        let snapshot = sse.snapshot().await;
        (sse, snapshot)
    }

    async fn set_user(&self, sql: &'static str, user: Uuid) {
        sqlx::query(sql)
            .bind(user)
            .execute(self.pool())
            .await
            .unwrap();
    }
}

fn entry_ids(entries: &[Value]) -> Vec<String> {
    entries
        .iter()
        .map(|e| e["id"].as_str().unwrap().to_owned())
        .collect()
}

// ---------------------------------------------------------------------------------------------------------------
// Reading a stream

/// One frame of a stream.
#[derive(Debug, Clone, PartialEq)]
enum Frame {
    Retry(u32),
    Comment,
    Event(String, Value),
}

/// A stream's body, read frame by frame.
struct Sse {
    body: Body,
    buffer: String,
}

impl Sse {
    fn new(body: Body) -> Self {
        Self {
            body,
            buffer: String::new(),
        }
    }

    /// The next frame within `limit`; `None` when the stream ended or nothing came.
    async fn next_within(&mut self, limit: StdDuration) -> Option<Frame> {
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            if let Some(end) = self.buffer.find("\n\n") {
                let block: String = self.buffer.drain(..end + 2).collect();
                return Some(parse_block(block.trim_end()));
            }
            let frame = tokio::time::timeout_at(deadline, self.body.frame())
                .await
                .ok()??;
            let data = frame.unwrap().into_data().unwrap();
            self.buffer.push_str(std::str::from_utf8(&data).unwrap());
        }
    }

    async fn next(&mut self) -> Frame {
        self.next_within(WAIT).await.expect("a frame of the stream")
    }

    /// The next frame that is not a comment.
    async fn event(&mut self) -> (String, Value) {
        loop {
            match self.next().await {
                Frame::Comment => {}
                Frame::Event(name, data) => return (name, data),
                other => panic!("not an event: {other:?}"),
            }
        }
    }

    async fn snapshot(&mut self) -> Vec<Value> {
        let (name, data) = self.event().await;
        assert_eq!(name, "snapshot", "{data}");
        data["entries"].as_array().unwrap().clone()
    }

    /// The next event must be a `start`: its entry.
    async fn start(&mut self) -> Value {
        let (name, data) = self.event().await;
        assert_eq!(name, "start", "{data}");
        data
    }

    /// The next event that is not a `start` equal to an entry of `known` (a repeat of a snapshot's entry).
    async fn next_new(&mut self, known: &[Value]) -> (String, Value) {
        loop {
            let (name, data) = self.event().await;
            if !(name == "start" && known.contains(&data)) {
                return (name, data);
            }
        }
    }

    /// The next event must be an `end` of this live session.
    async fn expect_end(&mut self, id: Uuid, user_id: Uuid) {
        let (name, data) = self.event().await;
        assert_eq!(name, "end", "{data}");
        assert_eq!(data, json!({ "id": id, "user_id": user_id }));
    }

    /// `true` when the body ends within `limit`, after any frames still in it.
    async fn ends_within(&mut self, limit: StdDuration) -> bool {
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            match tokio::time::timeout_at(deadline, self.body.frame()).await {
                Err(_) => return false,
                Ok(None) => return true,
                Ok(Some(_)) => {}
            }
        }
    }
}

fn parse_block(block: &str) -> Frame {
    if block.lines().all(|line| line.starts_with(':')) {
        return Frame::Comment;
    }
    if let Some(retry) = block.strip_prefix("retry: ") {
        return Frame::Retry(retry.parse().unwrap());
    }
    let mut lines = block.lines();
    let name = lines
        .next()
        .unwrap()
        .strip_prefix("event: ")
        .unwrap()
        .to_owned();
    let data = lines.next().unwrap().strip_prefix("data: ").unwrap();
    assert_eq!(lines.next(), None, "one data line: {block}");
    (name, serde_json::from_str(data).unwrap()).into()
}

impl From<(String, Value)> for Frame {
    fn from((name, data): (String, Value)) -> Self {
        Self::Event(name, data)
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Replicas

/// A server whose presence listener runs. Stop it with [`Replica::stop`], so its connection is gone before the test
/// database is dropped.
struct Replica {
    server: Server,
    listener: JoinHandle<()>,
}

impl Deref for Replica {
    type Target = Server;

    fn deref(&self) -> &Server {
        &self.server
    }
}

impl Replica {
    async fn start(pool: PgPool, settings: StreamSettings) -> Self {
        let state = state_with_config(pool, config(), hasher(4), NoAssets).with_presence(settings);
        let listener = state.presence().spawn_listener(state.db());
        tokio::time::timeout(WAIT, state.presence().wait_listening())
            .await
            .expect("the listener listens");
        Self {
            server: Server::from_state(state),
            listener,
        }
    }

    async fn new(pool: PgPool) -> Self {
        Self::start(pool, StreamSettings::default()).await
    }

    fn hub(&self) -> &presence::PresenceHub {
        self.state.presence()
    }

    async fn stop(self) {
        let pid = self.hub().listener_pid();
        let Self { server, listener } = self;
        listener.abort();
        let _ = listener.await;
        if let Some(pid) = pid {
            wait_until_gone(server.pool(), pid).await;
        }
    }
}

/// Waits until the backend `pid` has exited.
async fn wait_until_gone(pool: &PgPool, pid: i32) {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let alive: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE pid = $1)")
                .bind(pid)
                .fetch_one(pool)
                .await
                .unwrap();
        if !alive {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "backend {pid} is still there"
        );
        tokio::time::sleep(StdDuration::from_millis(20)).await;
    }
}

/// Waits until the hub holds `open` streams: a stream's producer frees its slot when it notices that its body is
/// gone.
async fn wait_for_streams(hub: &presence::PresenceHub, open: usize) {
    tokio::time::timeout(WAIT, async {
        while hub.open_streams() != open {
            tokio::time::sleep(StdDuration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} streams, not {open}", hub.open_streams()));
}

/// The next hub event within [`WAIT`].
async fn hub_event(events: &mut broadcast::Receiver<HubEvent>) -> HubEvent {
    tokio::time::timeout(WAIT, events.recv())
        .await
        .expect("a hub event")
        .unwrap()
}

fn start_id(event: &HubEvent) -> Uuid {
    match event {
        HubEvent::Start(entry) => entry.id,
        other => panic!("not a start: {other:?}"),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Writes

db_test! {
    async fn a_put_starts_a_live_session_heartbeats_keep_it_and_a_delete_ends_it(pool: PgPool) {
        let replica = Replica::new(pool).await;
        let mut events = replica.hub().subscribe();
        let alice = replica.player("alice").await;
        let (game, user_game) = replica.presence_game(&alice.device.access, Some(10), "Hades").await;
        let started = minutes_ago(10);

        assert_eq!(replica.go_live(&alice.device.access, game, &started, "public").await, "public");
        let (id, stored_start, visibility) = replica.live_row(user_game).await.unwrap();
        assert_eq!(wire(stored_start), started);
        assert_eq!(visibility, "public");
        let HubEvent::Start(entry) = hub_event(&mut events).await else { panic!("a start") };
        assert_eq!(entry.id, id);
        assert_eq!(entry.user.id, alice.id);
        assert_eq!(entry.user.username, "alice");
        assert_eq!(entry.game.name, "Hades");
        assert!(!entry.game.verified);
        assert_eq!(wire(entry.started_at.into()), started);

        // A heartbeat keeps the ID, moves the heartbeat and sends nothing.
        sqlx::query("UPDATE live_sessions SET last_heartbeat_at = now() - interval '1 minute'")
            .execute(replica.pool()).await.unwrap();
        assert_eq!(replica.go_live(&alice.device.access, game, &started, "public").await, "public");
        assert_eq!(replica.live_row(user_game).await.unwrap().0, id);
        assert_eq!(replica.count("SELECT count(*) FROM live_sessions WHERE last_heartbeat_at > now() - interval '5 seconds'").await, 1);

        // A new `started_at` keeps the ID and announces it again.
        let restarted = minutes_ago(2);
        replica.go_live(&alice.device.access, game, &restarted, "public").await;
        let event = hub_event(&mut events).await;
        assert_eq!(start_id(&event), id);
        let HubEvent::Start(entry) = event else { unreachable!() };
        assert_eq!(wire(entry.started_at.into()), restarted);

        // The delete ends it; another delete, or one of an unmapped game, is fine.
        replica.end_live(&alice.device.access, game).await;
        assert_eq!(hub_event(&mut events).await, HubEvent::End(protocol::PresenceEnd { id, user_id: alice.id }));
        assert!(replica.live_row(user_game).await.is_none());
        replica.end_live(&alice.device.access, game).await;
        replica.end_live(&alice.device.access, Uuid::now_v7()).await;

        // A start after the end is a new live session.
        replica.go_live(&alice.device.access, game, &restarted, "public").await;
        let new_id = start_id(&hub_event(&mut events).await);
        assert_ne!(new_id, id);
        assert_eq!(replica.live_row(user_game).await.unwrap().0, new_id);

        // A local game that is not a UUID is not found.
        let reply = replica.put(&presence_path("not-a-uuid"), json!({ "started_at": restarted, "visibility": "public" }))
            .bearer(&alice.device.access).send().await;
        reply.assert_error(StatusCode::NOT_FOUND, "not_found");
        let reply = replica.delete(&presence_path("not-a-uuid")).bearer(&alice.device.access).send().await;
        reply.assert_error(StatusCode::NOT_FOUND, "not_found");
        replica.stop().await;
    }
}

db_test! {
    async fn a_put_refuses_an_unmapped_or_deleted_game_and_a_start_out_of_range(pool: PgPool) {
        let server = Server::new(pool);
        let alice = server.player("alice").await;
        let (game, user_game) = server.presence_game(&alice.device.access, None, "Hades").await;

        let reply = server.put_presence(&alice.device.access, Uuid::now_v7(), &minutes_ago(1), "public").await;
        reply.assert_error(StatusCode::CONFLICT, "games.not_mapped");
        // Another user's mapping is not this device's.
        let bob = server.player("bob").await;
        let reply = server.put_presence(&bob.device.access, game, &minutes_ago(1), "public").await;
        reply.assert_error(StatusCode::CONFLICT, "games.not_mapped");

        let ahead = wire(OffsetDateTime::now_utc() + Duration::minutes(6));
        let old = wire(OffsetDateTime::now_utc() - Duration::days(7) - Duration::minutes(1));
        for started_at in [ahead, old] {
            let reply = server.put_presence(&alice.device.access, game, &started_at, "public").await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
            assert_eq!(reply.json["details"], json!({ "started_at": "validation.out_of_range" }));
        }
        let reply = server.put(&presence_path(game), json!({ "started_at": minutes_ago(1) }))
            .bearer(&alice.device.access).send().await;
        assert_eq!(reply.json["details"], json!({ "body": "validation.invalid_body" }));

        sqlx::query("UPDATE user_games SET deleted_at = now() WHERE id = $1").bind(user_game)
            .execute(server.pool()).await.unwrap();
        let reply = server.put_presence(&alice.device.access, game, &minutes_ago(1), "public").await;
        reply.assert_error(StatusCode::CONFLICT, "games.not_mapped");
        assert_eq!(server.count("SELECT count(*) FROM live_sessions").await, 0);
    }
}

db_test! {
    async fn a_seventeenth_live_session_of_a_user_is_too_many(pool: PgPool) {
        let server = Server::new(pool);
        let alice = server.player("alice").await;
        let second = server.pair(&alice.cookie, None).await;
        let mut games = Vec::new();
        for n in 0..17 {
            let access = if n % 2 == 0 { &alice.device.access } else { &second.access };
            let (game, _) = server.presence_game(access, None, &format!("Game {n}")).await;
            games.push((access.clone(), game));
        }
        let started = minutes_ago(1);
        for (access, game) in &games[..16] {
            server.go_live(access, *game, &started, "public").await;
        }
        let (access, last) = &games[16];
        let reply = server.put_presence(access, *last, &started, "public").await;
        reply.assert_error(StatusCode::CONFLICT, "presence.too_many");
        // The 16 still heartbeat.
        let (access, first) = &games[0];
        server.go_live(access, *first, &started, "private").await;
        // One ends, and the 17th game starts.
        server.end_live(access, *first).await;
        let (access, last) = &games[16];
        server.go_live(access, *last, &started, "public").await;
        assert_eq!(server.count("SELECT count(*) FROM live_sessions").await, 16);
        // Another user has a limit of their own.
        let bob = server.player("bob").await;
        let (bobs_game, _) = server.presence_game(&bob.device.access, None, "Celeste").await;
        server.go_live(&bob.device.access, bobs_game, &started, "public").await;
    }
}

db_test! {
    async fn a_live_session_that_was_private_stays_private(pool: PgPool) {
        let server = Server::new(pool);
        let alice = server.player("alice").await;
        let (game, user_game) = server.presence_game(&alice.device.access, Some(10), "Hades").await;
        let (other, _) = server.presence_game(&alice.device.access, Some(11), "Celeste").await;
        let started = minutes_ago(5);

        // The desktop's private, then public again: private.
        assert_eq!(server.go_live(&alice.device.access, game, &started, "private").await, "private");
        assert_eq!(server.go_live(&alice.device.access, game, &started, "public").await, "private");

        // A private session makes a new start private, and it stays private after the session ends.
        let privacy = |mode: &str| json!({ "private_session": { "mode": mode } });
        let reply = server.patch("/api/v1/me/privacy", privacy("on")).session(&alice.cookie).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(server.go_live(&alice.device.access, other, &started, "public").await, "private");
        let reply = server.patch("/api/v1/me/privacy", privacy("off")).session(&alice.cookie).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(server.go_live(&alice.device.access, other, &started, "public").await, "private");
        assert_eq!(server.go_live(&alice.device.access, game, &started, "public").await, "private");
        assert!(server.feed(&alice.cookie).await.is_empty());

        // A new live session after the end is private while it overlaps the private session's period, and public
        // when it starts after it.
        server.end_live(&alice.device.access, game).await;
        assert_eq!(server.go_live(&alice.device.access, game, &started, "public").await, "private");
        server.end_live(&alice.device.access, game).await;
        let after = after_now();
        assert_eq!(server.go_live(&alice.device.access, game, &after, "public").await, "public");
        assert_eq!(server.live_row(user_game).await.unwrap().2, "public");
        // A private default makes it private.
        server.set_user("UPDATE users SET default_visibility = 'private' WHERE id = $1", alice.id).await;
        assert_eq!(server.go_live(&alice.device.access, game, &after, "public").await, "private");
    }
}

db_test! {
    /// A live session that started inside a private-mode period stays private after its row goes (the stale job) and
    /// the desktop's next heartbeat, after the period, starts it again with the same `started_at`.
    async fn a_live_session_that_started_while_private_stays_private_after_its_row_goes(pool: PgPool) {
        let replica = Replica::new(pool).await;
        let mut events = replica.hub().subscribe();
        let viewer = replica.player("viewer").await;
        let alice = replica.player("alice").await;
        let (game, user_game) = replica.presence_game(&alice.device.access, Some(10), "Hades").await;
        let (other, _) = replica.presence_game(&alice.device.access, Some(11), "Celeste").await;
        let privacy = |mode: &str| json!({ "private_session": { "mode": mode } });

        // A private session from 10 minutes ago; the game started 5 minutes ago, inside it.
        let reply = replica.patch("/api/v1/me/privacy", privacy("on")).session(&alice.cookie).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        sqlx::query("UPDATE private_mode_periods SET started_at = started_at - interval '10 minutes' WHERE user_id = $1")
            .bind(alice.id).execute(replica.pool()).await.unwrap();
        let started = minutes_ago(5);
        assert_eq!(replica.go_live(&alice.device.access, game, &started, "public").await, "private");
        let reply = replica.patch("/api/v1/me/privacy", privacy("off")).session(&alice.cookie).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);

        // The heartbeats stop for longer than the stale time: the row goes.
        sqlx::query("UPDATE live_sessions SET last_heartbeat_at = now() - interval '181 seconds'")
            .execute(replica.pool()).await.unwrap();
        assert_eq!(presence::sweep_stale(replica.pool()).await.unwrap(), 1);
        assert!(replica.live_row(user_game).await.is_none());

        // The next heartbeat, with the same start: private, and not in the feed.
        assert_eq!(replica.go_live(&alice.device.access, game, &started, "public").await, "private");
        assert_eq!(replica.live_row(user_game).await.unwrap().2, "private");
        assert!(replica.feed(&viewer.cookie).await.is_empty());

        // A game that starts after the period is public; its start is the first event.
        let after = after_now();
        assert_eq!(replica.go_live(&alice.device.access, other, &after, "public").await, "public");
        let HubEvent::Start(entry) = hub_event(&mut events).await else { panic!("a start") };
        assert_eq!(entry.game.name, "Celeste");
        assert_eq!(replica.feed(&viewer.cookie).await.len(), 1);
        replica.stop().await;
    }
}

db_test! {
    /// A heartbeat that moves `started_at` of a public live session back into a past private-mode period turns it
    /// private, with an `end`.
    async fn a_heartbeat_that_moves_the_start_into_a_past_period_turns_the_live_session_private(pool: PgPool) {
        let replica = Replica::new(pool).await;
        let mut events = replica.hub().subscribe();
        let alice = replica.player("alice").await;
        let (game, user_game) = replica.presence_game(&alice.device.access, Some(10), "Hades").await;
        // A private session from 30 to 20 minutes ago.
        sqlx::query(
            "INSERT INTO private_mode_periods (user_id, started_at, ended_at)
             VALUES ($1, now() - interval '30 minutes', now() - interval '20 minutes')",
        )
        .bind(alice.id).execute(replica.pool()).await.unwrap();

        assert_eq!(replica.go_live(&alice.device.access, game, &minutes_ago(10), "public").await, "public");
        let id = start_id(&hub_event(&mut events).await);
        let earlier = minutes_ago(25);
        assert_eq!(replica.go_live(&alice.device.access, game, &earlier, "public").await, "private");
        assert_eq!(hub_event(&mut events).await, HubEvent::End(protocol::PresenceEnd { id, user_id: alice.id }));
        let (row_id, row_start, visibility) = replica.live_row(user_game).await.unwrap();
        assert_eq!((row_id, wire(row_start), visibility.as_str()), (id, earlier, "private"));
        // And it stays private when the start moves out again.
        assert_eq!(replica.go_live(&alice.device.access, game, &minutes_ago(10), "public").await, "private");
        replica.stop().await;
    }
}

db_test! {
    /// `PUT` and `DELETE` count against one limit per device: 30 at once, then one more every 2 s.
    async fn presence_writes_are_limited_per_device(pool: PgPool) {
        let server = Server::with_manual_clock(pool);
        let alice = server.player("alice").await;
        let second = server.pair(&alice.cookie, None).await;
        let (game, _) = server.presence_game(&alice.device.access, None, "Hades").await;
        let (other, _) = server.presence_game(&second.access, None, "Celeste").await;
        let started = minutes_ago(1);
        for n in 0..PRESENCE_PER_DEVICE_BURST {
            if n % 2 == 0 {
                server.go_live(&alice.device.access, game, &started, "public").await;
            } else {
                server.end_live(&alice.device.access, game).await;
            }
        }
        let reply = server.put_presence(&alice.device.access, game, &started, "public").await;
        reply.assert_error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
        assert_eq!(reply.headers[header::RETRY_AFTER], "2");
        let reply = server.delete(&presence_path(game)).bearer(&alice.device.access).send().await;
        reply.assert_error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
        // Another device of the user has its own budget.
        server.go_live(&second.access, other, &started, "public").await;
        // One more every 2 s.
        server.clock().advance(StdDuration::from_secs(2));
        server.end_live(&alice.device.access, game).await;
        let reply = server.put_presence(&alice.device.access, game, &started, "public").await;
        reply.assert_error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
}

db_test! {
    async fn presence_writes_take_only_a_device_and_the_bearer_csrf_rules(pool: PgPool) {
        let server = Server::new(pool);
        let alice = server.player("alice").await;
        let (game, _) = server.presence_game(&alice.device.access, None, "Hades").await;
        let body = json!({ "started_at": minutes_ago(1), "visibility": "public" });

        // The cookie, with the CSRF header and the origin: not a device.
        let reply = server.put(&presence_path(game), body.clone()).session(&alice.cookie).send().await;
        reply.assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
        let reply = server.delete(&presence_path(game)).session(&alice.cookie).send().await;
        reply.assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
        // The cookie without the CSRF header: the full check of a cookie request.
        let reply = server.put(&presence_path(game), body.clone()).session(&alice.cookie).without_csrf_header().send().await;
        reply.assert_error(StatusCode::FORBIDDEN, "csrf.rejected");
        // A bearer token with a cookie and no CSRF header: the bearer exemption needs a request without a cookie.
        let reply = server.put(&presence_path(game), body.clone()).bearer(&alice.device.access)
            .cookie(&format!("gtt_session={}", alice.cookie)).send().await;
        reply.assert_error(StatusCode::FORBIDDEN, "csrf.rejected");
        // A bearer token alone, without an origin or the CSRF header: the desktop.
        let reply = server.put(&presence_path(game), body).bearer(&alice.device.access).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json, json!({ "visibility": "public" }));
        // No token.
        let reply = server.delete(&presence_path(game)).send().await;
        reply.assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
    }
}

db_test! {
    async fn a_rolled_back_write_publishes_nothing(pool: PgPool) {
        let replica = Replica::new(pool).await;
        let mut events = replica.hub().subscribe();
        let alice = replica.player("alice").await;
        let (game, _) = replica.presence_game(&alice.device.access, Some(10), "Hades").await;
        let (other, _) = replica.presence_game(&alice.device.access, Some(11), "Celeste").await;
        let update = PresenceUpdate { started_at: minutes_ago(1).parse().unwrap(), visibility: Visibility::Public };

        let mut tx = replica.pool().begin().await.unwrap();
        let stored = presence::put_live(&mut tx, alice.id, alice.device.device, game, &update).await.unwrap();
        assert_eq!(stored, Visibility::Public);
        tx.rollback().await.unwrap();
        assert_eq!(replica.count("SELECT count(*) FROM live_sessions").await, 0);

        // The next event is the one of a write that commits.
        replica.go_live(&alice.device.access, other, &minutes_ago(1), "public").await;
        let HubEvent::Start(entry) = hub_event(&mut events).await else { panic!("a start") };
        assert_eq!(entry.game.name, "Celeste");
        replica.stop().await;
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The feed

db_test! {
    async fn the_feed_shows_only_public_live_sessions_of_eligible_users_and_identified_games(pool: PgPool) {
        let server = Server::new(pool);
        let viewer = server.player("viewer").await;
        let mut players = Vec::new();
        for name in ["alice", "bob", "carol", "dave", "erin", "frank", "gina"] {
            players.push(server.player(name).await);
        }
        let [alice, bob, carol, dave, erin, frank, gina] = &players[..] else { unreachable!() };
        sqlx::query("UPDATE users SET display_name = 'Alice A.' WHERE id = $1").bind(alice.id)
            .execute(server.pool()).await.unwrap();
        // Alice and Bob play one catalog game under their own names; Alice's name made the catalog row.
        let (alices, _) = server.presence_game(&alice.device.access, Some(77), "Hollow Knight").await;
        let (bobs, _) = server.presence_game(&bob.device.access, Some(77), "HK (my copy)").await;
        let (carols, _) = server.presence_game(&carol.device.access, None, "Homebrew").await;
        let mut games = Vec::new();
        for player in [dave, erin, frank, gina] {
            games.push(server.presence_game(&player.device.access, Some(78), "Celeste").await.0);
        }
        let alice_started = minutes_ago(30);
        server.go_live(&alice.device.access, alices, &alice_started, "public").await;
        server.go_live(&bob.device.access, bobs, &minutes_ago(10), "public").await;
        server.go_live(&carol.device.access, carols, &minutes_ago(5), "public").await;
        for (player, game) in [dave, erin, frank, gina].into_iter().zip(&games) {
            server.go_live(&player.device.access, *game, &minutes_ago(1), "public").await;
        }
        assert_eq!(server.count("SELECT count(*) FROM live_sessions WHERE visibility = 'public'").await, 7);
        // Each one ineligible in its own way, with its live session still stored public.
        server.set_user("UPDATE users SET default_visibility = 'private' WHERE id = $1", dave.id).await;
        server.set_user("UPDATE users SET is_active = false WHERE id = $1", erin.id).await;
        server.set_user("UPDATE users SET deletion_requested_at = now() WHERE id = $1", frank.id).await;
        server.set_user("UPDATE users SET private_mode_until = now() + interval '1 hour' WHERE id = $1", gina.id).await;

        let entries = server.feed(&viewer.cookie).await;
        // Newest start first; Carol's unidentified game is not there.
        assert_eq!(entries.len(), 2, "{entries:?}");
        assert_eq!(entries[0]["user"], json!({ "id": bob.id, "username": "bob", "display_name": null, "avatar": null }));
        assert_eq!(entries[0]["game"]["name"], "HK (my copy)");
        assert_eq!(entries[0]["game"]["verified"], false);
        assert_eq!(entries[0]["game"]["sgdb_id"], 77);
        assert_eq!(entries[1]["user"], json!({ "id": alice.id, "username": "alice", "display_name": "Alice A.", "avatar": null }));
        assert_eq!(entries[1]["game"]["name"], "Hollow Knight");
        assert_eq!(entries[0]["game"]["game_id"], entries[1]["game"]["game_id"]);
        assert_eq!(entries[1]["started_at"], alice_started);
        assert_eq!(entries[0].as_object().unwrap().len(), 4, "no device: {}", entries[0]);

        // Verified: both under the catalog's name.
        sqlx::query("UPDATE games SET verified_at = now(), name = 'Hollow Knight (2017)' WHERE name = 'Hollow Knight'")
            .execute(server.pool()).await.unwrap();
        let entries = server.feed(&viewer.cookie).await;
        for entry in &entries {
            assert_eq!(entry["game"]["name"], "Hollow Knight (2017)");
            assert_eq!(entry["game"]["verified"], true);
        }
        // A deleted user game is not shown.
        sqlx::query("UPDATE user_games SET deleted_at = now() WHERE user_id = $1").bind(bob.id)
            .execute(server.pool()).await.unwrap();
        assert_eq!(entry_ids(&server.feed(&viewer.cookie).await).len(), 1);
        // A timed private session that has ended does not hide.
        server.set_user("UPDATE users SET private_mode_until = now() - interval '1 second' WHERE id = $1", gina.id).await;
        assert_eq!(server.feed(&viewer.cookie).await.len(), 2);
    }
}

db_test! {
    async fn the_feed_and_the_stream_need_a_session_with_the_public_permission(pool: PgPool) {
        let server = Server::new(pool);
        let alice = server.player("alice").await;
        for path in [FEED, STREAM] {
            let reply = server.get(path).bearer(&alice.device.access).send().await;
            reply.assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
            let reply = server.get(path).send().await;
            reply.assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
        }
        // Without a role, no `stats.view_public`.
        sqlx::query("DELETE FROM user_roles WHERE user_id = $1").bind(alice.id).execute(server.pool()).await.unwrap();
        for path in [FEED, STREAM] {
            let reply = server.get(path).session(&alice.cookie).send().await;
            reply.assert_error(StatusCode::FORBIDDEN, "auth.forbidden");
        }
        assert_eq!(server.state.presence().open_streams(), 0);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The stream

db_test! {
    async fn the_stream_sends_a_snapshot_then_starts_and_ends(pool: PgPool) {
        let replica = Replica::new(pool).await;
        let viewer = replica.player("viewer").await;
        let alice = replica.player("alice").await;
        let (playing, _) = replica.presence_game(&alice.device.access, Some(10), "Hades").await;
        let (game, user_game) = replica.presence_game(&alice.device.access, Some(11), "Celeste").await;
        let (homebrew, _) = replica.presence_game(&alice.device.access, None, "Homebrew").await;
        replica.go_live(&alice.device.access, playing, &minutes_ago(20), "public").await;

        let (mut sse, snapshot) = replica.stream(&viewer.cookie).await;
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0]["game"]["name"], "Hades");
        assert_eq!(snapshot, replica.feed(&viewer.cookie).await);

        let started = minutes_ago(3);
        replica.go_live(&alice.device.access, game, &started, "public").await;
        // The listener may deliver the first start after the stream read its snapshot: a start of an entry that the
        // snapshot holds already, which a client applies as a replacement.
        let mut entry = sse.start().await;
        if entry["id"] == snapshot[0]["id"] {
            entry = sse.start().await;
        }
        let (id, _, _) = replica.live_row(user_game).await.unwrap();
        assert_eq!(entry, json!({
            "id": id,
            "user": { "id": alice.id, "username": "alice", "display_name": null, "avatar": null },
            "game": entry["game"].clone(),
            "started_at": started,
        }));
        assert_eq!(entry["game"]["name"], "Celeste");
        assert_eq!(entry["game"]["sgdb_id"], 11);
        // A heartbeat, a private start and an unidentified game send nothing; the next event is the end.
        replica.go_live(&alice.device.access, game, &started, "public").await;
        replica.go_live(&alice.device.access, homebrew, &started, "public").await;
        replica.end_live(&alice.device.access, homebrew).await;
        replica.end_live(&alice.device.access, game).await;
        sse.expect_end(id, alice.id).await;
        // A user who may not be shown gets no start, though the row is stored public.
        sqlx::query("UPDATE users SET deletion_requested_at = now() WHERE id = $1").bind(alice.id)
            .execute(replica.pool()).await.unwrap();
        replica.go_live(&alice.device.access, game, &started, "public").await;
        replica.end_live(&alice.device.access, game).await;
        sqlx::query("UPDATE users SET deletion_requested_at = NULL WHERE id = $1").bind(alice.id)
            .execute(replica.pool()).await.unwrap();
        // The end of that row came; then a public live session that turns private by the desktop's value ends.
        let (name, _) = sse.event().await;
        assert_eq!(name, "end");
        replica.go_live(&alice.device.access, game, &started, "public").await;
        let id = sse.start().await["id"].as_str().unwrap().parse().unwrap();
        assert_eq!(replica.go_live(&alice.device.access, game, &started, "private").await, "private");
        sse.expect_end(id, alice.id).await;
        drop(sse);
        replica.stop().await;
    }
}

db_test! {
    async fn the_stream_sends_comments_and_ends_after_its_lifetime(pool: PgPool) {
        let settings = StreamSettings {
            keepalive: StdDuration::from_millis(100),
            lifetime: StdDuration::from_millis(700),
            ..StreamSettings::default()
        };
        let replica = Replica::start(pool, settings).await;
        let viewer = replica.player("viewer").await;
        let opened = tokio::time::Instant::now();
        let (mut sse, _) = replica.stream(&viewer.cookie).await;
        assert_eq!(sse.next().await, Frame::Comment);
        assert_eq!(sse.next().await, Frame::Comment);
        assert_eq!(replica.hub().open_streams(), 1);
        assert!(sse.ends_within(WAIT).await);
        assert!(opened.elapsed() >= StdDuration::from_millis(700));
        // The body is done; dropping it frees the slot.
        drop(sse);
        assert_eq!(replica.hub().open_streams(), 0);
        replica.stop().await;
    }
}

db_test! {
    /// The producer holds the slot: a client that keeps its connection and never reads frees it at the lifetime.
    async fn a_stream_whose_body_nobody_reads_frees_its_slot_after_its_lifetime(pool: PgPool) {
        let settings = StreamSettings {
            lifetime: StdDuration::from_millis(500),
            ..StreamSettings::default()
        };
        let replica = Replica::start(pool, settings).await;
        let viewer = replica.player("viewer").await;
        let opened = tokio::time::Instant::now();
        let response = replica.get(STREAM).session(&viewer.cookie).send_raw().await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(replica.hub().open_streams(), 1);
        wait_for_streams(replica.hub(), 0).await;
        assert!(opened.elapsed() >= StdDuration::from_millis(500));
        // The body, still held, has its frames and then ends.
        let mut sse = Sse::new(response.into_body());
        assert_eq!(sse.next().await, Frame::Retry(5000));
        assert!(sse.snapshot().await.is_empty());
        assert!(sse.ends_within(WAIT).await);
        replica.stop().await;
    }
}

db_test! {
    async fn the_shutdown_ends_every_stream(pool: PgPool) {
        let replica = Replica::new(pool).await;
        let viewer = replica.player("viewer").await;
        let (mut first, _) = replica.stream(&viewer.cookie).await;
        let (mut second, _) = replica.stream(&viewer.cookie).await;
        replica.hub().shutdown();
        assert!(first.ends_within(WAIT).await);
        assert!(second.ends_within(WAIT).await);
        // A stream that opens during the shutdown ends at once.
        let response = replica.get(STREAM).session(&viewer.cookie).send_raw().await;
        assert_eq!(response.status(), StatusCode::OK);
        let mut late = Sse::new(response.into_body());
        assert!(late.ends_within(WAIT).await);
        drop((first, second, late));
        assert_eq!(replica.hub().open_streams(), 0);
        replica.stop().await;
    }
}

db_test! {
    async fn streams_are_limited_per_user_and_per_replica(pool: PgPool) {
        let settings = StreamSettings { total: 5, ..StreamSettings::default() };
        let replica = Replica::start(pool, settings).await;
        let alice = replica.player("alice").await;
        let bob = replica.player("bob").await;
        let mut alices = Vec::new();
        for _ in 0..4 {
            alices.push(replica.stream(&alice.cookie).await.0);
        }
        let reply = replica.get(STREAM).session(&alice.cookie).send().await;
        reply.assert_error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
        assert_eq!(reply.headers[header::RETRY_AFTER], "5");
        // The feed is not a stream.
        replica.feed(&alice.cookie).await;

        let (bobs, _) = replica.stream(&bob.cookie).await;
        let reply = replica.get(STREAM).session(&bob.cookie).send().await;
        reply.assert_error(StatusCode::SERVICE_UNAVAILABLE, "presence.busy");
        assert_eq!(reply.headers[header::RETRY_AFTER], "30");
        assert_eq!(replica.hub().open_streams(), 5);

        // A dropped body ends its producer, which frees the slot.
        alices.pop();
        wait_for_streams(replica.hub(), 4).await;
        let (bobs_second, _) = replica.stream(&bob.cookie).await;
        let reply = replica.get(STREAM).session(&alice.cookie).send().await;
        reply.assert_error(StatusCode::SERVICE_UNAVAILABLE, "presence.busy");
        drop((alices, bobs, bobs_second));
        wait_for_streams(replica.hub(), 0).await;
        let (again, _) = replica.stream(&alice.cookie).await;
        drop(again);
        replica.stop().await;
    }
}

db_test! {
    async fn a_lagging_stream_and_a_resync_get_a_new_snapshot(pool: PgPool) {
        let replica = Replica::new(pool).await;
        let viewer = replica.player("viewer").await;
        let alice = replica.player("alice").await;
        let (game, _) = replica.presence_game(&alice.device.access, Some(10), "Hades").await;
        let (mut sse, snapshot) = replica.stream(&viewer.cookie).await;
        assert!(snapshot.is_empty());
        replica.go_live(&alice.device.access, game, &minutes_ago(1), "public").await;
        let id = sse.start().await["id"].clone();

        // More events than the channel holds, while the stream reads nothing: it lags.
        for _ in 0..presence::BROADCAST_CAPACITY + 10 {
            replica.hub().publish(HubEvent::End(protocol::PresenceEnd { id: Uuid::nil(), user_id: Uuid::nil() }));
        }
        let snapshot = sse.snapshot().await;
        assert_eq!(entry_ids(&snapshot), [id.as_str().unwrap()]);
        // The rest of the channel follows.
        let (name, _) = sse.event().await;
        assert_eq!(name, "end");

        // A shared snapshot is sent as it is, without a read of the stream's own.
        let mut sse = replica.stream(&viewer.cookie).await.0;
        let reads = replica.hub().snapshot_reads();
        let feed = presence::read_feed(replica.pool()).await.unwrap();
        replica.hub().publish(HubEvent::Snapshot(Arc::new(feed)));
        assert_eq!(entry_ids(&sse.snapshot().await), [id.as_str().unwrap()]);
        assert_eq!(replica.hub().snapshot_reads(), reads);
        drop(sse);
        replica.stop().await;
    }
}

db_test! {
    /// After a reconnect the listener reads one snapshot for every stream of the replica.
    async fn a_reconnect_reads_one_snapshot_for_every_stream(pool: PgPool) {
        let replica = Replica::new(pool).await;
        let viewer = replica.player("viewer").await;
        let alice = replica.player("alice").await;
        let (game, _) = replica.presence_game(&alice.device.access, Some(10), "Hades").await;
        replica.go_live(&alice.device.access, game, &minutes_ago(1), "public").await;
        let mut streams = Vec::new();
        for _ in 0..4 {
            streams.push(replica.stream(&viewer.cookie).await.0);
        }
        let reads = replica.hub().snapshot_reads();

        let old_pid = replica.hub().listener_pid().unwrap();
        let killed: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)").bind(old_pid)
            .fetch_one(replica.pool()).await.unwrap();
        assert!(killed);
        for sse in &mut streams {
            // A start of the entry may come first (a write before the stream opened); then the snapshot.
            let (name, data) = sse.next_new(&[]).await;
            let snapshot = if name == "start" { sse.snapshot().await } else {
                assert_eq!(name, "snapshot", "{data}");
                data["entries"].as_array().unwrap().clone()
            };
            assert_eq!(snapshot.len(), 1);
            assert_eq!(snapshot[0]["game"]["name"], "Hades");
        }
        assert_ne!(replica.hub().listener_pid(), Some(old_pid));
        assert_eq!(replica.hub().snapshot_reads(), reads + 1);
        drop(streams);
        replica.stop().await;
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Every path that ends a live session

db_test! {
    async fn privacy_changes_the_stale_job_and_a_new_mapping_send_end_events(pool: PgPool) {
        let replica = Replica::new(pool).await;
        let viewer = replica.player("viewer").await;
        let alice = replica.player("alice").await;
        let (game, user_game) = replica.presence_game(&alice.device.access, Some(10), "Hades").await;
        let (mut sse, _) = replica.stream(&viewer.cookie).await;
        let started = minutes_ago(1);

        // A private session turns the live session private: an end.
        replica.go_live(&alice.device.access, game, &started, "public").await;
        let id = sse.start().await["id"].as_str().unwrap().parse().unwrap();
        let reply = replica.patch("/api/v1/me/privacy", json!({ "private_session": { "mode": "on" } }))
            .bearer(&alice.device.access).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        sse.expect_end(id, alice.id).await;
        assert_eq!(replica.live_row(user_game).await.unwrap().2, "private");
        let reply = replica.patch("/api/v1/me/privacy", json!({ "private_session": { "mode": "off" } }))
            .bearer(&alice.device.access).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        replica.end_live(&alice.device.access, game).await;

        // The stale job: only rows older than 3 minutes go; a private one sends nothing. The sessions start after the
        // private session's period.
        let started = after_now();
        let (other, other_user_game) = replica.presence_game(&alice.device.access, Some(11), "Celeste").await;
        let (third, _) = replica.presence_game(&alice.device.access, Some(12), "Tunic").await;
        replica.go_live(&alice.device.access, game, &started, "public").await;
        let id = sse.start().await["id"].as_str().unwrap().parse().unwrap();
        replica.go_live(&alice.device.access, other, &started, "private").await;
        replica.go_live(&alice.device.access, third, &started, "public").await;
        let fresh = sse.start().await["id"].clone();
        let fresh_id: Uuid = fresh.as_str().unwrap().parse().unwrap();
        sqlx::query("UPDATE live_sessions SET last_heartbeat_at = now() - interval '181 seconds' WHERE id <> $1")
            .bind(fresh_id).execute(replica.pool()).await.unwrap();
        assert_eq!(presence::sweep_stale(replica.pool()).await.unwrap(), 2);
        sse.expect_end(id, alice.id).await;
        assert!(replica.live_row(other_user_game).await.is_none());
        assert_eq!(replica.count("SELECT count(*) FROM live_sessions").await, 1);
        assert_eq!(presence::sweep_stale(replica.pool()).await.unwrap(), 0);
        // The job's run, under its lock.
        let ran = crate::jobs::run_once(replica.pool(), &crate::jobs::PRESENCE_STALE, || async {
            Ok(presence::sweep_stale(replica.pool()).await?)
        }).await.unwrap();
        assert_eq!(ran, Some(0));

        // Mapping the local game to another user game ends the old one's live session.
        let reply = replica.post(&format!("/api/v1/devices/me/games/{third}:map"), json!({ "user_game_id": user_game, "name": "x" }))
            .bearer(&alice.device.access).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        sse.expect_end(fresh_id, alice.id).await;
        assert_eq!(replica.count("SELECT count(*) FROM live_sessions").await, 0);
        drop(sse);
        replica.stop().await;
    }
}

db_test! {
    async fn revoking_devices_and_disabling_a_user_send_end_events(pool: PgPool) {
        let replica = Replica::new(pool).await;
        let (_, admin) = replica.admin().await;
        let viewer = replica.player("viewer").await;
        let alice = replica.player("alice").await;
        let (game, _) = replica.presence_game(&alice.device.access, Some(10), "Hades").await;
        let (mut sse, _) = replica.stream(&viewer.cookie).await;
        let started = minutes_ago(1);
        let start = async |device: &Tokens, sse: &mut Sse| -> Uuid {
            let (local, _) = replica.presence_game(&device.access, Some(10), "Hades").await;
            replica.go_live(&device.access, local, &started, "public").await;
            sse.start().await["id"].as_str().unwrap().parse().unwrap()
        };

        // The user's revoke on the web.
        replica.go_live(&alice.device.access, game, &started, "public").await;
        let id: Uuid = sse.start().await["id"].as_str().unwrap().parse().unwrap();
        let reply = replica.delete(&format!("/api/v1/devices/{}", alice.device.device)).session(&alice.cookie).send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        sse.expect_end(id, alice.id).await;

        // The desktop's Disconnect.
        let device = replica.pair(&alice.cookie, None).await;
        let id = start(&device, &mut sse).await;
        let reply = replica.delete("/api/v1/devices/me").bearer(&device.access).send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        sse.expect_end(id, alice.id).await;

        // A password change revokes every device.
        let device = replica.pair(&alice.cookie, None).await;
        let id = start(&device, &mut sse).await;
        let reply = replica.post("/api/v1/me/password", json!({ "current_password": PASSWORD, "new_password": "another long password" }))
            .session(&alice.cookie).send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        sse.expect_end(id, alice.id).await;

        // A device that a new pairing succeeds.
        let device = replica.pair(&alice.cookie, None).await;
        let id = start(&device, &mut sse).await;
        let successor = replica.pair(&alice.cookie, Some(device.device)).await;
        sse.expect_end(id, alice.id).await;

        // The admin's disable.
        let id = start(&successor, &mut sse).await;
        let reply = replica.patch(&format!("/api/v1/admin/users/{}", alice.id), json!({ "is_active": false }))
            .session(&admin).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        sse.expect_end(id, alice.id).await;
        assert_eq!(replica.count("SELECT count(*) FROM live_sessions").await, 0);
        drop(sse);
        replica.stop().await;
    }
}

db_test! {
    /// A deletion (ADR 0077), by an admin or by the user, ends the live sessions with their `end` events and hides the
    /// user from the feed.
    async fn deleting_a_user_sends_end_events_and_hides_the_user(pool: PgPool) {
        let replica = Replica::new(pool).await;
        let (_, admin) = replica.admin().await;
        let viewer = replica.player("viewer").await;
        let alice = replica.player("alice").await;
        let bob = replica.player("bob").await;
        let (alice_game, _) = replica.presence_game(&alice.device.access, Some(10), "Hades").await;
        let (bob_game, _) = replica.presence_game(&bob.device.access, Some(10), "Hades").await;
        let (mut sse, _) = replica.stream(&viewer.cookie).await;
        let started = minutes_ago(1);

        // The admin's delete.
        replica.go_live(&alice.device.access, alice_game, &started, "public").await;
        let id: Uuid = sse.start().await["id"].as_str().unwrap().parse().unwrap();
        assert_eq!(replica.feed(&viewer.cookie).await.len(), 1);
        let reply = replica.delete(&format!("/api/v1/admin/users/{}", alice.id)).session(&admin).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        sse.expect_end(id, alice.id).await;
        assert!(replica.feed(&viewer.cookie).await.is_empty());
        // The revoked device cannot come back live.
        let reply = replica.put_presence(&alice.device.access, alice_game, &started, "public").await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.json);
        assert!(replica.feed(&viewer.cookie).await.is_empty());

        // The user's own delete.
        replica.go_live(&bob.device.access, bob_game, &started, "public").await;
        let id: Uuid = sse.start().await["id"].as_str().unwrap().parse().unwrap();
        let reply = replica.post("/api/v1/me/delete", json!({ "current_password": PASSWORD })).session(&bob.cookie).send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        sse.expect_end(id, bob.id).await;
        assert!(replica.feed(&viewer.cookie).await.is_empty());
        assert_eq!(replica.count("SELECT count(*) FROM live_sessions").await, 0);
        drop(sse);
        replica.stop().await;
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Two replicas (ADR 0053, ADR 0075)

db_test! {
    async fn two_replicas_relay_every_event_through_postgres(pool: PgPool) {
        let a = Replica::new(pool.clone()).await;
        let b = Replica::new(pool).await;
        let viewer = a.player("viewer").await;
        let alice = a.player("alice").await;
        let (game, _) = a.presence_game(&alice.device.access, Some(10), "Hades").await;
        let (secret, _) = a.presence_game(&alice.device.access, Some(11), "Celeste").await;
        let (on_a, _) = a.stream(&viewer.cookie).await;
        let (on_b, _) = b.stream(&viewer.cookie).await;
        let mut streams = [on_a, on_b];

        // A device writes through A; both streams get the start, then the end.
        let started = minutes_ago(2);
        a.go_live(&alice.device.access, game, &started, "public").await;
        let mut ids = Vec::new();
        for sse in &mut streams {
            ids.push(sse.start().await["id"].clone());
        }
        assert_eq!(ids[0], ids[1]);
        let id: Uuid = ids[0].as_str().unwrap().parse().unwrap();
        a.end_live(&alice.device.access, game).await;
        for sse in &mut streams {
            sse.expect_end(id, alice.id).await;
        }

        // A private write on either replica sends nothing to either: the next event is B's public start.
        a.go_live(&alice.device.access, secret, &started, "private").await;
        b.go_live(&alice.device.access, secret, &started, "private").await;
        b.go_live(&alice.device.access, game, &started, "public").await;
        let mut ids = Vec::new();
        for sse in &mut streams {
            let entry = sse.start().await;
            assert_eq!(entry["game"]["name"], "Hades");
            ids.push(entry["id"].clone());
        }
        assert_eq!(ids[0], ids[1]);
        let id: Uuid = ids[0].as_str().unwrap().parse().unwrap();

        // The stale job on one replica: both streams get the end.
        sqlx::query("UPDATE live_sessions SET last_heartbeat_at = now() - interval '200 seconds'")
            .execute(b.pool()).await.unwrap();
        assert_eq!(presence::sweep_stale(b.pool()).await.unwrap(), 2);
        for sse in &mut streams {
            sse.expect_end(id, alice.id).await;
        }
        drop(streams);
        a.stop().await;
        b.stop().await;
    }
}

db_test! {
    async fn a_listener_that_loses_its_connection_reconnects_and_resyncs(pool: PgPool) {
        let a = Replica::new(pool.clone()).await;
        let b = Replica::new(pool).await;
        let viewer = a.player("viewer").await;
        let alice = a.player("alice").await;
        let (game, _) = a.presence_game(&alice.device.access, Some(10), "Hades").await;
        let (mut sse, _) = b.stream(&viewer.cookie).await;

        let old_pid = b.hub().listener_pid().unwrap();
        let killed: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)").bind(old_pid)
            .fetch_one(a.pool()).await.unwrap();
        assert!(killed);
        // Written while B's listener is down (unless it is back already): B's stream gets a snapshot after the
        // reconnect, with the entry, or the start after an empty one.
        wait_until_gone(a.pool(), old_pid).await;
        a.go_live(&alice.device.access, game, &minutes_ago(1), "public").await;
        let snapshot = sse.snapshot().await;
        let entry = match &snapshot[..] {
            [] => sse.start().await,
            [entry] => entry.clone(),
            more => panic!("{more:?}"),
        };
        assert_eq!(entry["game"]["name"], "Hades");
        let new_pid = b.hub().listener_pid().unwrap();
        assert_ne!(new_pid, old_pid);

        // And B relays again. A write between the new `LISTEN` and the snapshot's read is in the snapshot and comes
        // as a start too.
        a.end_live(&alice.device.access, game).await;
        let id: Uuid = entry["id"].as_str().unwrap().parse().unwrap();
        let (name, data) = sse.next_new(std::slice::from_ref(&entry)).await;
        assert_eq!((name.as_str(), data), ("end", json!({ "id": id, "user_id": alice.id })));
        drop(sse);
        a.stop().await;
        b.stop().await;
    }
}

#[test]
fn a_slot_error_is_the_documented_api_error() {
    let hub = presence::PresenceHub::new(StreamSettings {
        per_user: 0,
        ..StreamSettings::default()
    });
    assert!(matches!(
        hub.try_stream_slot(Uuid::nil()),
        Err(ApiError::RateLimited {
            retry_after_secs: 5
        })
    ));
}
