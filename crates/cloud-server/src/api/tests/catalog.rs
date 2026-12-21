//! The admin catalog merge ([ADR 0081] § 1, [ADR 0085]): the list, the permission, the preview, the merge with its
//! fold (the Alice example of ADR 0081 end to end), live sessions, the redirect, the errors, the races with
//! `games:resolve`, and a test that the fold and the redirect handle every foreign key into `user_games` and `games`.
//! The merge is also a write path of the rollup's consistency test ([`super::rollup`]).
//!
//! [ADR 0081]: ../../../../../docs/decisions/0081-s3-owner-decisions-the-fold-sgdb-images-profile-pictures-avatars-and-the-audit-log-view.md
//! [ADR 0085]: ../../../../../docs/decisions/0085-the-catalog-merge-and-the-fold.md

use std::{collections::BTreeSet, time::Duration};

use axum::http::StatusCode;
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgListener};
use time::OffsetDateTime;
use uuid::Uuid;

use super::{Reply, Server, pairing::Tokens, rollup::check_consistency};
use crate::{
    catalog::{self, FOLD_STEPS, REDIRECT_STEPS},
    games::{self, CatalogGame, Lookup},
    presence::{self, Envelope},
    privacy, retention,
    testing::db_test,
};

const GAMES: &str = "/api/v1/admin/games";

fn merge_uri(source: Uuid) -> String {
    format!("{GAMES}/{source}/merge")
}

fn preview_uri(source: Uuid, target: Uuid) -> String {
    format!("{GAMES}/{source}/merge-preview?into={target}")
}

fn wire(time: OffsetDateTime) -> String {
    protocol::WireTime::try_from(time).unwrap().to_string()
}

fn id(value: &Value) -> Uuid {
    value.as_str().unwrap().parse().unwrap()
}

impl Server {
    /// `:map` of a new local game of the device to an SGDB ID (the catalog row is unverified: no SGDB key). Returns
    /// the local game and the user game.
    async fn map_sgdb(&self, access: &str, sgdb_id: u64, name: &str) -> (Uuid, Uuid) {
        self.map_sgdb_with(access, sgdb_id, name, json!({})).await
    }

    /// [`Server::map_sgdb`] with more fields in the body.
    async fn map_sgdb_with(
        &self,
        access: &str,
        sgdb_id: u64,
        name: &str,
        extra: Value,
    ) -> (Uuid, Uuid) {
        let local = Uuid::now_v7();
        let mut body = json!({ "sgdb_id": sgdb_id, "name": name });
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let reply = self
            .post(&format!("/api/v1/devices/me/games/{local}:map"), body)
            .bearer(access)
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        (local, id(&reply.json["user_game"]["id"]))
    }

    /// A user with a paired device.
    async fn with_device(&self, name: &str) -> (Uuid, Tokens) {
        let (user, cookie) = self.logged_in(&format!("{name}@example.com"), name).await;
        (user, self.pair(&cookie, None).await)
    }

