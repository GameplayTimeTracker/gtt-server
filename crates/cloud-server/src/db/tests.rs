//! Tests of the schema and the startup step. They need a running Postgres: see [`crate::testing`].

use std::collections::BTreeSet;

use sqlx::{Connection, PgConnection, PgPool, postgres::PgConnectOptions};
use uuid::Uuid;

use super::*;
use crate::testing::{config, db_test, hasher};

const ALL_PERMISSIONS: [&str; 7] = [
    "users.manage",
    "server.settings",
    "audit.read",
    "catalog.merge",
    "stats.view_public",
    "files.read_any",
    "storage.view",
];

async fn insert_user(pool: &PgPool, email: &str, username: &str) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO users (id, email, username, password_hash, created_at) VALUES ($1, $2, $3, 'x', now())",
    )
    .bind(id)
    .bind(email)
    .bind(username)
    .execute(pool)
    .await?;
    Ok(id)
}

/// The constraint that a unique violation names, or a panic for any other result.
fn unique_violation(result: Result<Uuid, sqlx::Error>) -> String {
    let error = result.expect_err("the insert should fail");
    let db_error = error.as_database_error().expect("a database error");
    assert!(db_error.is_unique_violation(), "{error}");
    db_error.constraint().expect("a constraint name").to_owned()
}

async fn permissions_of(pool: &PgPool, role: &str) -> BTreeSet<String> {
    sqlx::query_scalar(
        "SELECT p.name FROM role_permissions rp
         JOIN roles r ON r.id = rp.role_id
         JOIN permissions p ON p.id = rp.permission_id
         WHERE r.name = $1",
    )
    .bind(role)
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .collect()
}

db_test! {
    async fn migrations_seed_the_roles_and_their_permissions(pool: PgPool) {
        let roles: Vec<(Uuid, String)> = sqlx::query_as("SELECT id, name FROM roles ORDER BY name")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(
            roles,
            [(ADMIN_ROLE_ID, "admin".to_owned()), (USER_ROLE_ID, "user".to_owned())]
        );

        let permissions: BTreeSet<String> = sqlx::query_scalar("SELECT name FROM permissions")
            .fetch_all(&pool)
            .await
            .unwrap()
            .into_iter()
            .collect();
        let all: BTreeSet<String> = ALL_PERMISSIONS.iter().map(|&p| p.to_owned()).collect();
        assert_eq!(permissions, all);

        assert_eq!(permissions_of(&pool, "admin").await, all);
        assert_eq!(
            permissions_of(&pool, "user").await,
            BTreeSet::from(["stats.view_public".to_owned()])
        );
    }
}

db_test! {
    /// Every `Permission` marker type names a seeded permission, and every seeded permission has a marker.
    async fn permission_markers_match_the_seeded_permissions(pool: PgPool) {
        let seeded: BTreeSet<String> = sqlx::query_scalar("SELECT name FROM permissions")
            .fetch_all(&pool)
            .await
            .unwrap()
            .into_iter()
            .collect();
        let markers: BTreeSet<String> = crate::auth::extract::ALL_PERMISSION_NAMES
            .iter()
            .map(|&name| name.to_owned())
            .collect();
        assert_eq!(markers, seeded);
    }
}

db_test! {
    async fn the_audit_log_takes_inserts_and_refuses_every_change(pool: PgPool) {
        let insert = "INSERT INTO audit_log (id, action, created_at) VALUES ($1, 'user.create', now())";
        let id = Uuid::now_v7();
        sqlx::query(insert).bind(id).execute(&pool).await.unwrap();

        for statement in [
            "UPDATE audit_log SET action = 'changed'",
            "DELETE FROM audit_log",
            "TRUNCATE audit_log",
        ] {
            let error = sqlx::query(statement).execute(&pool).await.expect_err(statement);
            let db_error = error.as_database_error().expect("a database error");
            assert_eq!(db_error.code().as_deref(), Some("42501"), "{statement}: {error}");
            assert!(db_error.message().contains("append-only"), "{statement}: {error}");
        }

        // The row is unchanged, and the next insert still works.
        let action: String = sqlx::query_scalar("SELECT action FROM audit_log WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(action, "user.create");
        sqlx::query(insert).bind(Uuid::now_v7()).execute(&pool).await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 2);
    }
}

db_test! {
    async fn usernames_are_unique_after_nfkc_and_lower_case(pool: PgPool) {
        insert_user(&pool, "a@example.com", "admin").await.unwrap();

        for (n, taken) in ["Admin", "ADMIN", "ａｄｍｉｎ", "ＡＤＭＩＮ"].into_iter().enumerate() {
            let result = insert_user(&pool, &format!("b{n}@example.com"), taken).await;
            assert_eq!(unique_violation(result), "users_username_key", "{taken}");
        }

        // Different names are fine.
        insert_user(&pool, "c@example.com", "admin2").await.unwrap();
        insert_user(&pool, "d@example.com", "ádmin").await.unwrap();
    }
}

db_test! {
    async fn emails_are_unique(pool: PgPool) {
        insert_user(&pool, "same@example.com", "first").await.unwrap();
        let result = insert_user(&pool, "same@example.com", "second").await;
        assert_eq!(unique_violation(result), "users_email_key");
    }
}

