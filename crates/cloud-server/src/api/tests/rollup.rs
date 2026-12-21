//! The rollup `user_game_daily_totals` ([ADR 0055], [ADR 0074]): the consistency test over every write path, the
//! lock order under concurrent batches, the rebuild, and the user's own totals read from it.
//!
//! [`check_consistency`] compares every rollup row with a fresh computation straight from `game_sessions`, written
//! here a second time on purpose (by source unions instead of the sweep of [`crate::stats::attribute`], and day
//! arithmetic on milliseconds instead of [`crate::rollup::days_of`]), and fails on a missing or an extra row.
//!
//! The write paths: `sessions:batch`, `sessions:delete`, `:map` and `games:resolve` that move sessions, a change of
//! `user_games.game_id`, a change of the privacy settings, the purge of a deleted user, and the catalog merge with its
//! fold ([`crate::catalog`]).
//!
//! **A new write path joins [`every_write_path_keeps_the_rollup_true`]**, through the HTTP API where it has a route.
//!
//! [ADR 0055]: ../../../../../docs/decisions/0055-own-totals-from-the-rollup-with-a-consistency-test-and-a-rebuild.md
//! [ADR 0074]: ../../../../../docs/decisions/0074-migration-0004-and-the-rollup.md

use std::collections::{BTreeMap, HashMap};

use axum::http::StatusCode;
use protocol::WireTime;
use serde_json::{Value, json};
use sqlx::PgPool;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use super::{Server, pairing::Tokens, privacy};
use crate::{
    deletion,
    games::{self, CatalogGame, Lookup},
    rollup::{self, RebuildError},
    testing::db_test,
};

const DAY: i64 = 86_400_000;

/// A small deterministic generator, as in `crate::stats`' tests.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, below: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % below
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.next(items.len() as u64) as usize]
    }
}

fn ms(time: OffsetDateTime) -> i64 {
    i64::try_from(time.unix_timestamp_nanos() / 1_000_000).unwrap()
}

fn wire(ms: i64) -> String {
    WireTime::from_unix_ms(ms).unwrap().to_string()
}

fn base() -> i64 {
    "2026-03-01T00:00:00Z"
        .parse::<WireTime>()
        .unwrap()
        .unix_ms()
}

fn session(local_game: Uuid, start: i64, end: i64, source: &str, visibility: &str) -> Value {
    json!({
        "local_session_id": Uuid::now_v7(),
        "local_game_id": local_game,
        "started_at": wire(start),
        "ended_at": wire(end),
        "source": source,
        "visibility": visibility,
    })
}

/// A random session of a local game in the 20 days from [`base`]: short ones with millisecond ends, ones across
/// midnight, whole days from midnight to midnight, several days, and the longest (7 days); every source and visibility.
fn random_session(rng: &mut Lcg, local_game: Uuid) -> Value {
    let day = base() + rng.next(20) as i64 * DAY;
    let (start, length) = match rng.next(10) {
        0 => (day, DAY),
        1 => (day + rng.next(DAY as u64) as i64, 7 * DAY),
        2 => {
            let before = 1 + rng.next(3_600_000) as i64;
            (day + DAY - before, before + rng.next(7_200_000) as i64)
        }
        3 => (
            day + 1000 * rng.next(86_400) as i64,
            1 + rng.next(3 * DAY as u64) as i64,
        ),
        _ => (
            day + rng.next(DAY as u64) as i64,
            1 + rng.next(4 * 3_600_000) as i64,
        ),
    };
    let source = *rng.pick(&["tracked", "manual", "imported"]);
    let visibility = *rng.pick(&["public", "private"]);
    session(local_game, start, start + length, source, visibility)
}

async fn batch(server: &Server, access: &str, sessions: &[Value]) {
    let reply = server
        .post("/api/v1/sessions:batch", json!({ "sessions": sessions }))
        .bearer(access)
        .send()
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
    for result in reply.json["results"].as_array().unwrap() {
        assert!(
            result["status"] == "stored" || result["status"] == "duplicate",
            "{result}"
        );
    }
}

async fn tombstones(server: &Server, access: &str, ids: &[Value]) -> u64 {
    let reply = server
        .post(
            "/api/v1/sessions:delete",
            json!({ "local_session_ids": ids }),
        )
        .bearer(access)
        .send()
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
    reply.json["deleted"].as_u64().unwrap()
}