    /// The catalog game of a user game.
    async fn game_of(&self, user_game: Uuid) -> Option<Uuid> {
        sqlx::query_scalar("SELECT game_id FROM user_games WHERE id = $1")
            .bind(user_game)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    async fn merge(&self, cookie: &str, source: Uuid, target: Uuid) -> Reply {
        self.post(&merge_uri(source), json!({ "into_game_id": target }))
            .session(cookie)
            .send()
            .await
    }

    async fn catalog(&self, cookie: &str, query: &str) -> Reply {
        self.get(&format!("{GAMES}{query}"))
            .session(cookie)
            .send()
            .await
    }

    /// A count with one UUID bound as `$1`.
    async fn count_of(&self, sql: &'static str, id: Uuid) -> i64 {
        sqlx::query_scalar(sql)
            .bind(id)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    async fn sessions(&self, access: &str, sessions: Value) {
        let reply = self
            .post("/api/v1/sessions:batch", json!({ "sessions": sessions }))
            .bearer(access)
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        for result in reply.json["results"].as_array().unwrap() {
            assert_eq!(result["status"], "stored", "{result}");
        }
    }
}

fn session(local: Uuid, started_at: &str, ended_at: &str) -> Value {
    json!({
        "local_session_id": Uuid::now_v7(),
        "local_game_id": local,
        "started_at": started_at,
        "ended_at": ended_at,
        "source": "tracked",
        "visibility": "public",
    })
}

/// A catalog row made straight through [`games::find_or_create_game`], unverified.
async fn catalog_row(pool: &PgPool, sgdb_id: u64, name: &str) -> Uuid {
    match games::find_or_create_game(pool, Lookup::Off, None, sgdb_id, name)
        .await
        .unwrap()
    {
        CatalogGame::Game(game) => game,
        CatalogGame::Unknown => panic!("no catalog game"),
    }
}

/// A snapshot row of a user game, made by `device` at `created_at`, with no files.
async fn snapshot(
    pool: &PgPool,
    user: Uuid,
    user_game: Uuid,
    device: Uuid,
    created_at: OffsetDateTime,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO save_snapshots (id, user_id, user_game_id, device_id, client_snapshot_id, trigger, file_count,
                                     total_size, client_created_at, created_at)
         VALUES ($1, $2, $3, $4, $5, 'auto', 0, 0, $6, now())",
    )
    .bind(id)
    .bind(user)
    .bind(user_game)
    .bind(device)
    .bind(Uuid::now_v7())
    .bind(created_at)
    .execute(pool)
    .await
    .unwrap();
    id
}

// ---------------------------------------------------------------------------------------------------------------
// The list

db_test! {
    async fn the_catalog_lists_filters_and_pages_by_name(pool: PgPool) {
        let server = Server::new(pool);
        let (_, admin) = server.admin().await;
        let pool = server.pool().clone();
        let hades = catalog_row(&pool, 11, "Hades").await;
        let hades_two = catalog_row(&pool, 12, "hades II").await;
        let celeste = catalog_row(&pool, 13, "Celeste").await;
        let juice = catalog_row(&pool, 14, "100% Orange_Juice").await;
        let alpha = catalog_row(&pool, 15, "alpha").await;
        let merged = catalog_row(&pool, 16, "Zelda").await;
        sqlx::query("UPDATE games SET merged_into_game_id = $1 WHERE id = $2").bind(hades).bind(merged)
            .execute(&pool).await.unwrap();
        sqlx::query("UPDATE games SET verified_at = now(), release_year = 2018 WHERE id = $1").bind(celeste)
            .execute(&pool).await.unwrap();
        // A second SGDB ID, smaller than the first: the list sorts them.
        sqlx::query("INSERT INTO game_external_ids (id, game_id, provider, external_id) VALUES ($1, $2, 'sgdb', '9')")
            .bind(Uuid::now_v7()).bind(hades).execute(&pool).await.unwrap();
        // One live and one deleted user game of Hades: the count has the live one.
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let device = server.pair(&cookie, None).await;
        server.map_sgdb(&device.access, 11, "Hades").await;
        let (bob, bob_cookie) = server.logged_in("bob@example.com", "bob").await;
        let bobs = server.pair(&bob_cookie, None).await;
        server.map_sgdb(&bobs.access, 11, "Hades").await;
        sqlx::query("UPDATE user_games SET deleted_at = now() WHERE user_id = $1").bind(bob)
            .execute(&pool).await.unwrap();

        let names = |reply: &Reply| -> Vec<String> {
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
            reply.json["games"].as_array().unwrap().iter().map(|g| g["name"].as_str().unwrap().to_owned()).collect()
        };
        let all = server.catalog(&admin, "").await;
        assert_eq!(names(&all), ["100% Orange_Juice", "alpha", "Celeste", "Hades", "hades II"]);
        assert_eq!(all.json["next_after"], Value::Null);
        let games = all.json["games"].as_array().unwrap();
        assert_eq!(games[3], json!({
            "id": hades,
            "name": "Hades",
            "release_year": null,
            "sgdb_ids": [9, 11],
            "verified": false,
            "user_game_count": 1,
            "merged_into_game_id": null,
            "created_at": games[3]["created_at"],
        }));
        assert_eq!(games[2]["verified"], true);
        assert_eq!(games[2]["release_year"], 2018);
        assert_eq!(games[2]["user_game_count"], 0);

        // The text filter: case ignored, the wildcards of LIKE are plain characters.
        assert_eq!(names(&server.catalog(&admin, "?q=ADES").await), ["Hades", "hades II"]);
        assert_eq!(names(&server.catalog(&admin, "?q=%25").await), ["100% Orange_Juice"]);
        assert_eq!(names(&server.catalog(&admin, "?q=_").await), ["100% Orange_Juice"]);
        assert_eq!(names(&server.catalog(&admin, "?q=%5C").await), Vec::<String>::new());
        assert_eq!(names(&server.catalog(&admin, "?q=%20%20").await).len(), 5);
        // Merged rows only when asked, with their target.
        let with_merged = server.catalog(&admin, "?merged=true").await;
        assert_eq!(names(&with_merged).len(), 6);
        assert_eq!(with_merged.json["games"][5]["merged_into_game_id"], json!(hades));
        assert_eq!(names(&server.catalog(&admin, "?merged=false&unverified=true").await),
                   ["100% Orange_Juice", "alpha", "Hades", "hades II"]);

        // Pages of two, through the cursor, give the whole list once.
        let mut paged = Vec::new();
        let mut query = "?limit=2&merged=true".to_owned();
        let mut pages = 0;
        loop {
            let page = server.catalog(&admin, &query).await;
            paged.extend(names(&page));
            pages += 1;
            match page.json["next_after"].as_str() {
                Some(after) => query = format!("?limit=2&merged=true&after={after}"),
                None => break,
            }
        }
        assert_eq!(pages, 3);
        assert_eq!(paged, ["100% Orange_Juice", "alpha", "Celeste", "Hades", "hades II", "Zelda"]);
        let _ = (hades_two, juice, alpha);

        // The query's checks.
        for (query, field, code) in [
            ("?limit=0", "limit", "validation.out_of_range"),
            ("?limit=101", "limit", "validation.out_of_range"),
            ("?after=%21%21", "after", "validation.invalid_body"),
            ("?before=x", "query", "validation.invalid_body"),
            ("?merged=maybe", "query", "validation.invalid_body"),
        ] {
            let reply = server.catalog(&admin, query).await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
            assert_eq!(reply.json["details"][field], code, "{query}");
        }
        let long = "x".repeat(201);
        let reply = server.catalog(&admin, &format!("?q={long}")).await;
        assert_eq!(reply.json["details"]["q"], "validation.out_of_range");
        assert_eq!(names(&server.catalog(&admin, "?limit=100").await).len(), 5);
    }
}

db_test! {
    async fn the_catalog_routes_need_a_session_and_the_permission(pool: PgPool) {
        let server = Server::new(pool);
        let (_, admin) = server.admin().await;
        let (_, user) = server.logged_in("alice@example.com", "alice").await;
        let device = server.pair(&user, None).await;
        let (a, b) = (catalog_row(server.pool(), 1, "A").await, catalog_row(server.pool(), 2, "B").await);
        let routes = [
            ("GET", GAMES.to_owned()),
            ("GET", preview_uri(b, a)),
            ("POST", merge_uri(b)),
        ];
        let call = |method: &str, uri: &str| match method {
            "GET" => server.get(uri),
            _ => server.post(uri, json!({ "into_game_id": a })),
        };
        for (method, uri) in &routes {
            call(method, uri).send().await.assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
            call(method, uri).session(&user).send().await.assert_error(StatusCode::FORBIDDEN, "auth.forbidden");
            // A device token is not a session: a GET is refused by the extractor, a POST by the CSRF check first.
            let reply = call(method, uri).bearer(&device.access).send().await;
            assert!(
                reply.status == StatusCode::UNAUTHORIZED || reply.status == StatusCode::FORBIDDEN,
                "{method} {uri}: {}",
                reply.json
            );
            // The permission comes before the path and the body.
            if *method == "POST" {
                let reply = server.post(&merge_uri(Uuid::nil()), json!([1])).session(&user).send().await;
                reply.assert_error(StatusCode::FORBIDDEN, "auth.forbidden");
            }
        }
        // A cookie POST from another origin is refused.
        let reply = server.post(&merge_uri(b), json!({ "into_game_id": a })).session(&admin)
            .origin(Some("https://evil.example")).send().await;
        reply.assert_error(StatusCode::FORBIDDEN, "csrf.rejected");
        assert_eq!(server.count("SELECT count(*) FROM games WHERE merged_into_game_id IS NOT NULL").await, 0);
        assert!(server.audit().await.iter().all(|row| row.action != "catalog.merge"));
        // The admin passes.
        for (method, uri) in &routes {
            let reply = call(method, uri).session(&admin).send().await;
            assert_eq!(reply.status, StatusCode::OK, "{method} {uri}: {}", reply.json);
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The merge and the fold

db_test! {
    /// The example of ADR 0081: Alice's laptop maps Hades to game A, her PC to the duplicate B ("Hades (PC)"). After
    /// the merge of B into A she has one "Hades" with both histories (overlapping time once), 15 snapshots, A's
    /// policies, both computers mapped to it, and the next retention run moves the 5 oldest snapshots to the trash.
    async fn alice_s_two_hades_fold_into_the_target_s_user_game(pool: PgPool) {
        let server = Server::new(pool);
        let pool = server.pool().clone();
        let (root, admin) = server.admin().await;
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let laptop = server.pair(&cookie, None).await;
        let pc = server.pair(&cookie, None).await;
        let (l_laptop, ug_a) = server.map_sgdb(&laptop.access, 1001, "Hades").await;
        let legacy_key = Uuid::now_v7();
        let (l_pc, ug_b) = server
            .map_sgdb_with(&pc.access, 1002, "Hades (PC)", json!({ "imported": { "legacy_key": legacy_key, "seconds": 3600 } }))
            .await;
        let (a, b) = (server.game_of(ug_a).await.unwrap(), server.game_of(ug_b).await.unwrap());
        assert_ne!(a, b);
        // The policies: A keeps the newest 10, B the newest 100.
        sqlx::query("UPDATE user_games SET auto_keep_last = 10, auto_keep_days = NULL WHERE id = $1").bind(ug_a)
            .execute(&pool).await.unwrap();
        sqlx::query("UPDATE user_games SET auto_keep_last = 100, auto_keep_days = NULL WHERE id = $1").bind(ug_b)
            .execute(&pool).await.unwrap();

        // Sessions that overlap from 11:00 to 12:00 across the two user games, and one more on the PC.
        server.sessions(&laptop.access, json!([session(l_laptop, "2026-03-01T10:00:00.000Z", "2026-03-01T12:00:00.000Z")])).await;
        server.sessions(&pc.access, json!([
            session(l_pc, "2026-03-01T11:00:00.000Z", "2026-03-01T13:00:00.000Z"),
            session(l_pc, "2026-03-02T10:00:00.000Z", "2026-03-02T11:00:00.000Z"),
        ])).await;
        // 12 snapshots of A from the laptop, 3 live ones of B from the PC (the newest is kept) and 1 of B in the trash.
        let base = OffsetDateTime::now_utc() - time::Duration::days(30);
        let mut live = Vec::new();
        for hour in 0..12 {
            let at = base + time::Duration::hours(hour);
            live.push((at, snapshot(&pool, alice, ug_a, laptop.device, at).await));
        }
        for minutes in [150, 330, 1200] {
            let at = base + time::Duration::minutes(minutes);
            live.push((at, snapshot(&pool, alice, ug_b, pc.device, at).await));
        }
        sqlx::query("UPDATE save_snapshots SET kept = true WHERE id = $1").bind(live.last().unwrap().1)
            .execute(&pool).await.unwrap();
        let trashed = snapshot(&pool, alice, ug_b, pc.device, base + time::Duration::minutes(90)).await;
        sqlx::query("UPDATE save_snapshots SET deleted_at = now() WHERE id = $1").bind(trashed)
            .execute(&pool).await.unwrap();
        // An admin's unlock of B's saves.
        sqlx::query(
            "INSERT INTO admin_save_unlocks (id, admin_user_id, user_game_id, expires_at, created_at)
             VALUES ($1, $2, $3, now() + interval '15 minutes', now())",
        )
        .bind(Uuid::now_v7()).bind(root).bind(ug_b).execute(&pool).await.unwrap();
        check_consistency(&pool, "before the merge").await;

        // The preview names the fold and writes nothing.
        let preview = server.get(&preview_uri(b, a)).session(&admin).send().await;
        assert_eq!(preview.status, StatusCode::OK, "{}", preview.json);
        assert_eq!(preview.json["from"]["id"], json!(b));
        assert_eq!(preview.json["into"]["id"], json!(a));
        assert_eq!(preview.json["from"]["user_game_count"], 1);
        assert_eq!(preview.json["user_games_moved"], 0);
        assert_eq!(preview.json["folds"], json!([{
            "user_id": alice,
            "username": "alice",
            "kept_display_name": "Hades",
            "folded_display_name": "Hades (PC)",
        }]));
        assert_eq!(server.count_of("SELECT count(*) FROM user_games WHERE id = $1", ug_b).await, 1);

        let reply = server.merge(&admin, b, a).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json, json!({
            "into_game_id": a,
            "user_games_moved": 0,
            "user_games_folded": 1,
            "external_ids_moved": 1,
        }));

        // One user game: A's, with its name; the folded row is gone, and nothing names it.
        let list = server.get("/api/v1/user-games").session(&cookie).send().await;
        let list = list.json.as_array().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["id"], json!(ug_a));
        assert_eq!(list[0]["display_name"], "Hades");
        assert_eq!(list[0]["snapshot_count"], 15);
        assert_eq!(server.count_of("SELECT count(*) FROM user_games WHERE id = $1", ug_b).await, 0);
        assert_eq!(server.count_of("SELECT count(*) FROM admin_save_unlocks WHERE user_game_id = $1", ug_a).await, 0);
        // Both computers map to it; every session, the offset and every snapshot (the trash too) moved.
        let mapped: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT device_id, user_game_id FROM device_game_mappings ORDER BY device_id",
        ).fetch_all(&pool).await.unwrap();
        let mut expected = vec![(laptop.device, ug_a), (pc.device, ug_a)];
        expected.sort();
        assert_eq!(mapped, expected);
        assert_eq!(server.count_of("SELECT count(*) FROM game_sessions WHERE user_game_id = $1", ug_a).await, 3);
        assert_eq!(server.count_of("SELECT count(*) FROM imported_offsets WHERE user_game_id = $1", ug_a).await, 1);
        assert_eq!(server.count_of("SELECT count(*) FROM save_snapshots WHERE user_game_id = $1", ug_a).await, 16);
        assert_eq!(
            server.count_of("SELECT count(*) FROM save_snapshots WHERE user_game_id = $1 AND kept", ug_a).await,
            1
        );
        // The overlap counts once: 10:00 to 13:00, 1 hour on the 2nd, and the offset.
        let detail = server.get(&format!("/api/v1/user-games/{ug_a}")).session(&cookie).send().await;
        assert_eq!(detail.status, StatusCode::OK, "{}", detail.json);
        assert_eq!(detail.json["totals"]["total_seconds"], 3 * 3600 + 3600 + 3600);
        assert_eq!(detail.json["totals"]["session_count"], 3);
        check_consistency(&pool, "after the merge").await;
        // A's policies won.
        let keep_last: Option<i32> = sqlx::query_scalar("SELECT auto_keep_last FROM user_games WHERE id = $1")
            .bind(ug_a).fetch_one(&pool).await.unwrap();
        assert_eq!(keep_last, Some(10));

        // The redirect and the audit entry.
        let redirect: Option<Uuid> = sqlx::query_scalar("SELECT merged_into_game_id FROM games WHERE id = $1")
            .bind(b).fetch_one(&pool).await.unwrap();
        assert_eq!(redirect, Some(a));
        let audit = server.audit().await;
        let entry = audit.last().unwrap();
        assert_eq!(entry.action, "catalog.merge");
        assert_eq!(entry.actor_user_id, Some(root));
        assert_eq!((entry.target_type.as_deref(), entry.target_id), (Some("game"), Some(b)));
        assert_eq!(entry.details(), json!({
            "into_game_id": a,
            "user_games_moved": 0,
            "user_games_folded": 1,
            "external_ids_moved": 1,
        }));
        assert_eq!(entry.ip.as_deref(), Some("203.0.113.7"));

        // The next retention run applies A's policy: the 5 oldest live snapshots go to the trash.
        let report = retention::run_all(&pool).await.unwrap();
        assert_eq!((report.games, report.trashed, report.failed), (1, 5, 0));
        live.sort();
        let oldest: BTreeSet<Uuid> = live.iter().take(5).map(|(_, id)| *id).collect();
        let now_trashed: BTreeSet<Uuid> = sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM save_snapshots WHERE deleted_at IS NOT NULL AND id <> $1",
        ).bind(trashed).fetch_all(&pool).await.unwrap().into_iter().collect();
        assert_eq!(now_trashed, oldest);
    }
}