db_test! {
    async fn check_constraints_refuse_unknown_values(pool: PgPool) {
        let user = insert_user(&pool, "a@example.com", "alice").await.unwrap();

        let visibility = sqlx::query("UPDATE users SET default_visibility = 'friends' WHERE id = $1")
            .bind(user)
            .execute(&pool)
            .await;
        assert!(visibility.is_err(), "default_visibility accepted 'friends'");

        let device = Uuid::now_v7();
        sqlx::query("INSERT INTO devices (id, user_id, name, created_at) VALUES ($1, $2, 'PC', now())")
            .bind(device)
            .bind(user)
            .execute(&pool)
            .await
            .unwrap();

        let session = "INSERT INTO auth_sessions (id, user_id, device_id, session_type, expires_at, created_at)
                       VALUES ($1, $2, $3, $4, now() + interval '30 days', now())";
        // An unknown type, a web session with a device, a device session without one (M6), and a device session whose
        // device does not exist (the M6 foreign key).
        for (session_type, device) in [
            ("api", None),
            ("web", Some(device)),
            ("device", None),
            ("device", Some(Uuid::now_v7())),
        ] {
            let result = sqlx::query(session)
                .bind(Uuid::now_v7())
                .bind(user)
                .bind(device)
                .bind(session_type)
                .execute(&pool)
                .await;
            assert!(result.is_err(), "accepted a {session_type} session with device {device:?}");
        }
        // A web session without a device, and a device session with its device.
        for (session_type, device) in [("web", None), ("device", Some(device))] {
            sqlx::query(session)
                .bind(Uuid::now_v7())
                .bind(user)
                .bind(device)
                .bind(session_type)
                .execute(&pool)
                .await
                .unwrap();
        }
    }
}

db_test! {
    migrations = false;
    /// Two replicas start at once: both succeed, the migrations run once, and the lock is free afterwards.
    async fn prepare_runs_safely_twice_at_once(pool: PgPool) {
        let (config, hasher) = (config(), hasher(2));
        let (first, second) = tokio::join!(
            prepare(&pool, &config, &hasher),
            prepare(&pool, &config, &hasher)
        );
        // No user and no env bootstrap: each start stores and logs its own setup token.
        for outcome in [first.unwrap(), second.unwrap()] {
            assert!(matches!(outcome, StartupOutcome::SetupTokenIssued { .. }), "{outcome:?}");
        }

        let applied: i64 = sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations WHERE success")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(applied, i64::try_from(MIGRATOR.iter().count()).unwrap());
        let roles: i64 = sqlx::query_scalar("SELECT count(*) FROM roles")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(roles, 2);

        // Another session can take the startup lock, so neither call left it held.
        let options = PgConnectOptions::clone(&pool.connect_options());
        let mut conn = PgConnection::connect_with(&options).await.unwrap();
        let free: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(STARTUP_LOCK_KEY)
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert!(free);
        conn.close().await.unwrap();

        // A later start finds nothing to do.
        prepare(&pool, &config, &hasher).await.unwrap();
    }
}

db_test! {
    async fn a_superuser_role_is_warned_about_and_a_plain_role_is_not(pool: PgPool) {
        let mut conn = pool.acquire().await.unwrap();
        let superuser: bool =
            sqlx::query_scalar("SELECT rolsuper FROM pg_roles WHERE rolname = current_user")
                .fetch_one(&mut *conn)
                .await
                .unwrap();
        let log = crate::testing::LogCapture::start();
        assert_eq!(warn_if_superuser(&mut conn).await.unwrap(), superuser);
        assert_eq!(log.text().contains("the database role is a superuser"), superuser);

        // A plain role, for this connection only. Role names are cluster-wide, so the name is unique.
        if superuser {
            let role = format!("gtt_plain_{}", Uuid::now_v7().simple());
            sqlx::query(sqlx::AssertSqlSafe(format!("CREATE ROLE {role} NOLOGIN"))).execute(&mut *conn).await.unwrap();
            sqlx::query(sqlx::AssertSqlSafe(format!("SET ROLE {role}"))).execute(&mut *conn).await.unwrap();
            let log = crate::testing::LogCapture::start();
            assert!(!warn_if_superuser(&mut conn).await.unwrap());
            assert!(!log.text().contains("superuser"), "{}", log.text());
            sqlx::query("RESET ROLE").execute(&mut *conn).await.unwrap();
            sqlx::query(sqlx::AssertSqlSafe(format!("DROP ROLE {role}"))).execute(&mut *conn).await.unwrap();
        }
    }
}

