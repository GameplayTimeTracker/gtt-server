//! Deleting users ([ADR 0077]): the admin's delete and the self-delete, the last-admin rule, the cancel, the purge job
//! and the tombstone it leaves. The self-delete's login limits are in `login_limits`, its `end` events in `presence`,
//! and the purge's place in the rollup's consistency test in `rollup`.
//!
//! [ADR 0077]: ../../../../../docs/decisions/0077-disabling-and-deleting-users-as-built.md

use std::collections::{BTreeMap, BTreeSet};

use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

use super::{
    pairing::Tokens,
    snapshots::{self, file},
    uploads::data,
    *,
};
use crate::{
    deletion::{self, PURGED_REFERENCES},
    jobs,
    reset_password::{self, ResetError},
};

/// A `users` row's email, username, password hash, display name, active flag, "deleted" and profile picture.
type Tombstone = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    bool,
    bool,
    Option<Uuid>,
);

fn user_uri(id: Uuid) -> String {
    format!("/api/v1/admin/users/{id}")
}

fn cancel_uri(id: Uuid) -> String {
    format!("/api/v1/admin/users/{id}/cancel-deletion")
}

fn time_of(value: &Value) -> OffsetDateTime {
    OffsetDateTime::parse(value.as_str().unwrap(), &Rfc3339).unwrap()
}

impl Server {
    /// `DELETE /api/v1/admin/users/{id}` as `admin`.
    async fn delete_user(&self, admin: &str, id: Uuid) -> Reply {
        self.delete(&user_uri(id)).session(admin).send().await
    }

    async fn cancel_deletion(&self, admin: &str, id: Uuid) -> Reply {
        self.post(&cancel_uri(id), json!({}))
            .session(admin)
            .send()
            .await
    }

    async fn delete_me(&self, cookie: &str, password: &str) -> Reply {
        self.post("/api/v1/me/delete", json!({ "current_password": password }))
            .session(cookie)
            .send()
            .await
    }

    /// Moves the user's deletion request this many days into the past.
    async fn backdate_deletion(&self, id: Uuid, days: i64) {
        sqlx::query(
            "UPDATE users SET deletion_requested_at = deletion_requested_at - make_interval(days => $2)
             WHERE id = $1",
        )
        .bind(id)
        .bind(i32::try_from(days).unwrap())
        .execute(self.pool())
        .await
        .unwrap();
    }

    /// One run of the purge, now, with the server's retention.
    async fn purge(&self) -> deletion::PurgeReport {
        deletion::purge_due(
            self.pool(),
            self.state.blobs().as_ref(),
            self.state.pictures(),
            self.state.config().trash_retention_days,
            OffsetDateTime::now_utc(),
        )
        .await
        .unwrap()
    }