db_test! {
    /// A user with only the source's user game keeps it under the target; deleted user games move and are never
    /// folded, on either side.
    async fn user_games_that_only_move_and_deleted_ones_are_never_folded(pool: PgPool) {
        let server = Server::new(pool);
        let pool = server.pool().clone();
        let (_, admin) = server.admin().await;
        let (bob, bobs) = server.with_device("bob").await;
        let (_, carols) = server.with_device("carol").await;
        let (_, daves) = server.with_device("dave").await;
        let (_, erins) = server.with_device("erin").await;
        // Bob: only the source. Carol: a deleted one of the source and a live one of the target. Dave: a deleted one
        // of the source only. Erin: a deleted one of the target and a live one of the source.
        let (bob_local, bob_s) = server.map_sgdb(&bobs.access, 3002, "Celeste (Bob)").await;
        let (_, carol_t) = server.map_sgdb(&carols.access, 3001, "Celeste").await;
        let (_, carol_s) = server.map_sgdb(&carols.access, 3002, "Celeste old").await;
        let (_, dave_s) = server.map_sgdb(&daves.access, 3002, "Celeste").await;
        let (_, erin_t) = server.map_sgdb(&erins.access, 3001, "Celeste").await;
        let (_, erin_s) = server.map_sgdb(&erins.access, 3002, "Celeste again").await;
        for deleted in [carol_s, dave_s, erin_t] {
            sqlx::query("UPDATE user_games SET deleted_at = now() WHERE id = $1").bind(deleted)
                .execute(&pool).await.unwrap();
        }
        server.sessions(&bobs.access, json!([session(bob_local, "2026-03-01T10:00:00.000Z", "2026-03-01T11:00:00.000Z")])).await;
        let (target, source) = (server.game_of(carol_t).await.unwrap(), server.game_of(bob_s).await.unwrap());

        let preview = server.get(&preview_uri(source, target)).session(&admin).send().await;
        assert_eq!(preview.json["user_games_moved"], 4, "{}", preview.json);
        assert_eq!(preview.json["folds"], json!([]));
        let reply = server.merge(&admin, source, target).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json["user_games_moved"], 4);
        assert_eq!(reply.json["user_games_folded"], 0);

        // Every user game is still there, under the target, deleted or not as before.
        for (user_game, deleted) in [(bob_s, false), (carol_t, false), (carol_s, true), (dave_s, true), (erin_t, true), (erin_s, false)] {
            let row: (Option<Uuid>, bool) = sqlx::query_as("SELECT game_id, deleted_at IS NOT NULL FROM user_games WHERE id = $1")
                .bind(user_game).fetch_one(&pool).await.unwrap();
            assert_eq!(row, (Some(target), deleted), "{user_game}");
        }
        // Bob's history and name stay, and his rollup rows name the target.
        let list = server.get("/api/v1/user-games").session(&server.login("bob@example.com", super::PASSWORD).await).send().await;
        assert_eq!(list.json[0]["display_name"], "Celeste (Bob)");
        assert_eq!(list.json[0]["game_id"], json!(target));
        let games: Vec<Option<Uuid>> = sqlx::query_scalar("SELECT game_id FROM user_game_daily_totals WHERE user_id = $1")
            .bind(bob).fetch_all(&pool).await.unwrap();
        assert_eq!(games, [Some(target)]);
        check_consistency(&pool, "after the merge").await;
        assert_eq!(server.count_of("SELECT count(*) FROM user_games WHERE game_id = $1", source).await, 0);
    }
}

