//! Privacy settings, private-mode periods and the effective visibility of synced sessions ([ADR 0072], [ADR 0073]).
//!
//! The property that [`check_no_public_session_in_a_period`] checks, also after racing a settings change against a
//! batch: in every committed state, no `public` session of a user overlaps a private-mode period of that user.
//!
//! [ADR 0072]: ../../../../../docs/decisions/0072-c2-social-wire-types-their-release-and-the-s2-routes.md
//! [ADR 0073]: ../../../../../docs/decisions/0073-effective-visibility-the-private-session-and-private-mode-periods.md

use axum::http::StatusCode;
use protocol::WireTime;
use serde_json::{Value, json};
use sqlx::PgPool;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::{Reply, Server};
use crate::testing::db_test;

const PRIVACY: &str = "/api/v1/me/privacy";

type Period = (OffsetDateTime, Option<OffsetDateTime>);

fn wire(time: OffsetDateTime) -> String {
    WireTime::try_from(time).unwrap().to_string()
}

fn now() -> OffsetDateTime {
    OffsetDateTime::now_utc()
}

impl Server {
    async fn patch_privacy(&self, cookie: &str, body: Value) -> Reply {
        self.patch(PRIVACY, body).session(cookie).send().await
    }

    async fn privacy_ok(&self, cookie: &str, body: Value) -> Value {
        let reply = self.patch_privacy(cookie, body).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        reply.json
    }

    async fn periods(&self, user: Uuid) -> Vec<Period> {
        sqlx::query_as(
            "SELECT started_at, ended_at FROM private_mode_periods WHERE user_id = $1 ORDER BY started_at",
        )
        .bind(user)
        .fetch_all(self.pool())
        .await
        .unwrap()
    }

    /// `users.updated_at` and `private_mode_until` as text (`infinity` stays readable).
    async fn privacy_columns(
        &self,
        user: Uuid,
    ) -> (Option<OffsetDateTime>, String, Option<String>) {
        sqlx::query_as(
            "SELECT updated_at, default_visibility, private_mode_until::text FROM users WHERE id = $1",
        )
        .bind(user)
        .fetch_one(self.pool())
        .await
        .unwrap()
    }

