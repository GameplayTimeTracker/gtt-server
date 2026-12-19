//! Admin save access ([ADR 0064] § Save access, § Audit): the game list, the unlock with the confirmation string, and
//! the snapshot list, the manifest and the archive behind a live unlock.
//!
//! [ADR 0064]: ../../../../../docs/decisions/0064-admin-storage-quotas-and-save-access.md

use axum::http::{Method, StatusCode, header};
use serde_json::{Value, json};
use sqlx::PgPool;
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use super::{
    AuditRow, Reply, Server,
    downloads::{assert_download_headers, body_of, file, unzip},
    pairing::Tokens,
    uploads::data,
};
use crate::{
    db::{ADMIN_ROLE_ID, USER_ROLE_ID},
    testing::db_test,
};

const MTIME: &str = "2024-05-01T08:00:00Z";

fn games_uri(user: Uuid) -> String {
    format!("/api/v1/admin/users/{user}/user-games")
}

fn unlock_uri(user_game: Uuid) -> String {
    format!("/api/v1/admin/user-games/{user_game}/unlock")
}

fn list_uri(user_game: Uuid) -> String {
    format!("/api/v1/admin/user-games/{user_game}/snapshots")
}

fn manifest_uri(snapshot: Uuid) -> String {
    format!("/api/v1/admin/snapshots/{snapshot}")
}

fn archive_uri(snapshot: Uuid) -> String {
    format!("/api/v1/admin/snapshots/{snapshot}/archive")
}

/// Alice's saves, and a logged-in admin.
struct Saves {
    admin_id: Uuid,
    admin: String,
    alice: Uuid,
    tokens: Tokens,
    /// "Hades": `first` (a.sav, b.sav) and `second` (a.sav), which is in the trash.
    hades: Uuid,
    first: Uuid,
    second: Uuid,
    /// "Celeste": `third` (c.sav).
    celeste: Uuid,
    third: Uuid,
}

const A: &[u8] = b"first file";
const B: &[u8] = b"second";
const C: &[u8] = b"celeste save";

impl Server {
    async fn saves(&self) -> Saves {
        let (admin_id, admin) = self.admin().await;
        let (alice, tokens) = self.uploader("alice").await;
        let hades = self.new_user_game(&tokens.access, "Hades").await;
        let celeste = self.new_user_game(&tokens.access, "Celeste").await;
        for content in [A, B, C] {
            self.upload_all(&tokens.access, content).await;
        }
        // Manual snapshots: retention keeps them, however old they are.
        let first = self
            .commit_snapshot(
                &tokens.access,
                hades,
                "2024-06-01T10:00:00Z",
                vec![file("a.sav", A, MTIME), file("b.sav", B, MTIME)],
            )
            .await;
        let second = self
            .commit_snapshot(
                &tokens.access,
                hades,
                "2024-06-02T10:00:00Z",
                vec![file("a.sav", A, MTIME)],
            )
            .await;
        self.trash(second).await;
        let third = self
            .commit_snapshot(
                &tokens.access,
                celeste,
                "2024-06-03T10:00:00Z",
                vec![file("c.sav", C, MTIME)],
            )
            .await;
        Saves {
            admin_id,
            admin,
            alice,
            tokens,
            hades,
            first,
            second,
            third,
            celeste,
        }
    }

    async fn unlock(&self, admin: &str, user_game: Uuid, confirmation: &str) -> Reply {
        self.post(
            &unlock_uri(user_game),
            json!({ "confirmation": confirmation }),
        )
        .session(admin)
        .send()
        .await
    }

    async fn unlocked(&self, admin: &str, user_game: Uuid, confirmation: &str) -> Value {
        let reply = self.unlock(admin, user_game, confirmation).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        reply.json
    }

    async fn save_audit(&self) -> Vec<AuditRow> {
        self.audit()
            .await
            .into_iter()
            .filter(|row| row.action.starts_with("save."))
            .collect()
    }

    async fn unlock_rows(&self) -> i64 {
        self.count("SELECT count(*) FROM admin_save_unlocks").await
    }

    /// A second admin, logged in.
    async fn second_admin(&self) -> String {
        self.user("root2@example.com", "root2", ADMIN_ROLE_ID, false)
            .await;
        self.login("root2@example.com", super::PASSWORD).await
    }