db_test! {
    /// An admin's unlock of the surviving user game was confirmed for its own saves, not for the snapshots that the
    /// fold moves into it: the fold ends it, with the folded one's. An unlock of a user game that only moves, or of
    /// one that the merge does not fold, stays.
    async fn a_fold_ends_the_admin_unlocks_of_both_user_games(pool: PgPool) {
        let server = Server::new(pool);
        let pool = server.pool().clone();
        let (root, admin) = server.admin().await;
        let (alice, alices) = server.with_device("alice").await;
        let (bob, bobs) = server.with_device("bob").await;
        let (_, carols) = server.with_device("carol").await;
        let (_, alice_t) = server.map_sgdb(&alices.access, 4001, "Celeste").await;
        let (_, alice_s) = server.map_sgdb(&alices.access, 4002, "Celeste (PC)").await;
        let (_, bob_s) = server.map_sgdb(&bobs.access, 4002, "Celeste").await;
        let (_, carol_t) = server.map_sgdb(&carols.access, 4001, "Celeste").await;
        for user_game in [alice_t, alice_s, bob_s, carol_t] {
            sqlx::query(
                "INSERT INTO admin_save_unlocks (id, admin_user_id, user_game_id, expires_at, created_at)
                 VALUES ($1, $2, $3, now() + interval '15 minutes', now())",
            )
            .bind(Uuid::now_v7()).bind(root).bind(user_game).execute(&pool).await.unwrap();
        }
        let (target, source) = (server.game_of(alice_t).await.unwrap(), server.game_of(alice_s).await.unwrap());
        let reply = server.merge(&admin, source, target).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json["user_games_folded"], 1);
        assert_eq!(reply.json["user_games_moved"], 1);
        let unlocked = |user_game: Uuid| server.count_of("SELECT count(*) FROM admin_save_unlocks WHERE user_game_id = $1", user_game);
        assert_eq!(unlocked(alice_t).await, 0, "the surviving user game");
        assert_eq!(unlocked(alice_s).await, 0, "the folded user game");
        assert_eq!(unlocked(bob_s).await, 1, "a user game that only moved");
        assert_eq!(unlocked(carol_t).await, 1, "a user game of the target without a fold");
        // The admin's list shows Alice's user game locked again; Bob's stays unlocked.
        let unlock_of = |user: Uuid, user_game: Uuid| {
            let server = &server;
            let admin = &admin;
            async move {
                let reply = server.get(&format!("/api/v1/admin/users/{user}/user-games")).session(admin).send().await;
                assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
                let row = reply.json["user_games"].as_array().unwrap().iter().find(|row| row["id"] == json!(user_game)).cloned();
                row.unwrap()["unlock_expires_at"].clone()
            }
        };
        assert_eq!(unlock_of(alice, alice_t).await, Value::Null);
        assert!(unlock_of(bob, bob_s).await.is_string());
        check_consistency(&pool, "after the merge").await;
    }
}

