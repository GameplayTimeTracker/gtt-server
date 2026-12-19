//! The trash routes, the retention routes and retention after a commit ([ADR 0060], [ADR 0062]).
//!
//! [ADR 0060]: ../../../../../docs/decisions/0060-save-storage-routes-limits-timeouts-and-error-codes.md
//! [ADR 0062]: ../../../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md

use axum::http::StatusCode;
use protocol::WireTime;
use serde_json::{Value, json};
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use super::{Server, snapshots::file, uploads::data};
use crate::testing::db_test;

const TRASH: &str = "/api/v1/snapshots/trash";
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

fn snapshot_uri(id: impl std::fmt::Display) -> String {
    format!("/api/v1/snapshots/{id}")
}

fn retention_uri(user_game: impl std::fmt::Display) -> String {
    format!("/api/v1/user-games/{user_game}/retention")
}

/// The wire time `days` days (and `minutes` minutes) before now.
fn ago(days: i64, minutes: i64) -> String {
    WireTime::from_unix_ms(WireTime::now().unix_ms() - days * DAY_MS - minutes * 60_000)
        .unwrap()
        .to_string()
}

fn commit_body(trigger: &str, created_at: &str, files: Vec<Value>) -> Value {
    json!({
        "client_snapshot_id": Uuid::now_v7(),
        "created_at": created_at,
        "trigger": trigger,
        "files": files,
    })
}

fn policy(keep_last: Option<u32>, keep_days: Option<u32>, rule: &str) -> Value {
    json!({ "keep_last": keep_last, "keep_days": keep_days, "rule": rule })
}

impl Server {
    /// Commits a snapshot with this trigger and time; checks the `201` and returns its ID.
    async fn commit_as(
        &self,
        access: &str,
        user_game: Uuid,
        trigger: &str,
        created_at: &str,
        files: Vec<Value>,
    ) -> Uuid {
        let reply = self
            .commit(access, user_game, commit_body(trigger, created_at, files))
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        super::snapshots::id_of(&reply)
    }

    async fn deleted_at(&self, snapshot: Uuid) -> Option<OffsetDateTime> {
        sqlx::query_scalar("SELECT deleted_at FROM save_snapshots WHERE id = $1")
            .bind(snapshot)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    async fn exists(&self, snapshot: Uuid) -> bool {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM save_snapshots WHERE id = $1)")
            .bind(snapshot)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    /// The live snapshots of a game, as a set.
    async fn live(&self, user_game: Uuid) -> Vec<Uuid> {
        sqlx::query_scalar(
            "SELECT id FROM save_snapshots WHERE user_game_id = $1 AND deleted_at IS NULL ORDER BY id",
        )
        .bind(user_game)
        .fetch_all(self.pool())
        .await
        .unwrap()
    }

    async fn unreferenced(&self, blob: Uuid) -> Option<OffsetDateTime> {
        self.blob_row(blob).await.unreferenced_since
    }

    async fn set_retention(&self, cookie: &str, user_game: Uuid, auto: Value, manual: Value) {
        let reply = self
            .put(
                &retention_uri(user_game),
                json!({ "auto": auto, "manual": manual }),
            )
            .session(cookie)
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
    }
}

/// `sorted(ids)`, for comparing with [`Server::live`].
fn sorted(mut ids: Vec<Uuid>) -> Vec<Uuid> {
    ids.sort();
    ids
}

// ---------------------------------------------------------------------------------------------------------------
// The trash

db_test! {
    async fn delete_undelete_purge_and_the_trash_list(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, cookie, tokens, game) = server.alice_game().await;
        let content = data(64, 1);
        server.upload_all(&tokens.access, &content).await;
        let older = server.commit_as(&tokens.access, game, "manual", &ago(0, 20), vec![file("a.sav", &content)]).await;
        let newer = server.commit_as(&tokens.access, game, "manual", &ago(0, 10), vec![file("a.sav", &content)]).await;

        // Delete: 204, and again 204 without moving `deleted_at`.
        let reply = server.delete(&snapshot_uri(older)).session(&cookie).send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        let first = server.deleted_at(older).await.expect("in the trash");
        let reply = server.delete(&snapshot_uri(older)).session(&cookie).send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        assert_eq!(server.deleted_at(older).await, Some(first));

        // Not in the list or the manifest; in the trash.
        let list = server.get(&format!("/api/v1/user-games/{game}/snapshots")).session(&cookie).send().await;
        assert_eq!(list.json["snapshots"].as_array().unwrap().len(), 1);
        assert_eq!(list.json["snapshots"][0]["id"], json!(newer));
        let reply = server.get(&snapshot_uri(older)).session(&cookie).send().await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);