    /// Maps a new local game of this device to an unidentified user game.
    async fn privacy_game(&self, access: &str, name: &str) -> (Uuid, Uuid) {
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
        let user_game = reply.json["user_game"]["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        (local, user_game)
    }

    /// Sends sessions; every one must be stored. Returns their local IDs.
    async fn sync(&self, access: &str, items: &[Value]) -> Vec<Uuid> {
        let reply = self
            .post("/api/v1/sessions:batch", json!({ "sessions": items }))
            .bearer(access)
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        for result in reply.json["results"].as_array().unwrap() {
            assert_eq!(result["status"], "stored", "{result}");
        }
        items
            .iter()
            .map(|item| item["local_session_id"].as_str().unwrap().parse().unwrap())
            .collect()
    }

    async fn stored_visibility(&self, local_session: Uuid) -> String {
        sqlx::query_scalar("SELECT visibility FROM game_sessions WHERE local_session_id = $1")
            .bind(local_session)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }
}

fn played(local_game: Uuid, start: OffsetDateTime, end: OffsetDateTime, visibility: &str) -> Value {
    json!({
        "local_session_id": Uuid::now_v7(),
        "local_game_id": local_game,
        "started_at": wire(start),
        "ended_at": wire(end),
        "source": "tracked",
        "visibility": visibility,
    })
}

/// No `public` session of any user overlaps a private-mode period of that user.
pub(super) async fn check_no_public_session_in_a_period(pool: &PgPool, step: &str) {
    let leaks: Vec<(Uuid, OffsetDateTime, OffsetDateTime)> = sqlx::query_as(
        "SELECT s.id, s.started_at, s.ended_at FROM game_sessions s
         JOIN private_mode_periods p ON p.user_id = s.user_id
         WHERE s.visibility = 'public' AND p.started_at < s.ended_at
           AND (p.ended_at IS NULL OR p.ended_at > s.started_at)",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert!(
        leaks.is_empty(),
        "{step}: public sessions in a period: {leaks:?}"
    );
}

/// The current settings through `GET`.
async fn get_settings(server: &Server, cookie: &str) -> Value {
    let reply = server.get(PRIVACY).session(cookie).send().await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
    reply.json
}

fn assert_near(time: OffsetDateTime, expected: OffsetDateTime, what: &str) {
    assert!(
        (time - expected).abs() < Duration::seconds(30),
        "{what}: {time} vs {expected}"
    );
}

db_test! {
    /// On for 2 hours, extended to 4, turned off early: one period, whose end follows each change.
    async fn a_timed_session_is_one_period_that_follows_each_change(pool: PgPool) {
        let server = Server::new(pool);
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        assert!(server.periods(alice).await.is_empty());

        let before = now();
        let answer = server.privacy_ok(&cookie, json!({ "private_session": { "mode": "for", "hours": 2 } })).await;
        let periods = server.periods(alice).await;
        assert_eq!(periods.len(), 1);
        let (start, end) = periods[0];
        assert_near(start, before, "the start");
        assert_eq!(end, Some(start + Duration::hours(2)));
        assert_eq!(answer, json!({
            "default_visibility": "public",
            "private_session": { "mode": "until", "until": wire(start + Duration::hours(2)) },
            "effective_visibility": "private",
        }));

        // Extended: a new 4 hours from now, the same period.
        server.privacy_ok(&cookie, json!({ "private_session": { "mode": "for", "hours": 4 } })).await;
        let periods = server.periods(alice).await;
        assert_eq!(periods.len(), 1);
        assert_eq!(periods[0].0, start);
        let until = periods[0].1.unwrap();
        assert_near(until, now() + Duration::hours(4), "the extended end");
        assert!(until > start + Duration::hours(4));
        // On until turned off: no end.
        server.privacy_ok(&cookie, json!({ "private_session": { "mode": "on" } })).await;
        assert_eq!(server.periods(alice).await, vec![(start, None)]);

        // Off early: the period ends now.
        let answer = server.privacy_ok(&cookie, json!({ "private_session": { "mode": "off" } })).await;
        let periods = server.periods(alice).await;
        assert_eq!(periods.len(), 1);
        assert_eq!(periods[0].0, start);
        assert_near(periods[0].1.unwrap(), now(), "the end");
        assert_eq!(answer["private_session"], json!({ "mode": "off" }));
        assert_eq!(answer["effective_visibility"], "public");
        assert_eq!(server.privacy_columns(alice).await.2, None);
    }
}

db_test! {
    /// A private default is a period too; back to public ends it.
    async fn a_private_default_is_a_period(pool: PgPool) {
        let server = Server::new(pool);
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let answer = server.privacy_ok(&cookie, json!({ "default_visibility": "private" })).await;
        assert_eq!(answer, json!({
            "default_visibility": "private",
            "private_session": { "mode": "off" },
            "effective_visibility": "private",
        }));
        let periods = server.periods(alice).await;
        assert_eq!(periods.len(), 1);
        assert_eq!(periods[0].1, None);

        server.privacy_ok(&cookie, json!({ "default_visibility": "public" })).await;
        let after = server.periods(alice).await;
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].0, periods[0].0);
        assert!(after[0].1.unwrap() > after[0].0);
        assert_eq!(get_settings(&server, &cookie).await["effective_visibility"], "public");
    }
}