db_test! {
    /// Postgres does not index foreign keys on its own: every foreign key's columns lead some index.
    async fn every_foreign_key_is_indexed(pool: PgPool) {
        let missing: Vec<(String, String)> = sqlx::query_as(
            "SELECT c.conrelid::regclass::text, c.conname::text
             FROM pg_constraint c
             WHERE c.contype = 'f'
               AND NOT EXISTS (
                   SELECT 1 FROM pg_index i
                   WHERE i.indrelid = c.conrelid
                     AND (string_to_array(i.indkey::text, ' ')::int2[])[1:cardinality(c.conkey)] = c.conkey
               )
             ORDER BY 1, 2",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert!(missing.is_empty(), "foreign keys without an index: {missing:?}");
    }
}

db_test! {
    /// The M6 tables refuse rows that the server's own checks would never write.
    async fn m6_check_constraints_refuse_bad_rows(pool: PgPool) {
        let user = insert_user(&pool, "a@example.com", "alice").await.unwrap();
        let device = Uuid::now_v7();
        sqlx::query("INSERT INTO devices (id, user_id, name, created_at) VALUES ($1, $2, 'PC', now())")
            .bind(device)
            .bind(user)
            .execute(&pool)
            .await
            .unwrap();
        let user_game = Uuid::now_v7();
        sqlx::query("INSERT INTO user_games (id, user_id, display_name, created_at) VALUES ($1, $2, 'Game', now())")
            .bind(user_game)
            .bind(user)
            .execute(&pool)
            .await
            .unwrap();

        let refused = [
            "INSERT INTO devices (id, user_id, name, created_at) VALUES (gen_random_uuid(), $1, '', now())",
            "INSERT INTO devices (id, user_id, name, platform, created_at) VALUES (gen_random_uuid(), $1, 'x', 'macos', now())",
            "INSERT INTO devices (id, user_id, name, client_version, created_at)
             VALUES (gen_random_uuid(), $1, 'x', repeat('1', 33), now())",
            "INSERT INTO devices (id, user_id, name, created_at) VALUES (gen_random_uuid(), $1, repeat('a', 65), now())",
            "INSERT INTO user_games (id, user_id, display_name, auto_keep_rule, created_at)
             VALUES (gen_random_uuid(), $1, 'G', 'xor', now())",
            "INSERT INTO user_games (id, user_id, display_name, created_at) VALUES (gen_random_uuid(), $1, '', now())",
        ];
        for sql in refused {
            assert!(sqlx::query(sql).bind(user).execute(&pool).await.is_err(), "{sql}");
        }

        let session = "INSERT INTO game_sessions
                (id, user_id, user_game_id, device_id, local_session_id, started_at, ended_at, source, visibility, created_at)
             VALUES (gen_random_uuid(), $1, $2, $3, gen_random_uuid(), $4::timestamptz, $5::timestamptz, $6, $7, now())";
        for (started, ended, source, visibility) in [
            ("2026-01-01T10:00:00Z", "2026-01-01T10:00:00Z", "tracked", "public"),
            ("2026-01-01T10:00:00Z", "2026-01-01T09:00:00Z", "tracked", "public"),
            ("2026-01-01T10:00:00Z", "2026-01-08T10:00:01Z", "tracked", "public"),
            ("1999-12-31T23:00:00Z", "1999-12-31T23:30:00Z", "tracked", "public"),
            ("2026-01-01T10:00:00Z", "2026-01-01T11:00:00Z", "live", "public"),
            ("2026-01-01T10:00:00Z", "2026-01-01T11:00:00Z", "tracked", "friends"),
        ] {
            let result = sqlx::query(session)
                .bind(user).bind(user_game).bind(device)
                .bind(started).bind(ended).bind(source).bind(visibility)
                .execute(&pool)
                .await;
            assert!(result.is_err(), "{started} {ended} {source} {visibility}");
        }
        sqlx::query(session)
            .bind(user).bind(user_game).bind(device)
            .bind("2026-01-01T10:00:00Z").bind("2026-01-08T10:00:00Z").bind("imported").bind("private")
            .execute(&pool)
            .await
            .unwrap();

        let offset = "INSERT INTO imported_offsets (user_id, legacy_key, user_game_id, device_id, seconds, created_at)
                      VALUES ($1, gen_random_uuid(), $2, $3, $4, now())";
        for (seconds, ok) in [(-1_i64, false), (360_000_001, false), (0, true), (360_000_000, true)] {
            let result = sqlx::query(offset)
                .bind(user).bind(user_game).bind(device).bind(seconds)
                .execute(&pool)
                .await;
            assert_eq!(result.is_ok(), ok, "{seconds}");
        }

        // One live user game per identified game and user; a deleted one does not count.
        let game = Uuid::now_v7();
        sqlx::query("INSERT INTO games (id, name, created_at) VALUES ($1, 'Game', now())")
            .bind(game)
            .execute(&pool)
            .await
            .unwrap();
        let identified = "INSERT INTO user_games (id, user_id, game_id, display_name, deleted_at, created_at)
                          VALUES (gen_random_uuid(), $1, $2, 'G', $3, now())";
        let deleted: Option<time::OffsetDateTime> = Some(time::OffsetDateTime::now_utc());
        sqlx::query(identified).bind(user).bind(game).bind(deleted).execute(&pool).await.unwrap();
        sqlx::query(identified).bind(user).bind(game).bind(None::<time::OffsetDateTime>).execute(&pool).await.unwrap();
        assert!(
            sqlx::query(identified).bind(user).bind(game).bind(None::<time::OffsetDateTime>).execute(&pool).await.is_err()
        );

        // An SGDB ID is a positive decimal integer.
        let external = "INSERT INTO game_external_ids (id, game_id, provider, external_id) VALUES (gen_random_uuid(), $1, $2, $3)";
        for (provider, id) in [("sgdb", "0"), ("sgdb", "12a"), ("sgdb", "-5"), ("steam", "570")] {
            assert!(sqlx::query(external).bind(game).bind(provider).bind(id).execute(&pool).await.is_err(), "{provider} {id}");
        }
        sqlx::query(external).bind(game).bind("sgdb").bind("5254").execute(&pool).await.unwrap();
    }
}

/// The SQLSTATE of a failed statement, or a panic if it succeeded.
fn sqlstate<T: std::fmt::Debug>(result: Result<T, sqlx::Error>, what: &str) -> String {
    let error = result.expect_err(what);
    let db_error = error
        .as_database_error()
        .unwrap_or_else(|| panic!("{what}: not a database error: {error}"));
    db_error
        .code()
        .unwrap_or_else(|| panic!("{what}: no SQLSTATE: {error}"))
        .into_owned()
}

const CHECK_VIOLATION: &str = "23514";
const FOREIGN_KEY_VIOLATION: &str = "23503";
const UNIQUE_VIOLATION: &str = "23505";
const NOT_NULL_VIOLATION: &str = "23502";

/// A lower-case hex SHA-256 made from one digit.
fn hash(digit: char) -> String {
    std::iter::repeat_n(digit, 64).collect()
}

/// A user with a device and a user game, for the S1 tests.
async fn user_device_game(pool: &PgPool) -> (Uuid, Uuid, Uuid) {
    let user = insert_user(pool, "a@example.com", "alice").await.unwrap();
    let device = Uuid::now_v7();
    sqlx::query("INSERT INTO devices (id, user_id, name, created_at) VALUES ($1, $2, 'PC', now())")
        .bind(device)
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
    let user_game = Uuid::now_v7();
    sqlx::query("INSERT INTO user_games (id, user_id, display_name, created_at) VALUES ($1, $2, 'Game', now())")
        .bind(user_game)
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
    (user, device, user_game)
}

async fn insert_blob(pool: &PgPool, user: Uuid, sha256: &str) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO blobs (id, user_id, sha256, size, storage_key, created_at)
         VALUES ($1, $2, $3, 10, gen_random_uuid(), now())",
    )
    .bind(id)
    .bind(user)
    .bind(sha256)
    .execute(pool)
    .await?;
    Ok(id)
}