/// The NOTIFY payloads of the presence channel, until `count` arrived.
async fn presence_events(listener: &mut PgListener, count: usize) -> Vec<Envelope> {
    let mut events = Vec::new();
    while events.len() < count {
        let notification = tokio::time::timeout(Duration::from_secs(10), listener.recv())
            .await
            .expect("a presence event")
            .unwrap();
        events.push(serde_json::from_str(notification.payload()).unwrap());
    }
    events
}

db_test! {
    /// One device with a live session of both user games keeps the later one under the surviving user game and ends
    /// the other; a live session on another device moves; the feed shows the target.
    async fn live_sessions_of_one_device_fold_into_the_later_one(pool: PgPool) {
        let server = Server::new(pool);
        let pool = server.pool().clone();
        let (_, admin) = server.admin().await;
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let d1 = server.pair(&cookie, None).await;
        let d2 = server.pair(&cookie, None).await;
        let (l_a, ug_a) = server.map_sgdb(&d1.access, 2001, "Hades").await;
        let (l_b, ug_b) = server.map_sgdb(&d1.access, 2002, "Hades (PC)").await;
        let (l_b2, _) = server.map_sgdb(&d2.access, 2002, "Hades (PC)").await;
        let now = OffsetDateTime::now_utc().replace_millisecond(0).unwrap();
        let live = |tokens: &Tokens, local: Uuid, minutes: i64| {
            let body = json!({ "started_at": wire(now - time::Duration::minutes(minutes)), "visibility": "public" });
            let call = server.put(&format!("/api/v1/presence/{local}"), body).bearer(&tokens.access);
            async move {
                let reply = call.send().await;
                assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
            }
        };
        live(&d1, l_a, 30).await;
        live(&d1, l_b, 10).await;
        live(&d2, l_b2, 5).await;
        let row = |device: Uuid, user_game: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, Uuid>("SELECT id FROM live_sessions WHERE device_id = $1 AND user_game_id = $2")
                    .bind(device).bind(user_game).fetch_optional(&pool).await.unwrap()
            }
        };
        let (earlier, later, other) = (
            row(d1.device, ug_a).await.unwrap(),
            row(d1.device, ug_b).await.unwrap(),
            row(d2.device, ug_b).await.unwrap(),
        );
        let (a, b) = (server.game_of(ug_a).await.unwrap(), server.game_of(ug_b).await.unwrap());

        let mut listener = PgListener::connect_with(&pool).await.unwrap();
        listener.listen(presence::CHANNEL).await.unwrap();
        let reply = server.merge(&admin, b, a).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        let events = presence_events(&mut listener, 3).await;
        drop(listener);
        // The earlier one ends first; then both moved ones start again, under the target.
        assert_eq!(events[0], Envelope::End { id: earlier, user_id: alice });
        let mut started = Vec::new();
        for event in &events[1..] {
            let Envelope::Start { entry } = event else { panic!("not a start: {event:?}") };
            assert_eq!(entry.game.game_id, a);
            assert_eq!(entry.game.name, "Hades");
            started.push(entry.id);
        }
        started.sort();
        let mut expected = vec![later, other];
        expected.sort();
        assert_eq!(started, expected);
        // The rows: the later one of d1 and d2's, both under A, with their IDs.
        assert_eq!(row(d1.device, ug_a).await, Some(later));
        assert_eq!(row(d2.device, ug_a).await, Some(other));
        assert_eq!(server.count("SELECT count(*) FROM live_sessions").await, 2);
        let feed = server.get("/api/v1/presence").session(&admin).send().await;
        let entries = feed.json["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2, "{}", feed.json);
        assert!(entries.iter().all(|entry| entry["game"]["game_id"] == json!(a)));
        // The next heartbeat of either local game of d1 refreshes the same row.
        live(&d1, l_a, 10).await;
        assert_eq!(row(d1.device, ug_a).await, Some(later));
    }
}

