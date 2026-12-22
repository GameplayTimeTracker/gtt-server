//! Session sync and the read APIs ([ADR 0047], [ADR 0048], [ADR 0098]).
//!
//! [ADR 0047]: ../../../../../docs/decisions/0047-session-sync-outbox-worker-batch-api-tombstones.md
//! [ADR 0048]: ../../../../../docs/decisions/0048-the-m6-web-ui-games-sessions-stats-devices-consent.md
//! [ADR 0098]: ../../../../../docs/decisions/0098-stats-over-long-ranges-buckets-and-the-split-per-game.md

use std::time::Duration;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{NoAssets, Reply, Server, pairing::Tokens};
use crate::{
    hardening::BODY_LIMIT,
    slots::Slots,
    testing::{config, db_test, hasher, state_with_config},
};

const BATCH: &str = "/api/v1/sessions:batch";

fn session(
    local_session: Uuid,
    local_game: Uuid,
    start: &str,
    end: &str,
    source: &str,
    visibility: &str,
) -> Value {
    json!({
        "local_session_id": local_session,
        "local_game_id": local_game,
        "started_at": start,
        "ended_at": end,
        "source": source,
        "visibility": visibility,
    })
}

fn tracked(local_game: Uuid, start: &str, end: &str) -> Value {
    session(Uuid::now_v7(), local_game, start, end, "tracked", "public")
}

impl Server {
    async fn batch(&self, access: &str, sessions: Value) -> Reply {
        self.post(BATCH, json!({ "sessions": sessions }))
            .bearer(access)
            .send()
            .await
    }

    async fn batch_ok(&self, access: &str, sessions: Value) -> Vec<Value> {
        let reply = self.batch(access, sessions).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        reply.json["results"].as_array().unwrap().clone()
    }