db_test! {
    /// A private default with a timed session, then a public default: the period ends when the timed session does.
    async fn a_public_default_leaves_the_timed_session_running(pool: PgPool) {
        let server = Server::new(pool);
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        server.privacy_ok(&cookie, json!({ "default_visibility": "private" })).await;
        let start = server.periods(alice).await[0].0;
        let answer = server.privacy_ok(&cookie, json!({ "private_session": { "mode": "for", "hours": 3 } })).await;
        // Still private with no known end: the default has none.
        assert_eq!(server.periods(alice).await, vec![(start, None)]);
        let until: WireTime = answer["private_session"]["until"].as_str().unwrap().parse().unwrap();
        assert_eq!(answer["effective_visibility"], "private");

        let answer = server.privacy_ok(&cookie, json!({ "default_visibility": "public" })).await;
        assert_eq!(server.periods(alice).await, vec![(start, Some(until.into()))]);
        assert_eq!(answer, json!({
            "default_visibility": "public",
            "private_session": { "mode": "until", "until": until },
            "effective_visibility": "private",
        }));
        // Both at once: off and public end it now.
        server.privacy_ok(&cookie, json!({ "default_visibility": "private" })).await;
        server.privacy_ok(&cookie, json!({ "default_visibility": "public", "private_session": { "mode": "off" } })).await;
        let periods = server.periods(alice).await;
        assert_eq!(periods.len(), 1);
        assert_near(periods[0].1.unwrap(), now(), "the end");
    }
}

db_test! {
    /// A timed session whose end has passed reads as off, and a new one is a new period.
    async fn a_timed_session_that_ended_reads_as_off_and_a_new_one_is_a_new_period(pool: PgPool) {
        let server = Server::new(pool);
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let whole = |time: OffsetDateTime| OffsetDateTime::from(WireTime::try_from(time).unwrap());
        let (old_start, old_end) = (whole(now() - Duration::hours(5)), whole(now() - Duration::hours(1)));
        sqlx::query("UPDATE users SET private_mode_until = $2 WHERE id = $1").bind(alice).bind(old_end).execute(server.pool()).await.unwrap();
        sqlx::query("INSERT INTO private_mode_periods (user_id, started_at, ended_at) VALUES ($1, $2, $3)")
            .bind(alice).bind(old_start).bind(old_end).execute(server.pool()).await.unwrap();
        assert_eq!(get_settings(&server, &cookie).await, json!({
            "default_visibility": "public",
            "private_session": { "mode": "off" },
            "effective_visibility": "public",
        }));
        // Off while it reads as off writes nothing.
        let columns = server.privacy_columns(alice).await;
        server.privacy_ok(&cookie, json!({ "private_session": { "mode": "off" } })).await;
        assert_eq!(server.privacy_columns(alice).await, columns);

        server.privacy_ok(&cookie, json!({ "private_session": { "mode": "for", "hours": 1 } })).await;
        let periods = server.periods(alice).await;
        assert_eq!(periods.len(), 2);
        assert_eq!(periods[0], (old_start, Some(old_end)));
        assert_near(periods[1].0, now(), "the new start");
        assert_eq!(periods[1].1, Some(periods[1].0 + Duration::hours(1)));
    }
}

db_test! {
    /// A change that changes nothing writes nothing: no field, the same default, on while on, off while off.
    async fn a_change_that_changes_nothing_writes_nothing(pool: PgPool) {
        let server = Server::new(pool);
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let columns = server.privacy_columns(alice).await;
        for body in [
            json!({}),
            json!({ "default_visibility": "public" }),
            json!({ "private_session": { "mode": "off" } }),
            json!({ "default_visibility": "public", "private_session": { "mode": "off" } }),
        ] {
            let answer = server.privacy_ok(&cookie, body.clone()).await;
            assert_eq!(answer["effective_visibility"], "public", "{body}");
            assert_eq!(server.privacy_columns(alice).await, columns, "{body}");
            assert!(server.periods(alice).await.is_empty(), "{body}");
        }

        server.privacy_ok(&cookie, json!({ "private_session": { "mode": "on" } })).await;
        let (columns, periods) = (server.privacy_columns(alice).await, server.periods(alice).await);
        assert_eq!(columns.2.as_deref(), Some("infinity"));
        for body in [json!({}), json!({ "private_session": { "mode": "on" } }), json!({ "default_visibility": "public" })] {
            let answer = server.privacy_ok(&cookie, body.clone()).await;
            assert_eq!(answer["private_session"], json!({ "mode": "on" }), "{body}");
            assert_eq!(server.privacy_columns(alice).await, columns, "{body}");
            assert_eq!(server.periods(alice).await, periods, "{body}");
        }
        // A private default while on: the period has no end either way, so it stays as it is.
        server.privacy_ok(&cookie, json!({ "default_visibility": "private" })).await;
        assert_eq!(server.periods(alice).await, periods);
    }
}

