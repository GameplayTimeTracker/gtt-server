//! Storage use and quotas: `GET /api/v1/me/storage`, `GET /api/v1/admin/storage` and
//! `PUT /api/v1/admin/users/{id}/quota` (ADR 0064).

use super::{snapshots::file, uploads::data, *};
use crate::api::storage::SNAPSHOT_ENTRY_QUOTA_BYTES;

const ME: &str = "/api/v1/me/storage";
const OVERVIEW: &str = "/api/v1/admin/storage";

fn quota_uri(user: Uuid) -> String {
    format!("/api/v1/admin/users/{user}/quota")
}

impl Server {
    async fn put_quota(&self, admin: &str, user: Uuid, quota: Value) -> Reply {
        self.put(&quota_uri(user), json!({ "quota_bytes": quota }))
            .session(admin)
            .send()
            .await
    }

    async fn quota_rows(&self) -> Vec<AuditRow> {
        self.audit()
            .await
            .into_iter()
            .filter(|row| row.action == "user.quota")
            .collect()
    }

    async fn expire_uploads(&self) {
        sqlx::query("UPDATE upload_sessions SET expires_at = now() - interval '1 hour'")
            .execute(self.pool())
            .await
            .unwrap();
    }

    /// The user's row of the admin overview.
    async fn overview_row(&self, admin: &str, user: Uuid) -> Value {
        let reply = self.get(OVERVIEW).session(admin).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        reply.json["users"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["user_id"] == json!(user))
            .cloned()
            .expect("the user is listed")
    }
}

db_test! {
    async fn me_storage_answers_the_use_of_the_cookie_and_of_a_device(pool: PgPool) {
        let server = Server::uploads(pool);
        let (alice, cookie, tokens, game) = server.alice_game().await;
        let expected = json!({
            "used_bytes": 0, "reserved_bytes": 0, "quota_bytes": server.state.config().default_quota_bytes
        });
        let reply = server.get(ME).session(&cookie).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json, expected);
        // A bearer token needs no CSRF header and no device flag.
        server.set_device_flag(tokens.device, "can_upload", false).await;
        server.set_device_flag(tokens.device, "can_download", false).await;
        let reply = server.get(ME).bearer(&tokens.access).without_csrf_header().send().await;
        assert_eq!(reply.json, expected);
        server.get(ME).send().await.assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
        // Only GET: the route sits in the bearer group.
        let reply = server.put(ME, json!({})).bearer(&tokens.access).send().await;
        assert_eq!(reply.status, StatusCode::METHOD_NOT_ALLOWED, "{}", reply.json);

        // Stored blobs (also the ones of a trashed snapshot), then an open upload that reserves its size.
        server.set_device_flag(tokens.device, "can_upload", true).await;
        let (one, two) = (data(100, 1), data(250, 2));
        server.upload_all(&tokens.access, &one).await;
        server.upload_all(&tokens.access, &two).await;
        let snapshot = server
            .commit_new(&tokens.access, game, "2024-06-01T10:00:00Z", vec![file("a.sav", &one)])
            .await;
        server.trash(snapshot).await;
        let reply = server.create(&tokens.access, &data(400, 3)).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        // The blobs, plus the one entry of the trashed snapshot (ADR 0066 § M1).
        let used = 350 + SNAPSHOT_ENTRY_QUOTA_BYTES;
        let reply = server.get(ME).session(&cookie).send().await;
        assert_eq!(reply.json["used_bytes"], used);
        assert_eq!(reply.json["reserved_bytes"], 400);

        // The numbers are the ones of the quota check, and the admin overview agrees.
        let admin = server.admin().await.1;
        let row = server.overview_row(&admin, alice).await;
        assert_eq!((row["used_bytes"].clone(), row["reserved_bytes"].clone()), (json!(used), json!(400)));
        let overview = server.get(OVERVIEW).session(&admin).send().await;
        assert_eq!(overview.json["total_used_bytes"], used);

        // An expired open upload reserves nothing.
        server.expire_uploads().await;
        let reply = server.get(ME).session(&cookie).send().await;
        assert_eq!(reply.json["reserved_bytes"], 0);
        assert_eq!(server.overview_row(&admin, alice).await["reserved_bytes"], 0);

        // Unlimited is `null`.
        server.set_quota(alice, None).await;
        assert_eq!(server.get(ME).session(&cookie).send().await.json["quota_bytes"], Value::Null);
    }
}