    /// Maps a new local game of this device to an unidentified user game. Returns the local game and the user game.
    async fn local_game(&self, access: &str, name: &str) -> (Uuid, Uuid) {
        let local = Uuid::now_v7();
        let reply = self
            .post(
                &format!("/api/v1/devices/me/games/{local}:map"),
                json!({ "unidentified": true, "name": name }),
            )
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

    /// Maps a local game of this device to an existing user game.
    async fn map_to(&self, access: &str, user_game: Uuid) -> Uuid {
        let local = Uuid::now_v7();
        let reply = self
            .post(
                &format!("/api/v1/devices/me/games/{local}:map"),
                json!({ "user_game_id": user_game, "name": "x" }),
            )
            .bearer(access)
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        local
    }

    async fn user_with_device(&self, email: &str, username: &str) -> (Uuid, String, Tokens) {
        let (id, cookie) = self.logged_in(email, username).await;
        let tokens = self.pair(&cookie, None).await;
        (id, cookie, tokens)
    }
}

fn statuses(results: &[Value]) -> Vec<String> {
    results
        .iter()
        .map(|r| match r["code"].as_str() {
            Some(code) => format!("{}:{code}", r["status"].as_str().unwrap()),
            None => r["status"].as_str().unwrap().to_owned(),
        })
        .collect()
}

db_test! {
    async fn a_batch_answers_each_session_in_order(pool: PgPool) {
        let server = Server::new(pool);
        let (_, cookie, tokens) = server.user_with_device("alice@example.com", "alice").await;
        let (game, _) = server.local_game(&tokens.access, "Hades").await;
        let repeated = Uuid::now_v7();
        let mut bad_source = tracked(game, "2026-01-01T10:00:00Z", "2026-01-01T11:00:00Z");
        bad_source["source"] = json!("guessed");
        let mut bad_time = tracked(game, "2026-01-01T10:00:00Z", "2026-01-01T11:00:00Z");
        bad_time["ended_at"] = json!("yesterday");
        let sessions = json!([
            session(repeated, game, "2026-01-01T10:00:00Z", "2026-01-01T11:00:00Z", "tracked", "public"),
            session(repeated, game, "2026-01-02T10:00:00Z", "2026-01-02T11:00:00Z", "tracked", "public"),
            tracked(game, "2026-01-01T10:00:00Z", "2026-01-01T10:00:00Z"),
            tracked(game, "2099-01-01T10:00:00Z", "2099-01-01T11:00:00Z"),
            tracked(game, "1999-12-31T10:00:00Z", "1999-12-31T11:00:00Z"),
            tracked(game, "2026-01-01T10:00:00Z", "2026-01-08T10:00:01Z"),
            bad_source,
            bad_time,
            tracked(Uuid::now_v7(), "2026-01-01T10:00:00Z", "2026-01-01T11:00:00Z"),
            tracked(game, "2026-01-01T12:00:00Z", "2026-01-08T12:00:00Z"),
        ]);
        let results = server.batch_ok(&tokens.access, sessions.clone()).await;
        assert_eq!(statuses(&results), [
            "stored",
            "duplicate",
            "rejected:sessions.invalid_range",
            "rejected:sessions.in_future",
            "rejected:sessions.too_old",
            "rejected:sessions.too_long",
            "rejected:validation.invalid_body",
            "rejected:validation.invalid_body",
            "not_mapped",
            "stored",
        ]);
        for (result, sent) in results.iter().zip(sessions.as_array().unwrap()) {
            assert_eq!(result["local_session_id"], sent["local_session_id"]);
        }
        assert_eq!(server.count("SELECT count(*) FROM game_sessions").await, 2);
        // The first of the repeated pair won.
        let started: String = sqlx::query_scalar("SELECT to_char(started_at AT TIME ZONE 'UTC', 'YYYY-MM-DD') FROM game_sessions WHERE local_session_id = $1")
            .bind(repeated)
            .fetch_one(server.pool())
            .await
            .unwrap();
        assert_eq!(started, "2026-01-01");

        // A retry: every stored one is now a duplicate, the rest answer the same.
        let again = server.batch_ok(&tokens.access, sessions).await;
        let expected: Vec<String> = statuses(&results).into_iter().map(|s| if s == "stored" { "duplicate".to_owned() } else { s }).collect();
        assert_eq!(statuses(&again), expected);

        // Request errors: an item without an ID, too many items, a cookie instead of a bearer token.
        server.batch(&tokens.access, json!([{ "local_game_id": game }])).await
            .assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
        let many: Vec<Value> = (0..501).map(|_| tracked(game, "2026-01-01T10:00:00Z", "2026-01-01T11:00:00Z")).collect();
        server.batch(&tokens.access, Value::Array(many)).await
            .assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
        server.post(BATCH, json!({ "sessions": [] })).session(&cookie).send().await
            .assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
        server.post("/api/v1/sessions:delete", json!({ "local_session_ids": [] })).session(&cookie).send().await
            .assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
    }
}

db_test! {
    async fn a_batch_of_500_sessions_fits_the_256_kib_limit(pool: PgPool) {
        let server = Server::new(pool);
        let (_, _, tokens) = server.user_with_device("alice@example.com", "alice").await;
        let (game, _) = server.local_game(&tokens.access, "Hades").await;
        let sessions: Vec<Value> = (0..500)
            .map(|n| {
                let day = 1 + n % 28;
                let hour = n / 28;
                tracked(game, &format!("2026-02-{day:02}T{hour:02}:00:00Z"), &format!("2026-02-{day:02}T{hour:02}:30:00Z"))
            })
            .collect();
        let body = json!({ "sessions": sessions }).to_string();
        assert!(body.len() > BODY_LIMIT, "{}", body.len());
        let reply = server.call(Method::POST, BATCH).bearer(&tokens.access).raw_body(axum::body::Body::from(body)).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert!(reply.json["results"].as_array().unwrap().iter().all(|r| r["status"] == "stored"));
        assert_eq!(server.count("SELECT count(*) FROM game_sessions").await, 500);
    }
}

db_test! {
    async fn an_imported_session_counts_once_per_user_across_devices(pool: PgPool) {
        let server = Server::new(pool);
        let (_, cookie, first) = server.user_with_device("alice@example.com", "alice").await;
        let second = server.pair(&cookie, None).await;
        let (game_a, user_game) = server.local_game(&first.access, "Hades").await;
        let game_b = server.map_to(&second.access, user_game).await;
        let imported = Uuid::now_v7();
        let at = ("2024-05-01T10:00:00Z", "2024-05-01T12:00:00Z");

        let results = server.batch_ok(&first.access, json!([session(imported, game_a, at.0, at.1, "imported", "private")])).await;
        assert_eq!(statuses(&results), ["stored"]);
        let results = server.batch_ok(&second.access, json!([
            session(imported, game_b, at.0, at.1, "imported", "private"),
            // The same key as a tracked session of another device is another session.
            session(imported, game_b, at.0, at.1, "tracked", "private"),
        ])).await;
        assert_eq!(statuses(&results), ["duplicate", "duplicate"]);
        let results = server.batch_ok(&second.access, json!([session(imported, game_b, at.0, at.1, "tracked", "private")])).await;
        assert_eq!(statuses(&results), ["stored"]);
        assert_eq!(server.count("SELECT count(*) FROM game_sessions").await, 2);
    }
}

db_test! {
    async fn a_deleted_or_unmapped_game_is_not_mapped(pool: PgPool) {
        let server = Server::new(pool);
        let (_, _, tokens) = server.user_with_device("alice@example.com", "alice").await;
        let (_, bob_cookie) = server.logged_in("bob@example.com", "bob").await;
        let bob = server.pair(&bob_cookie, None).await;
        let (game, user_game) = server.local_game(&tokens.access, "Hades").await;
        let (bobs_game, _) = server.local_game(&bob.access, "Bob's").await;
        sqlx::query("UPDATE user_games SET deleted_at = now() WHERE id = $1").bind(user_game).execute(server.pool()).await.unwrap();
        // Bob's local game ID means nothing on Alice's device.
        let results = server.batch_ok(&tokens.access, json!([
            tracked(game, "2026-01-01T10:00:00Z", "2026-01-01T11:00:00Z"),
            tracked(bobs_game, "2026-01-01T10:00:00Z", "2026-01-01T11:00:00Z"),
        ])).await;
        assert_eq!(statuses(&results), ["not_mapped", "not_mapped"]);
        assert_eq!(server.count("SELECT count(*) FROM game_sessions").await, 0);
    }
}

db_test! {
    async fn a_tombstone_deletes_only_this_devices_sessions(pool: PgPool) {
        let server = Server::new(pool);
        let (_, cookie, first) = server.user_with_device("alice@example.com", "alice").await;
        let second = server.pair(&cookie, None).await;
        let (game_a, user_game) = server.local_game(&first.access, "Hades").await;
        let game_b = server.map_to(&second.access, user_game).await;
        let shared = Uuid::now_v7();
        let only_mine = Uuid::now_v7();
        server.batch_ok(&first.access, json!([
            session(shared, game_a, "2026-01-01T10:00:00Z", "2026-01-01T11:00:00Z", "tracked", "private"),
            session(only_mine, game_a, "2026-01-02T10:00:00Z", "2026-01-02T11:00:00Z", "tracked", "private"),
        ])).await;
        server.batch_ok(&second.access, json!([session(shared, game_b, "2026-01-03T10:00:00Z", "2026-01-03T11:00:00Z", "tracked", "private")])).await;

        let reply = server.post("/api/v1/sessions:delete", json!({ "local_session_ids": [shared, only_mine, Uuid::now_v7()] }))
            .bearer(&first.access).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json, json!({ "deleted": 2 }));
        assert_eq!(server.count("SELECT count(*) FROM game_sessions").await, 1);
        let reply = server.post("/api/v1/sessions:delete", json!({ "local_session_ids": [shared] })).bearer(&first.access).send().await;
        assert_eq!(reply.json, json!({ "deleted": 0 }));
        let many: Vec<Uuid> = (0..501).map(|_| Uuid::now_v7()).collect();
        server.post("/api/v1/sessions:delete", json!({ "local_session_ids": many })).bearer(&first.access).send().await
            .assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
    }
}