db_test! {
    /// The answer in every state, by cookie and by bearer token; the route checks the body and the credential.
    async fn the_settings_answer_and_the_checks(pool: PgPool) {
        let server = Server::new(pool);
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let device = server.pair(&cookie, None).await;
        let public_off = json!({
            "default_visibility": "public",
            "private_session": { "mode": "off" },
            "effective_visibility": "public",
        });
        assert_eq!(get_settings(&server, &cookie).await, public_off);
        let reply = server.get(PRIVACY).bearer(&device.access).send().await;
        assert_eq!((reply.status, &reply.json), (StatusCode::OK, &public_off));

        // A bearer request without a cookie needs no CSRF header and no Origin.
        let reply = server.patch(PRIVACY, json!({ "private_session": { "mode": "on" } })).bearer(&device.access).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        let on = json!({
            "default_visibility": "public",
            "private_session": { "mode": "on" },
            "effective_visibility": "private",
        });
        assert_eq!(reply.json, on);
        assert_eq!(get_settings(&server, &cookie).await, on);

        // A cookie `PATCH` without the CSRF header is refused, and changes nothing.
        let reply = server.patch(PRIVACY, json!({ "private_session": { "mode": "off" } })).session(&cookie).without_csrf_header().send().await;
        reply.assert_error(StatusCode::FORBIDDEN, "csrf.rejected");
        assert_eq!(get_settings(&server, &cookie).await, on);

        let answer = server.privacy_ok(&cookie, json!({ "default_visibility": "private", "private_session": { "mode": "off" } })).await;
        assert_eq!(answer, json!({
            "default_visibility": "private",
            "private_session": { "mode": "off" },
            "effective_visibility": "private",
        }));
        assert_eq!(get_settings(&server, &cookie).await, answer);

        // `hours` from 1 to 168.
        for hours in [0, 169, 100_000] {
            let reply = server.patch_privacy(&cookie, json!({ "private_session": { "mode": "for", "hours": hours } })).await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
            assert_eq!(reply.json["details"], json!({ "private_session.hours": "validation.out_of_range" }), "{hours}");
        }
        for hours in [1, 168] {
            let before = now();
            let answer = server.privacy_ok(&cookie, json!({ "default_visibility": "public", "private_session": { "mode": "for", "hours": hours } })).await;
            let until: WireTime = answer["private_session"]["until"].as_str().unwrap().parse().unwrap();
            assert_near(until.into(), before + Duration::hours(hours), "until");
            assert_eq!(answer["private_session"]["mode"], "until");
            assert_eq!(answer["effective_visibility"], "private");
            assert_eq!(get_settings(&server, &cookie).await, answer);
        }
        // A past end reads as off.
        sqlx::query("UPDATE users SET private_mode_until = now() - interval '1 minute' WHERE id = $1")
            .bind(alice).execute(server.pool()).await.unwrap();
        assert_eq!(get_settings(&server, &cookie).await, public_off);

        // Unknown fields, an end time in a request, bad JSON.
        for body in [
            json!({ "private_mode_until": null }),
            json!({ "private_session": { "mode": "until", "until": "2030-01-01T00:00:00.000Z" } }),
            json!({ "private_session": { "mode": "for" } }),
            json!({ "default_visibility": "friends" }),
        ] {
            let reply = server.patch_privacy(&cookie, body.clone()).await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
            assert_eq!(reply.json["details"], json!({ "body": "validation.invalid_body" }), "{body}");
        }

        // No credential; a pending password change, by cookie and by bearer token.
        server.get(PRIVACY).send().await.assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
        sqlx::query("UPDATE users SET must_change_password = true WHERE id = $1").bind(alice).execute(server.pool()).await.unwrap();
        server.get(PRIVACY).session(&cookie).send().await.assert_error(StatusCode::FORBIDDEN, "auth.password_change_required");
        server.get(PRIVACY).bearer(&device.access).send().await.assert_error(StatusCode::FORBIDDEN, "auth.password_change_required");
        server.patch_privacy(&cookie, json!({})).await.assert_error(StatusCode::FORBIDDEN, "auth.password_change_required");
        server.patch(PRIVACY, json!({})).bearer(&device.access).send().await.assert_error(StatusCode::FORBIDDEN, "auth.password_change_required");
    }
}