db_test! {
    async fn the_admin_overview_needs_storage_view(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, admin) = server.admin().await;
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        server.get(OVERVIEW).send().await.assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
        server.get(OVERVIEW).session(&cookie).send().await.assert_error(StatusCode::FORBIDDEN, "auth.forbidden");
        assert_eq!(server.get(OVERVIEW).session(&admin).send().await.status, StatusCode::OK);

        // Only the permission counts: a role with `storage.view` and without `users.manage` sees it, but cannot
        // change a quota.
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission_id)
             SELECT $1, id FROM permissions WHERE name = 'storage.view'",
        )
        .bind(USER_ROLE_ID)
        .execute(server.pool())
        .await
        .unwrap();
        assert_eq!(server.get(OVERVIEW).session(&cookie).send().await.status, StatusCode::OK);
        let reply = server.put(&quota_uri(Uuid::now_v7()), json!({ "quota_bytes": 1 })).session(&cookie).send().await;
        reply.assert_error(StatusCode::FORBIDDEN, "auth.forbidden");
    }
}

db_test! {
    async fn the_overview_has_every_user_totals_sorting_and_the_volume(pool: PgPool) {
        let server = Server::uploads(pool);
        let (admin_id, admin) = server.admin().await;
        let (alice, alice_tokens) = server.uploader("alice").await;
        let (bob, bob_tokens) = server.uploader("bob").await;
        let (carol, _) = server.uploader("carol").await;
        let (dave, _) = server.uploader("dave").await;
        sqlx::query("UPDATE users SET is_active = false WHERE id = $1")
            .bind(dave)
            .execute(server.pool())
            .await
            .unwrap();
        server.set_quota(carol, None).await;
        server.upload_all(&alice_tokens.access, &data(100, 1)).await;
        server.upload_all(&bob_tokens.access, &data(300, 2)).await;
        let reply = server.create(&alice_tokens.access, &data(50, 3)).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);

        let reply = server.get(OVERVIEW).session(&admin).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        let ids: Vec<Value> = reply.json["users"].as_array().unwrap().iter().map(|u| u["user_id"].clone()).collect();
        // bob 300, alice 100, then the users without blobs by username: carol, dave, root.
        assert_eq!(ids, [json!(bob), json!(alice), json!(carol), json!(dave), json!(admin_id)]);
        assert_eq!(reply.json["total_used_bytes"], 400);
        assert_eq!(reply.json["total_reserved_bytes"], 50);
        let total = reply.json["volume_total_bytes"].as_u64().unwrap();
        assert!(total > 0 && reply.json["volume_free_bytes"].as_u64().unwrap() <= total);

        let rows = reply.json["users"].as_array().unwrap();
        let default_quota = server.state.config().default_quota_bytes;
        assert_eq!(
            rows[1],
            json!({
                "user_id": alice, "username": "alice", "display_name": null, "is_active": true,
                "quota_bytes": default_quota, "used_bytes": 100, "reserved_bytes": 50,
                "snapshot_count": 0, "trashed_snapshot_count": 0,
            })
        );
        assert_eq!(rows[2]["quota_bytes"], Value::Null);
        assert_eq!(rows[3]["is_active"], false);
    }
}

db_test! {
    async fn the_overview_counts_snapshots_and_the_trash(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, admin) = server.admin().await;
        let (alice, _, tokens, game) = server.alice_game().await;
        let content = data(10, 1);
        server.upload_all(&tokens.access, &content).await;
        // Keep every auto snapshot: the default auto policy (newer than 30 days) would move these old ones to the
        // trash after each commit.
        sqlx::query("UPDATE user_games SET auto_keep_days = NULL")
            .execute(server.pool())
            .await
            .unwrap();
        let mut ids = Vec::new();
        for day in 1..=3 {
            ids.push(
                server
                    .commit_new(&tokens.access, game, &format!("2024-06-0{day}T10:00:00Z"), vec![file("a.sav", &content)])
                    .await,
            );
        }
        server.trash(ids[0]).await;
        let row = server.overview_row(&admin, alice).await;
        assert_eq!((row["snapshot_count"].clone(), row["trashed_snapshot_count"].clone()), (json!(2), json!(1)));
        // The trash still holds its blobs, and every entry of a live or trashed snapshot counts (ADR 0066 § M1).
        assert_eq!(row["used_bytes"], 10 + 3 * SNAPSHOT_ENTRY_QUOTA_BYTES);
        let reply = server.get(ME).bearer(&tokens.access).send().await;
        assert_eq!(reply.json["used_bytes"], row["used_bytes"]);
    }
}

