//! Rankings, the shared stats of a game and public profiles ([ADR 0076]): what counts, the week's edges, the floor,
//! ties and the cut at 100, the cache with its single-flight, the 404s, and the routes' permission.
//!
//! The data comes through the API where it can (`:map` with an imported offset, `sessions:batch`, presence and the
//! privacy settings), so the rollup is the one the write paths build. The test of the cut at 100 writes its users and
//! rollup rows directly.
//!
//! [ADR 0076]: ../../../../../docs/decisions/0076-public-profiles-shared-game-stats-and-rankings.md

use std::sync::{
    Arc,
    atomic::{AtomicI64, Ordering},
};

use axum::http::StatusCode;
use protocol::WireTime;
use serde_json::{Value, json};
use sqlx::PgPool;
use time::{Date, Duration, OffsetDateTime};
use uuid::Uuid;

use super::{NoAssets, Server};
use crate::{
    public::cache::{Clock, RankingCache},
    testing::{config, db_test, hasher, state_with_config},
};

const RANKINGS: &str = "/api/v1/rankings";

/// A paired player.
pub(super) struct Player {
    pub(super) id: Uuid,
    pub(super) cookie: String,
    pub(super) access: String,
}

fn wire(time: OffsetDateTime) -> String {
    WireTime::try_from(time).unwrap().to_string()
}

fn today() -> Date {
    OffsetDateTime::now_utc().date()
}

/// `hours` after the start of a UTC day.
fn at(day: Date, hours: i64) -> OffsetDateTime {
    day.midnight().assume_utc() + Duration::hours(hours)
}

fn days_ago(days: i64) -> Date {
    today() - Duration::days(days)
}

fn day_text(day: Date) -> String {
    format!(
        "{:04}-{:02}-{:02}",
        day.year(),
        u8::from(day.month()),
        day.day()
    )
}

fn sources(tracked: u64, manual: u64, imported: u64, offset: u64) -> Value {
    json!({ "tracked": tracked, "manual": manual, "imported": imported, "offset": offset })
}

fn period(tracked: u64, manual: u64, imported: u64, offset: u64) -> Value {
    json!({
        "total_seconds": tracked + manual + imported + offset,
        "sources": sources(tracked, manual, imported, offset),
    })
}

/// `(rank, username, total_seconds)` of each entry.
fn ranks(ranking: &Value) -> Vec<(u64, String, u64)> {
    ranking["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            (
                entry["rank"].as_u64().unwrap(),
                entry["user"]["username"].as_str().unwrap().to_owned(),
                entry["total_seconds"].as_u64().unwrap(),
            )
        })
        .collect()
}

fn names(ranking: &Value) -> Vec<String> {
    ranks(ranking)
        .into_iter()
        .map(|(_, name, _)| name)
        .collect()
}

/// A server whose ranking cache runs on a clock that the test moves forward, in seconds.
fn with_ranking_clock(pool: PgPool) -> (Server, Arc<AtomicI64>) {
    let offset = Arc::new(AtomicI64::new(0));
    let seconds = offset.clone();
    let clock: Clock = Arc::new(move || {
        OffsetDateTime::now_utc() + Duration::seconds(seconds.load(Ordering::SeqCst))
    });
    let state = state_with_config(pool, config(), hasher(4), NoAssets)
        .with_rankings(RankingCache::new(Duration::seconds(300), clock));
    (Server::from_state(state), offset)
}

impl Server {
    pub(super) async fn social_player(&self, name: &str) -> Player {
        let email = format!("{}@example.com", name.to_lowercase());
        let (id, cookie) = self.logged_in(&email, name).await;
        let access = self.pair(&cookie, None).await.access;
        Player { id, cookie, access }
    }