    fn admin_get(&self, uri: &str, admin: &str) -> super::Call {
        self.get(uri).session(admin)
    }
}

fn parse_time(value: &Value) -> OffsetDateTime {
    OffsetDateTime::parse(value.as_str().unwrap(), &Rfc3339).unwrap()
}

// ---------------------------------------------------------------------------------------------------------------
// The game list

db_test! {
    async fn the_game_list_needs_files_read_any(pool: PgPool) {
        let server = Server::uploads(pool);
        let saves = server.saves().await;
        let (_, cookie) = server.logged_in("bob@example.com", "bob").await;
        let uri = games_uri(saves.alice);
        server.get(&uri).send().await.assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
        server.admin_get(&uri, &cookie).send().await.assert_error(StatusCode::FORBIDDEN, "auth.forbidden");
        // `storage.view` is not enough.
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission_id)
             SELECT $1, id FROM permissions WHERE name = 'storage.view'",
        )
        .bind(USER_ROLE_ID)
        .execute(server.pool())
        .await
        .unwrap();
        server.admin_get(&uri, &cookie).send().await.assert_error(StatusCode::FORBIDDEN, "auth.forbidden");
        // A device token is not a session.
        let reply = server.get(&uri).bearer(&saves.tokens.access).send().await;
        reply.assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
        assert_eq!(server.admin_get(&uri, &saves.admin).send().await.status, StatusCode::OK);
    }
}