db_test! {
    async fn the_quota_can_be_set_unset_and_set_again_with_audit(pool: PgPool) {
        let server = Server::uploads(pool);
        let (admin_id, admin) = server.admin().await;
        let (alice, _) = server.logged_in("alice@example.com", "alice").await;
        let default_quota = server.state.config().default_quota_bytes;

        let reply = server.put_quota(&admin, alice, json!(5000)).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json["user_id"], json!(alice));
        assert_eq!(reply.json["username"], "alice");
        assert_eq!(reply.json["quota_bytes"], 5000);
        assert_eq!(reply.json["used_bytes"], 0);
        let reply = server.put_quota(&admin, alice, Value::Null).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json["quota_bytes"], Value::Null);
        // The same value again changes nothing and writes nothing.
        let reply = server.put_quota(&admin, alice, Value::Null).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        // The largest value, and 0.
        let reply = server.put_quota(&admin, alice, json!((1_u64 << 53) - 1)).await;
        assert_eq!(reply.json["quota_bytes"], (1_u64 << 53) - 1);
        assert_eq!(server.put_quota(&admin, alice, json!(0)).await.json["quota_bytes"], 0);

        let rows = server.quota_rows().await;
        assert_eq!(rows.len(), 4);
        let details: Vec<Value> = rows.iter().map(AuditRow::details).collect();
        assert_eq!(
            details,
            [
                json!({ "old": default_quota, "new": 5000 }),
                json!({ "old": 5000, "new": null }),
                json!({ "old": null, "new": (1_u64 << 53) - 1 }),
                json!({ "old": (1_u64 << 53) - 1, "new": 0 }),
            ]
        );
        for row in &rows {
            assert_eq!(row.actor_user_id, Some(admin_id));
            assert_eq!(row.target_type.as_deref(), Some("user"));
            assert_eq!(row.target_id, Some(alice));
            assert!(row.ip.is_some());
        }

        // An admin may change their own quota.
        let reply = server.put_quota(&admin, admin_id, json!(1)).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(server.quota_rows().await.len(), 5);
    }
}

db_test! {
    async fn a_quota_outside_the_range_or_of_an_unknown_user_is_refused(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, admin) = server.admin().await;
        let (alice, _) = server.logged_in("alice@example.com", "alice").await;
        for bad in [json!(-1), json!(1_u64 << 53)] {
            let reply = server.put_quota(&admin, alice, bad).await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
            assert_eq!(reply.json["details"], json!({ "quota_bytes": "validation.out_of_range" }));
        }
        // A missing field is not "unlimited"; a string or a fraction is not a number of bytes.
        for body in [json!({}), json!({ "quota_bytes": "5" }), json!({ "quota_bytes": 1.5 })] {
            let reply = server.put(&quota_uri(alice), body).session(&admin).send().await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
        }
        server.put_quota(&admin, Uuid::now_v7(), json!(5)).await.assert_error(StatusCode::NOT_FOUND, "not_found");
        let reply = server.put("/api/v1/admin/users/nope/quota", json!({ "quota_bytes": 5 })).session(&admin).send().await;
        reply.assert_error(StatusCode::NOT_FOUND, "not_found");
        assert!(server.quota_rows().await.is_empty());
    }
}

db_test! {
    async fn setting_a_quota_needs_users_manage_a_session_and_the_csrf_header(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, admin) = server.admin().await;
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let body = json!({ "quota_bytes": 5 });
        server.put(&quota_uri(alice), body.clone()).send().await.assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
        server.put(&quota_uri(alice), body.clone()).session(&cookie).send().await.assert_error(StatusCode::FORBIDDEN, "auth.forbidden");
        let reply = server.put(&quota_uri(alice), body.clone()).session(&admin).without_csrf_header().send().await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.json);
        assert_eq!(reply.code(), "csrf.rejected");
        // A made-up bearer header does not skip the check.
        let reply = server.put(&quota_uri(alice), body).bearer("made-up").without_csrf_header().send().await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.json);
        assert!(server.quota_rows().await.is_empty());
    }
}

db_test! {
    async fn a_lowered_quota_refuses_the_next_upload_and_deletes_nothing(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, admin) = server.admin().await;
        let (alice, tokens) = server.uploader("alice").await;
        let blob = server.upload_all(&tokens.access, &data(500, 1)).await;

        let reply = server.put_quota(&admin, alice, json!(100)).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!((reply.json["used_bytes"].clone(), reply.json["quota_bytes"].clone()), (json!(500), json!(100)));
        let reply = server.create(&tokens.access, &data(10, 2)).await;
        reply.assert_error(StatusCode::FORBIDDEN, "storage.quota_exceeded");
        assert_eq!(reply.json["details"], json!({ "quota_bytes": 100, "used_bytes": 500, "reserved_bytes": 0 }));
        // The blob is still there, and its content.
        assert_eq!(server.blob_content(blob).await, data(500, 1));

        // Raising it again lets the upload through.
        server.put_quota(&admin, alice, json!(1000)).await;
        let reply = server.create(&tokens.access, &data(10, 2)).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
    }
}