    /// Maps a new local game: to the catalog game of `sgdb_id` (unverified: no SGDB key) or unidentified, with an
    /// imported offset or none. Returns the local game and the user game.
    pub(super) async fn social_game(
        &self,
        player: &Player,
        sgdb_id: Option<u64>,
        name: &str,
        offset: Option<u32>,
    ) -> (Uuid, Uuid) {
        let local = Uuid::now_v7();
        let mut body = match sgdb_id {
            Some(id) => json!({ "sgdb_id": id, "name": name }),
            None => json!({ "unidentified": true, "name": name }),
        };
        if let Some(seconds) = offset {
            body["imported"] = json!({ "legacy_key": Uuid::new_v4(), "seconds": seconds });
        }
        let reply = self
            .post(&format!("/api/v1/devices/me/games/{local}:map"), body)
            .bearer(&player.access)
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        let user_game = reply.json["user_game"]["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        (local, user_game)
    }

    /// Syncs one session of `seconds` from `start`; it must be stored.
    pub(super) async fn play(
        &self,
        player: &Player,
        local: Uuid,
        start: OffsetDateTime,
        seconds: i64,
        source: &str,
        visibility: &str,
    ) {
        let item = json!({
            "local_session_id": Uuid::now_v7(),
            "local_game_id": local,
            "started_at": wire(start),
            "ended_at": wire(start + Duration::seconds(seconds)),
            "source": source,
            "visibility": visibility,
        });
        let reply = self
            .post("/api/v1/sessions:batch", json!({ "sessions": [item] }))
            .bearer(&player.access)
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(
            reply.json["results"][0]["status"], "stored",
            "{}",
            reply.json
        );
    }

    /// Verifies the catalog game of a user game; returns its ID.
    async fn verify(&self, user_game: Uuid) -> Uuid {
        sqlx::query_scalar(
            "UPDATE games SET verified_at = now()
             WHERE id = (SELECT game_id FROM user_games WHERE id = $1) RETURNING id",
        )
        .bind(user_game)
        .fetch_one(self.pool())
        .await
        .unwrap()
    }

    async fn catalog_game(&self, user_game: Uuid) -> Uuid {
        sqlx::query_scalar("SELECT game_id FROM user_games WHERE id = $1")
            .bind(user_game)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    async fn exec(&self, sql: &'static str, id: Uuid) {
        sqlx::query(sql)
            .bind(id)
            .execute(self.pool())
            .await
            .unwrap();
    }

    /// `GET /api/v1/rankings?<query>`, which must succeed.
    pub(super) async fn ranking(&self, cookie: &str, query: &str) -> Value {
        let reply = self
            .get(&format!("{RANKINGS}?{query}"))
            .session(cookie)
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{query}: {}", reply.json);
        reply.json
    }

    async fn game_stats(&self, cookie: &str, game: Uuid) -> Value {
        let reply = self
            .get(&format!("/api/v1/games/{game}/stats"))
            .session(cookie)
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        reply.json
    }

    async fn profile_status(&self, cookie: &str, user: &str) -> StatusCode {
        self.get(&format!("/api/v1/users/{user}"))
            .session(cookie)
            .send()
            .await
            .status
    }

    pub(super) async fn profile(&self, cookie: &str, user: Uuid) -> Value {
        let reply = self
            .get(&format!("/api/v1/users/{user}"))
            .session(cookie)
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        reply.json
    }

    async fn set_default_private(&self, player: &Player) {
        let reply = self
            .patch(
                "/api/v1/me/privacy",
                json!({ "default_visibility": "private" }),
            )
            .session(&player.cookie)
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// What counts

db_test! {
    async fn rankings_count_public_play_of_eligible_users_once(pool: PgPool) {
        let server = Server::new(pool);
        let viewer = server.social_player("viewer").await;
        let alice = server.social_player("alice").await;
        let day = days_ago(2);

        // A verified game with an offset: a tracked session and a manual one that overlaps it by an hour, which counts
        // once; a private session, which never counts.
        let (celeste, celeste_ug) = server.social_game(&alice, Some(100), "Celeste", Some(1000)).await;
        server.play(&alice, celeste, at(day, 10), 7200, "tracked", "public").await;
        server.play(&alice, celeste, at(day, 11), 7200, "manual", "public").await;
        server.play(&alice, celeste, at(day, 15), 1800, "tracked", "private").await;
        let celeste_game = server.verify(celeste_ug).await;
        // An unidentified game and an unverified one: only in the overall ranking.
        let (homebrew, _) = server.social_game(&alice, None, "Homebrew", Some(50)).await;
        server.play(&alice, homebrew, at(day, 18), 600, "imported", "public").await;
        let (unverified, unverified_ug) = server.social_game(&alice, Some(101), "Indie", None).await;
        server.play(&alice, unverified, at(day, 20), 1200, "tracked", "public").await;
        let unverified_game = server.catalog_game(unverified_ug).await;
        // A deleted user game: neither its play nor its offset counts.
        let (gone, gone_ug) = server.social_game(&alice, Some(102), "Gone", Some(5000)).await;
        server.play(&alice, gone, at(day, 22), 900, "tracked", "public").await;
        server.verify(gone_ug).await;
        server.exec("UPDATE user_games SET deleted_at = now() WHERE id = $1", gone_ug).await;

        // Users who are not eligible: a private default (public play from before it), disabled, deletion pending.
        let mut others = Vec::new();
        for name in ["bob", "carol", "dave"] {
            let player = server.social_player(name).await;
            let (local, _) = server.social_game(&player, Some(100), "Celeste", Some(900)).await;
            server.play(&player, local, at(day, 1), 3600, "tracked", "public").await;
            others.push(player);
        }
        server.set_default_private(&others[0]).await;
        server.exec("UPDATE users SET is_active = false WHERE id = $1", others[1].id).await;
        server.exec(
            "UPDATE users SET is_active = false, deletion_requested_at = now() WHERE id = $1",
            others[2].id,
        ).await;

        // Week, every game: 7200 tracked + 3600 manual (Celeste), 600 imported, 1200 tracked (Indie).
        let week = server.ranking(&viewer.cookie, "window=week").await;
        assert_eq!(ranks(&week), vec![(1, "alice".to_owned(), 12600)]);
        assert_eq!(week["entries"][0]["sources"], sources(8400, 3600, 600, 0));
        assert_eq!(week["entries"][0]["user"], json!({ "id": alice.id, "username": "alice", "display_name": null, "avatar": null }));
        assert_eq!(week["window"], "week");
        assert_eq!(week["by"], "total");
        assert_eq!(week["game"], Value::Null);
        assert_eq!(week["me"], Value::Null);
        // Ever: the offsets of Celeste and the unidentified game too.
        let ever = server.ranking(&viewer.cookie, "window=all_time").await;
        assert_eq!(ever["entries"][0]["sources"], sources(8400, 3600, 600, 1050));
        assert_eq!(ever["from_day"], Value::Null);
        assert_eq!(ever["to_day"], Value::Null);
        assert_eq!(ranks(&ever).len(), 1);

        // Per game: only Celeste's own time; the game named by the catalog.
        let week = server.ranking(&viewer.cookie, &format!("window=week&game_id={celeste_game}")).await;
        assert_eq!(week["entries"][0]["sources"], sources(7200, 3600, 0, 0));
        assert_eq!(week["game"], json!({ "game_id": celeste_game, "name": "Celeste", "verified": true, "sgdb_id": 100 }));
        let ever = server.ranking(&viewer.cookie, &format!("window=all_time&game_id={celeste_game}")).await;
        assert_eq!(ever["entries"][0]["sources"], sources(7200, 3600, 0, 1000));
        assert_eq!(names(&ever), vec!["alice"]);

        // An unverified game, an unknown ID: 404.
        for game in [unverified_game, Uuid::now_v7()] {
            let reply = server.get(&format!("{RANKINGS}?window=week&game_id={game}"))
                .session(&viewer.cookie).send().await;
            reply.assert_error(StatusCode::NOT_FOUND, "not_found");
        }
    }
}

db_test! {
    async fn turning_private_or_disabled_removes_a_user_at_once_despite_the_cache(pool: PgPool) {
        let server = Server::new(pool);
        let viewer = server.social_player("viewer").await;
        let alice = server.social_player("alice").await;
        let bob = server.social_player("bob").await;
        for player in [&alice, &bob] {
            let (local, _) = server.social_game(player, None, "Game", Some(500)).await;
            server.play(player, local, at(days_ago(1), 9), 600, "tracked", "public").await;
        }
        for window in ["week", "all_time"] {
            assert_eq!(names(&server.ranking(&viewer.cookie, &format!("window={window}")).await), vec!["alice", "bob"]);
        }
        assert_eq!(server.state.rankings().computations(), 2);

        server.set_default_private(&alice).await;
        server.exec("UPDATE users SET is_active = false WHERE id = $1", bob.id).await;
        for window in ["week", "all_time"] {
            assert!(names(&server.ranking(&viewer.cookie, &format!("window={window}")).await).is_empty());
        }
        // Still the cached sums: eligibility was read on each request.
        assert_eq!(server.state.rankings().computations(), 2);

        // Public again: back, with the play (and the offset) from before.
        let reply = server.patch("/api/v1/me/privacy", json!({ "default_visibility": "public" }))
            .session(&alice.cookie).send().await;
        assert_eq!(reply.status, StatusCode::OK);
        let ever = server.ranking(&viewer.cookie, "window=all_time").await;
        assert_eq!(ranks(&ever), vec![(1, "alice".to_owned(), 1100)]);
    }
}

db_test! {
    async fn the_week_is_today_and_the_six_days_before(pool: PgPool) {
        let server = Server::new(pool);
        let alice = server.social_player("alice").await;
        let (local, _) = server.social_game(&alice, None, "Game", None).await;
        server.play(&alice, local, at(days_ago(7), 12), 100, "tracked", "public").await;
        server.play(&alice, local, at(days_ago(6), 12), 200, "tracked", "public").await;
        server.play(&alice, local, at(today(), 0), 60, "tracked", "public").await;
        let week = server.ranking(&alice.cookie, "window=week").await;
        assert_eq!(ranks(&week), vec![(1, "alice".to_owned(), 260)]);
        assert_eq!(week["from_day"], day_text(days_ago(6)));
        assert_eq!(week["to_day"], day_text(today()));
        let ever = server.ranking(&alice.cookie, "window=all_time").await;
        assert_eq!(ranks(&ever), vec![(1, "alice".to_owned(), 360)]);
        // A session that crosses into the window counts only with its days in it.
        server.play(&alice, local, at(days_ago(6), 0) - Duration::seconds(30), 90, "manual", "public").await;
        let profile = server.profile(&alice.cookie, alice.id).await;
        assert_eq!(profile["totals"]["week"], period(260, 60, 0, 0));
        assert_eq!(profile["totals"]["all_time"], period(360, 90, 0, 0));
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The floor, ties, "tracked only" and the cut at 100

db_test! {
    async fn the_floor_ties_and_the_tracked_only_ranking(pool: PgPool) {
        let server = Server::new(pool);
        let viewer = server.social_player("viewer").await;
        let day = days_ago(1);
        // (name, tracked, manual)
        let plays = [("p59", 59, 0), ("p60", 60, 0), ("tie_b", 600, 0), ("Tie_a", 600, 0), ("man", 30, 3000)];
        for (name, tracked, manual) in plays {
            let player = server.social_player(name).await;
            let (local, _) = server.social_game(&player, None, "Game", None).await;
            if tracked > 0 {
                server.play(&player, local, at(day, 1), tracked, "tracked", "public").await;
            }
            if manual > 0 {
                server.play(&player, local, at(day, 5), manual, "manual", "public").await;
            }
        }
        let total = server.ranking(&viewer.cookie, "window=week&by=total").await;
        assert_eq!(
            ranks(&total),
            vec![
                (1, "man".to_owned(), 3030),
                (2, "Tie_a".to_owned(), 600),
                (2, "tie_b".to_owned(), 600),
                (4, "p60".to_owned(), 60),
            ]
        );
        // "Tracked only": the floor is on tracked seconds; the entry's total is still every source.
        let tracked = server.ranking(&viewer.cookie, "window=week&by=tracked").await;
        assert_eq!(tracked["by"], "tracked");
        assert_eq!(
            ranks(&tracked),
            vec![(1, "Tie_a".to_owned(), 600), (1, "tie_b".to_owned(), 600), (3, "p60".to_owned(), 60)]
        );
        // Without `by`: the total.
        assert_eq!(server.ranking(&viewer.cookie, "window=week").await["entries"], total["entries"]);
    }
}

db_test! {
    async fn a_ranking_lists_a_hundred_and_the_caller_below_them(pool: PgPool) {
        let server = Server::new(pool);
        let (low, low_cookie) = server.logged_in("low@example.com", "zz_low").await;
        let (top, top_cookie) = server.logged_in("top@example.com", "aa_top").await;
        let (_, viewer_cookie) = server.logged_in("viewer@example.com", "viewer").await;
        let mut users = vec![(top, 100_000)];
        for n in 0..105u32 {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO users (id, email, username, password_hash, created_at)
                 VALUES ($1, $2, $2 || '-name', 'x', now())",
            )
            .bind(id)
            .bind(format!("u{n:03}"))
            .execute(server.pool())
            .await
            .unwrap();
            users.push((id, 60_000 - i64::from(n) * 100));
        }
        users.push((low, 61));
        for (user, seconds) in users {
            let user_game = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO user_games (id, user_id, display_name, created_at) VALUES ($1, $2, 'Game', now())",
            )
            .bind(user_game)
            .bind(user)
            .execute(server.pool())
            .await
            .unwrap();
            // The seconds over up to 6 days of the week, at most a day each.
            let mut left = seconds;
            let mut day = 0;
            while left > 0 {
                let chunk = left.min(86_400);
                sqlx::query(
                    "INSERT INTO user_game_daily_totals
                       (user_id, user_game_id, day, public_tracked_seconds, all_tracked_seconds)
                     VALUES ($1, $2, $3, $4, $4)",
                )
                .bind(user)
                .bind(user_game)
                .bind(days_ago(day))
                .bind(chunk)
                .execute(server.pool())
                .await
                .unwrap();
                left -= chunk;
                day += 1;
            }
        }
        let ranking = server.ranking(&low_cookie, "window=week").await;
        let entries = ranks(&ranking);
        assert_eq!(entries.len(), 100);
        assert_eq!(entries[0], (1, "aa_top".to_owned(), 100_000));
        assert_eq!(entries[99].0, 100);
        assert_eq!(ranking["me"]["rank"], 107);
        assert_eq!(ranking["me"]["user"]["username"], "zz_low");
        assert_eq!(ranking["me"]["total_seconds"], 61);
        // In the list, or not ranked at all: no `me`.
        assert_eq!(server.ranking(&top_cookie, "window=week").await["me"], Value::Null);
        assert_eq!(server.ranking(&viewer_cookie, "window=week").await["me"], Value::Null);
        // Not eligible: no `me` either.
        server.exec("UPDATE users SET default_visibility = 'private' WHERE id = $1", low).await;
        assert_eq!(server.ranking(&low_cookie, "window=week").await["me"], Value::Null);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The cache

db_test! {
    async fn a_cached_ranking_lives_five_minutes(pool: PgPool) {
        let (server, clock) = with_ranking_clock(pool);
        let alice = server.social_player("alice").await;
        let (local, _) = server.social_game(&alice, None, "Game", None).await;
        server.play(&alice, local, at(days_ago(1), 3), 600, "tracked", "public").await;
        let first = server.ranking(&alice.cookie, "window=all_time").await;
        assert_eq!(ranks(&first), vec![(1, "alice".to_owned(), 600)]);
        assert_eq!(server.state.rankings().computations(), 1);

        // New play within the lifetime: not seen.
        server.play(&alice, local, at(days_ago(1), 6), 600, "tracked", "public").await;
        clock.store(299, Ordering::SeqCst);
        let cached = server.ranking(&alice.cookie, "window=all_time").await;
        assert_eq!(cached, first);
        assert_eq!(server.state.rankings().computations(), 1);
        // Another key is its own entry.
        server.ranking(&alice.cookie, "window=week").await;
        assert_eq!(server.state.rankings().computations(), 2);

        // After 5 minutes: computed again.
        clock.store(300, Ordering::SeqCst);
        let fresh = server.ranking(&alice.cookie, "window=all_time").await;
        assert_eq!(ranks(&fresh), vec![(1, "alice".to_owned(), 1200)]);
        assert_ne!(fresh["computed_at"], first["computed_at"]);
        assert_eq!(server.state.rankings().computations(), 3);
    }
}

db_test! {
    async fn concurrent_requests_on_an_expired_entry_compute_it_once(pool: PgPool) {
        let (server, clock) = with_ranking_clock(pool);
        let alice = server.social_player("alice").await;
        let (local, _) = server.social_game(&alice, None, "Game", None).await;
        server.play(&alice, local, at(days_ago(1), 3), 600, "tracked", "public").await;
        server.ranking(&alice.cookie, "window=all_time").await;
        assert_eq!(server.state.rankings().computations(), 1);
        clock.store(600, Ordering::SeqCst);

        let requests: Vec<_> = (0..16)
            .map(|_| {
                let call = server.get(&format!("{RANKINGS}?window=all_time")).session(&alice.cookie);
                tokio::spawn(call.send())
            })
            .collect();
        let mut answers = Vec::new();
        for request in requests {
            let reply = request.await.unwrap();
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
            answers.push(reply.json);
        }
        assert_eq!(server.state.rankings().computations(), 2);
        assert!(answers.iter().all(|answer| answer == &answers[0]));
    }
}

db_test! {
    async fn a_failed_computation_is_not_cached(pool: PgPool) {
        let (server, _clock) = with_ranking_clock(pool);
        let alice = server.social_player("alice").await;
        let (_, _) = server.social_game(&alice, None, "Game", Some(700)).await;
        // The query of "ever" reads the offsets; without the table it fails.
        sqlx::query("ALTER TABLE imported_offsets RENAME TO imported_offsets_away")
            .execute(server.pool()).await.unwrap();
        let reply = server.get(&format!("{RANKINGS}?window=all_time")).session(&alice.cookie).send().await;
        assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", reply.json);
        assert_eq!(server.state.rankings().computations(), 1);
        sqlx::query("ALTER TABLE imported_offsets_away RENAME TO imported_offsets")
            .execute(server.pool()).await.unwrap();
        let ever = server.ranking(&alice.cookie, "window=all_time").await;
        assert_eq!(ranks(&ever), vec![(1, "alice".to_owned(), 700)]);
        assert_eq!(server.state.rankings().computations(), 2);
        server.ranking(&alice.cookie, "window=all_time").await;
        assert_eq!(server.state.rankings().computations(), 2);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Shared stats of a game

db_test! {
    async fn game_stats_count_eligible_players_over_the_floor(pool: PgPool) {
        let (server, _clock) = with_ranking_clock(pool);
        let viewer = server.social_player("viewer").await;
        // (name, seconds this week, seconds 30 days ago, offset)
        let plays = [
            ("a", 600, 0, None),
            ("b", 59, 3600, None),
            ("c", 0, 0, Some(1000)),
            ("d", 30, 0, None),
            ("private", 900, 900, Some(500)),
        ];
        let mut game = None;
        let mut players = Vec::new();
        for (name, week, old, offset) in plays {
            let player = server.social_player(name).await;
            let (local, user_game) = server.social_game(&player, Some(300), "Celeste", offset).await;
            game = Some(server.catalog_game(user_game).await);
            if week > 0 {
                server.play(&player, local, at(days_ago(1), 2), week, "tracked", "public").await;
            }
            if old > 0 {
                server.play(&player, local, at(days_ago(30), 2), old, "manual", "public").await;
            }
            players.push(player);
        }
        let game = game.unwrap();
        server.set_default_private(&players[4]).await;

        // Unverified: 404, like an unknown ID or one that is not a UUID.
        for path in [game.to_string(), Uuid::now_v7().to_string(), "not-a-uuid".to_owned()] {
            let reply = server.get(&format!("/api/v1/games/{path}/stats")).session(&viewer.cookie).send().await;
            reply.assert_error(StatusCode::NOT_FOUND, "not_found");
        }
        server.exec("UPDATE games SET verified_at = now() WHERE id = $1", game).await;

        let stats = server.game_stats(&viewer.cookie, game).await;
        assert_eq!(stats["game"], json!({ "game_id": game, "name": "Celeste", "verified": true, "sgdb_id": 300 }));
        // The week: a (600); b has 59, d 30.
        assert_eq!(stats["week"], json!({ "players": 1, "total_seconds": 600, "sources": sources(600, 0, 0, 0) }));
        // Ever: a (600), b (59 + 3600), c (the offset); d has 30.
        assert_eq!(
            stats["all_time"],
            json!({ "players": 3, "total_seconds": 5259, "sources": sources(659, 3600, 0, 1000) })
        );
        // The same sums as the per-game ranking, from the same cache entries.
        let computations = server.state.rankings().computations();
        let ever = server.ranking(&viewer.cookie, &format!("window=all_time&game_id={game}")).await;
        assert_eq!(names(&ever), vec!["b", "c", "a"]);
        assert_eq!(server.state.rankings().computations(), computations);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Public profiles

db_test! {
    async fn a_profile_shows_the_public_totals_and_the_named_games(pool: PgPool) {
        let server = Server::new(pool);
        let viewer = server.social_player("viewer").await;
        let alice = server.social_player("alice").await;
        let old = days_ago(20);
        let recent = days_ago(1);

        // Verified, named by the catalog: 7200 ever, 600 of it this week.
        let (verified, verified_ug) = server.social_game(&alice, Some(400), "my celeste", None).await;
        server.play(&alice, verified, at(old, 1), 6600, "tracked", "public").await;
        server.play(&alice, verified, at(recent, 1), 600, "tracked", "public").await;
        let verified_game = server.verify(verified_ug).await;
        server.exec("UPDATE games SET name = 'Celeste' WHERE id = $1", verified_game).await;
        // Unverified, named by the player: 3600 manual + an offset of 600.
        let (unverified, unverified_ug) = server.social_game(&alice, Some(401), "my indie", Some(600)).await;
        server.play(&alice, unverified, at(old, 5), 3600, "manual", "public").await;
        let unverified_game = server.catalog_game(unverified_ug).await;
        server.exec("UPDATE games SET name = 'Catalog indie' WHERE id = $1", unverified_game).await;
        // An offset only.
        let (_, offset_ug) = server.social_game(&alice, Some(402), "Old game", Some(300)).await;
        let offset_game = server.catalog_game(offset_ug).await;
        // A catalog game without an SGDB ID: its `sgdb_id` is null.
        server.exec("DELETE FROM game_external_ids WHERE game_id = $1", offset_game).await;
        // Unidentified: only in the totals.
        let (homebrew, _) = server.social_game(&alice, None, "Homebrew", Some(40)).await;
        server.play(&alice, homebrew, at(recent, 8), 120, "imported", "public").await;
        // Only private play: not listed, counts nothing.
        let (hidden, _) = server.social_game(&alice, Some(403), "Hidden", None).await;
        server.play(&alice, hidden, at(recent, 10), 5000, "tracked", "private").await;
        // Deleted: nowhere.
        let (gone, gone_ug) = server.social_game(&alice, Some(404), "Gone", Some(70)).await;
        server.play(&alice, gone, at(recent, 12), 900, "tracked", "public").await;
        server.exec("UPDATE user_games SET deleted_at = now() WHERE id = $1", gone_ug).await;
        // Live, public, on the verified game.
        let reply = server.put(
            &format!("/api/v1/presence/{verified}"),
            json!({ "started_at": wire(OffsetDateTime::now_utc() - Duration::minutes(5)), "visibility": "public" }),
        ).bearer(&alice.access).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);

        let profile = server.profile(&viewer.cookie, alice.id).await;
        let created_at: OffsetDateTime = sqlx::query_scalar("SELECT created_at FROM users WHERE id = $1")
            .bind(alice.id).fetch_one(server.pool()).await.unwrap();
        assert_eq!(profile["user"], json!({ "id": alice.id, "username": "alice", "display_name": null, "avatar": null }));
        assert_eq!(profile["member_since"], wire(created_at));
        assert_eq!(profile["visible_to_others"], true);
        assert_eq!(profile["totals"]["week"], period(600, 0, 120, 0));
        assert_eq!(profile["totals"]["all_time"], period(7200, 3600, 120, 940));
        assert_eq!(
            profile["games"],
            json!([
                {
                    "game": { "game_id": verified_game, "name": "Celeste", "verified": true, "sgdb_id": 400 },
                    "week": period(600, 0, 0, 0),
                    "all_time": period(7200, 0, 0, 0),
                },
                {
                    "game": { "game_id": unverified_game, "name": "my indie", "verified": false, "sgdb_id": 401 },
                    "week": period(0, 0, 0, 0),
                    "all_time": period(0, 3600, 0, 600),
                },
                {
                    "game": { "game_id": offset_game, "name": "Old game", "verified": false, "sgdb_id": null },
                    "week": period(0, 0, 0, 0),
                    "all_time": period(0, 0, 0, 300),
                },
            ])
        );
        let now_playing = profile["now_playing"].as_array().unwrap();
        assert_eq!(now_playing.len(), 1);
        assert_eq!(now_playing[0]["game"]["name"], "Celeste");
        assert_eq!(now_playing[0]["user"]["username"], "alice");

        // In a private session: the profile stays, without the running session.
        let reply = server.patch("/api/v1/me/privacy", json!({ "private_session": { "mode": "on" } }))
            .session(&alice.cookie).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        let profile = server.profile(&viewer.cookie, alice.id).await;
        assert_eq!(profile["now_playing"], json!([]));
        assert_eq!(profile["games"].as_array().unwrap().len(), 3);
    }
}

db_test! {
    async fn profiles_of_users_others_do_not_see_are_not_found(pool: PgPool) {
        let server = Server::new(pool);
        let viewer = server.social_player("viewer").await;
        let alice = server.social_player("alice").await;
        let (local, _) = server.social_game(&alice, None, "Game", Some(100)).await;
        server.play(&alice, local, at(days_ago(1), 1), 600, "tracked", "public").await;
        assert_eq!(server.profile(&alice.cookie, alice.id).await["visible_to_others"], true);

        // A private default: 404 for others; the user's own profile answers, with the public numbers as stored.
        server.set_default_private(&alice).await;
        assert_eq!(server.profile_status(&viewer.cookie, &alice.id.to_string()).await, StatusCode::NOT_FOUND);
        let own = server.profile(&alice.cookie, alice.id).await;
        assert_eq!(own["visible_to_others"], false);
        assert_eq!(own["totals"]["all_time"], period(600, 0, 0, 100));
        assert_eq!(own["games"], json!([]));

        // Disabled, deletion pending, deleted: 404, for the user too.
        let bob = server.social_player("bob").await;
        server.exec("UPDATE users SET is_active = false WHERE id = $1", bob.id).await;
        let carol = server.social_player("carol").await;
        server.exec("UPDATE users SET is_active = false, deletion_requested_at = now() WHERE id = $1", carol.id).await;
        let dave = server.social_player("dave").await;
        server.exec(
            "UPDATE users SET is_active = false, deleted_at = now(), email = NULL, username = NULL,
                    password_hash = NULL WHERE id = $1",
            dave.id,
        ).await;
        for user in [bob.id, carol.id, dave.id, Uuid::now_v7()] {
            assert_eq!(server.profile_status(&viewer.cookie, &user.to_string()).await, StatusCode::NOT_FOUND);
        }
        let reply = server.get("/api/v1/users/not-a-uuid").session(&viewer.cookie).send().await;
        reply.assert_error(StatusCode::NOT_FOUND, "not_found");
        // A user with no play has a profile with zeros.
        let profile = server.profile(&alice.cookie, viewer.id).await;
        assert_eq!(profile["totals"]["all_time"], period(0, 0, 0, 0));
        assert_eq!(profile["games"], json!([]));
        assert_eq!(profile["now_playing"], json!([]));
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The routes

db_test! {
    async fn the_public_routes_need_a_session_with_the_public_permission(pool: PgPool) {
        let server = Server::new(pool);
        let alice = server.social_player("alice").await;
        let paths = [
            "/api/v1/rankings?window=week".to_owned(),
            format!("/api/v1/games/{}/stats", Uuid::now_v7()),
            format!("/api/v1/users/{}", alice.id),
        ];
        for path in &paths {
            let reply = server.get(path).bearer(&alice.access).send().await;
            reply.assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
            let reply = server.get(path).send().await;
            reply.assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
        }
        sqlx::query("DELETE FROM user_roles WHERE user_id = $1").bind(alice.id).execute(server.pool()).await.unwrap();
        for path in &paths {
            let reply = server.get(path).session(&alice.cookie).send().await;
            reply.assert_error(StatusCode::FORBIDDEN, "auth.forbidden");
        }
    }
}

db_test! {
    async fn a_bad_ranking_query_is_a_validation_error_on_query(pool: PgPool) {
        let server = Server::new(pool);
        let alice = server.social_player("alice").await;
        for query in ["", "window=month", "window=week&by=manual", "window=week&game_id=x", "window=week&limit=5", "by=total"] {
            let reply = server.get(&format!("{RANKINGS}?{query}")).session(&alice.cookie).send().await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
            assert_eq!(reply.json["details"], json!({ "query": "validation.invalid_body" }), "{query}");
        }
        let empty = server.ranking(&alice.cookie, "window=all_time&by=tracked").await;
        assert_eq!(empty["entries"], json!([]));
        assert_eq!(empty["me"], Value::Null);
    }
}