db_test! {
    async fn the_session_list_pages_newest_first_and_is_scoped_by_user(pool: PgPool) {
        let server = Server::new(pool);
        let (_, cookie, tokens) = server.user_with_device("alice@example.com", "alice").await;
        let (_, bob_cookie, bob) = server.user_with_device("bob@example.com", "bob").await;
        let (hades, hades_ug) = server.local_game(&tokens.access, "Hades").await;
        let (celeste, _) = server.local_game(&tokens.access, "Celeste").await;
        let (_, bobs_ug) = server.local_game(&bob.access, "Bob's").await;
        let mut sent = Vec::new();
        for day in 1..=5 {
            sent.push(tracked(hades, &format!("2026-01-0{day}T10:00:00Z"), &format!("2026-01-0{day}T11:00:00Z")));
        }
        sent.push(tracked(celeste, "2026-01-03T12:00:00Z", "2026-01-03T13:00:00Z"));
        server.batch_ok(&tokens.access, Value::Array(sent)).await;

        let mut seen = Vec::new();
        let mut uri = "/api/v1/sessions?limit=2".to_owned();
        loop {
            let page = server.get(&uri).session(&cookie).send().await;
            assert_eq!(page.status, StatusCode::OK, "{}", page.json);
            for s in page.json["sessions"].as_array().unwrap() {
                seen.push(s["started_at"].as_str().unwrap().to_owned());
                assert_eq!(s["device_id"], json!(tokens.device));
            }
            match page.json["next_before"].as_str() {
                Some(cursor) => uri = format!("/api/v1/sessions?limit=2&before={cursor}"),
                None => break,
            }
        }
        assert_eq!(seen, [
            "2026-01-05T10:00:00.000Z", "2026-01-04T10:00:00.000Z", "2026-01-03T12:00:00.000Z",
            "2026-01-03T10:00:00.000Z", "2026-01-02T10:00:00.000Z", "2026-01-01T10:00:00.000Z",
        ]);
        let page = server.get(&format!("/api/v1/sessions?user_game_id={hades_ug}")).session(&cookie).send().await;
        assert_eq!(page.json["sessions"].as_array().unwrap().len(), 5);
        assert_eq!(page.json["next_before"], Value::Null);
        assert_eq!(page.json["sessions"][0]["source"], "tracked");

        // Bob sees none of it, and Alice's game ID is not found for him.
        let page = server.get("/api/v1/sessions").session(&bob_cookie).send().await;
        assert_eq!(page.json["sessions"], json!([]));
        server.get(&format!("/api/v1/sessions?user_game_id={hades_ug}")).session(&bob_cookie).send().await
            .assert_error(StatusCode::NOT_FOUND, "not_found");
        server.get(&format!("/api/v1/sessions?user_game_id={bobs_ug}")).session(&cookie).send().await
            .assert_error(StatusCode::NOT_FOUND, "not_found");
        for bad in ["limit=0", "limit=201", "before=junk", "user_game_id=x", "other=1"] {
            server.get(&format!("/api/v1/sessions?{bad}")).session(&cookie).send().await
                .assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
        }
        // Cookie only.
        server.get("/api/v1/sessions").bearer(&tokens.access).send().await
            .assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
    }
}