        // The trash: the latest deletion first, with the game's name and the purge time (30 days by default).
        server.delete(&snapshot_uri(newer)).session(&cookie).send().await;
        sqlx::query("UPDATE save_snapshots SET deleted_at = deleted_at - interval '1 hour' WHERE id = $1")
            .bind(older)
            .execute(server.pool())
            .await
            .unwrap();
        let older_deleted = server.deleted_at(older).await.unwrap();
        let trash = server.get(TRASH).session(&cookie).send().await;
        assert_eq!(trash.status, StatusCode::OK, "{}", trash.json);
        let items = trash.json["snapshots"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["snapshot"]["id"], json!(newer));
        assert_eq!(items[1]["snapshot"]["id"], json!(older));
        assert_eq!(items[1]["game_display_name"], "Hades");
        assert!(items[1]["snapshot"]["deleted_at"].is_string());
        let purge_at = WireTime::try_from(older_deleted + time::Duration::days(30)).unwrap();
        assert_eq!(items[1]["purge_at"], json!(purge_at.to_string()));

        // Undelete: 200, live again and kept.
        let reply = server.post(&format!("{}:undelete", snapshot_uri(older)), json!({})).session(&cookie).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json["id"], json!(older));
        assert_eq!(reply.json["kept"], true);
        assert_eq!(reply.json["deleted_at"], Value::Null);
        assert_eq!(server.deleted_at(older).await, None);

        // A live snapshot: 409 for both actions.
        for action in ["undelete", "purge"] {
            let reply = server.post(&format!("{}:{action}", snapshot_uri(older)), json!({})).session(&cookie).send().await;
            assert_eq!(reply.status, StatusCode::CONFLICT, "{action}: {}", reply.json);
            assert_eq!(reply.json["code"], "snapshots.not_in_trash");
        }

        // Purge: 204, gone with its entries; again 404.
        let reply = server.post(&format!("{}:purge", snapshot_uri(newer)), json!({})).session(&cookie).send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        assert!(!server.exists(newer).await);
        assert_eq!(server.count("SELECT count(*) FROM save_snapshot_entries").await, 1);
        let reply = server.post(&format!("{}:purge", snapshot_uri(newer)), json!({})).session(&cookie).send().await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        let trash = server.get(TRASH).session(&cookie).send().await;
        assert_eq!(trash.json["snapshots"], json!([]));
    }
}

db_test! {
    async fn the_trash_list_pages_by_the_latest_deletion(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, cookie, tokens, game) = server.alice_game().await;
        let other = server.new_user_game(&tokens.access, "Celeste").await;
        let mut ids = Vec::new();
        for i in 0..5 {
            let user_game = if i % 2 == 0 { game } else { other };
            ids.push(server.commit_as(&tokens.access, user_game, "manual", &ago(0, 50 - i), vec![]).await);
        }
        // Deleted in this order, the first one hour ago and each next one later; the last two at the same time, so
        // the ID breaks the tie.
        for (i, id) in ids.iter().enumerate() {
            let minutes = [60, 50, 40, 30, 30][i];
            sqlx::query("UPDATE save_snapshots SET deleted_at = now() - make_interval(mins => $2) WHERE id = $1")
                .bind(id)
                .bind(minutes)
                .execute(server.pool())
                .await
                .unwrap();
        }
        let expected = [ids[4], ids[3], ids[2], ids[1], ids[0]];

        let mut seen = Vec::new();
        let mut uri = format!("{TRASH}?limit=2");
        loop {
            let page = server.get(&uri).session(&cookie).send().await;
            assert_eq!(page.status, StatusCode::OK, "{}", page.json);
            for item in page.json["snapshots"].as_array().unwrap() {
                let id: Uuid = item["snapshot"]["id"].as_str().unwrap().parse().unwrap();
                let name = if ids.iter().position(|x| *x == id).unwrap() % 2 == 0 { "Hades" } else { "Celeste" };
                assert_eq!(item["game_display_name"], name);
                seen.push(id);
            }
            match page.json.get("next_before") {
                Some(cursor) => uri = format!("{TRASH}?limit=2&before={}", cursor.as_str().unwrap()),
                None => break,
            }
        }
        assert_eq!(seen, expected);

        // The default limit holds them all, and the last page has no cursor.
        let page = server.get(TRASH).session(&cookie).send().await;
        assert_eq!(page.json["snapshots"].as_array().unwrap().len(), 5);
        assert!(page.json.get("next_before").is_none(), "{}", page.json);

        // The limits and the cursor of the snapshot list.
        for (query, field) in [
            ("limit=0", "limit"),
            ("limit=201", "limit"),
            ("before=nope", "before"),
            ("after=x", "query"),
        ] {
            let reply = server.get(&format!("{TRASH}?{query}")).session(&cookie).send().await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
            assert!(reply.json["details"].get(field).is_some(), "{query}: {}", reply.json);
        }
    }
}