db_test! {
    /// A public session is stored private when a period overlaps it, past or open; one before or after stays public.
    async fn a_session_in_a_period_is_stored_private(pool: PgPool) {
        let server = Server::new(pool);
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let device = server.pair(&cookie, None).await;
        let (game, _) = server.privacy_game(&device.access, "Hades").await;
        let at = |text: &str| OffsetDateTime::from(text.parse::<WireTime>().unwrap());
        sqlx::query("INSERT INTO private_mode_periods (user_id, started_at, ended_at) VALUES ($1, $2, $3)")
            .bind(alice).bind(at("2026-06-01T10:00:00Z")).bind(at("2026-06-01T12:00:00Z"))
            .execute(server.pool()).await.unwrap();
        let ids = server.sync(&device.access, &[
            // Before it, ending at its start.
            played(game, at("2026-06-01T08:00:00Z"), at("2026-06-01T10:00:00Z"), "public"),
            // Across its start, inside it, across its end, around it.
            played(game, at("2026-06-01T09:00:00Z"), at("2026-06-01T10:00:00.001Z"), "public"),
            played(game, at("2026-06-01T10:30:00Z"), at("2026-06-01T11:00:00Z"), "public"),
            played(game, at("2026-06-01T11:59:59.999Z"), at("2026-06-01T13:00:00Z"), "public"),
            played(game, at("2026-06-01T09:00:00Z"), at("2026-06-01T13:00:00Z"), "public"),
            // After it, from its end.
            played(game, at("2026-06-01T12:00:00Z"), at("2026-06-01T13:00:00Z"), "public"),
            // Private stays private.
            played(game, at("2026-06-01T07:00:00Z"), at("2026-06-01T08:00:00Z"), "private"),
        ]).await;
        let mut stored = Vec::new();
        for id in &ids {
            stored.push(server.stored_visibility(*id).await);
        }
        assert_eq!(stored, ["public", "private", "private", "private", "private", "public", "private"]);

        // An open period: a session overlapping it is private, one that ended before it public.
        server.privacy_ok(&cookie, json!({ "private_session": { "mode": "on" } })).await;
        let ids = server.sync(&device.access, &[
            played(game, now() - Duration::hours(1), now() + Duration::minutes(1), "public"),
            played(game, now() - Duration::hours(3), now() - Duration::hours(2), "public"),
        ]).await;
        assert_eq!(server.stored_visibility(ids[0]).await, "private");
        assert_eq!(server.stored_visibility(ids[1]).await, "public");
        check_no_public_session_in_a_period(server.pool(), "the end").await;
    }
}

db_test! {
    /// ADR 0073: a session played while the default was private, synced with a stale `public` after the user switched
    /// back to public, is stored private.
    async fn play_while_the_default_was_private_stays_private(pool: PgPool) {
        let server = Server::new(pool);
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let device = server.pair(&cookie, None).await;
        let (game, _) = server.privacy_game(&device.access, "Hades").await;
        server.privacy_ok(&cookie, json!({ "default_visibility": "private" })).await;
        server.privacy_ok(&cookie, json!({ "default_visibility": "public" })).await;
        let periods = server.periods(alice).await;
        let (start, end) = (periods[0].0, periods[0].1.unwrap());
        let ids = server.sync(&device.access, &[
            played(game, start, end, "public"),
            played(game, end, end + Duration::minutes(1), "public"),
        ]).await;
        assert_eq!(server.stored_visibility(ids[0]).await, "private");
        assert_eq!(server.stored_visibility(ids[1]).await, "public");
    }
}