db_test! {
    async fn totals_merge_overlaps_across_devices_and_add_the_offsets(pool: PgPool) {
        let server = Server::new(pool);
        let (_, cookie, first) = server.user_with_device("alice@example.com", "alice").await;
        let second = server.pair(&cookie, None).await;
        let (_, bob_cookie, _) = server.user_with_device("bob@example.com", "bob").await;
        let local = Uuid::now_v7();
        let reply = server.post(&format!("/api/v1/devices/me/games/{local}:map"), json!({
            "unidentified": true, "name": "Hades", "imported": { "legacy_key": Uuid::now_v7(), "seconds": 1000 },
        })).bearer(&first.access).send().await;
        let user_game: Uuid = reply.json["user_game"]["id"].as_str().unwrap().parse().unwrap();
        let other = server.map_to(&second.access, user_game).await;
        let (unplayed, unplayed_ug) = server.local_game(&first.access, "Unplayed").await;
        let _ = unplayed;

        // Device 1: tracked 10:00–11:00, private. Device 2: manual 10:30–11:30, imported 11:15–12:00 and 13:00–13:10.
        server.batch_ok(&first.access, json!([session(Uuid::now_v7(), local, "2026-01-01T10:00:00Z", "2026-01-01T11:00:00Z", "tracked", "private")])).await;
        server.batch_ok(&second.access, json!([
            session(Uuid::now_v7(), other, "2026-01-01T10:30:00Z", "2026-01-01T11:30:00Z", "manual", "public"),
            session(Uuid::now_v7(), other, "2026-01-01T11:15:00Z", "2026-01-01T12:00:00Z", "imported", "public"),
            session(Uuid::now_v7(), other, "2026-01-01T13:00:00Z", "2026-01-01T13:10:00Z", "imported", "public"),
        ])).await;

        let reply = server.get(&format!("/api/v1/user-games/{user_game}")).session(&cookie).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json["user_game"]["display_name"], "Hades");
        assert_eq!(reply.json["totals"], json!({
            "total_seconds": 3600 + 1800 + 2400 + 1000,
            "sources": { "tracked": 3600, "manual": 1800, "imported": 2400, "offset": 1000 },
            "session_count": 4,
            "last_played": "2026-01-01T13:10:00.000Z",
        }));
        let empty = server.get(&format!("/api/v1/user-games/{unplayed_ug}")).session(&cookie).send().await;
        assert_eq!(empty.json["totals"], json!({
            "total_seconds": 0, "sources": { "tracked": 0, "manual": 0, "imported": 0, "offset": 0 },
            "session_count": 0, "last_played": null,
        }));

        let list = server.get("/api/v1/stats/games?tz=Europe/Budapest").session(&cookie).send().await;
        assert_eq!(list.status, StatusCode::OK, "{}", list.json);
        assert_eq!(list.json.as_array().unwrap().len(), 2);
        assert_eq!(list.json[0]["user_game_id"], json!(user_game));
        assert_eq!(list.json[0]["totals"]["total_seconds"], 8800);
        assert_eq!(list.json[1]["totals"]["total_seconds"], 0);

        // ID guessing, a bad ID, bad zones, cookie only.
        server.get(&format!("/api/v1/user-games/{user_game}")).session(&bob_cookie).send().await
            .assert_error(StatusCode::NOT_FOUND, "not_found");
        server.get("/api/v1/user-games/nope").session(&cookie).send().await.assert_error(StatusCode::NOT_FOUND, "not_found");
        assert_eq!(server.get("/api/v1/stats/games?tz=UTC").session(&bob_cookie).send().await.json, json!([]));
        let reply = server.get("/api/v1/stats/games?tz=Mars/Olympus").session(&cookie).send().await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
        assert_eq!(reply.json["details"], json!({ "tz": "validation.time_zone_unknown" }));
        server.get("/api/v1/stats/games").session(&cookie).send().await
            .assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
        server.get(&format!("/api/v1/user-games/{user_game}")).bearer(&first.access).send().await
            .assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
    }
}