db_test! {
    /// Rows merged into the source earlier point at the target (one step); the external IDs move, so a resolve of
    /// the source's SGDB ID maps to the target; public reads of the source are `404`.
    async fn the_redirect_is_one_step_and_the_source_s_ids_resolve_to_the_target(pool: PgPool) {
        let server = Server::new(pool);
        let pool = server.pool().clone();
        let (_, admin) = server.admin().await;
        let a = catalog_row(&pool, 4001, "Hades").await;
        let b = catalog_row(&pool, 4002, "Hades (PC)").await;
        let c = catalog_row(&pool, 4003, "Hades (old)").await;
        sqlx::query("UPDATE games SET verified_at = now() WHERE id = ANY($1)").bind([a, b, c])
            .execute(&pool).await.unwrap();
        let reply = server.merge(&admin, c, b).await;
        assert_eq!(reply.json["external_ids_moved"], 1, "{}", reply.json);
        let reply = server.merge(&admin, b, a).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json["external_ids_moved"], 2);
        let redirects: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as("SELECT id, merged_into_game_id FROM games ORDER BY id")
            .fetch_all(&pool).await.unwrap();
        let mut expected = vec![(a, None), (b, Some(a)), (c, Some(a))];
        expected.sort();
        assert_eq!(redirects, expected);
        let ids: Vec<String> = sqlx::query_scalar("SELECT external_id FROM game_external_ids WHERE game_id = $1 ORDER BY external_id")
            .bind(a).fetch_all(&pool).await.unwrap();
        assert_eq!(ids, ["4001", "4002", "4003"]);
        // The list: hidden unless asked, with the target.
        let list = server.catalog(&admin, "?merged=true&q=hades").await;
        let rows = list.json["games"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["sgdb_ids"], json!([4001, 4002, 4003]));
        assert_eq!(server.catalog(&admin, "?q=hades").await.json["games"].as_array().unwrap().len(), 1);

        // A desktop that resolves the source's SGDB ID gets the target.
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let device = server.pair(&cookie, None).await;
        let reply = server
            .post("/api/v1/devices/me/games:resolve", json!({ "games": [{ "local_game_id": Uuid::now_v7(), "name": "x", "sgdb_id": 4003 }] }))
            .bearer(&device.access)
            .send()
            .await;
        assert_eq!(reply.json["results"][0]["status"], "mapped", "{}", reply.json);
        assert_eq!(reply.json["results"][0]["user_game"]["game_id"], json!(a));
        let (_, mapped) = server.map_sgdb(&device.access, 4002, "y").await;
        assert_eq!(server.game_of(mapped).await, Some(a));
        assert_eq!(server.count_of("SELECT count(*) FROM user_games WHERE game_id <> $1", a).await, 0);

        // Public reads: the source is 404, the target answers.
        for (game, status) in [(b, StatusCode::NOT_FOUND), (c, StatusCode::NOT_FOUND), (a, StatusCode::OK)] {
            let reply = server.get(&format!("/api/v1/games/{game}/stats")).session(&admin).send().await;
            assert_eq!(reply.status, status, "{game}: {}", reply.json);
        }
    }
}