db_test! {
    async fn the_trash_routes_answer_404_for_other_users_bad_ids_and_deleted_games(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, cookie, tokens, game) = server.alice_game().await;
        let (_, bob) = server.logged_in("bob@example.com", "bob").await;
        let live = server.commit_as(&tokens.access, game, "manual", &ago(0, 2), vec![]).await;
        let trashed = server.commit_as(&tokens.access, game, "manual", &ago(0, 1), vec![]).await;
        server.trash(trashed).await;

        // Bob sees nothing of Alice's.
        let reply = server.delete(&snapshot_uri(live)).session(&bob).send().await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        for action in ["undelete", "purge"] {
            let reply = server.post(&format!("{}:{action}", snapshot_uri(trashed)), json!({})).session(&bob).send().await;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{action}");
        }
        assert_eq!(server.get(TRASH).session(&bob).send().await.json["snapshots"], json!([]));
        assert_eq!(server.deleted_at(live).await, None);
        assert!(server.deleted_at(trashed).await.is_some());

        // Malformed IDs and unknown suffixes.
        for uri in [
            "/api/v1/snapshots/nope".to_owned(),
            format!("{}:undelete", snapshot_uri(live)),
        ] {
            let reply = server.delete(&uri).session(&cookie).send().await;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "DELETE {uri}");
        }
        for uri in [
            format!("{}:restore", snapshot_uri(trashed)),
            snapshot_uri(trashed),
            "/api/v1/snapshots/nope:purge".to_owned(),
        ] {
            let reply = server.post(&uri, json!({})).session(&cookie).send().await;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "POST {uri}");
        }

        // A bearer token cannot use the cookie-only routes.
        let reply = server.delete(&snapshot_uri(live)).bearer(&tokens.access).send().await;
        assert_ne!(reply.status, StatusCode::NO_CONTENT);
        assert_eq!(server.deleted_at(live).await, None);

        // A deleted user game: 404, and its snapshots leave the trash list.
        sqlx::query("UPDATE user_games SET deleted_at = now() WHERE id = $1")
            .bind(game)
            .execute(server.pool())
            .await
            .unwrap();
        let reply = server.delete(&snapshot_uri(live)).session(&cookie).send().await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        let reply = server.post(&format!("{}:undelete", snapshot_uri(trashed)), json!({})).session(&cookie).send().await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert_eq!(server.get(TRASH).session(&cookie).send().await.json["snapshots"], json!([]));
    }
}

db_test! {
    async fn a_purge_marks_only_blobs_that_lost_their_last_reference(pool: PgPool) {
        let server = Server::uploads(pool);
        let (alice, cookie, tokens, game) = server.alice_game().await;
        let (shared, own, picture) = (data(10, 1), data(20, 2), data(30, 3));
        let shared_blob = server.upload_all(&tokens.access, &shared).await;
        let own_blob = server.upload_all(&tokens.access, &own).await;
        let picture_blob = server.upload_all(&tokens.access, &picture).await;
        let first = server
            .commit_as(&tokens.access, game, "manual", &ago(0, 2), vec![
                file("shared.sav", &shared),
                file("own.sav", &own),
                file("picture.png", &picture),
            ])
            .await;
        let second = server
            .commit_as(&tokens.access, game, "manual", &ago(0, 1), vec![file("shared.sav", &shared)])
            .await;
        sqlx::query("UPDATE users SET profile_picture_blob_id = $2 WHERE id = $1")
            .bind(alice)
            .bind(picture_blob)
            .execute(server.pool())
            .await
            .unwrap();

        server.trash(first).await;
        let reply = server.post(&format!("{}:purge", snapshot_uri(first)), json!({})).session(&cookie).send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        assert!(server.unreferenced(own_blob).await.is_some(), "no entry is left");
        assert_eq!(server.unreferenced(shared_blob).await, None, "the second snapshot has it");
        assert_eq!(server.unreferenced(picture_blob).await, None, "a profile picture");

        // A blob that is marked already keeps its time.
        sqlx::query("UPDATE blobs SET unreferenced_since = now() - interval '2 hours' WHERE id = $1")
            .bind(own_blob)
            .execute(server.pool())
            .await
            .unwrap();
        let marked = server.unreferenced(own_blob).await;
        server.trash(second).await;
        let reply = server.post(&format!("{}:purge", snapshot_uri(second)), json!({})).session(&cookie).send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        assert!(server.unreferenced(shared_blob).await.is_some());
        assert_eq!(server.unreferenced(own_blob).await, marked);
    }
}