/// `:map` with a body; returns the user game.
async fn map(server: &Server, access: &str, local: Uuid, body: Value) -> Uuid {
    let reply = server
        .post(&format!("/api/v1/devices/me/games/{local}:map"), body)
        .bearer(access)
        .send()
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
    reply.json["user_game"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

/// `games:resolve` of one game with an SGDB ID; returns the user game.
async fn resolve(server: &Server, access: &str, local: Uuid, name: &str, sgdb_id: u64) -> Uuid {
    let reply = server
        .post(
            "/api/v1/devices/me/games:resolve",
            json!({ "games": [{ "local_game_id": local, "name": name, "sgdb_id": sgdb_id }] }),
        )
        .bearer(access)
        .send()
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
    let result = &reply.json["results"][0];
    assert_eq!(result["status"], "mapped", "{result}");
    result["user_game"]["id"].as_str().unwrap().parse().unwrap()
}

fn unidentified(name: &str) -> Value {
    json!({ "unidentified": true, "name": name })
}

fn to_user_game(user_game: Uuid) -> Value {
    json!({ "user_game_id": user_game, "name": "x" })
}

/// One rollup row's values: user, catalog game, public and all seconds by source, session count, last end.
type RowValues = (Uuid, Option<Uuid>, [i64; 3], [i64; 3], i64, Option<i64>);

fn union_len(mut intervals: Vec<(i64, i64)>) -> i64 {
    intervals.sort_unstable();
    let mut total = 0;
    let mut current: Option<(i64, i64)> = None;
    for (start, end) in intervals {
        current = match current {
            Some((s, e)) if start <= e => Some((s, e.max(end))),
            Some((s, e)) => {
                total += e - s;
                Some((start, end))
            }
            None => Some((start, end)),
        };
    }
    total + current.map_or(0, |(s, e)| e - s)
}

/// Seconds by source from one day's clipped intervals: tracked is the union of the tracked ones, manual what the
/// manual ones add to it, imported what the rest adds; each rounded down.
fn by_source(intervals: &[(i64, i64, String)]) -> [i64; 3] {
    let up_to = |sources: &[&str]| {
        union_len(
            intervals
                .iter()
                .filter(|(_, _, source)| sources.contains(&source.as_str()))
                .map(|&(s, e, _)| (s, e))
                .collect(),
        )
    };
    let tracked = up_to(&["tracked"]);
    let manual = up_to(&["tracked", "manual"]);
    let all = up_to(&["tracked", "manual", "imported"]);
    [
        tracked / 1000,
        (manual - tracked) / 1000,
        (all - manual) / 1000,
    ]
}

fn date_of_day(day: i64) -> Date {
    OffsetDateTime::from_unix_timestamp(day * 86_400)
        .unwrap()
        .date()
}

/// The rollup as it must be, from `game_sessions` and `user_games` alone.
async fn expected_rollup(pool: &PgPool) -> BTreeMap<(Uuid, Date), RowValues> {
    let owners: HashMap<Uuid, (Uuid, Option<Uuid>)> =
        sqlx::query_as::<_, (Uuid, Uuid, Option<Uuid>)>(
            "SELECT id, user_id, game_id FROM user_games",
        )
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|(id, user, game)| (id, (user, game)))
        .collect();
    let sessions: Vec<(Uuid, OffsetDateTime, OffsetDateTime, String, String)> = sqlx::query_as(
        "SELECT user_game_id, started_at, ended_at, source, visibility FROM game_sessions",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    type Acc = (
        Vec<(i64, i64, String)>,
        Vec<(i64, i64, String)>,
        i64,
        Option<i64>,
    );
    let mut days: BTreeMap<(Uuid, i64), Acc> = BTreeMap::new();
    for (user_game, started_at, ended_at, source, visibility) in sessions {
        let (start, end) = (ms(started_at), ms(ended_at));
        let mut day = start.div_euclid(DAY);
        while day * DAY < end {
            let clipped = (
                start.max(day * DAY),
                end.min((day + 1) * DAY),
                source.clone(),
            );
            let acc = days.entry((user_game, day)).or_default();
            acc.0.push(clipped.clone());
            if visibility == "public" {
                acc.1.push(clipped);
            }
            if day == start.div_euclid(DAY) {
                acc.2 += 1;
                acc.3 = acc.3.max(Some(end));
            }
            day += 1;
        }
    }
    days.into_iter()
        .map(|((user_game, day), (all, public, count, last))| {
            let (user, game) = owners[&user_game];
            (
                (user_game, date_of_day(day)),
                (user, game, by_source(&public), by_source(&all), count, last),
            )
        })
        .collect()
}

async fn actual_rollup(pool: &PgPool) -> BTreeMap<(Uuid, Date), RowValues> {
    type Row = (
        Uuid,
        Date,
        Uuid,
        Option<Uuid>,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i32,
        Option<OffsetDateTime>,
    );
    sqlx::query_as::<_, Row>(
        "SELECT user_game_id, day, user_id, game_id,
                public_tracked_seconds, public_manual_seconds, public_imported_seconds,
                all_tracked_seconds, all_manual_seconds, all_imported_seconds,
                all_session_count, all_last_ended_at
         FROM user_game_daily_totals",
    )
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .map(
        |(ug, day, user, game, pt, pm, pi, at, am, ai, count, last)| {
            (
                (ug, day),
                (
                    user,
                    game,
                    [pt, pm, pi],
                    [at, am, ai],
                    i64::from(count),
                    last.map(ms),
                ),
            )
        },
    )
    .collect()
}

/// Every rollup row equals the fresh computation, and no other row exists. Returns the number of rows.
pub(super) async fn check_consistency(pool: &PgPool, step: &str) -> usize {
    let expected = expected_rollup(pool).await;
    let actual = actual_rollup(pool).await;
    for (key, values) in &expected {
        assert_eq!(actual.get(key), Some(values), "{step}: the row {key:?}");
    }
    for key in actual.keys() {
        assert!(expected.contains_key(key), "{step}: an extra row {key:?}");
    }
    expected.len()
}

/// The user's own totals from the API equal the rollup's sums (plus offsets), count every session once, end at the
/// latest end, and differ from one merge over all time (the M6 computation) by less than a second per day.
async fn check_own_totals(server: &Server, cookie: &str, user: Uuid) {
    let expected = expected_rollup(server.pool()).await;
    let list = server
        .get("/api/v1/stats/games?tz=UTC")
        .session(cookie)
        .send()
        .await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.json);
    let games = list.json.as_array().unwrap();
    assert!(!games.is_empty());
    for entry in games {
        let user_game: Uuid = entry["user_game_id"].as_str().unwrap().parse().unwrap();
        let totals = &entry["totals"];
        let detail = server
            .get(&format!("/api/v1/user-games/{user_game}"))
            .session(cookie)
            .send()
            .await;
        assert_eq!(
            &detail.json["totals"], totals,
            "the list and the detail agree"
        );

        let rows: Vec<&RowValues> = expected
            .iter()
            .filter(|((ug, _), _)| *ug == user_game)
            .map(|(_, values)| values)
            .collect();
        assert!(rows.iter().all(|(owner, ..)| *owner == user));
        let sum = |i: usize| rows.iter().map(|r| r.3[i]).sum::<i64>();
        let offset: i64 = sqlx::query_scalar(
            "SELECT coalesce(sum(seconds), 0)::bigint FROM imported_offsets WHERE user_game_id = $1",
        )
        .bind(user_game)
        .fetch_one(server.pool())
        .await
        .unwrap();
        assert_eq!(
            totals["sources"],
            json!({ "tracked": sum(0), "manual": sum(1), "imported": sum(2), "offset": offset })
        );
        assert_eq!(totals["total_seconds"], sum(0) + sum(1) + sum(2) + offset);

        // The M6 computation, straight from the sessions.
        let sessions: Vec<(OffsetDateTime, OffsetDateTime, String)> = sqlx::query_as(
            "SELECT started_at, ended_at, source FROM game_sessions WHERE user_game_id = $1",
        )
        .bind(user_game)
        .fetch_all(server.pool())
        .await
        .unwrap();
        assert_eq!(totals["session_count"], sessions.len());
        let last = sessions.iter().map(|s| ms(s.1)).max();
        assert_eq!(
            totals["last_played"],
            last.map_or(Value::Null, |l| json!(wire(l)))
        );
        let all_time = by_source(
            &sessions
                .iter()
                .map(|(s, e, source)| (ms(*s), ms(*e), source.clone()))
                .collect::<Vec<_>>(),
        );
        for (i, merged) in all_time.iter().enumerate() {
            let difference = merged - sum(i);
            assert!(
                (0..=rows.len() as i64).contains(&difference),
                "source {i}: all time {merged}, by day {}, {} days",
                sum(i),
                rows.len()
            );
        }
    }
}

/// A device's sent sessions, for tombstones and repeats.
#[derive(Default)]
struct Sent {
    items: Vec<Value>,
}

impl Sent {
    fn ids(&self) -> Vec<Value> {
        self.items
            .iter()
            .map(|item| item["local_session_id"].clone())
            .collect()
    }
}

/// A random batch of a device: new sessions of its local games, and a few it sent before (duplicates).
fn random_batch(rng: &mut Lcg, locals: &[Uuid], sent: &mut Sent, count: usize) -> Vec<Value> {
    let mut items: Vec<Value> = (0..count)
        .map(|_| {
            let local = *rng.pick(locals);
            random_session(rng, local)
        })
        .collect();
    if !sent.items.is_empty() {
        for _ in 0..3 {
            items.push(rng.pick(&sent.items).clone());
        }
    }
    sent.items.extend(items.iter().cloned());
    items
}

fn random_ids(rng: &mut Lcg, sent: &Sent, count: usize) -> Vec<Value> {
    let ids = sent.ids();
    let mut picked: Vec<Value> = (0..count).map(|_| rng.pick(&ids).clone()).collect();
    picked.push(json!(Uuid::now_v7()));
    picked
}

/// Sets `user_games.game_id` and recomputes every day of the user game, as the catalog merge does.
async fn set_game_id(pool: &PgPool, user_game: Uuid, game: Option<Uuid>) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE user_games SET game_id = $2 WHERE id = $1")
        .bind(user_game)
        .bind(game)
        .execute(&mut *tx)
        .await
        .unwrap();
    rollup::recompute_user_game(&mut tx, user_game)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn catalog_game(pool: &PgPool, sgdb_id: u64, name: &str) -> Uuid {
    match games::find_or_create_game(pool, Lookup::Off, None, sgdb_id, name)
        .await
        .unwrap()
    {
        CatalogGame::Game(game) => game,
        CatalogGame::Unknown => panic!("no catalog game"),
    }
}

/// Alice with two devices, Bob with one; the local games and user games of [`every_write_path_keeps_the_rollup_true`].
struct World {
    alice: Uuid,
    alice_cookie: String,
    d1: Tokens,
    d2: Tokens,
    d3: Tokens,
    /// d1: Alpha (unidentified), Beta (SGDB 101), Gamma (unidentified).
    l1: Uuid,
    l2: Uuid,
    l6: Uuid,
    /// d2: Alpha (by user game), Beta (SGDB 101).
    l3: Uuid,
    l4: Uuid,
    /// d3 (Bob): Celeste.
    l5: Uuid,
    ug_a: Uuid,
    ug_b: Uuid,
    ug_g: Uuid,
}

async fn world(server: &Server) -> World {
    let (alice, alice_cookie) = server.logged_in("alice@example.com", "alice").await;
    let d1 = server.pair(&alice_cookie, None).await;
    let d2 = server.pair(&alice_cookie, None).await;
    let (_, bob_cookie) = server.logged_in("bob@example.com", "bob").await;
    let d3 = server.pair(&bob_cookie, None).await;
    let (l1, l2, l3, l4, l5, l6) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let ug_a = map(server, &d1.access, l1, unidentified("Alpha")).await;
    let ug_b = resolve(server, &d1.access, l2, "Beta", 101).await;
    let ug_g = map(server, &d1.access, l6, unidentified("Gamma")).await;
    assert_eq!(map(server, &d2.access, l3, to_user_game(ug_a)).await, ug_a);
    assert_eq!(resolve(server, &d2.access, l4, "Beta", 101).await, ug_b);
    map(server, &d3.access, l5, unidentified("Celeste")).await;
    World {
        alice,
        alice_cookie,
        d1,
        d2,
        d3,
        l1,
        l2,
        l6,
        l3,
        l4,
        l5,
        ug_a,
        ug_b,
        ug_g,
    }
}

db_test! {
    /// Every write path of ADR 0074 on random sessions, checked after each step.
    async fn every_write_path_keeps_the_rollup_true(pool: PgPool) {
        let server = Server::new(pool);
        let w = world(&server).await;
        let pool = server.pool().clone();
        let mut rng = Lcg(2026);
        let (mut s1, mut s2, mut s3) = (Sent::default(), Sent::default(), Sent::default());
        let renamed = catalog_game(&pool, 404, "Delta").await;
        let (_, admin) = server.admin().await;

        for round in 0..6 {
            // sessions:batch, on every device.
            let items = random_batch(&mut rng, &[w.l1, w.l2, w.l6], &mut s1, 40);
            batch(&server, &w.d1.access, &items).await;
            let items = random_batch(&mut rng, &[w.l3, w.l4], &mut s2, 30);
            batch(&server, &w.d2.access, &items).await;
            let items = random_batch(&mut rng, &[w.l5], &mut s3, 20);
            batch(&server, &w.d3.access, &items).await;
            // The same imported v2 session from Alice's other device is a duplicate for the user.
            if let Some(imported) = s1.items.iter().find(|item| item["source"] == "imported") {
                let mut again = imported.clone();
                again["local_game_id"] = json!(w.l3);
                batch(&server, &w.d2.access, &[again]).await;
            }
            check_consistency(&pool, &format!("round {round}: batches")).await;

            // sessions:delete, also of IDs that are gone already or never existed.
            tombstones(&server, &w.d1.access, &random_ids(&mut rng, &s1, 8)).await;
            tombstones(&server, &w.d2.access, &random_ids(&mut rng, &s2, 5)).await;
            tombstones(&server, &w.d3.access, &random_ids(&mut rng, &s3, 4)).await;
            check_consistency(&pool, &format!("round {round}: tombstones")).await;

            // :map that moves d1's history: Gamma's local game to Alpha's user game and back.
            let target = if round % 2 == 0 { w.ug_a } else { w.ug_g };
            assert_eq!(map(&server, &w.d1.access, w.l6, to_user_game(target)).await, target);
            check_consistency(&pool, &format!("round {round}: map to a user game")).await;
            // :map with an SGDB ID, and back to unidentified: d2's Alpha moves to a new user game and on.
            map(&server, &w.d2.access, w.l3, json!({ "sgdb_id": 303 + round, "name": "Alpha" })).await;
            check_consistency(&pool, &format!("round {round}: map to an SGDB ID")).await;
            map(&server, &w.d2.access, w.l3, unidentified("Alpha again")).await;
            check_consistency(&pool, &format!("round {round}: map to unidentified")).await;

            // games:resolve that replaces a mapping: d2's Beta to another SGDB ID, and back to 101.
            let other = resolve(&server, &w.d2.access, w.l4, "Beta II", 202).await;
            assert_ne!(other, w.ug_b);
            check_consistency(&pool, &format!("round {round}: resolve replaces")).await;
            if round % 2 == 1 {
                assert_eq!(resolve(&server, &w.d2.access, w.l4, "Beta", 101).await, w.ug_b);
                check_consistency(&pool, &format!("round {round}: resolve back")).await;
            }

            // A change of user_games.game_id, through the function: every day of Gamma.
            set_game_id(&pool, w.ug_g, if round % 2 == 0 { Some(renamed) } else { None }).await;
            check_consistency(&pool, &format!("round {round}: game_id")).await;

            // The catalog merge (ADR 0085), through `POST /api/v1/admin/games/{id}/merge`: Alice has a user game of
            // both games with sessions from two devices (a fold), Bob only one of the source (a move).
            let (target_sgdb, source_sgdb) = (7000 + 2 * round as u64, 7001 + 2 * round as u64);
            let (lt, ls, ls2, lb) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
            let ug_target = resolve(&server, &w.d1.access, lt, "Merge target", target_sgdb).await;
            let ug_source = resolve(&server, &w.d1.access, ls, "Merge source", source_sgdb).await;
            assert_eq!(resolve(&server, &w.d2.access, ls2, "Merge source", source_sgdb).await, ug_source);
            let ug_bob = resolve(&server, &w.d3.access, lb, "Merge source", source_sgdb).await;
            let mut merge_sent = Sent::default();
            let items = random_batch(&mut rng, &[lt, ls], &mut merge_sent, 20);
            batch(&server, &w.d1.access, &items).await;
            let items = random_batch(&mut rng, &[ls2], &mut Sent::default(), 10);
            batch(&server, &w.d2.access, &items).await;
            let items = random_batch(&mut rng, &[lb], &mut Sent::default(), 10);
            batch(&server, &w.d3.access, &items).await;
            check_consistency(&pool, &format!("round {round}: before the merge")).await;
            let game_of = |user_game: Uuid| {
                let pool = pool.clone();
                async move {
                    sqlx::query_scalar::<_, Uuid>("SELECT game_id FROM user_games WHERE id = $1")
                        .bind(user_game)
                        .fetch_one(&pool)
                        .await
                        .unwrap()
                }
            };
            let (target, source) = (game_of(ug_target).await, game_of(ug_source).await);
            let reply = server
                .post(&format!("/api/v1/admin/games/{source}/merge"), json!({ "into_game_id": target }))
                .session(&admin)
                .send()
                .await;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
            assert_eq!((&reply.json["user_games_moved"], &reply.json["user_games_folded"]), (&json!(1), &json!(1)));
            assert_eq!(game_of(ug_bob).await, target);
            check_consistency(&pool, &format!("round {round}: the catalog merge")).await;

            // A change of the privacy settings (ADR 0073), through `PATCH /api/v1/me/privacy`: first sessions that
            // still run (they may end 5 minutes from now), so a new period stores some of them as `private`.
            let now = ms(OffsetDateTime::now_utc());
            let running: Vec<Value> = (0..4)
                .map(|i| {
                    let local = *rng.pick(&[w.l1, w.l2, w.l6]);
                    let source = *rng.pick(&["tracked", "manual"]);
                    let start = now - 1 - rng.next(7_200_000) as i64;
                    session(local, start, now + 60_000 * (i + 1), source, "public")
                })
                .collect();
            batch(&server, &w.d1.access, &running).await;
            s1.items.extend(running);
            check_consistency(&pool, &format!("round {round}: running sessions")).await;
            for _ in 0..2 {
                let change = rng
                    .pick(&[
                        json!({ "private_session": { "mode": "on" } }),
                        json!({ "private_session": { "mode": "off" } }),
                        json!({ "private_session": { "mode": "for", "hours": 1 + round } }),
                        json!({ "default_visibility": "private" }),
                        json!({ "default_visibility": "public" }),
                        json!({ "default_visibility": "public", "private_session": { "mode": "off" } }),
                    ])
                    .clone();
                let reply = server.patch("/api/v1/me/privacy", change).session(&w.alice_cookie).send().await;
                assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
                check_consistency(&pool, &format!("round {round}: privacy")).await;
                privacy::check_no_public_session_in_a_period(&pool, &format!("round {round}: privacy")).await;
            }

            // The purge of a deleted user (ADR 0077): a user with sessions on a shared catalog game is deleted and
            // purged; no row of theirs is left, and every other row is unchanged.
            let (gone, gone_cookie) = server
                .logged_in(&format!("gone{round}@example.com"), &format!("gone{round}"))
                .await;
            let device = server.pair(&gone_cookie, None).await;
            let (gone_a, gone_b) = (Uuid::now_v7(), Uuid::now_v7());
            resolve(&server, &device.access, gone_a, "Beta", 101).await;
            map(&server, &device.access, gone_b, unidentified("Mine")).await;
            let mut sent = Sent::default();
            let items = random_batch(&mut rng, &[gone_a, gone_b], &mut sent, 15);
            batch(&server, &device.access, &items).await;
            check_consistency(&pool, &format!("round {round}: a user to delete")).await;
            let others: BTreeMap<_, _> = actual_rollup(&pool)
                .await
                .into_iter()
                .filter(|(_, row)| row.0 != gone)
                .collect();
            assert!(actual_rollup(&pool).await.values().any(|row| row.0 == gone));
            let reply = server.delete(&format!("/api/v1/admin/users/{gone}")).session(&admin).send().await;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
            sqlx::query("UPDATE users SET deletion_requested_at = now() - interval '31 days' WHERE id = $1")
                .bind(gone)
                .execute(&pool)
                .await
                .unwrap();
            let purged = deletion::purge_due(
                &pool,
                server.state.blobs().as_ref(),
                server.state.pictures(),
                server.state.config().trash_retention_days,
                OffsetDateTime::now_utc(),
            )
            .await
            .unwrap();
            assert_eq!(purged.purged, 1);
            check_consistency(&pool, &format!("round {round}: the purge")).await;
            assert_eq!(actual_rollup(&pool).await, others, "round {round}: the purge changed other rows");
            let left: i64 = sqlx::query_scalar(
                "SELECT (SELECT count(*) FROM game_sessions WHERE user_id = $1)
                      + (SELECT count(*) FROM user_game_daily_totals WHERE user_id = $1)
                      + (SELECT count(*) FROM user_games WHERE user_id = $1)",
            )
            .bind(gone)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(left, 0, "round {round}: rows of the purged user");
        }

        let rows = check_consistency(&pool, "the end").await;
        assert!(rows > 50, "{rows} rows: the test made too little data");
        // Every kind of row occurred: public and private seconds, days reached only from the day before.
        let actual = actual_rollup(&pool).await;
        assert!(actual.values().any(|r| r.2.iter().sum::<i64>() > 0));
        assert!(actual.values().any(|r| r.2.iter().sum::<i64>() < r.3.iter().sum::<i64>()));
        assert!(actual.values().any(|r| r.4 == 0));
        assert!(actual.values().any(|r| r.3[1] > 0 && r.3[2] > 0));
        assert!(actual.values().any(|r| r.3.iter().sum::<i64>() == 86_400));
        check_own_totals(&server, &w.alice_cookie, w.alice).await;
    }
}

db_test! {
    /// Two batches that touch the same two user games in opposite order, at the same time, many times: the
    /// recompute locks them in ID order, so neither waits for the other in a cycle (a deadlock would abort one
    /// with a 500).
    async fn concurrent_batches_in_opposite_order_do_not_deadlock(pool: PgPool) {
        let server = Server::new(pool);
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let d1 = server.pair(&cookie, None).await;
        let d2 = server.pair(&cookie, None).await;
        let (a1, b1, a2, b2) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let ug_a = map(&server, &d1.access, a1, unidentified("A")).await;
        let ug_b = map(&server, &d1.access, b1, unidentified("B")).await;
        map(&server, &d2.access, a2, to_user_game(ug_a)).await;
        map(&server, &d2.access, b2, to_user_game(ug_b)).await;
        let mut rng = Lcg(7);
        let mut sent = Sent::default();
        for round in 0..15 {
            let day = base() + (round % 3) * DAY;
            let one: Vec<Value> = (0..6)
                .map(|i| {
                    let local = if i < 3 { b1 } else { a1 };
                    session(local, day + i * 600_000, day + i * 600_000 + 3_600_000, "tracked", "public")
                })
                .collect();
            let two: Vec<Value> = (0..6)
                .map(|i| {
                    let local = if i < 3 { a2 } else { b2 };
                    session(local, day + i * 700_000, day + i * 700_000 + 3_600_000, "manual", "private")
                })
                .collect();
            sent.items.extend(one.iter().cloned());
            let gone = random_ids(&mut rng, &sent, 3);
            let (first, second, third) = tokio::join!(
                server.post("/api/v1/sessions:batch", json!({ "sessions": one })).bearer(&d1.access).send(),
                server.post("/api/v1/sessions:batch", json!({ "sessions": two })).bearer(&d2.access).send(),
                server.post("/api/v1/sessions:delete", json!({ "local_session_ids": gone })).bearer(&d1.access).send(),
            );
            for reply in [first, second, third] {
                assert_eq!(reply.status, StatusCode::OK, "round {round}: {}", reply.json);
            }
        }
        check_consistency(server.pool(), "after the concurrent batches").await;
    }
}

db_test! {
    /// `rebuild-totals` repairs changed, missing and extra rows, for everyone or for one user; an unknown name is
    /// an error, and a tombstone's user games are skipped.
    async fn the_rebuild_repairs_the_rollup(pool: PgPool) {
        let server = Server::new(pool);
        let w = world(&server).await;
        let pool = server.pool().clone();
        let mut rng = Lcg(99);
        let mut sent = Sent::default();
        batch(&server, &w.d1.access, &random_batch(&mut rng, &[w.l1, w.l2], &mut sent, 40)).await;
        let mut bobs = Sent::default();
        batch(&server, &w.d3.access, &random_batch(&mut rng, &[w.l5], &mut bobs, 20)).await;
        let rows = check_consistency(&pool, "before").await;

        let corrupt = async || {
            for sql in [
                "UPDATE user_game_daily_totals SET all_tracked_seconds = 0, all_session_count = 7
                 WHERE (user_game_id, day) IN (SELECT user_game_id, min(day) FROM user_game_daily_totals GROUP BY user_game_id)",
                "DELETE FROM user_game_daily_totals
                 WHERE (user_game_id, day) IN (SELECT user_game_id, max(day) FROM user_game_daily_totals GROUP BY user_game_id)",
                "UPDATE user_game_daily_totals SET game_id = NULL",
                // A day that no session overlaps, for every user game with sessions, and for Gamma, which has none.
                "INSERT INTO user_game_daily_totals (user_id, user_game_id, day, all_manual_seconds)
                 SELECT user_id, id, '2030-01-01', 5 FROM user_games",
            ] {
                sqlx::query(sql).execute(&pool).await.unwrap();
            }
        };
        corrupt().await;
        let rebuilt = rollup::rebuild(&pool, None).await.unwrap();
        check_consistency(&pool, "after the rebuild").await;
        // Alice's three user games and Bob's one.
        assert_eq!(rebuilt.user_games, 4);
        assert_eq!(rebuilt.rows.written as usize, rows);
        assert!(rebuilt.rows.deleted >= 4, "{rebuilt:?}");
        let report = rollup::report(&rebuilt);
        assert!(report.contains("4 user game(s)"), "{report}");

        // One user, by username or email: only their rows are repaired.
        corrupt().await;
        let alices = rollup::rebuild(&pool, Some("ALICE")).await.unwrap();
        assert_eq!(alices.user_games, 3);
        let bobs_game: Uuid = sqlx::query_scalar("SELECT id FROM user_games WHERE user_id <> $1")
            .bind(w.alice)
            .fetch_one(&pool)
            .await
            .unwrap();
        let expected = expected_rollup(&pool).await;
        let actual = actual_rollup(&pool).await;
        let of = |map: &BTreeMap<(Uuid, Date), RowValues>, mine: bool| {
            map.iter()
                .filter(|((ug, _), _)| (*ug != bobs_game) == mine)
                .map(|(k, v)| (*k, *v))
                .collect::<Vec<_>>()
        };
        assert_eq!(of(&actual, true), of(&expected, true));
        assert_ne!(of(&actual, false), of(&expected, false));
        assert_eq!(rollup::rebuild(&pool, Some(" Bob@Example.com ")).await.unwrap().user_games, 1);
        check_consistency(&pool, "after both").await;

        // A tombstone's user games are skipped; its name is unknown, as is any other.
        let tombstone = Uuid::now_v7();
        sqlx::query("INSERT INTO users (id, deleted_at, created_at) VALUES ($1, now(), now())")
            .bind(tombstone)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO user_games (id, user_id, display_name, created_at) VALUES (gen_random_uuid(), $1, 'Old', now())")
            .bind(tombstone)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(rollup::rebuild(&pool, None).await.unwrap().user_games, 4);
        for who in ["nobody", "nobody@example.com", "alice@"] {
            let error = rollup::rebuild(&pool, Some(who)).await.unwrap_err();
            assert!(matches!(error, RebuildError::UnknownUser), "{who}: {error}");
        }
    }
}

db_test! {
    migrations = false;
    /// Like `reset-password`, it never migrates: an empty database is refused, and nothing is created.
    async fn the_rebuild_refuses_a_database_without_this_binarys_migrations(pool: PgPool) {
        match rollup::rebuild(&pool, None).await {
            Err(RebuildError::NotReady(text)) => assert!(text.contains("start the server once first"), "{text}"),
            other => panic!("expected NotReady, got {other:?}"),
        }
        let tables: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_tables WHERE schemaname = 'public'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(tables, 0);
    }
}

db_test! {
    /// The own totals read the rollup: a session that a tombstone deletes leaves the totals, a moved one follows its
    /// mapping, and a total split over several days loses less than a second per day to the rounding.
    async fn own_totals_follow_the_rollup(pool: PgPool) {
        let server = Server::new(pool);
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let device = server.pair(&cookie, None).await;
        let (local, other_local) = (Uuid::now_v7(), Uuid::now_v7());
        let game = map(&server, &device.access, local, unidentified("Hades")).await;
        let other = map(&server, &device.access, other_local, unidentified("Celeste")).await;
        let totals = async |user_game: Uuid| {
            server.get(&format!("/api/v1/user-games/{user_game}")).session(&cookie).send().await.json["totals"].clone()
        };
        // 23:59:59.500 to 00:00:00.700: 0.5 s and 0.7 s, rounded down on each day.
        let midnight = base() + DAY;
        let split = session(local, midnight - 500, midnight + 700, "tracked", "private");
        let gone = session(local, midnight + 3_600_000, midnight + 7_200_000, "manual", "public");
        batch(&server, &device.access, &[split.clone(), gone.clone()]).await;
        assert_eq!(totals(game).await, json!({
            "total_seconds": 3600,
            "sources": { "tracked": 0, "manual": 3600, "imported": 0, "offset": 0 },
            "session_count": 2,
            "last_played": wire(midnight + 7_200_000),
        }));
        assert_eq!(tombstones(&server, &device.access, &[gone["local_session_id"].clone()]).await, 1);
        assert_eq!(totals(game).await, json!({
            "total_seconds": 0,
            "sources": { "tracked": 0, "manual": 0, "imported": 0, "offset": 0 },
            "session_count": 1,
            "last_played": wire(midnight + 700),
        }));
        // Remapping the local game moves the device's history, and its totals with it.
        map(&server, &device.access, local, to_user_game(other)).await;
        assert_eq!(totals(game).await["session_count"], 0);
        assert_eq!(totals(other).await["session_count"], 1);
        check_consistency(server.pool(), "the end").await;
    }
}