impl Server {
    /// `GET /api/v1/stats/daily` with this query, in days when it names no unit.
    async fn daily(&self, cookie: &str, query: &str) -> Reply {
        let unit = if query.contains("unit=") {
            ""
        } else {
            "&unit=day&week_start=monday"
        };
        self.get(&format!("/api/v1/stats/daily?{query}{unit}"))
            .session(cookie)
            .send()
            .await
    }

    async fn daily_ok(&self, cookie: &str, query: &str) -> Value {
        let reply = self.daily(cookie, query).await;
        assert_eq!(reply.status, StatusCode::OK, "{query}: {}", reply.json);
        reply.json
    }
}

/// `games` of the daily stats.
fn game_seconds(games: &[(Uuid, u32)]) -> Value {
    games
        .iter()
        .map(|(id, seconds)| json!({ "user_game_id": id, "seconds": seconds }))
        .collect()
}

/// A bucket of one day of the daily stats, without other games.
fn day(date: &str, values: Value) -> Value {
    json!({ "from": date, "to": date, "values": values, "other": 0 })
}

db_test! {
    async fn daily_stats_follow_the_local_days_of_the_zone(pool: PgPool) {
        let server = Server::new(pool);
        let (_, cookie, first) = server.user_with_device("alice@example.com", "alice").await;
        let second = server.pair(&cookie, None).await;
        let (_, bob_cookie, bob) = server.user_with_device("bob@example.com", "bob").await;
        let local = Uuid::now_v7();
        let reply = server.post(&format!("/api/v1/devices/me/games/{local}:map"), json!({
            "unidentified": true, "name": "Hades", "imported": { "legacy_key": Uuid::now_v7(), "seconds": 99999 },
        })).bearer(&first.access).send().await;
        let hades: Uuid = reply.json["user_game"]["id"].as_str().unwrap().parse().unwrap();
        let other = server.map_to(&second.access, hades).await;
        let (celeste_local, celeste) = server.local_game(&first.access, "Celeste").await;
        let (deleted_local, deleted) = server.local_game(&first.access, "Deleted").await;
        let (bobs_local, bobs_game) = server.local_game(&bob.access, "Bob's").await;

        server.batch_ok(&first.access, json!([
            // Budapest, 2026-03-29 (23 h): local 01:00–04:00 is 00:00Z–02:00Z, two real hours.
            tracked(local, "2026-03-29T00:00:00Z", "2026-03-29T02:00:00Z"),
            // Across midnight: local 22:00 on the 30th to 03:00 on the 31st (CEST): 2 h and 3 h.
            tracked(local, "2026-03-30T20:00:00Z", "2026-03-31T01:00:00Z"),
            // Another game on the 31st.
            tracked(celeste_local, "2026-03-31T08:00:00Z", "2026-03-31T08:30:00Z"),
            // Before the range: local 22:00 on the 27th to 01:00 on the 28th: 1 h on the 28th.
            tracked(local, "2026-03-27T21:00:00Z", "2026-03-28T00:00:00Z"),
            // A deleted game counts nowhere, however long it was played.
            tracked(deleted_local, "2026-03-29T00:00:00Z", "2026-03-30T00:00:00Z"),
        ])).await;
        // The other device overlaps the session across midnight, and goes on after it: 3 h and then 1 h more.
        server.batch_ok(&second.access, json!([
            tracked(other, "2026-03-30T21:00:00Z", "2026-03-30T23:00:00Z"),
            tracked(other, "2026-03-31T00:30:00Z", "2026-03-31T02:00:00Z"),
        ])).await;
        server.batch_ok(&bob.access, json!([tracked(bobs_local, "2026-03-29T10:00:00Z", "2026-03-29T20:00:00Z")])).await;
        sqlx::query("UPDATE user_games SET deleted_at = now() WHERE id = $1").bind(deleted).execute(server.pool()).await.unwrap();

        let range = "from=2026-03-28&to=2026-04-01&tz=Europe/Budapest";
        assert_eq!(server.daily_ok(&cookie, range).await, json!({
            "unit": "day",
            "games": game_seconds(&[(hades, 9 * 3600), (celeste, 1800)]),
            "other_games": 0,
            "buckets": [
                day("2026-03-28", json!([3600, 0])),
                day("2026-03-29", json!([7200, 0])),
                day("2026-03-30", json!([7200, 0])),
                day("2026-03-31", json!([4 * 3600, 1800])),
                day("2026-04-01", json!([0, 0])),
            ],
        }));
        // The same range in weeks and months. 2026-03-28 is a Saturday.
        for (unit, buckets) in [
            ("unit=week&week_start=monday", json!([
                { "from": "2026-03-28", "to": "2026-03-29", "values": [3 * 3600, 0], "other": 0 },
                { "from": "2026-03-30", "to": "2026-04-01", "values": [6 * 3600, 1800], "other": 0 },
            ])),
            ("unit=week&week_start=sunday", json!([
                day("2026-03-28", json!([3600, 0])),
                { "from": "2026-03-29", "to": "2026-04-01", "values": [8 * 3600, 1800], "other": 0 },
            ])),
            ("unit=week&week_start=saturday", json!([
                { "from": "2026-03-28", "to": "2026-04-01", "values": [9 * 3600, 1800], "other": 0 },
            ])),
            ("unit=month&week_start=saturday", json!([
                { "from": "2026-03-28", "to": "2026-03-31", "values": [9 * 3600, 1800], "other": 0 },
                day("2026-04-01", json!([0, 0])),
            ])),
        ] {
            let answer = server.daily_ok(&cookie, &format!("{range}&{unit}")).await;
            assert_eq!(answer["buckets"], buckets, "{unit}");
            assert_eq!(answer["games"], game_seconds(&[(hades, 9 * 3600), (celeste, 1800)]), "{unit}");
        }

        // The October change: a session over the whole local 25 h day.
        server.batch_ok(&first.access, json!([tracked(local, "2026-10-24T22:00:00Z", "2026-10-25T23:00:00Z")])).await;
        let answer = server.daily_ok(&cookie, "from=2026-10-25&to=2026-10-25&tz=Europe/Budapest").await;
        assert_eq!(answer["buckets"], json!([day("2026-10-25", json!([25 * 3600]))]));
        // In UTC the same session splits differently.
        let answer = server.daily_ok(&cookie, "from=2026-10-24&to=2026-10-25&tz=UTC").await;
        assert_eq!(answer["buckets"], json!([day("2026-10-24", json!([2 * 3600])), day("2026-10-25", json!([23 * 3600]))]));

        // Bob sees his own game only, and empty days have no games.
        let answer = server.daily_ok(&bob_cookie, "from=2026-03-28&to=2026-03-29&tz=UTC").await;
        assert_eq!(answer["games"], game_seconds(&[(bobs_game, 10 * 3600)]));
        let answer = server.daily_ok(&bob_cookie, "from=2026-03-30&to=2026-03-31&tz=UTC").await;
        assert_eq!(answer, json!({
            "unit": "day", "games": [], "other_games": 0,
            "buckets": [day("2026-03-30", json!([])), day("2026-03-31", json!([]))],
        }));
    }
}