db_test! {
    async fn the_game_list_has_counts_sizes_and_the_unlock_without_an_unlock(pool: PgPool) {
        let server = Server::uploads(pool);
        let saves = server.saves().await;
        // A deleted user game is not listed, and a game without snapshots is.
        let gone = server.new_user_game(&saves.tokens.access, "Zelda").await;
        sqlx::query("UPDATE user_games SET deleted_at = now() WHERE id = $1")
            .bind(gone)
            .execute(server.pool())
            .await
            .unwrap();
        let empty = server.new_user_game(&saves.tokens.access, "Axiom Verge").await;

        let reply = server.admin_get(&games_uri(saves.alice), &saves.admin).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json["user_id"], json!(saves.alice));
        assert_eq!(reply.json["username"], "alice");
        assert_eq!(
            reply.json["user_games"],
            json!([
                {
                    "id": empty, "display_name": "Axiom Verge", "snapshot_count": 0, "trashed_snapshot_count": 0,
                    "total_bytes": 0, "latest_snapshot_at": null, "unlock_expires_at": null,
                },
                {
                    "id": saves.celeste, "display_name": "Celeste", "snapshot_count": 1,
                    "trashed_snapshot_count": 0, "total_bytes": C.len(),
                    "latest_snapshot_at": "2024-06-03T10:00:00Z", "unlock_expires_at": null,
                },
                {
                    // a.sav is in both snapshots and counts once; the trashed snapshot counts for the size, not for
                    // the newest time.
                    "id": saves.hades, "display_name": "Hades", "snapshot_count": 1, "trashed_snapshot_count": 1,
                    "total_bytes": A.len() + B.len(), "latest_snapshot_at": "2024-06-01T10:00:00Z",
                    "unlock_expires_at": null,
                },
            ])
        );
        // The list needs no unlock and writes no audit row.
        assert!(server.save_audit().await.is_empty());

        // The caller's own live unlock shows; another admin's does not.
        let unlock = server.unlocked(&saves.admin, saves.hades, "alice/Hades").await;
        let reply = server.admin_get(&games_uri(saves.alice), &saves.admin).send().await;
        assert_eq!(reply.json["user_games"][2]["unlock_expires_at"], unlock["expires_at"]);
        let other = server.second_admin().await;
        let reply = server.admin_get(&games_uri(saves.alice), &other).send().await;
        assert_eq!(reply.json["user_games"][2]["unlock_expires_at"], Value::Null);

        // Unknown and malformed users are 404.
        for uri in [games_uri(Uuid::now_v7()), "/api/v1/admin/users/x/user-games".to_owned()] {
            server.admin_get(&uri, &saves.admin).send().await.assert_error(StatusCode::NOT_FOUND, "not_found");
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The unlock

db_test! {
    async fn a_wrong_confirmation_is_422_and_writes_nothing(pool: PgPool) {
        let server = Server::uploads(pool);
        let saves = server.saves().await;
        server.logged_in("bob@example.com", "bob").await;
        for wrong in [
            "Alice/Hades",
            "alice/hades",
            "alice/Hades ",
            " alice/Hades",
            "alice / Hades",
            "bob/Hades",
            "alice/Celeste",
            "",
        ] {
            let reply = server.unlock(&saves.admin, saves.hades, wrong).await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "admin.confirmation_mismatch");
        }
        assert!(server.save_audit().await.is_empty());
        assert_eq!(server.unlock_rows().await, 0);
    }
}

db_test! {
    async fn the_right_confirmation_unlocks_for_15_minutes_with_an_audit_row(pool: PgPool) {
        let server = Server::uploads(pool);
        let saves = server.saves().await;
        let before = OffsetDateTime::now_utc();
        let reply = server.unlocked(&saves.admin, saves.hades, "alice/Hades").await;
        let expires_at = parse_time(&reply["expires_at"]);
        let lifetime = expires_at - before;
        assert!(lifetime > Duration::minutes(14) && lifetime <= Duration::minutes(15) + Duration::seconds(5), "{lifetime}");

        let (admin_user, user_game, stored): (Uuid, Uuid, OffsetDateTime) =
            sqlx::query_as("SELECT admin_user_id, user_game_id, expires_at FROM admin_save_unlocks")
                .fetch_one(server.pool())
                .await
                .unwrap();
        assert_eq!((admin_user, user_game, stored), (saves.admin_id, saves.hades, expires_at));

        let audit = server.save_audit().await;
        assert_eq!(audit.len(), 1);
        let row = &audit[0];
        assert_eq!(row.action, "save.unlock");
        assert_eq!(row.actor_user_id, Some(saves.admin_id));
        assert_eq!(row.target_type.as_deref(), Some("user_game"));
        assert_eq!(row.target_id, Some(saves.hades));
        assert_eq!(row.ip.as_deref(), Some("203.0.113.7"));
        let details = row.details();
        assert_eq!(details["user_id"], json!(saves.alice));
        assert_eq!(parse_time(&details["expires_at"]), expires_at);

        // A new unlock while one is live adds a row.
        server.unlocked(&saves.admin, saves.hades, "alice/Hades").await;
        assert_eq!(server.unlock_rows().await, 2);
        assert_eq!(server.save_audit().await.len(), 2);
    }
}

db_test! {
    async fn an_unknown_or_deleted_user_game_has_no_unlock(pool: PgPool) {
        let server = Server::uploads(pool);
        let saves = server.saves().await;
        for uri in [unlock_uri(Uuid::now_v7()), "/api/v1/admin/user-games/x/unlock".to_owned()] {
            let reply = server.post(&uri, json!({ "confirmation": "alice/Hades" })).session(&saves.admin).send().await;
            reply.assert_error(StatusCode::NOT_FOUND, "not_found");
        }
        sqlx::query("UPDATE user_games SET deleted_at = now() WHERE id = $1")
            .bind(saves.hades)
            .execute(server.pool())
            .await
            .unwrap();
        server.unlock(&saves.admin, saves.hades, "alice/Hades").await.assert_error(StatusCode::NOT_FOUND, "not_found");
        // A body without the field.
        let reply = server.post(&unlock_uri(saves.celeste), json!({})).session(&saves.admin).send().await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
        assert_eq!(server.unlock_rows().await, 0);
    }
}

db_test! {
    async fn the_eleventh_unlock_attempt_in_a_minute_is_429(pool: PgPool) {
        let server = Server::uploads(pool);
        let saves = server.saves().await;
        for _ in 0..10 {
            let reply = server.unlock(&saves.admin, saves.hades, "alice/hades").await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "admin.confirmation_mismatch");
        }
        // Also the right string, once the limit is spent.
        let reply = server.unlock(&saves.admin, saves.hades, "alice/Hades").await;
        reply.assert_error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
        let retry: u64 = reply.headers[header::RETRY_AFTER].to_str().unwrap().parse().unwrap();
        assert!((1..=6).contains(&retry), "{retry}");
        assert_eq!(server.unlock_rows().await, 0);
        // Another admin has a budget of their own.
        let other = server.second_admin().await;
        server.unlocked(&other, saves.hades, "alice/Hades").await;
    }
}