async fn insert_snapshot(
    pool: &PgPool,
    (user, device, user_game): (Uuid, Uuid, Uuid),
    trigger: &str,
) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO save_snapshots
             (id, user_id, user_game_id, device_id, client_snapshot_id, trigger, file_count, total_size,
              client_created_at, created_at)
         VALUES ($1, $2, $3, $4, gen_random_uuid(), $5, 1, 10, now(), now())",
    )
    .bind(id)
    .bind(user)
    .bind(user_game)
    .bind(device)
    .bind(trigger)
    .execute(pool)
    .await?;
    Ok(id)
}

async fn insert_entry(
    pool: &PgPool,
    snapshot: Uuid,
    path: &str,
    blob: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO save_snapshot_entries (snapshot_id, path, blob_id, mtime) VALUES ($1, $2, $3, now())")
        .bind(snapshot)
        .bind(path)
        .bind(blob)
        .execute(pool)
        .await
        .map(drop)
}

db_test! {
    migrations = false;
    /// The S1 migration on a database with M5 and M6 data: a missing quota becomes 10 GiB, an explicit one stays
    /// (ADR 0061). The other DB tests run every migration on an empty database.
    async fn s1_migration_gives_users_without_a_quota_10_gib(pool: PgPool) {
        MIGRATOR.run_to(2, &pool).await.unwrap();
        let (unlimited, device, user_game) = user_device_game(&pool).await;
        sqlx::query(
            "INSERT INTO game_sessions
                 (id, user_id, user_game_id, device_id, local_session_id, started_at, ended_at, created_at)
             VALUES (gen_random_uuid(), $1, $2, $3, gen_random_uuid(), now() - interval '1 hour', now(), now())",
        )
        .bind(unlimited)
        .bind(user_game)
        .bind(device)
        .execute(&pool)
        .await
        .unwrap();
        let mut explicit = Vec::new();
        for (n, quota) in [0_i64, 5 << 30, 20 << 30].into_iter().enumerate() {
            let user = insert_user(&pool, &format!("q{n}@example.com"), &format!("quota{n}")).await.unwrap();
            sqlx::query("UPDATE users SET storage_quota_bytes = $1 WHERE id = $2")
                .bind(quota)
                .bind(user)
                .execute(&pool)
                .await
                .unwrap();
            explicit.push((user, quota));
        }

        MIGRATOR.run(&pool).await.unwrap();

        let quota_of = async |user: Uuid| -> Option<i64> {
            sqlx::query_scalar("SELECT storage_quota_bytes FROM users WHERE id = $1")
                .bind(user)
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        assert_eq!(quota_of(unlimited).await, Some(10_737_418_240));
        for (user, quota) in explicit {
            assert_eq!(quota_of(user).await, Some(quota));
        }
        let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM game_sessions")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(sessions, 1);
    }
}

db_test! {
    /// The S1 tables refuse rows that the server's own checks would never write.
    async fn s1_check_constraints_refuse_bad_rows(pool: PgPool) {
        let ids @ (user, device, user_game) = user_device_game(&pool).await;

        // Blobs: a lower-case hex hash, one blob per hash and user, a size not below 0.
        let blob = insert_blob(&pool, user, &hash('a')).await.unwrap();
        for bad in [hash('A'), "a".repeat(63), format!("{}g", "a".repeat(63))] {
            assert_eq!(sqlstate(insert_blob(&pool, user, &bad).await, &bad), CHECK_VIOLATION, "{bad}");
        }
        let duplicate = insert_blob(&pool, user, &hash('a')).await;
        assert_eq!(unique_violation(duplicate), "blobs_user_id_sha256_key");
        let other = insert_user(&pool, "b@example.com", "bob").await.unwrap();
        insert_blob(&pool, other, &hash('a')).await.unwrap();
        let negative = sqlx::query(
            "INSERT INTO blobs (id, user_id, sha256, size, storage_key, created_at)
             VALUES (gen_random_uuid(), $1, $2, -1, gen_random_uuid(), now())",
        )
        .bind(user)
        .bind(hash('b'))
        .execute(&pool)
        .await;
        assert_eq!(sqlstate(negative, "size -1"), CHECK_VIOLATION);

        // Snapshots: the trigger values, the earliest time, sizes, and a device snapshot has its idempotency key.
        for trigger in ["auto", "manual", "pre_restore", "cloud_restore"] {
            insert_snapshot(&pool, ids, trigger).await.unwrap();
        }
        assert_eq!(sqlstate(insert_snapshot(&pool, ids, "restore").await, "restore"), CHECK_VIOLATION);
        let snapshot = "INSERT INTO save_snapshots
                (id, user_id, user_game_id, device_id, client_snapshot_id, trigger, file_count, total_size,
                 client_created_at, created_at)
             VALUES (gen_random_uuid(), $1, $2, $3, $4, 'auto', $5, $6, $7::timestamptz, now())";
        let key = Some(Uuid::now_v7());
        for (device, key, files, size, created) in [
            (Some(device), key, -1, 0_i64, "2026-01-01T00:00:00Z"),
            (Some(device), key, 0, -1, "2026-01-01T00:00:00Z"),
            (Some(device), key, 0, 0, "1999-12-31T23:59:59Z"),
            (Some(device), None, 0, 0, "2026-01-01T00:00:00Z"),
        ] {
            let result = sqlx::query(snapshot)
                .bind(user).bind(user_game).bind(device).bind(key).bind(files).bind(size).bind(created)
                .execute(&pool)
                .await;
            assert_eq!(sqlstate(result, created), CHECK_VIOLATION, "{device:?} {key:?} {files} {size} {created}");
        }
        // An empty snapshot from 2000-01-01 is fine; the same key again on the same device is not.
        let insert = async |device: Option<Uuid>, key: Option<Uuid>| {
            sqlx::query(snapshot)
                .bind(user).bind(user_game).bind(device).bind(key).bind(0).bind(0_i64).bind("2000-01-01T00:00:00Z")
                .execute(&pool)
                .await
        };
        insert(Some(device), key).await.unwrap();
        assert_eq!(sqlstate(insert(Some(device), key).await, "the same key"), UNIQUE_VIOLATION);
        // Without a device (made on the server), the key is optional.
        insert(None, None).await.unwrap();

        // Entries: a path of 1 to 1 024 bytes, counted in bytes, not characters.
        let snapshot = insert_snapshot(&pool, ids, "manual").await.unwrap();
        for path in ["a".to_owned(), "a".repeat(1024), format!("{}é", "a".repeat(1022))] {
            insert_entry(&pool, snapshot, &path, blob).await.unwrap();
        }
        for path in [String::new(), "a".repeat(1025), format!("{}é", "a".repeat(1023))] {
            let result = insert_entry(&pool, snapshot, &path, blob).await;
            assert_eq!(sqlstate(result, "path"), CHECK_VIOLATION, "{} bytes", path.len());
        }
        let result = insert_entry(&pool, snapshot, "a", blob).await;
        assert_eq!(sqlstate(result, "the same path"), UNIQUE_VIOLATION);
        let result = insert_entry(&pool, snapshot, "b", Uuid::now_v7()).await;
        assert_eq!(sqlstate(result, "a missing blob"), FOREIGN_KEY_VIOLATION);

        // Uploads: the status values, a lower-case hex hash, 0 <= received_size <= expected_size, and a completed
        // upload has its blob.
        let upload = "INSERT INTO upload_sessions
                (id, user_id, device_id, expected_size, expected_sha256, received_size, hash_state, status, blob_id,
                 expires_at, created_at)
             VALUES (gen_random_uuid(), $1, $2, $3, $4, $5, '\\x00', $6, $7, now() + interval '24 hours', now())";
        let none = None::<Uuid>;
        for (expected, sha256, received, status, blob_id) in [
            (10_i64, hash('c'), 11_i64, "open", none),
            (10, hash('c'), -1, "open", none),
            (-1, hash('c'), 0, "open", none),
            (10, hash('C'), 0, "open", none),
            (10, hash('c'), 0, "paused", none),
            (10, hash('c'), 10, "completed", none),
        ] {
            let result = sqlx::query(upload)
                .bind(user).bind(device).bind(expected).bind(&sha256).bind(received).bind(status).bind(blob_id)
                .execute(&pool)
                .await;
            assert_eq!(sqlstate(result, status), CHECK_VIOLATION, "{expected} {sha256} {received} {status}");
        }
        for (expected, received, status, blob_id) in [
            (10_i64, 0_i64, "open", none),
            (10, 10, "open", none),
            (0, 0, "open", none),
            (10, 10, "completed", Some(blob)),
            (10, 4, "failed", none),
            (10, 4, "expired", none),
        ] {
            sqlx::query(upload)
                .bind(user).bind(device).bind(expected).bind(hash('a')).bind(received).bind(status).bind(blob_id)
                .execute(&pool)
                .await
                .unwrap_or_else(|error| panic!("{expected} {received} {status}: {error}"));
        }
    }
}

db_test! {
    /// A snapshot's entries go with it; a blob that something references cannot be deleted (ADR 0062).
    async fn s1_foreign_keys_cascade_to_entries_and_guard_blobs(pool: PgPool) {
        let ids @ (user, device, _) = user_device_game(&pool).await;
        let blob = insert_blob(&pool, user, &hash('a')).await.unwrap();
        let first = insert_snapshot(&pool, ids, "auto").await.unwrap();
        let second = insert_snapshot(&pool, ids, "auto").await.unwrap();
        for snapshot in [first, second] {
            insert_entry(&pool, snapshot, "save.dat", blob).await.unwrap();
            insert_entry(&pool, snapshot, "dir/other.dat", blob).await.unwrap();
        }
        let entries = async || -> i64 {
            sqlx::query_scalar("SELECT count(*) FROM save_snapshot_entries")
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        let delete_blob = async || sqlx::query("DELETE FROM blobs WHERE id = $1").bind(blob).execute(&pool).await;

        assert_eq!(sqlstate(delete_blob().await, "a referenced blob"), FOREIGN_KEY_VIOLATION);

        sqlx::query("DELETE FROM save_snapshots WHERE id = $1").bind(first).execute(&pool).await.unwrap();
        assert_eq!(entries().await, 2);
        sqlx::query("DELETE FROM save_snapshots WHERE id = $1").bind(second).execute(&pool).await.unwrap();
        assert_eq!(entries().await, 0);

        // A completed upload guards a blob too.
        sqlx::query(
            "INSERT INTO upload_sessions
                 (id, user_id, device_id, expected_size, expected_sha256, received_size, hash_state, status, blob_id,
                  expires_at, created_at)
             VALUES (gen_random_uuid(), $1, $2, 10, $3, 10, '\\x00', 'completed', $4, now(), now())",
        )
        .bind(user)
        .bind(device)
        .bind(hash('a'))
        .bind(blob)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(sqlstate(delete_blob().await, "an upload's blob"), FOREIGN_KEY_VIOLATION);
        sqlx::query("DELETE FROM upload_sessions").execute(&pool).await.unwrap();
        delete_blob().await.unwrap();

        // An admin unlock needs a real admin and user game.
        let unlock = sqlx::query(
            "INSERT INTO admin_save_unlocks (id, admin_user_id, user_game_id, expires_at, created_at)
             VALUES (gen_random_uuid(), $1, $2, now() + interval '15 minutes', now())",
        )
        .bind(user)
        .bind(Uuid::now_v7())
        .execute(&pool)
        .await;
        assert_eq!(sqlstate(unlock, "a missing user game"), FOREIGN_KEY_VIOLATION);
    }
}

db_test! {
    /// The S2 migration (0004): the tombstone rule of `users`, and the M8 tables refuse rows that the server's own
    /// code would never write (ADR 0056, 0073, 0074).
    async fn s2_check_constraints_refuse_bad_rows(pool: PgPool) {
        let (user, device, user_game) = user_device_game(&pool).await;

        // Users: the login columns are NULL exactly when `deleted_at` is set.
        let tombstone = "INSERT INTO users (id, email, username, password_hash, deleted_at, created_at)
                         VALUES (gen_random_uuid(), $1, $2, $3, $4, now())";
        let now = Some(time::OffsetDateTime::now_utc());
        for (email, username, hash, deleted_at) in [
            (Some("t@example.com"), Some("t"), Some("x"), now),
            (None, None, Some("x"), now),
            (None, Some("t"), None, now),
            (None, None, None, None),
            (Some("t@example.com"), None, Some("x"), None),
        ] {
            let result = sqlx::query(tombstone).bind(email).bind(username).bind(hash).bind(deleted_at).execute(&pool).await;
            assert_eq!(sqlstate(result, "tombstone"), CHECK_VIOLATION, "{email:?} {username:?} {hash:?} {deleted_at:?}");
        }
        // Two tombstones: the unique email and username take any number of NULLs.
        for _ in 0..2 {
            sqlx::query(tombstone).bind(None::<&str>).bind(None::<&str>).bind(None::<&str>).bind(now)
                .execute(&pool).await.unwrap();
        }
        let visibility = sqlx::query("UPDATE users SET default_visibility = 'friends' WHERE id = $1").bind(user).execute(&pool).await;
        assert_eq!(sqlstate(visibility, "default_visibility"), CHECK_VIOLATION);

        // Private-mode periods: an end after the start, or none.
        let period = "INSERT INTO private_mode_periods (user_id, started_at, ended_at)
                      VALUES ($1, '2026-01-01T10:00:00Z', $2::timestamptz)";
        for end in [Some("2026-01-01T10:00:00Z"), Some("2026-01-01T09:00:00Z")] {
            let result = sqlx::query(period).bind(user).bind(end).execute(&pool).await;
            assert_eq!(sqlstate(result, "period"), CHECK_VIOLATION, "{end:?}");
        }
        sqlx::query(period).bind(user).bind(None::<&str>).execute(&pool).await.unwrap();

        // Live sessions: a known visibility, a unique ID.
        let live = "INSERT INTO live_sessions (id, device_id, user_game_id, user_id, started_at, last_heartbeat_at, visibility)
                    VALUES ($1, $2, $3, $4, now(), now(), $5)";
        let id = Uuid::now_v7();
        let bad = sqlx::query(live).bind(id).bind(device).bind(user_game).bind(user).bind("friends").execute(&pool).await;
        assert_eq!(sqlstate(bad, "live visibility"), CHECK_VIOLATION);
        sqlx::query(live).bind(id).bind(device).bind(user_game).bind(user).bind("public").execute(&pool).await.unwrap();
        let other_game = Uuid::now_v7();
        sqlx::query("INSERT INTO user_games (id, user_id, display_name, created_at) VALUES ($1, $2, 'Other', now())")
            .bind(other_game).bind(user).execute(&pool).await.unwrap();
        let same_id = sqlx::query(live).bind(id).bind(device).bind(other_game).bind(user).bind("private").execute(&pool).await;
        assert_eq!(sqlstate(same_id, "live id"), UNIQUE_VIOLATION);

        // The rollup: each seconds column 0 to 86 400, each set's sum at most 86 400, a last end exactly when a
        // session starts on the day.
        let row = "INSERT INTO user_game_daily_totals
                (user_id, user_game_id, day, public_tracked_seconds, public_manual_seconds, public_imported_seconds,
                 all_tracked_seconds, all_manual_seconds, all_imported_seconds, all_session_count, all_last_ended_at)
             VALUES ($1, $2, $3::date, $4, $5, $6, $7, $8, $9, $10, $11::timestamptz)";
        let end = Some("2026-01-01T11:00:00Z");
        type Row = ([i64; 6], i32, Option<&'static str>);
        let bad: [Row; 9] = [
            ([86401, 0, 0, 0, 0, 0], 1, end),
            ([0, -1, 0, 0, 0, 0], 1, end),
            ([0, 0, 86401, 0, 0, 0], 1, end),
            ([0, 0, 0, -1, 0, 0], 1, end),
            ([0, 0, 0, 0, 86401, 0], 1, end),
            ([40000, 40000, 6401, 0, 0, 0], 1, end),
            ([0, 0, 0, 40000, 40000, 6401], 1, end),
            ([0, 0, 0, 0, 0, 10], 0, end),
            ([0, 0, 0, 0, 0, 10], 1, None),
        ];
        let insert = async |(s, count, last): Row, day: &str| {
            sqlx::query(row)
                .bind(user).bind(user_game).bind(day)
                .bind(s[0]).bind(s[1]).bind(s[2]).bind(s[3]).bind(s[4]).bind(s[5])
                .bind(count).bind(last)
                .execute(&pool)
                .await
        };
        for values in bad {
            assert_eq!(sqlstate(insert(values, "2026-01-01").await, "rollup"), CHECK_VIOLATION, "{values:?}");
        }
        let negative_count = insert(([0; 6], -1, end), "2026-01-01").await;
        assert_eq!(sqlstate(negative_count, "count"), CHECK_VIOLATION);
        insert(([86400, 0, 0, 43200, 43200, 0], 2, end), "2026-01-01").await.unwrap();
        // A day that a session from the day before reaches: no session starts on it.
        insert(([0, 0, 0, 0, 0, 3600], 0, None), "2026-01-02").await.unwrap();
        assert_eq!(sqlstate(insert(([0; 6], 0, None), "2026-01-02").await, "the same day"), UNIQUE_VIOLATION);
    }
}

db_test! {
    /// The S3 migration (0005): a user's current picture is one of the user's own pictures and has a time of change,
    /// every upload has a device, and the SGDB caches refuse rows that the server's own code would never write
    /// (ADR 0083, 0084).
    async fn s3_constraints_refuse_bad_rows(pool: PgPool) {
        let (alice, device, _) = user_device_game(&pool).await;
        let bob = insert_user(&pool, "b@example.com", "bob").await.unwrap();

        // The indexes of 0005 are there, and the blob column of the picture is gone with its index.
        let indexes: BTreeSet<String> = sqlx::query_scalar(
            "SELECT indexname::text FROM pg_indexes WHERE schemaname = current_schema()",
        )
        .fetch_all(&pool)
        .await
        .unwrap()
        .into_iter()
        .collect();
        for index in [
            "profile_pictures_user_id_created_at_idx",
            "users_profile_picture_id_idx",
            "sgdb_images_last_used_at_idx",
            "sgdb_images_fetched_at_idx",
            "audit_log_action_created_at_idx",
        ] {
            assert!(indexes.contains(index), "{index}");
        }
        assert!(!indexes.contains("users_profile_picture_blob_id_idx"));
        let blob_column: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM information_schema.columns
             WHERE table_schema = current_schema() AND table_name = 'users' AND column_name = 'profile_picture_blob_id'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(blob_column, 0);

        // Pictures: a known source type.
        let picture = "INSERT INTO profile_pictures (id, user_id, source_type, created_at) VALUES ($1, $2, $3, now())";
        let bad = sqlx::query(picture).bind(Uuid::now_v7()).bind(alice).bind("gif").execute(&pool).await;
        assert_eq!(sqlstate(bad, "source_type"), CHECK_VIOLATION);
        let (alices, bobs) = (Uuid::now_v7(), Uuid::now_v7());
        sqlx::query(picture).bind(alices).bind(alice).bind("svg").execute(&pool).await.unwrap();
        sqlx::query(picture).bind(bobs).bind(bob).bind("jpeg").execute(&pool).await.unwrap();

        // The current picture: never another user's or a missing one, and only with a time of change.
        let set = "UPDATE users SET profile_picture_id = $2, profile_picture_updated_at = $3 WHERE id = $1";
        let now = Some(time::OffsetDateTime::now_utc());
        let other = sqlx::query(set).bind(alice).bind(bobs).bind(now).execute(&pool).await;
        assert_eq!(sqlstate(other, "another user's picture"), FOREIGN_KEY_VIOLATION);
        let missing = sqlx::query(set).bind(alice).bind(Uuid::now_v7()).bind(now).execute(&pool).await;
        assert_eq!(sqlstate(missing, "a missing picture"), FOREIGN_KEY_VIOLATION);
        let no_time = sqlx::query(set).bind(alice).bind(alices).bind(None::<time::OffsetDateTime>).execute(&pool).await;
        assert_eq!(sqlstate(no_time, "no time of change"), CHECK_VIOLATION);
        sqlx::query(set).bind(alice).bind(alices).bind(now).execute(&pool).await.unwrap();
        // A removal keeps its time.
        sqlx::query(set).bind(bob).bind(None::<Uuid>).bind(now).execute(&pool).await.unwrap();
        // The current picture cannot be deleted; one that is not current can.
        let delete = "DELETE FROM profile_pictures WHERE id = $1";
        let current = sqlx::query(delete).bind(alices).execute(&pool).await;
        assert_eq!(sqlstate(current, "the current picture"), FOREIGN_KEY_VIOLATION);
        sqlx::query(delete).bind(bobs).execute(&pool).await.unwrap();
        let ghost = sqlx::query(picture).bind(Uuid::now_v7()).bind(Uuid::now_v7()).bind("png").execute(&pool).await;
        assert_eq!(sqlstate(ghost, "a missing user"), FOREIGN_KEY_VIOLATION);

        // Uploads: always from a device.
        let upload = "INSERT INTO upload_sessions
                (id, user_id, device_id, expected_size, expected_sha256, hash_state, status, expires_at, created_at)
             VALUES (gen_random_uuid(), $1, $2, 10, $3, '\\x00', 'open', now() + interval '24 hours', now())";
        let web = sqlx::query(upload).bind(alice).bind(None::<Uuid>).bind(hash('a')).execute(&pool).await;
        assert_eq!(sqlstate(web, "an upload without a device"), NOT_NULL_VIOLATION);
        sqlx::query(upload).bind(alice).bind(device).bind(hash('a')).execute(&pool).await.unwrap();

        // The SGDB proxy cache: a search, a game or an asset list.
        let cache = "INSERT INTO sgdb_cache (cache_key, response, fetched_at) VALUES ($1, '{}', now())";
        for key in ["image:1", "assets", "Assets:1:icon", ""] {
            let result = sqlx::query(cache).bind(key).execute(&pool).await;
            assert_eq!(sqlstate(result, key), CHECK_VIOLATION, "{key}");
        }
        for key in ["search:hades", "game:1145", "assets:1145:icon", "assets:1145:hero"] {
            sqlx::query(cache).bind(key).execute(&pool).await.unwrap_or_else(|error| panic!("{key}: {error}"));
        }

        // The SGDB image cache: positive IDs, an SGDB ID in range, a known kind and format, a size, a unique file.
        let image = "INSERT INTO sgdb_images
                (asset_id, sgdb_game_id, kind, format, size_bytes, storage_key, fetched_at, last_used_at)
             VALUES ($1, $2, $3, $4, $5, $6, now(), now())";
        let key = Uuid::new_v4();
        for (asset, game, kind, format, size) in [
            (0_i64, 1_i64, "icon", "png", 10_i64),
            (1, 0, "icon", "png", 10),
            (1, 9_007_199_254_740_992, "icon", "png", 10),
            (1, 1, "grid", "png", 10),
            (1, 1, "icon", "ico", 10),
            (1, 1, "icon", "png", -1),
        ] {
            let result = sqlx::query(image)
                .bind(asset).bind(game).bind(kind).bind(format).bind(size).bind(key)
                .execute(&pool)
                .await;
            assert_eq!(sqlstate(result, kind), CHECK_VIOLATION, "{asset} {game} {kind} {format} {size}");
        }
        sqlx::query(image)
            .bind(1_i64).bind(9_007_199_254_740_991_i64).bind("hero").bind("webp").bind(0_i64).bind(key)
            .execute(&pool)
            .await
            .unwrap();
        let same_file = sqlx::query(image)
            .bind(2_i64).bind(1_i64).bind("icon").bind("jpeg").bind(10_i64).bind(key)
            .execute(&pool)
            .await;
        assert_eq!(sqlstate(same_file, "the same storage key"), UNIQUE_VIOLATION);
    }
}

db_test! {
    migrations = false;
    /// Migration 0004 gives every user who is private when it runs a private-mode period from then on: no end for a
    /// private default or a private session without an end, the session's end for a timed one. Users who are public,
    /// or whose timed private session is over, get none.
    async fn migration_0004_turns_the_private_state_into_periods(pool: PgPool) {
        let up_to_0003 = sqlx::migrate::Migrator::with_migrations(
            MIGRATOR.iter().filter(|m| m.version <= 3).cloned().collect(),
        );
        up_to_0003.run(&pool).await.unwrap();
        let mut users = std::collections::BTreeMap::new();
        for (name, default, until) in [
            ("public", "public", None),
            ("default", "private", None),
            ("on", "public", Some("infinity")),
            ("timed", "public", Some("later")),
            ("over", "public", Some("earlier")),
            ("both", "private", Some("later")),
        ] {
            let id = insert_user(&pool, &format!("{name}@example.com"), name).await.unwrap();
            sqlx::query(
                "UPDATE users SET default_visibility = $2, private_mode_until = CASE $3
                     WHEN 'infinity' THEN 'infinity'::timestamptz
                     WHEN 'later' THEN now() + interval '2 hours'
                     WHEN 'earlier' THEN now() - interval '1 hour' END
                 WHERE id = $1",
            )
            .bind(id)
            .bind(default)
            .bind(until)
            .execute(&pool)
            .await
            .unwrap();
            users.insert(id, name);
        }
        let before: time::OffsetDateTime = sqlx::query_scalar("SELECT now()").fetch_one(&pool).await.unwrap();
        MIGRATOR.run(&pool).await.unwrap();
        let after: time::OffsetDateTime = sqlx::query_scalar("SELECT now()").fetch_one(&pool).await.unwrap();

        let rows: Vec<(Uuid, time::OffsetDateTime, Option<time::OffsetDateTime>, bool)> = sqlx::query_as(
            "SELECT p.user_id, p.started_at, p.ended_at, p.ended_at IS NOT DISTINCT FROM u.private_mode_until
             FROM private_mode_periods p JOIN users u ON u.id = p.user_id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let mut periods = std::collections::BTreeMap::new();
        for (user, started_at, ended_at, ends_with_the_session) in rows {
            assert!(started_at >= before.replace_nanosecond(0).unwrap() && started_at <= after, "{started_at}");
            assert_eq!(started_at.nanosecond() % 1_000_000, 0, "whole milliseconds");
            let end = match ended_at {
                None => "none",
                Some(_) if ends_with_the_session => "the session's end",
                Some(_) => "another end",
            };
            assert!(periods.insert(users[&user], end).is_none());
        }
        assert_eq!(
            periods,
            std::collections::BTreeMap::from([
                ("both", "none"),
                ("default", "none"),
                ("on", "none"),
                ("timed", "the session's end"),
            ])
        );
    }
}