db_test! {
    async fn a_session_of_seven_days_reaches_into_the_range(pool: PgPool) {
        let server = Server::new(pool);
        let (_, cookie, tokens) = server.user_with_device("alice@example.com", "alice").await;
        let (local, _) = server.local_game(&tokens.access, "Hades").await;
        // The longest session there can be: it ends one second after the start of the range.
        server.batch_ok(&tokens.access, json!([tracked(local, "2026-03-01T00:00:01Z", "2026-03-08T00:00:01Z")])).await;
        let answer = server.daily_ok(&cookie, "from=2026-03-08&to=2026-03-08&tz=UTC").await;
        assert_eq!(answer["buckets"], json!([day("2026-03-08", json!([1]))]));
    }
}

db_test! {
    async fn daily_stats_check_their_query(pool: PgPool) {
        let server = Server::new(pool);
        let (_, cookie, tokens) = server.user_with_device("alice@example.com", "alice").await;
        let out_of_range = |field: &str| json!({ field: "validation.out_of_range" });
        let bad_query = || json!({ "query": "validation.invalid_body" });
        for (query, details) in [
            ("from=2024-01-02&to=2024-01-01&tz=UTC", out_of_range("from")),
            ("from=2024-1-1&to=2024-02-30&tz=Nowhere/Land", json!({
                "from": "validation.invalid_body", "to": "validation.invalid_body", "tz": "validation.time_zone_unknown",
            })),
            ("from=2024-01-01&to=2024-01-02&tz=..%2Fetc", json!({ "tz": "validation.time_zone_unknown" })),
            // 7321 days, for every unit; then 401 days and 401 weeks.
            ("from=2004-01-01&to=2024-01-16&tz=UTC&unit=month&week_start=monday", out_of_range("to")),
            ("from=2004-01-01&to=2024-01-16&tz=UTC&unit=day&week_start=monday", out_of_range("to")),
            ("from=2024-01-01&to=2025-02-04&tz=UTC", out_of_range("unit")),
            ("from=2024-01-01&to=2031-09-01&tz=UTC&unit=week&week_start=monday", out_of_range("unit")),
            // Every parameter is needed, `week_start` for every unit, and no other is known.
            ("from=2024-01-01&tz=UTC", bad_query()),
            ("from=2024-01-01&to=2024-01-02", bad_query()),
            ("from=2024-01-01&to=2024-01-02&tz=UTC&unit=day", bad_query()),
            ("from=2024-01-01&to=2024-01-02&tz=UTC&unit=year&week_start=monday", bad_query()),
            ("from=2024-01-01&to=2024-01-02&tz=UTC&unit=week&week_start=friday", bad_query()),
            ("from=2024-01-01&to=2024-01-02&tz=UTC&user=x", bad_query()),
        ] {
            let reply = server.daily(&cookie, query).await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
            assert_eq!(reply.json["details"], details, "{query}");
        }
        for (query, buckets) in [
            ("from=2004-01-01&to=2024-01-15&tz=UTC&unit=month&week_start=monday", 241),
            ("from=2024-01-01&to=2025-02-03&tz=UTC", 400),
            // The first day that the form can name: the lower bound of the query is before the year 0.
            ("from=0000-01-01&to=0000-01-02&tz=UTC", 2),
            ("from=2024-01-01&to=2031-08-31&tz=UTC&unit=week&week_start=monday", 400),
        ] {
            let answer = server.daily_ok(&cookie, query).await;
            assert_eq!(answer["buckets"].as_array().unwrap().len(), buckets, "{query}");
        }
        server.get("/api/v1/stats/daily?from=2024-01-01&to=2024-01-01&tz=UTC&unit=day&week_start=monday")
            .bearer(&tokens.access).send().await
            .assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
    }
}