db_test! {
    /// Becoming private stores as private a public session that still runs (it ends after the period's start), moves
    /// its seconds out of the public rollup, and sets every live session to private; ending the period changes
    /// neither back.
    async fn becoming_private_hides_running_sessions_and_live_sessions(pool: PgPool) {
        let server = Server::new(pool);
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let device = server.pair(&cookie, None).await;
        let (game, user_game) = server.privacy_game(&device.access, "Hades").await;
        let (_, bob_cookie) = server.logged_in("bob@example.com", "bob").await;
        let bobs_device = server.pair(&bob_cookie, None).await;
        let (bobs_game, bobs_user_game) = server.privacy_game(&bobs_device.access, "Celeste").await;
        let bob: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE username = 'bob'").fetch_one(server.pool()).await.unwrap();

        let t0 = now();
        let running = played(game, t0 - Duration::minutes(30), t0 + Duration::minutes(3), "public");
        let earlier = played(game, t0 - Duration::hours(3), t0 - Duration::hours(2), "public");
        let bobs = played(bobs_game, t0 - Duration::minutes(30), t0 + Duration::minutes(3), "public");
        let ids = server.sync(&device.access, &[running, earlier]).await;
        server.sync(&bobs_device.access, &[bobs]).await;
        let public_seconds = async |user_game: Uuid| -> (i64, i64) {
            sqlx::query_as(
                "SELECT coalesce(sum(public_tracked_seconds), 0)::bigint, coalesce(sum(all_tracked_seconds), 0)::bigint
                 FROM user_game_daily_totals WHERE user_game_id = $1",
            )
            .bind(user_game)
            .fetch_one(server.pool())
            .await
            .unwrap()
        };
        let (public_before, all_before) = public_seconds(user_game).await;
        assert_eq!(public_before, all_before);
        // An hour and 33 minutes, less at most a second per day for the rounding.
        assert!((5578..=5580).contains(&all_before), "{all_before}");

        // Live sessions, inserted as presence will.
        let live = async |user: Uuid, device: Uuid, user_game: Uuid, visibility: &str| -> Uuid {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO live_sessions (id, device_id, user_game_id, user_id, started_at, last_heartbeat_at, visibility)
                 VALUES ($1, $2, $3, $4, now(), now(), $5)",
            )
            .bind(id).bind(device).bind(user_game).bind(user).bind(visibility)
            .execute(server.pool()).await.unwrap();
            id
        };
        let (_, other_user_game) = server.privacy_game(&device.access, "Celeste").await;
        let public_live = live(alice, device.device, user_game, "public").await;
        live(alice, device.device, other_user_game, "private").await;
        let bobs_live = live(bob, bobs_device.device, bobs_user_game, "public").await;

        let mut tx = server.pool().begin().await.unwrap();
        let changed = crate::privacy::change(
            &mut tx,
            alice,
            &protocol::PrivacyUpdate {
                default_visibility: None,
                private_session: Some(protocol::PrivateSessionRequest::On {}),
            },
        )
        .await
        .unwrap()
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(changed.hidden_live_sessions, vec![public_live]);
        assert_eq!(changed.hidden_sessions, 1);

        assert_eq!(server.stored_visibility(ids[0]).await, "private");
        assert_eq!(server.stored_visibility(ids[1]).await, "public");
        let (public_after, all_after) = public_seconds(user_game).await;
        assert_eq!(all_after, all_before);
        assert!((3599..=3600).contains(&public_after), "{public_after}");
        // Bob's are not touched.
        let (bob_public, bob_all) = public_seconds(bobs_user_game).await;
        assert_eq!(bob_public, bob_all);
        let live_visibility: Vec<(Uuid, String)> = sqlx::query_as("SELECT id, visibility FROM live_sessions ORDER BY id")
            .fetch_all(server.pool()).await.unwrap();
        for (id, visibility) in live_visibility {
            assert_eq!(visibility, if id == bobs_live { "public" } else { "private" });
        }
        super::rollup::check_consistency(server.pool(), "after the change").await;
        check_no_public_session_in_a_period(server.pool(), "after the change").await;

        // Ending it changes no stored session.
        server.privacy_ok(&cookie, json!({ "private_session": { "mode": "off" } })).await;
        assert_eq!(server.stored_visibility(ids[0]).await, "private");
        assert_eq!(public_seconds(user_game).await, (public_after, all_after));
        assert_eq!(server.count("SELECT count(*) FROM live_sessions WHERE visibility = 'public'").await, 1);
    }
}