db_test! {
    async fn the_purge_job_deletes_only_snapshots_past_the_trash_retention(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, _, tokens, game) = server.alice_game().await;
        let (old_content, new_content) = (data(10, 1), data(10, 2));
        let old_blob = server.upload_all(&tokens.access, &old_content).await;
        let new_blob = server.upload_all(&tokens.access, &new_content).await;
        let live = server.commit_as(&tokens.access, game, "manual", &ago(0, 3), vec![]).await;
        let old = server.commit_as(&tokens.access, game, "manual", &ago(0, 2), vec![file("a", &old_content)]).await;
        let recent = server.commit_as(&tokens.access, game, "manual", &ago(0, 1), vec![file("a", &new_content)]).await;
        for (id, days) in [(old, 31), (recent, 29)] {
            sqlx::query("UPDATE save_snapshots SET deleted_at = now() - make_interval(days => $2) WHERE id = $1")
                .bind(id)
                .bind(days)
                .execute(server.pool())
                .await
                .unwrap();
        }
        assert_eq!(crate::gc::purge_expired(server.pool(), 30).await.unwrap(), 1);
        assert!(!server.exists(old).await);
        assert!(server.exists(recent).await);
        assert!(server.exists(live).await);
        assert!(server.unreferenced(old_blob).await.is_some());
        assert_eq!(server.unreferenced(new_blob).await, None);
        assert_eq!(crate::gc::purge_expired(server.pool(), 30).await.unwrap(), 0);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Retention routes

db_test! {
    async fn the_retention_routes_read_count_save_and_run(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, cookie, tokens, game) = server.alice_game().await;

        // A new game has the column defaults.
        let reply = server.get(&retention_uri(game)).session(&cookie).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        let defaults = json!({
            "auto": policy(None, Some(30), "or"),
            "manual": policy(None, None, "or"),
        });
        assert_eq!(reply.json, defaults);

        let mut autos = Vec::new();
        for days in [4, 3, 2, 1] {
            autos.push(server.commit_as(&tokens.access, game, "auto", &ago(days, 0), vec![]).await);
        }
        let manual = server.commit_as(&tokens.access, game, "manual", &ago(5, 0), vec![]).await;
        assert_eq!(server.live(game).await.len(), 5);

        // A dry run counts and saves nothing.
        let request = json!({ "auto": policy(Some(2), None, "or"), "manual": policy(None, None, "and"), "dry_run": true });
        let reply = server.put(&retention_uri(game), request).session(&cookie).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json["trashed"], 2);
        assert_eq!(reply.json["retention"]["auto"], policy(Some(2), None, "or"));
        assert_eq!(server.live(game).await.len(), 5);
        assert_eq!(server.get(&retention_uri(game)).session(&cookie).send().await.json, defaults);

        // A save runs retention at once.
        let request = json!({ "auto": policy(Some(2), None, "or"), "manual": policy(None, None, "and") });
        let reply = server.put(&retention_uri(game), request).session(&cookie).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json["trashed"], 2);
        let saved = json!({ "auto": policy(Some(2), None, "or"), "manual": policy(None, None, "and") });
        assert_eq!(reply.json["retention"], saved);
        assert_eq!(server.get(&retention_uri(game)).session(&cookie).send().await.json, saved);
        assert_eq!(server.live(game).await, sorted(vec![autos[2], autos[3], manual]));
        // Again: nothing more to move.
        let reply = server.put(&retention_uri(game), saved.clone()).session(&cookie).send().await;
        assert_eq!(reply.json["trashed"], 0);
    }
}