    async fn active(&self, id: Uuid) -> bool {
        sqlx::query_scalar("SELECT is_active FROM users WHERE id = $1")
            .bind(id)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    async fn admin_count(&self) -> i64 {
        self.count(
            "SELECT count(*) FROM users u JOIN user_roles ur ON ur.user_id = u.id
             WHERE ur.role_id = '00000000-0000-7000-8000-000000000001' AND u.is_active",
        )
        .await
    }

    async fn login_refused(&self, email: &str) {
        self.post(
            "/api/v1/auth/login",
            json!({ "email": email, "password": PASSWORD }),
        )
        .send()
        .await
        .assert_error(StatusCode::UNAUTHORIZED, "auth.invalid_credentials");
    }

    async fn tombstone(&self, id: Uuid) -> bool {
        sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM users WHERE id = $1")
            .bind(id)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    async fn user_count(&self, sql: &'static str, id: Uuid) -> i64 {
        sqlx::query_scalar(sql)
            .bind(id)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    async fn files(&self) -> (BTreeSet<Uuid>, BTreeSet<Uuid>) {
        let blobs = self.state.blobs().list_blobs().await.unwrap();
        let temps = self.state.blobs().list_temps().await.unwrap();
        (
            blobs.into_iter().map(|f| f.id).collect(),
            temps.into_iter().map(|f| f.id).collect(),
        )
    }

    async fn storage_keys(&self, user: Uuid) -> BTreeSet<Uuid> {
        sqlx::query_scalar::<_, Uuid>("SELECT storage_key FROM blobs WHERE user_id = $1")
            .bind(user)
            .fetch_all(self.pool())
            .await
            .unwrap()
            .into_iter()
            .collect()
    }

    async fn upload_ids(&self, user: Uuid) -> BTreeSet<Uuid> {
        sqlx::query_scalar::<_, Uuid>("SELECT id FROM upload_sessions WHERE user_id = $1")
            .bind(user)
            .fetch_all(self.pool())
            .await
            .unwrap()
            .into_iter()
            .collect()
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The request

db_test! {
    async fn an_admin_deletes_a_user_who_is_disabled_and_signed_out_at_once(pool: PgPool) {
        let server = Server::new(pool);
        let (admin_id, admin) = server.admin().await;
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let device = server.pair(&cookie, None).await;
        assert!(server.bearer_works(&device.access).await);

        let reply = server.delete_user(&admin, alice).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json["id"], json!(alice));
        assert_eq!(reply.json["is_active"], false);
        let requested = time_of(&reply.json["deletion_requested_at"]);
        let purge_after = time_of(&reply.json["purge_after"]);
        assert_eq!(purge_after - requested, Duration::days(30));
        assert!((OffsetDateTime::now_utc() - requested).abs() < Duration::minutes(1));

        // Signed out everywhere, and no login.
        server.get("/api/v1/me").session(&cookie).send().await
            .assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
        assert!(!server.bearer_works(&device.access).await);
        assert_eq!(server.user_count("SELECT count(*) FROM auth_sessions WHERE user_id = $1 AND revoked_at IS NULL", alice).await, 0);
        assert_eq!(server.user_count("SELECT count(*) FROM devices WHERE user_id = $1 AND revoked_at IS NULL", alice).await, 0);
        server.login_refused("alice@example.com").await;

        // The audit row: no email or username.
        let audit = server.audit().await;
        let row = audit.last().unwrap();
        assert_eq!(row.action, "user.delete_request");
        assert_eq!(row.actor_user_id, Some(admin_id));
        assert_eq!((row.target_type.as_deref(), row.target_id), (Some("user"), Some(alice)));
        assert_eq!(row.details()["via"], "admin");
        assert_eq!(time_of(&row.details()["purge_after"]), purge_after);
        assert_eq!(row.details().as_object().unwrap().len(), 2, "{}", row.details);
        assert_eq!(row.ip.as_deref(), Some("203.0.113.7"));

        // The list shows the pending deletion.
        let list = server.get("/api/v1/admin/users").session(&admin).send().await;
        let entry = list.json.as_array().unwrap().iter().find(|u| u["id"] == json!(alice)).unwrap().clone();
        assert_eq!(entry, reply.json);
        let root = list.json.as_array().unwrap().iter().find(|u| u["id"] == json!(admin_id)).unwrap().clone();
        assert_eq!((&root["deletion_requested_at"], &root["purge_after"]), (&Value::Null, &Value::Null));

        // A repeated delete answers the same user and writes nothing.
        let again = server.delete_user(&admin, alice).await;
        assert_eq!(again.status, StatusCode::OK, "{}", again.json);
        assert_eq!(again.json, reply.json);
        assert_eq!(server.audit().await.len(), audit.len());

        // Enabling it is refused: the cancel does that. A disable changes nothing.
        server.patch(&user_uri(alice), json!({ "is_active": true })).session(&admin).send().await
            .assert_error(StatusCode::CONFLICT, "users.deletion_pending");
        let reply = server.patch(&user_uri(alice), json!({ "is_active": false })).session(&admin).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(server.audit().await.len(), audit.len());

        // The admin's own account, and an unknown one.
        server.delete_user(&admin, admin_id).await.assert_error(StatusCode::CONFLICT, "users.cannot_disable_self");
        server.delete_user(&admin, Uuid::now_v7()).await.assert_error(StatusCode::NOT_FOUND, "not_found");
        server.delete(&format!("/api/v1/admin/users/{}", "nope")).session(&admin).send().await
            .assert_error(StatusCode::NOT_FOUND, "not_found");
        assert!(server.active(admin_id).await);
    }
}

db_test! {
    async fn a_user_deletes_their_own_account_with_the_password(pool: PgPool) {
        let server = Server::new(pool);
        let (_, admin) = server.admin().await;
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let other = server.login("alice@example.com", PASSWORD).await;
        let device = server.pair(&cookie, None).await;

        // No password, or a wrong one: nothing changes.
        let reply = server.post("/api/v1/me/delete", json!({ "current_password": "" })).session(&cookie).send().await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
        server.delete_me(&cookie, "wrong password!!").await
            .assert_error(StatusCode::UNAUTHORIZED, "auth.invalid_credentials");
        assert!(server.active(alice).await);
        // A bearer token is not enough: the route takes only the cookie.
        server.post("/api/v1/me/delete", json!({ "current_password": PASSWORD })).bearer(&device.access).send().await
            .assert_error(StatusCode::FORBIDDEN, "csrf.rejected");

        let reply = server.delete_me(&cookie, PASSWORD).await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        assert!(reply.clears_cookie(), "{:?}", reply.headers);
        assert!(!server.active(alice).await);
        for session in [&cookie, &other] {
            server.get("/api/v1/me").session(session).send().await
                .assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
        }
        assert!(!server.bearer_works(&device.access).await);
        server.login_refused("alice@example.com").await;

        let audit = server.audit().await;
        let row = audit.last().unwrap();
        assert_eq!(row.action, "user.delete_request");
        assert_eq!(row.actor_user_id, Some(alice));
        assert_eq!(row.target_id, Some(alice));
        assert_eq!(row.details()["via"], "self");

        // The admin sees it pending.
        let list = server.get("/api/v1/admin/users").session(&admin).send().await;
        let entry = list.json.as_array().unwrap().iter().find(|u| u["id"] == json!(alice)).unwrap().clone();
        assert!(entry["purge_after"].is_string(), "{entry}");
    }
}

db_test! {
    async fn the_last_active_admin_cannot_delete_their_own_account(pool: PgPool) {
        let server = Server::new(pool);
        let (admin_id, admin) = server.admin().await;
        // A disabled admin does not count.
        let other = server.user("old@example.com", "old_admin", ADMIN_ROLE_ID, false).await;
        users::set_active(&mut server.pool().acquire().await.unwrap(), other, false).await.unwrap();

        server.delete_me(&admin, PASSWORD).await.assert_error(StatusCode::CONFLICT, "users.last_admin");
        assert!(server.active(admin_id).await);
        assert!(server.get("/api/v1/me").session(&admin).send().await.status.is_success());

        // With a second active admin, it works.
        users::set_active(&mut server.pool().acquire().await.unwrap(), other, true).await.unwrap();
        let reply = server.delete_me(&admin, PASSWORD).await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        assert_eq!(server.admin_count().await, 1);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The cancel

db_test! {
    async fn a_cancel_enables_the_user_who_logs_in_and_pairs_again(pool: PgPool) {
        let server = Server::new(pool);
        let (admin_id, admin) = server.admin().await;
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let device = server.pair(&cookie, None).await;

        server.cancel_deletion(&admin, alice).await
            .assert_error(StatusCode::CONFLICT, "users.deletion_not_pending");
        let deleted = server.delete_user(&admin, alice).await;
        assert_eq!(deleted.status, StatusCode::OK);

        let reply = server.cancel_deletion(&admin, alice).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json["is_active"], true);
        assert_eq!(reply.json["deletion_requested_at"], Value::Null);
        assert_eq!(reply.json["purge_after"], Value::Null);
        let row = server.audit().await.pop().unwrap();
        assert_eq!(row.action, "user.delete_cancel");
        assert_eq!(row.actor_user_id, Some(admin_id));
        assert_eq!(row.target_id, Some(alice));
        assert_eq!(time_of(&row.details()["deletion_requested_at"]), time_of(&deleted.json["deletion_requested_at"]));

        // The old session and device stay revoked; a new login works.
        server.get("/api/v1/me").session(&cookie).send().await
            .assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
        assert!(!server.bearer_works(&device.access).await);
        let cookie = server.login("alice@example.com", PASSWORD).await;
        let device = server.pair(&cookie, None).await;
        assert!(server.bearer_works(&device.access).await);

        server.cancel_deletion(&admin, alice).await
            .assert_error(StatusCode::CONFLICT, "users.deletion_not_pending");
        server.cancel_deletion(&admin, Uuid::now_v7()).await.assert_error(StatusCode::NOT_FOUND, "not_found");
    }
}

db_test! {
    /// Once the purge is due, the cancel is refused: a purge that deleted the files and then failed leaves the user
    /// pending. Just before the due time, it works.
    async fn a_cancel_is_refused_once_the_purge_is_due(pool: PgPool) {
        let server = Server::new(pool);
        let (_, admin) = server.admin().await;
        let (alice, _) = server.logged_in("alice@example.com", "alice").await;
        let days = i32::try_from(server.state.config().trash_retention_days).unwrap();
        let backdate = async |offset: &str| {
            sqlx::query(
                "UPDATE users SET deletion_requested_at = now() - make_interval(days => $2) + $3::interval WHERE id = $1",
            )
            .bind(alice)
            .bind(days)
            .bind(offset)
            .execute(server.pool())
            .await
            .unwrap();
        };

        // A minute before the due time.
        assert_eq!(server.delete_user(&admin, alice).await.status, StatusCode::OK);
        backdate("1 minute").await;
        let reply = server.cancel_deletion(&admin, alice).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert!(server.active(alice).await);

        // A second past it.
        assert_eq!(server.delete_user(&admin, alice).await.status, StatusCode::OK);
        backdate("-1 second").await;
        server.cancel_deletion(&admin, alice).await.assert_error(StatusCode::CONFLICT, "users.purge_due");
        assert!(!server.active(alice).await);
        let pending: bool = sqlx::query_scalar("SELECT deletion_requested_at IS NOT NULL FROM users WHERE id = $1")
            .bind(alice)
            .fetch_one(server.pool())
            .await
            .unwrap();
        assert!(pending);
        assert_eq!(server.audit().await.pop().unwrap().action, "user.delete_request");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The purge

/// Alice's IDs before the purge, by referenced table, for the check that no row points at any of them after it.
async fn owned_ids(server: &Server, user: Uuid) -> BTreeMap<&'static str, Vec<Uuid>> {
    let mut ids = BTreeMap::new();
    ids.insert("users", vec![user]);
    for (table, sql) in [
        ("user_games", "SELECT id FROM user_games WHERE user_id = $1"),
        ("devices", "SELECT id FROM devices WHERE user_id = $1"),
        ("blobs", "SELECT id FROM blobs WHERE user_id = $1"),
        (
            "auth_sessions",
            "SELECT id FROM auth_sessions WHERE user_id = $1",
        ),
        (
            "save_snapshots",
            "SELECT id FROM save_snapshots WHERE user_id = $1",
        ),
        (
            "profile_pictures",
            "SELECT id FROM profile_pictures WHERE user_id = $1",
        ),
    ] {
        let found: Vec<Uuid> = sqlx::query_scalar(sql)
            .bind(user)
            .fetch_all(server.pool())
            .await
            .unwrap();
        ids.insert(table, found);
    }
    ids
}

/// The rows of every foreign key of [`PURGED_REFERENCES`] (but the audit log's) that point at one of `ids`.
async fn referencing_rows(
    server: &Server,
    ids: &BTreeMap<&'static str, Vec<Uuid>>,
) -> BTreeMap<String, i64> {
    let mut counts = BTreeMap::new();
    for (table, column, referenced) in PURGED_REFERENCES {
        if *table == "audit_log" {
            continue;
        }
        let sql = format!("SELECT count(*) FROM {table} WHERE {column} = ANY($1)");
        let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(&ids[referenced])
            .fetch_one(server.pool())
            .await
            .unwrap();
        counts.insert(format!("{table}.{column}"), count);
    }
    counts
}

/// Every row of `user` in every table: a row in each table of the purge. Returns the device tokens and the user game.
async fn fill_every_table(
    server: &Server,
    admin: &str,
    user: Uuid,
    cookie: &str,
    bob: Uuid,
) -> (Tokens, Uuid) {
    let tokens = server.pair(cookie, None).await;
    let user_game = server.new_user_game(&tokens.access, "Hades").await;

    // Sessions (and the rollup), a private-mode period, a code that was never exchanged, a refresh grace row.
    let reply = server
        .post(
            "/api/v1/sessions:batch",
            json!({ "sessions": [{
                "local_session_id": Uuid::now_v7(),
                "local_game_id": sqlx::query_scalar::<_, Uuid>("SELECT local_game_id FROM device_game_mappings WHERE user_game_id = $1")
                    .bind(user_game).fetch_one(server.pool()).await.unwrap(),
                "started_at": "2026-03-01T10:00:00Z",
                "ended_at": "2026-03-01T11:00:00Z",
                "source": "tracked",
                "visibility": "public",
            }] }),
        )
        .bearer(&tokens.access)
        .send()
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
    let reply = server
        .patch(
            "/api/v1/me/privacy",
            json!({ "default_visibility": "private" }),
        )
        .session(cookie)
        .send()
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
    server.authorize(cookie).await;
    let refreshed = server.refresh(&tokens.refresh).await;
    assert_eq!(refreshed.status, StatusCode::OK, "{}", refreshed.json);
    let tokens = Tokens::from_reply(&refreshed);

    // Saves: two blobs in a snapshot, one blob alone, and an open upload with a temp file.
    let (one, two, alone) = (data(300, 1), data(500, 2), data(200, 3));
    server.upload_all(&tokens.access, &one).await;
    server.upload_all(&tokens.access, &two).await;
    server.upload_all(&tokens.access, &alone).await;
    let reply = server
        .commit(
            &tokens.access,
            user_game,
            snapshots::body(
                Uuid::now_v7(),
                "2026-03-01T12:00:00Z",
                vec![file("a.sav", &one), file("b/c.sav", &two)],
            ),
        )
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
    let reply = server.create(&tokens.access, &data(1000, 4)).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);

    // The admin's unlock of the user's game.
    let username: String = sqlx::query_scalar("SELECT username FROM users WHERE id = $1")
        .bind(user)
        .fetch_one(server.pool())
        .await
        .unwrap();
    let reply = server
        .post(
            &format!("/api/v1/admin/user-games/{user_game}/unlock"),
            json!({ "confirmation": format!("{username}/Hades") }),
        )
        .session(admin)
        .send()
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);

    // What no route here makes yet: the profile picture, an offset, an invite made and one used, an unlock that the user
    // holds as an admin (of Bob's game).
    let bob_game =
        sqlx::query_scalar::<_, Uuid>("SELECT id FROM user_games WHERE user_id = $1 LIMIT 1")
            .bind(bob)
            .fetch_one(server.pool())
            .await
            .unwrap();
    let picture = Uuid::now_v7();
    for (sql, extra) in [
        ("INSERT INTO profile_pictures (id, user_id, source_type, created_at) VALUES ($2, $1, 'png', now())", Some(picture)),
        ("UPDATE users SET profile_picture_id = $2, profile_picture_updated_at = now() WHERE id = $1", Some(picture)),
        ("INSERT INTO imported_offsets (user_id, legacy_key, user_game_id, device_id, seconds, created_at)
          VALUES ($1, gen_random_uuid(), $2, (SELECT id FROM devices WHERE user_id = $1 ORDER BY id LIMIT 1), 600, now())", Some(user_game)),
        ("INSERT INTO invites (id, token_hash, created_by_user_id, role_id, expires_at, created_at)
          VALUES (gen_random_uuid(), md5(random()::text), $1, '00000000-0000-7000-8000-000000000002', now() + interval '1 day', now())", None),
        ("INSERT INTO invites (id, token_hash, created_by_user_id, role_id, expires_at, used_by_user_id, used_at, created_at)
          VALUES (gen_random_uuid(), md5(random()::text), (SELECT id FROM users WHERE email = 'root@example.com'),
                  '00000000-0000-7000-8000-000000000002', now() + interval '1 day', $1, now(), now())", None),
        ("INSERT INTO admin_save_unlocks (id, admin_user_id, user_game_id, expires_at, created_at)
          VALUES (gen_random_uuid(), $1, $2, now() + interval '15 minutes', now())", Some(bob_game)),
    ] {
        let mut query = sqlx::query(sql).bind(user);
        if let Some(extra) = extra {
            query = query.bind(extra);
        }
        query.execute(server.pool()).await.unwrap();
    }
    (tokens, user_game)
}

db_test! {
    async fn the_purge_deletes_every_file_and_row_and_leaves_a_tombstone(pool: PgPool) {
        let server = Server::uploads(pool);
        let (admin_id, admin) = server.admin().await;
        let (bob, bob_tokens) = server.uploader("bob").await;
        let bob_game = server.new_user_game(&bob_tokens.access, "Celeste").await;
        let bob_blob = server.upload_all(&bob_tokens.access, &data(400, 9)).await;
        let bob_key = server.blob_row(bob_blob).await.storage_key;
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let (_, user_game) = fill_every_table(&server, &admin, alice, &cookie, bob).await;

        let reply = server.delete_user(&admin, alice).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        // A live session that outlived the request (normally none can): the purge deletes it too.
        sqlx::query(
            "INSERT INTO live_sessions (id, device_id, user_game_id, user_id, started_at, last_heartbeat_at, visibility)
             SELECT gen_random_uuid(), d.id, $2, $1, now(), now(), 'private' FROM devices d WHERE d.user_id = $1 LIMIT 1",
        )
        .bind(alice).bind(user_game).execute(server.pool()).await.unwrap();

        let ids = owned_ids(&server, alice).await;
        let before = referencing_rows(&server, &ids).await;
        for (reference, count) in &before {
            assert!(*count > 0, "the test made no row of {reference}: {before:?}");
        }
        let keys = server.storage_keys(alice).await;
        let uploads = server.upload_ids(alice).await;
        let (blob_files, temp_files) = server.files().await;
        assert_eq!(keys.len(), 3);
        assert!(keys.is_subset(&blob_files));
        assert!(uploads.iter().any(|id| temp_files.contains(id)));
        let bob_ids = owned_ids(&server, bob).await;
        let mut bob_rows = referencing_rows(&server, &bob_ids).await;
        // The one row of Bob's that goes: the unlock of Bob's game that Alice holds as an admin.
        assert_eq!(bob_rows.remove("admin_save_unlocks.user_game_id"), Some(1));
        let audit_before = server.audit().await.len();

        // Not old enough yet: nothing happens.
        assert_eq!(server.purge().await, deletion::PurgeReport::default());
        assert!(!server.tombstone(alice).await);

        server.backdate_deletion(alice, 31).await;
        assert_eq!(server.purge().await, deletion::PurgeReport { purged: 1, failed: 0 });

        // The files and the rows are gone; Bob's stay.
        let (blob_files, temp_files) = server.files().await;
        assert!(keys.is_disjoint(&blob_files));
        assert!(uploads.is_disjoint(&temp_files));
        assert!(blob_files.contains(&bob_key));
        let after = referencing_rows(&server, &ids).await;
        assert!(after.values().all(|count| *count == 0), "{after:?}");
        let mut bob_after = referencing_rows(&server, &bob_ids).await;
        assert_eq!(bob_after.remove("admin_save_unlocks.user_game_id"), Some(0));
        assert_eq!(bob_after, bob_rows);
        assert!(server.user_count("SELECT count(*) FROM user_games WHERE id = $1", bob_game).await == 1);
        // The redeemed invite stays, without the user; the one the user made is gone.
        assert_eq!(server.count("SELECT count(*) FROM invites WHERE used_at IS NOT NULL AND used_by_user_id IS NULL").await, 1);

        // The tombstone (the CHECK holds, or the update would have failed).
        let row: Tombstone = sqlx::query_as(
            "SELECT email, username, password_hash, display_name, is_active, deleted_at IS NOT NULL, profile_picture_id
             FROM users WHERE id = $1",
        )
        .bind(alice).fetch_one(server.pool()).await.unwrap();
        assert_eq!(row, (None, None, None, None, false, true, None));

        // The audit log keeps every row of the user, and the purge's row has the counts.
        let audit = server.audit().await;
        assert_eq!(audit.len(), audit_before + 1);
        assert!(audit.iter().any(|row| row.action == "user.delete_request" && row.target_id == Some(alice)));
        let purge = audit.last().unwrap();
        assert_eq!(purge.action, "user.purge");
        assert_eq!(purge.actor_user_id, None);
        assert_eq!(purge.target_id, Some(alice));
        let details = purge.details();
        assert_eq!(details["files"], json!({ "blobs": 3, "temps": 1 }));
        assert_eq!(details["user_games"], 1);
        assert_eq!(details["blobs"], 3);
        assert_eq!(details["game_sessions"], 1);
        assert_eq!(details["save_snapshots"], 1);
        assert_eq!(details["save_snapshot_entries"], 2);
        assert_eq!(details["admin_save_unlocks"], 2);
        assert_eq!(details["live_sessions"], 1);
        assert_eq!(details["invites"], 1);
        assert_eq!(details["invites_redeemed"], 1);
        assert_eq!(details["user_roles"], 1);
        assert_eq!(details["profile_pictures"], 1);
        assert!(!purge.details.contains("alice"), "{}", purge.details);

        // The email and the username are free again.
        let reply = server
            .post("/api/v1/admin/users", json!({ "email": "alice@example.com", "username": "Alice", "password": PASSWORD, "role": "user" }))
            .session(&admin)
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        assert_ne!(reply.json["id"], json!(alice));

        // A second run finds nothing.
        assert_eq!(server.purge().await, deletion::PurgeReport::default());
        assert!(server.active(admin_id).await);
    }
}

db_test! {
    async fn a_cancel_before_the_purge_keeps_the_user(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, admin) = server.admin().await;
        let (alice, tokens) = server.uploader("alice").await;
        let blob = server.upload_all(&tokens.access, &data(100, 1)).await;
        let key = server.blob_row(blob).await.storage_key;
        assert_eq!(server.delete_user(&admin, alice).await.status, StatusCode::OK);
        // A day before the purge is due (once it is due, the cancel is refused: `a_cancel_is_refused_once_the_purge_is_due`).
        let days = i64::from(server.state.config().trash_retention_days) - 1;
        server.backdate_deletion(alice, days).await;
        assert_eq!(server.cancel_deletion(&admin, alice).await.status, StatusCode::OK);

        // Not even a run a week later purges the user.
        let later = OffsetDateTime::now_utc() + Duration::days(7);
        let report = deletion::purge_due(
            server.pool(),
            server.state.blobs().as_ref(),
            server.state.pictures(),
            server.state.config().trash_retention_days,
            later,
        )
        .await
        .unwrap();
        assert_eq!(report, deletion::PurgeReport::default());
        assert!(!server.tombstone(alice).await);
        assert!(server.active(alice).await);
        assert!(server.files().await.0.contains(&key));
        assert_eq!(server.blob_content(blob).await, data(100, 1));

        // The purge's own check under the row lock: a user who is not due is left alone.
        let mut tx = server.pool().begin().await.unwrap();
        assert!(!deletion::lock_due(&mut tx, alice, OffsetDateTime::now_utc()).await.unwrap());
    }
}

db_test! {
    async fn a_purge_that_failed_after_the_files_ends_at_the_next_run(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, admin) = server.admin().await;
        let (alice, tokens) = server.uploader("alice").await;
        server.upload_all(&tokens.access, &data(100, 1)).await;
        let open = server.create(&tokens.access, &data(100, 2)).await;
        assert_eq!(open.status, StatusCode::CREATED);
        let keys = server.storage_keys(alice).await;
        let uploads = server.upload_ids(alice).await;
        assert_eq!(server.delete_user(&admin, alice).await.status, StatusCode::OK);
        server.backdate_deletion(alice, 31).await;

        // The first run: the files go, then the transaction fails (here: rolled back).
        let cutoff = OffsetDateTime::now_utc() - Duration::days(30);
        let mut tx = server.pool().begin().await.unwrap();
        assert!(deletion::lock_due(&mut tx, alice, cutoff).await.unwrap());
        let files = deletion::delete_files(&mut tx, server.state.blobs().as_ref(), alice).await.unwrap();
        assert_eq!(files, deletion::DeletedFiles { blobs: 1, temps: 1 });
        tx.rollback().await.unwrap();
        let (blob_files, temp_files) = server.files().await;
        assert!(keys.is_disjoint(&blob_files) && uploads.is_disjoint(&temp_files));
        assert_eq!(server.user_count("SELECT count(*) FROM blobs WHERE user_id = $1", alice).await, 1);
        assert!(!server.tombstone(alice).await);

        // The next run deletes the rest; the missing files are no error.
        assert_eq!(server.purge().await, deletion::PurgeReport { purged: 1, failed: 0 });
        assert!(server.tombstone(alice).await);
        assert_eq!(server.user_count("SELECT count(*) FROM blobs WHERE user_id = $1", alice).await, 0);
        let purge = server.audit().await.pop().unwrap();
        assert_eq!(purge.details()["files"], json!({ "blobs": 0, "temps": 0 }));
        assert_eq!(purge.details()["blobs"], 1);
    }
}

db_test! {
    async fn the_purge_job_runs_on_one_replica_at_a_time(pool: PgPool) {
        let server = Server::new(pool);
        let (_, admin) = server.admin().await;
        let (alice, _) = server.logged_in("alice@example.com", "alice").await;
        assert_eq!(server.delete_user(&admin, alice).await.status, StatusCode::OK);
        server.backdate_deletion(alice, 31).await;
        let run = || jobs::run_once(server.pool(), &jobs::USER_PURGE, || async { server.purge().await; Ok(()) });

        // Another replica holds the lock: this run skips.
        let mut holder = server.pool().acquire().await.unwrap();
        let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(jobs::USER_PURGE.lock_key).fetch_one(&mut *holder).await.unwrap();
        assert!(locked);
        assert_eq!(run().await.unwrap(), None);
        assert!(!server.tombstone(alice).await);

        sqlx::query("SELECT pg_advisory_unlock($1)").bind(jobs::USER_PURGE.lock_key).execute(&mut *holder).await.unwrap();
        assert_eq!(run().await.unwrap(), Some(()));
        assert!(server.tombstone(alice).await);
        assert_eq!(jobs::USER_PURGE.interval, std::time::Duration::from_secs(3600));
        assert_eq!(jobs::USER_PURGE.first_delay, std::time::Duration::from_secs(600));
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Tombstones

db_test! {
    async fn a_tombstone_is_in_no_list_and_not_found_on_every_route(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, admin) = server.admin().await;
        let (alice, _) = server.logged_in("alice@example.com", "alice").await;
        let (bob, _) = server.logged_in("bob@example.com", "bob").await;
        assert_eq!(server.delete_user(&admin, alice).await.status, StatusCode::OK);
        assert_eq!(server.delete_user(&admin, bob).await.status, StatusCode::OK);

        // Pending: still in the list and in the storage overview.
        let storage = server.get("/api/v1/admin/storage").session(&admin).send().await;
        assert!(storage.json["users"].as_array().unwrap().iter().any(|u| u["user_id"] == json!(alice)));

        server.backdate_deletion(alice, 31).await;
        assert_eq!(server.purge().await.purged, 1);

        let list = server.get("/api/v1/admin/users").session(&admin).send().await;
        assert_eq!(list.status, StatusCode::OK, "{}", list.json);
        let ids: Vec<&Value> = list.json.as_array().unwrap().iter().map(|u| &u["id"]).collect();
        assert!(!ids.contains(&&json!(alice)));
        assert!(ids.contains(&&json!(bob)));
        let storage = server.get("/api/v1/admin/storage").session(&admin).send().await;
        assert_eq!(storage.status, StatusCode::OK, "{}", storage.json);
        let ids: Vec<&Value> = storage.json["users"].as_array().unwrap().iter().map(|u| &u["user_id"]).collect();
        assert!(!ids.contains(&&json!(alice)));
        assert!(ids.contains(&&json!(bob)));
        // The invites list survives a tombstone too.
        assert_eq!(server.get("/api/v1/admin/invites").session(&admin).send().await.status, StatusCode::OK);

        let routes: Vec<(Method, String, Option<Value>)> = vec![
            (Method::PATCH, user_uri(alice), Some(json!({ "display_name": "x" }))),
            (Method::PATCH, user_uri(alice), Some(json!({ "is_active": true }))),
            (Method::DELETE, user_uri(alice), None),
            (Method::POST, cancel_uri(alice), Some(json!({}))),
            (Method::PUT, format!("/api/v1/admin/users/{alice}/roles"), Some(json!({ "roles": ["user"] }))),
            (Method::POST, format!("/api/v1/admin/users/{alice}/password-reset"), Some(json!({ "temporary_password": "temporary password 1" }))),
            (Method::PUT, format!("/api/v1/admin/users/{alice}/quota"), Some(json!({ "quota_bytes": 1000 }))),
            (Method::GET, format!("/api/v1/admin/users/{alice}/user-games"), None),
        ];
        let audit = server.audit().await.len();
        for (method, uri, body) in routes {
            let mut call = server.call(method.clone(), &uri).session(&admin);
            if let Some(body) = body {
                call = call.json(body);
            }
            let reply = call.send().await;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{method} {uri}: {}", reply.json);
            assert_eq!(reply.code(), "not_found", "{method} {uri}");
        }
        assert_eq!(server.audit().await.len(), audit);
        assert!(server.tombstone(alice).await);

        // The CLI does not know it, by the old email or username.
        let mut conn = server.pool().acquire().await.unwrap();
        assert!(reset_password::find_user(&mut conn, "alice@example.com").await.unwrap().is_none());
        assert!(reset_password::find_user(&mut conn, "alice").await.unwrap().is_none());
        drop(conn);
        let reset = reset_password::reset(server.pool(), server.state.hasher(), "alice").await;
        assert!(matches!(reset, Err(ResetError::UnknownUser)), "{reset:?}");
        // A pending user is still known.
        let mut conn = server.pool().acquire().await.unwrap();
        assert!(reset_password::find_user(&mut conn, "bob").await.unwrap().is_some());
    }
}