db_test! {
    async fn merges_of_unknown_same_or_merged_games_are_refused(pool: PgPool) {
        let server = Server::new(pool);
        let pool = server.pool().clone();
        let (_, admin) = server.admin().await;
        let a = catalog_row(&pool, 1, "A").await;
        let b = catalog_row(&pool, 2, "B").await;
        let c = catalog_row(&pool, 3, "C").await;
        let unknown = Uuid::now_v7();
        let preview = |source: Uuid, target: Uuid| server.get(&preview_uri(source, target)).session(&admin).send();
        for (source, target) in [(unknown, a), (a, unknown), (unknown, unknown)] {
            server.merge(&admin, source, target).await.assert_error(StatusCode::NOT_FOUND, "not_found");
            preview(source, target).await.assert_error(StatusCode::NOT_FOUND, "not_found");
        }
        let reply = server.post(&format!("{GAMES}/not-a-uuid/merge"), json!({ "into_game_id": a })).session(&admin).send().await;
        reply.assert_error(StatusCode::NOT_FOUND, "not_found");
        let reply = server.post(&merge_uri(b), json!({ "into": a })).session(&admin).send().await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
        let reply = server.get(&format!("{GAMES}/{b}/merge-preview")).session(&admin).send().await;
        assert_eq!(reply.json["details"]["query"], "validation.invalid_body", "{}", reply.json);
        server.merge(&admin, a, a).await.assert_error(StatusCode::CONFLICT, "catalog.same_game");
        preview(a, a).await.assert_error(StatusCode::CONFLICT, "catalog.same_game");

        assert_eq!(server.merge(&admin, c, b).await.status, StatusCode::OK);
        for (source, target) in [(c, a), (a, c), (c, b), (c, c)] {
            let expected = if source == target { "catalog.same_game" } else { "catalog.already_merged" };
            server.merge(&admin, source, target).await.assert_error(StatusCode::CONFLICT, expected);
            preview(source, target).await.assert_error(StatusCode::CONFLICT, expected);
        }
        // Only the one merge happened.
        let merges = server.audit().await.into_iter().filter(|row| row.action == "catalog.merge").count();
        assert_eq!(merges, 1);
        assert_eq!(server.count("SELECT count(*) FROM games WHERE merged_into_game_id IS NOT NULL").await, 1);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The races with the catalog writers

/// Waits until a backend of this test's database waits for a lock.
async fn wait_for_lock_waiter(pool: &PgPool) {
    for _ in 0..500 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no backend waits for a lock");
}

db_test! {
    /// A merge holds the source; a resolve of the source's SGDB ID waits for it, then follows the redirect: no user
    /// game of the source is stored after the merge.
    async fn a_resolve_that_waits_for_a_merge_maps_to_the_target(pool: PgPool) {
        let server = Server::new(pool);
        let pool = server.pool().clone();
        let a = catalog_row(&pool, 5001, "A").await;
        let b = catalog_row(&pool, 5002, "B").await;
        let (_, cookie) = server.logged_in("bob@example.com", "bob").await;
        let device = server.pair(&cookie, None).await;

        let mut merge_tx = pool.begin().await.unwrap();
        catalog::merge(&mut merge_tx, b, a).await.unwrap();
        let resolve = {
            let call = server
                .post(
                    "/api/v1/devices/me/games:resolve",
                    json!({ "games": [{ "local_game_id": Uuid::now_v7(), "name": "B", "sgdb_id": 5002 }] }),
                )
                .bearer(&device.access);
            tokio::spawn(call.send())
        };
        wait_for_lock_waiter(&pool).await;
        assert!(!resolve.is_finished(), "the resolve waits for the merge");
        merge_tx.commit().await.unwrap();
        let reply = resolve.await.unwrap();
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json["results"][0]["user_game"]["game_id"], json!(a), "{}", reply.json);
        assert_eq!(server.count_of("SELECT count(*) FROM user_games WHERE game_id = $1", b).await, 0);
        check_consistency(&pool, "after the race").await;
    }
}

db_test! {
    /// A resolve holds the source while it stores a user game of it; the merge waits for it, then folds that user
    /// game into the user's user game of the target.
    async fn a_merge_that_waits_for_a_resolve_folds_its_user_game(pool: PgPool) {
        let server = Server::new(pool);
        let pool = server.pool().clone();
        let (_, admin) = server.admin().await;
        let (bob, cookie) = server.logged_in("bob@example.com", "bob").await;
        let device = server.pair(&cookie, None).await;
        let (_, ug_a) = server.map_sgdb(&device.access, 6001, "A").await;
        let a = server.game_of(ug_a).await.unwrap();
        let b = catalog_row(&pool, 6002, "B").await;

        // The resolve's transaction, as `games:resolve` runs it: the game, the user, the user game, the mapping.
        let local = Uuid::now_v7();
        let (mut tx, game) = games::begin_on_game(&pool, b).await.unwrap();
        assert_eq!(game, b);
        privacy::share_user(&mut tx, bob).await.unwrap();
        let ug_b = games::user_game_for(&mut tx, bob, game, "B", None).await.unwrap();
        games::apply_mapping(&mut tx, bob, device.device, local, ug_b, None).await.unwrap();

        let merge = {
            let call = server.post(&merge_uri(b), json!({ "into_game_id": a })).session(&admin);
            tokio::spawn(call.send())
        };
        wait_for_lock_waiter(&pool).await;
        assert!(!merge.is_finished(), "the merge waits for the resolve");
        tx.commit().await.unwrap();
        let reply = merge.await.unwrap();
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json["user_games_folded"], 1);
        assert_eq!(server.count_of("SELECT count(*) FROM user_games WHERE id = $1", ug_b).await, 0);
        let mapped: Uuid = sqlx::query_scalar("SELECT user_game_id FROM device_game_mappings WHERE local_game_id = $1")
            .bind(local).fetch_one(&pool).await.unwrap();
        assert_eq!(mapped, ug_a);
        check_consistency(&pool, "after the race").await;
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Every foreign key

db_test! {
    /// Every foreign key into `user_games` has a step of the fold, and every foreign key into `games` a step of the
    /// redirect, and the other way round: a new one fails here until the merge handles it.
    async fn the_fold_and_the_redirect_handle_every_foreign_key(pool: PgPool) {
        let references = |table: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (String, String)>(
                    "SELECT cl.relname::text, a.attname::text
                     FROM pg_constraint c
                     JOIN pg_class cl ON cl.oid = c.conrelid
                     JOIN pg_class ref ON ref.oid = c.confrelid
                     JOIN pg_namespace n ON n.oid = cl.relnamespace
                     JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = c.conkey[1]
                     WHERE c.contype = 'f' AND n.nspname = current_schema() AND ref.relname = $1",
                )
                .bind(table)
                .fetch_all(&pool)
                .await
                .unwrap()
                .into_iter()
                .collect::<BTreeSet<_>>()
            }
        };
        let fold: BTreeSet<(String, String)> = FOLD_STEPS
            .iter()
            .map(|(table, _, _)| ((*table).to_owned(), "user_game_id".to_owned()))
            .collect();
        assert_eq!(references("user_games").await, fold);
        for (table, _, sql) in FOLD_STEPS {
            let words: Vec<&str> = sql.split_whitespace().collect();
            assert!(words.contains(table) && sql.contains("user_game_id"), "the step of {table}: {sql}");
        }
        let redirect: BTreeSet<(String, String)> = REDIRECT_STEPS
            .iter()
            .map(|(table, column, _)| ((*table).to_owned(), (*column).to_owned()))
            .collect();
        assert_eq!(references("games").await, redirect);
    }
}