db_test! {
    async fn the_retention_update_checks_ranges_and_shape(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, cookie, _, game) = server.alice_game().await;
        let keep_all = policy(None, None, "or");
        for (auto, manual, field) in [
            (policy(Some(0), None, "or"), keep_all.clone(), "auto.keep_last"),
            (policy(Some(1001), None, "or"), keep_all.clone(), "auto.keep_last"),
            (policy(None, Some(0), "or"), keep_all.clone(), "auto.keep_days"),
            (keep_all.clone(), policy(Some(1000), Some(3651), "and"), "manual.keep_days"),
            (keep_all.clone(), policy(Some(1001), Some(3650), "and"), "manual.keep_last"),
        ] {
            let reply = server
                .put(&retention_uri(game), json!({ "auto": auto, "manual": manual }))
                .session(&cookie)
                .send()
                .await;
            assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {}", reply.json);
            assert_eq!(reply.json["code"], "validation.failed");
            assert_eq!(reply.json["details"], json!({ field: "validation.out_of_range" }));
        }
        for body in [
            json!({ "auto": policy(None, None, "xor"), "manual": keep_all }),
            json!({ "auto": keep_all, "manual": keep_all, "extra": 1 }),
            json!({ "auto": { "keep_last": -1, "keep_days": null, "rule": "or" }, "manual": keep_all }),
            json!({ "auto": keep_all }),
        ] {
            let reply = server.put(&retention_uri(game), body.clone()).session(&cookie).send().await;
            assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {}", reply.json);
            assert_eq!(reply.json["details"], json!({ "body": "validation.invalid_body" }));
        }
        // The edges of the ranges are fine; nothing out of range was saved before.
        let edges = json!({ "auto": policy(Some(1), Some(3650), "and"), "manual": policy(Some(1000), Some(1), "or") });
        let reply = server.put(&retention_uri(game), edges.clone()).session(&cookie).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json["retention"], edges);
    }
}

db_test! {
    async fn the_retention_routes_answer_404_for_other_users_and_deleted_games(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, cookie, _, game) = server.alice_game().await;
        let (_, bob) = server.logged_in("bob@example.com", "bob").await;
        let body = json!({ "auto": policy(Some(1), None, "or"), "manual": policy(Some(1), None, "or") });
        let dry = json!({ "auto": policy(Some(1), None, "or"), "manual": policy(Some(1), None, "or"), "dry_run": true });
        let check = |cookie: String, uri: String| {
            let server = &server;
            let (body, dry) = (body.clone(), dry.clone());
            async move {
                assert_eq!(server.get(&uri).session(&cookie).send().await.status, StatusCode::NOT_FOUND, "GET {uri}");
                assert_eq!(server.put(&uri, body).session(&cookie).send().await.status, StatusCode::NOT_FOUND, "PUT {uri}");
                assert_eq!(server.put(&uri, dry).session(&cookie).send().await.status, StatusCode::NOT_FOUND, "dry {uri}");
            }
        };
        check(bob.clone(), retention_uri(game)).await;
        check(cookie.clone(), retention_uri("nope")).await;
        check(cookie.clone(), retention_uri(Uuid::now_v7())).await;
        sqlx::query("UPDATE user_games SET deleted_at = now() WHERE id = $1")
            .bind(game)
            .execute(server.pool())
            .await
            .unwrap();
        check(cookie, retention_uri(game)).await;
        // Bob's attempt changed nothing.
        let auto_keep_last: Option<i32> = sqlx::query_scalar("SELECT auto_keep_last FROM user_games WHERE id = $1")
            .bind(game)
            .fetch_one(server.pool())
            .await
            .unwrap();
        assert_eq!(auto_keep_last, None);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Retention after a commit

db_test! {
    async fn a_commit_runs_retention_and_the_newest_snapshot_never_expires(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, cookie, tokens, game) = server.alice_game().await;
        server.set_retention(&cookie, game, policy(Some(2), None, "or"), policy(None, None, "or")).await;

        let a = server.commit_as(&tokens.access, game, "auto", &ago(3, 0), vec![]).await;
        let b = server.commit_as(&tokens.access, game, "auto", &ago(2, 0), vec![]).await;
        assert_eq!(server.live(game).await, sorted(vec![a, b]));
        let c = server.commit_as(&tokens.access, game, "auto", &ago(1, 0), vec![]).await;
        assert_eq!(server.live(game).await, sorted(vec![b, c]));
        assert!(server.deleted_at(a).await.is_some(), "moved to the trash, not deleted");

        // A kept snapshot survives retention (it still counts among the newest 2).
        let reply = server.post(&format!("{}:undelete", snapshot_uri(a)), json!({})).session(&cookie).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        let d = server.commit_as(&tokens.access, game, "auto", &ago(0, 30), vec![]).await;
        assert_eq!(server.live(game).await, sorted(vec![a, c, d]));

        // The newest snapshot of the game never expires, however old.
        let other = server.new_user_game(&tokens.access, "Celeste").await;
        server.set_retention(&cookie, other, policy(None, Some(1), "or"), policy(None, Some(1), "or")).await;
        let old = server.commit_as(&tokens.access, other, "manual", &ago(400, 0), vec![]).await;
        assert_eq!(server.live(other).await, [old]);
        let older = server.commit_as(&tokens.access, other, "auto", &ago(500, 0), vec![]).await;
        assert_eq!(server.live(other).await, [old]);
        assert!(server.deleted_at(older).await.is_some());
    }
}