db_test! {
    /// A settings change and a batch racing many times: both succeed (no deadlock), and no committed public session
    /// overlaps a period, whichever commits first. The rollup stays true.
    async fn a_change_racing_a_batch_stays_consistent(pool: PgPool) {
        let server = Server::new(pool);
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let first = server.pair(&cookie, None).await;
        let second = server.pair(&cookie, None).await;
        let (game, _) = server.privacy_game(&first.access, "Hades").await;
        let (other, _) = server.privacy_game(&second.access, "Celeste").await;
        let mut sent: Vec<Value> = Vec::new();
        for round in 0..40_i64 {
            // The sessions start after the previous period ended, so only the racing change can make them private.
            let start = now();
            let items: Vec<Value> = (0..4)
                .map(|i| played(game, start + Duration::milliseconds(i), start + Duration::minutes(4), "public"))
                .collect();
            let others: Vec<Value> = (0..3)
                .map(|i| played(other, start + Duration::milliseconds(i), start + Duration::minutes(3), "public"))
                .collect();
            let gone: Vec<Value> = sent.iter().rev().take(2).map(|item| item["local_session_id"].clone()).collect();
            sent.extend(items.iter().cloned());
            let change = match round % 4 {
                0 => json!({ "private_session": { "mode": "on" } }),
                1 => json!({ "default_visibility": "private" }),
                2 => json!({ "private_session": { "mode": "for", "hours": 1 } }),
                _ => json!({ "default_visibility": "private", "private_session": { "mode": "for", "hours": 2 } }),
            };
            let (batch, other_batch, deleted, changed) = tokio::join!(
                server.post("/api/v1/sessions:batch", json!({ "sessions": items })).bearer(&first.access).send(),
                server.post("/api/v1/sessions:batch", json!({ "sessions": others })).bearer(&second.access).send(),
                server.post("/api/v1/sessions:delete", json!({ "local_session_ids": gone })).bearer(&first.access).send(),
                server.patch(PRIVACY, change).session(&cookie).send(),
            );
            for reply in [batch, other_batch, deleted, changed] {
                assert_eq!(reply.status, StatusCode::OK, "round {round}: {}", reply.json);
            }
            check_no_public_session_in_a_period(server.pool(), &format!("round {round}")).await;
            assert_eq!(
                server.count("SELECT count(*) FROM game_sessions WHERE visibility = 'public'").await,
                0,
                "round {round}"
            );
            // Public again, racing a batch too.
            let start = now();
            let items: Vec<Value> = (0..3)
                .map(|i| played(game, start + Duration::milliseconds(i), start + Duration::minutes(3), "public"))
                .collect();
            sent.extend(items.iter().cloned());
            let (batch, changed) = tokio::join!(
                server.post("/api/v1/sessions:batch", json!({ "sessions": items })).bearer(&first.access).send(),
                server.patch(PRIVACY, json!({ "default_visibility": "public", "private_session": { "mode": "off" } })).session(&cookie).send(),
            );
            for reply in [batch, changed] {
                assert_eq!(reply.status, StatusCode::OK, "round {round}: {}", reply.json);
            }
            check_no_public_session_in_a_period(server.pool(), &format!("round {round}, off")).await;
        }
        super::rollup::check_consistency(server.pool(), "after the races").await;
        assert!(server.count("SELECT count(*) FROM game_sessions").await > 200);
    }
}