db_test! {
    async fn the_unlock_needs_the_csrf_check_and_the_permission(pool: PgPool) {
        let server = Server::uploads(pool);
        let saves = server.saves().await;
        let body = json!({ "confirmation": "alice/Hades" });
        let reply = server.post(&unlock_uri(saves.hades), body.clone()).session(&saves.admin).without_csrf_header().send().await;
        reply.assert_error(StatusCode::FORBIDDEN, "csrf.rejected");
        let reply = server
            .post(&unlock_uri(saves.hades), body.clone())
            .session(&saves.admin)
            .origin(Some("https://evil.example"))
            .send()
            .await;
        reply.assert_error(StatusCode::FORBIDDEN, "csrf.rejected");
        // A device token gets nothing here.
        let reply = server.post(&unlock_uri(saves.hades), body.clone()).bearer(&saves.tokens.access).send().await;
        assert!(reply.status == StatusCode::FORBIDDEN || reply.status == StatusCode::UNAUTHORIZED, "{}", reply.json);
        let (_, cookie) = server.logged_in("bob@example.com", "bob").await;
        server.unlock(&cookie, saves.hades, "alice/Hades").await.assert_error(StatusCode::FORBIDDEN, "auth.forbidden");
        assert_eq!(server.unlock_rows().await, 0);
        assert!(server.save_audit().await.is_empty());
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The routes behind the unlock

db_test! {
    async fn the_snapshot_routes_need_a_live_unlock(pool: PgPool) {
        let server = Server::uploads(pool);
        let saves = server.saves().await;
        let routes = [list_uri(saves.hades), manifest_uri(saves.first), archive_uri(saves.first), manifest_uri(saves.second)];
        for uri in &routes {
            server.admin_get(uri, &saves.admin).send().await.assert_error(StatusCode::FORBIDDEN, "admin.unlock_required");
        }
        assert!(server.save_audit().await.is_empty());

        server.unlocked(&saves.admin, saves.hades, "alice/Hades").await;
        for uri in &routes {
            let reply = server.admin_get(uri, &saves.admin).send().await;
            assert_eq!(reply.status, StatusCode::OK, "{uri}: {}", reply.json);
        }

        // An expired unlock opens nothing.
        sqlx::query("UPDATE admin_save_unlocks SET expires_at = now() - interval '1 second'")
            .execute(server.pool())
            .await
            .unwrap();
        for uri in &routes {
            server.admin_get(uri, &saves.admin).send().await.assert_error(StatusCode::FORBIDDEN, "admin.unlock_required");
        }
        let reply = server.admin_get(&games_uri(saves.alice), &saves.admin).send().await;
        assert_eq!(reply.json["user_games"][1]["unlock_expires_at"], Value::Null);
    }
}

db_test! {
    async fn an_unlock_is_for_one_admin_and_one_game(pool: PgPool) {
        let server = Server::uploads(pool);
        let saves = server.saves().await;
        server.unlocked(&saves.admin, saves.hades, "alice/Hades").await;

        // Admin B has no unlock of their own.
        let other = server.second_admin().await;
        for uri in [list_uri(saves.hades), manifest_uri(saves.first), archive_uri(saves.first)] {
            server.admin_get(&uri, &other).send().await.assert_error(StatusCode::FORBIDDEN, "admin.unlock_required");
        }
        // Hades does not open Celeste.
        for uri in [list_uri(saves.celeste), manifest_uri(saves.third), archive_uri(saves.third)] {
            server.admin_get(&uri, &saves.admin).send().await.assert_error(StatusCode::FORBIDDEN, "admin.unlock_required");
        }
        // Hades' list has only Hades' snapshots.
        let reply = server.admin_get(&list_uri(saves.hades), &saves.admin).send().await;
        let ids: Vec<&str> = reply.json["snapshots"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()).collect();
        assert_eq!(ids, [saves.second.to_string(), saves.first.to_string()]);
        // Unknown IDs are 404, unlocked or not.
        for uri in [
            list_uri(Uuid::now_v7()),
            manifest_uri(Uuid::now_v7()),
            archive_uri(Uuid::now_v7()),
            "/api/v1/admin/snapshots/x".to_owned(),
            "/api/v1/admin/snapshots/x/archive".to_owned(),
            "/api/v1/admin/user-games/x/snapshots".to_owned(),
        ] {
            server.admin_get(&uri, &saves.admin).send().await.assert_error(StatusCode::NOT_FOUND, "not_found");
        }
        assert!(server.save_audit().await.iter().all(|row| row.action == "save.unlock"));
    }
}

db_test! {
    async fn the_list_has_the_trash_newest_first_in_pages(pool: PgPool) {
        let server = Server::uploads(pool);
        let saves = server.saves().await;
        server.unlocked(&saves.admin, saves.hades, "alice/Hades").await;
        let reply = server.admin_get(&format!("{}?limit=1", list_uri(saves.hades)), &saves.admin).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        let page = &reply.json["snapshots"];
        assert_eq!(page.as_array().unwrap().len(), 1);
        assert_eq!(page[0]["id"], json!(saves.second));
        assert!(page[0]["deleted_at"].is_string(), "{page}");
        let cursor = reply.json["next_before"].as_str().unwrap().to_owned();

        let uri = format!("{}?limit=1&before={cursor}", list_uri(saves.hades));
        let reply = server.admin_get(&uri, &saves.admin).send().await;
        assert_eq!(reply.json["snapshots"][0]["id"], json!(saves.first));
        assert_eq!(reply.json["snapshots"][0]["deleted_at"], Value::Null);
        assert_eq!(reply.json["next_before"], Value::Null);

        for (query, field) in [("limit=0", "limit"), ("limit=201", "limit"), ("before=nope", "before")] {
            let reply = server.admin_get(&format!("{}?{query}", list_uri(saves.hades)), &saves.admin).send().await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
            assert!(reply.json["details"][field].is_string(), "{}", reply.json);
        }
    }
}

db_test! {
    async fn the_manifest_shows_a_trashed_snapshot(pool: PgPool) {
        let server = Server::uploads(pool);
        let saves = server.saves().await;
        server.unlocked(&saves.admin, saves.hades, "alice/Hades").await;
        let reply = server.admin_get(&manifest_uri(saves.second), &saves.admin).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json["snapshot"]["id"], json!(saves.second));
        assert!(reply.json["snapshot"]["deleted_at"].is_string());
        let paths: Vec<&str> = reply.json["files"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap()).collect();
        assert_eq!(paths, ["a.sav"]);
        let reply = server.admin_get(&manifest_uri(saves.first), &saves.admin).send().await;
        assert_eq!(reply.json["files"].as_array().unwrap().len(), 2);
        // Reads write no audit row; only the archive does.
        assert_eq!(server.save_audit().await.len(), 1);
    }
}

db_test! {
    async fn the_archive_writes_a_download_row_and_streams_the_zip(pool: PgPool) {
        let server = Server::uploads(pool);
        let saves = server.saves().await;
        server.unlocked(&saves.admin, saves.hades, "alice/Hades").await;

        let response = server.admin_get(&archive_uri(saves.first), &saves.admin).send_raw().await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_download_headers(response.headers(), "application/zip");
        assert_eq!(
            response.headers()[header::CONTENT_DISPOSITION],
            "attachment; filename=\"Hades-20240601-100000.zip\"; filename*=UTF-8''Hades-20240601-100000.zip"
        );
        // The row is committed before the body is read.
        let audit = server.save_audit().await;
        assert_eq!(audit.len(), 2);
        let row = &audit[1];
        assert_eq!(row.action, "save.download");
        assert_eq!(row.actor_user_id, Some(saves.admin_id));
        assert_eq!(row.target_type.as_deref(), Some("user_game"));
        assert_eq!(row.target_id, Some(saves.hades));
        assert_eq!(row.ip.as_deref(), Some("203.0.113.7"));
        assert_eq!(row.details(), json!({ "user_id": saves.alice, "snapshot_id": saves.first }));

        let entries = unzip(&body_of(response).await.unwrap());
        let files: Vec<(String, Vec<u8>)> = entries.into_iter().map(|(name, data, _)| (name, data)).collect();
        assert_eq!(files, [("a.sav".to_owned(), A.to_vec()), ("b.sav".to_owned(), B.to_vec())]);

        // A trashed snapshot downloads too, with its own row.
        let response = server.admin_get(&archive_uri(saves.second), &saves.admin).send_raw().await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(unzip(&body_of(response).await.unwrap())[0].1, A);
        let audit = server.save_audit().await;
        assert_eq!(audit.len(), 3);
        assert_eq!(audit[2].details()["snapshot_id"], json!(saves.second));
    }
}

db_test! {
    async fn the_archive_takes_the_admins_own_slots(pool: PgPool) {
        let server = Server::uploads(pool);
        let saves = server.saves().await;
        let big = data(1024 * 1024, 9);
        server.upload_all(&saves.tokens.access, &big).await;
        let snapshot = server
            .commit_snapshot(&saves.tokens.access, saves.hades, "2024-06-04T10:00:00Z", vec![file("big.sav", &big, MTIME)])
            .await;
        server.unlocked(&saves.admin, saves.hades, "alice/Hades").await;
        let first = server.admin_get(&archive_uri(snapshot), &saves.admin).send_raw().await;
        let second = server.admin_get(&archive_uri(snapshot), &saves.admin).send_raw().await;
        assert_eq!((first.status(), second.status()), (StatusCode::OK, StatusCode::OK));
        assert_eq!(server.state.download_slots().held(saves.admin_id), 2);
        assert_eq!(server.state.download_slots().held(saves.alice), 0);
        let reply = server.admin_get(&archive_uri(snapshot), &saves.admin).send().await;
        reply.assert_error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
        // A refused download writes no row.
        assert_eq!(server.save_audit().await.len(), 3);
        // Alice's own downloads are not blocked by the admin's.
        let reply = server
            .get(&format!("/api/v1/snapshots/{snapshot}/archive"))
            .bearer(&saves.tokens.access)
            .send_raw()
            .await;
        assert_eq!(reply.status(), StatusCode::OK);
        drop((first, second));
    }
}

db_test! {
    async fn losing_files_read_any_ends_the_access_at_once(pool: PgPool) {
        let server = Server::uploads(pool);
        let saves = server.saves().await;
        server.unlocked(&saves.admin, saves.hades, "alice/Hades").await;
        assert_eq!(server.admin_get(&manifest_uri(saves.first), &saves.admin).send().await.status, StatusCode::OK);
        sqlx::query(
            "DELETE FROM role_permissions
             WHERE role_id = $1 AND permission_id = (SELECT id FROM permissions WHERE name = 'files.read_any')",
        )
        .bind(ADMIN_ROLE_ID)
        .execute(server.pool())
        .await
        .unwrap();
        for uri in [games_uri(saves.alice), list_uri(saves.hades), manifest_uri(saves.first), archive_uri(saves.first)] {
            server.admin_get(&uri, &saves.admin).send().await.assert_error(StatusCode::FORBIDDEN, "auth.forbidden");
        }
        server.unlock(&saves.admin, saves.hades, "alice/Hades").await.assert_error(StatusCode::FORBIDDEN, "auth.forbidden");
        assert_eq!(server.save_audit().await.len(), 1);
    }
}

db_test! {
    async fn the_admin_save_routes_are_read_only(pool: PgPool) {
        let server = Server::uploads(pool);
        let saves = server.saves().await;
        server.unlocked(&saves.admin, saves.hades, "alice/Hades").await;
        for (method, uri) in [
            (Method::DELETE, manifest_uri(saves.first)),
            (Method::POST, manifest_uri(saves.first)),
            (Method::PUT, list_uri(saves.hades)),
            (Method::POST, archive_uri(saves.first)),
        ] {
            let reply = server.call(method.clone(), &uri).session(&saves.admin).send().await;
            assert_eq!(reply.status, StatusCode::METHOD_NOT_ALLOWED, "{method} {uri}: {}", reply.json);
        }
        let live: i64 = server.count("SELECT count(*) FROM save_snapshots WHERE deleted_at IS NULL").await;
        assert_eq!(live, 2);
    }
}