db_test! {
    async fn the_manual_policy_covers_pre_restore_and_cloud_restore(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, cookie, tokens, game) = server.alice_game().await;
        server.set_retention(&cookie, game, policy(None, None, "or"), policy(Some(1), None, "or")).await;
        let manual = server.commit_as(&tokens.access, game, "manual", &ago(3, 0), vec![]).await;
        let pre_restore = server.commit_as(&tokens.access, game, "pre_restore", &ago(2, 0), vec![]).await;
        let cloud_restore = server.commit_as(&tokens.access, game, "cloud_restore", &ago(1, 0), vec![]).await;
        let auto = server.commit_as(&tokens.access, game, "auto", &ago(0, 1), vec![]).await;
        assert_eq!(server.live(game).await, sorted(vec![cloud_restore, auto]));
        assert!(server.deleted_at(manual).await.is_some());
        assert!(server.deleted_at(pre_restore).await.is_some());
    }
}

db_test! {
    async fn a_game_without_a_policy_uses_the_column_defaults(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, _, tokens, game) = server.alice_game().await;
        let content = data(5, 9);
        server.upload_all(&tokens.access, &content).await;
        // Auto: newer than 30 days. Manual: everything.
        let old_manual = server.commit_as(&tokens.access, game, "manual", &ago(41, 0), vec![]).await;
        let old_auto = server.commit_as(&tokens.access, game, "auto", &ago(40, 0), vec![file("a", &content)]).await;
        assert_eq!(server.live(game).await, sorted(vec![old_manual, old_auto]), "the newest stays");
        let recent_auto = server.commit_as(&tokens.access, game, "auto", &ago(29, 0), vec![]).await;
        let now = server.commit_as(&tokens.access, game, "auto", &ago(0, 0), vec![file("a", &content)]).await;
        assert_eq!(server.live(game).await, sorted(vec![old_manual, recent_auto, now]));
        assert!(server.deleted_at(old_auto).await.is_some());
    }
}

db_test! {
    async fn the_daily_run_covers_every_game_with_live_snapshots(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, _, tokens, game) = server.alice_game().await;
        let other = server.new_user_game(&tokens.access, "Celeste").await;
        let mut expected = Vec::new();
        for user_game in [game, other] {
            let old = server.commit_as(&tokens.access, user_game, "manual", &ago(2, 0), vec![]).await;
            let new = server.commit_as(&tokens.access, user_game, "manual", &ago(1, 0), vec![]).await;
            expected.push((user_game, old, new));
        }
        // A policy set behind the routes' back: only the daily run applies it.
        sqlx::query("UPDATE user_games SET manual_keep_last = 1")
            .execute(server.pool())
            .await
            .unwrap();
        let report = crate::retention::run_all(server.pool()).await.unwrap();
        assert_eq!(report, crate::retention::RetentionReport { games: 2, trashed: 2, failed: 0 });
        for (user_game, old, new) in expected {
            assert_eq!(server.live(user_game).await, [new]);
            assert!(server.deleted_at(old).await.is_some());
        }
        let report = crate::retention::run_all(server.pool()).await.unwrap();
        assert_eq!(report.trashed, 0);
    }
}