db_test! {
    async fn twenty_years_of_sessions_in_months(pool: PgPool) {
        let server = Server::new(pool);
        let (user, cookie, _) = server.user_with_device("alice@example.com", "alice").await;
        // 25 games; game n has the ID n. 40 000 sessions, one every 4 hours for 18 years, an hour each. Each one is
        // there twice, the second time half an hour later, so each pair is 1.5 h.
        sqlx::query(
            "INSERT INTO user_games (id, user_id, display_name, created_at)
             SELECT lpad(to_hex(n), 32, '0')::uuid, $1, 'Game ' || n, now() FROM generate_series(1, 25) n",
        ).bind(user).execute(server.pool()).await.unwrap();
        sqlx::query(
            "INSERT INTO game_sessions (id, user_id, user_game_id, started_at, ended_at, created_at)
             SELECT gen_random_uuid(), $1, lpad(to_hex(1 + i % 25), 32, '0')::uuid, at, at + interval '1 hour', now()
             FROM generate_series(0, 39999) i, generate_series(0, 1) half,
                  LATERAL (SELECT timestamptz '2006-01-01T00:00:00Z' + i * interval '4 hours'
                                  + half * interval '30 minutes' AS at) t",
        ).bind(user).execute(server.pool()).await.unwrap();

        let begin = std::time::Instant::now();
        let answer = server.daily_ok(&cookie, "from=2006-01-01&to=2026-01-01&tz=UTC&unit=month&week_start=monday").await;
        let took = begin.elapsed();
        // Every game has 1600 pairs. All tie, so the ten smallest IDs are named.
        let games: Vec<_> = (1..=10).map(|n| (Uuid::from_u128(n), 1600 * 5400)).collect();
        assert_eq!(answer["games"], game_seconds(&games));
        assert_eq!(answer["other_games"], 15);
        let buckets = answer["buckets"].as_array().unwrap();
        assert_eq!(buckets.len(), 241);
        let sum = |field: &dyn Fn(&Value) -> u64| buckets.iter().map(field).sum::<u64>();
        assert_eq!(sum(&|b| b["values"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).sum()), 16_000 * 5400);
        assert_eq!(sum(&|b| b["other"].as_u64().unwrap()), 24_000 * 5400);
        // Well under a second on a desktop; the limit is for a slow CI runner.
        assert!(took < Duration::from_secs(20), "{took:?}");
    }
}

/// Waits until the daily stats of `cookie` answer again.
async fn wait_for_a_free_slot(server: &Server, cookie: &str) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while server
            .daily(cookie, "from=2026-01-01&to=2026-01-01&tz=UTC")
            .await
            .status
            != StatusCode::OK
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the slot is free again");
}

db_test! {
    async fn daily_stats_take_a_slot_that_a_gone_client_keeps(pool: PgPool) {
        let state = state_with_config(pool, config(), hasher(4), NoAssets)
            .with_stats_slots(Slots::new(2, 1, Duration::from_millis(50)));
        let server = Server::from_state(state);
        let (alice, cookie, _) = server.user_with_device("alice@example.com", "alice").await;
        let (_, bob_cookie, _) = server.user_with_device("bob@example.com", "bob").await;
        let query = "from=2026-01-01&to=2026-01-01&tz=UTC";

        let held = server.state.stats_slots().acquire(alice).await.unwrap();
        let reply = server.daily(&cookie, query).await;
        reply.assert_error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
        assert_eq!(reply.headers["retry-after"], "1");
        // A bad query is refused before the slot, and another user has slots of their own.
        server.daily(&cookie, "from=2026-01-01&to=2026-01-01&tz=x").await
            .assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
        server.daily_ok(&bob_cookie, query).await;
        drop(held);
        server.daily_ok(&cookie, query).await;

        // A lock keeps the statement waiting. The client goes away, and the slot stays taken until the statement ends.
        let mut lock = server.pool().begin().await.unwrap();
        sqlx::query("LOCK TABLE game_sessions IN ACCESS EXCLUSIVE MODE").execute(&mut *lock).await.unwrap();
        let gone = tokio::time::timeout(Duration::from_millis(300), server.daily(&cookie, query)).await;
        assert!(gone.is_err());
        server.daily(&cookie, query).await.assert_error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
        lock.rollback().await.unwrap();
        wait_for_a_free_slot(&server, &cookie).await;
    }
}
