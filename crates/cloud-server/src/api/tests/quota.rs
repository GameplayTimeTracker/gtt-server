//! The default storage quota: every way of creating a user writes `GTT_DEFAULT_QUOTA_BYTES` (ADR 0064).

use protocol::RegistrationMode;

use super::*;

/// Not the 10 GiB default, so the tests see that the value comes from the config.
const QUOTA: u64 = 123_456_789;

fn quota_config() -> crate::Config {
    let mut config = config();
    config.default_quota_bytes = QUOTA;
    config
}

async fn quota_of(pool: &PgPool, username: &str) -> Option<i64> {
    sqlx::query_scalar("SELECT storage_quota_bytes FROM users WHERE username = $1")
        .bind(username)
        .fetch_one(pool)
        .await
        .unwrap()
}

db_test! {
    async fn setup_gives_the_admin_the_default_quota(pool: PgPool) {
        let server = Server::with(pool, quota_config(), hasher(4));
        let token = server.issue_setup_token().await;
        let reply = server.post("/api/v1/setup", setup_body(&token, "admin@example.com", "admin")).send().await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        assert_eq!(quota_of(server.pool(), "admin").await, Some(QUOTA as i64));
    }
}

db_test! {
    async fn the_env_bootstrap_gives_the_admin_the_default_quota(pool: PgPool) {
        let mut config = bootstrap_config("root@example.com", PASSWORD);
        config.default_quota_bytes = QUOTA;
        let mut conn = pool.acquire().await.unwrap();
        let outcome = bootstrap::at_startup(&mut conn, &config, &hasher(1)).await.unwrap();
        assert!(matches!(outcome, StartupOutcome::EnvAdminCreated { .. }), "{outcome:?}");
        assert_eq!(quota_of(&pool, "admin").await, Some(QUOTA as i64));
    }
}

db_test! {
    async fn registration_gives_the_user_the_default_quota(pool: PgPool) {
        let server = Server::with(pool, quota_config(), hasher(4));
        let mut conn = server.pool().acquire().await.unwrap();
        crate::settings::set_registration_mode(&mut conn, RegistrationMode::Open).await.unwrap();
        drop(conn);
        let reply = server
            .post(
                "/api/v1/auth/register",
                json!({ "email": "bob@example.com", "username": "bob", "password": PASSWORD }),
            )
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        assert_eq!(quota_of(server.pool(), "bob").await, Some(QUOTA as i64));
    }
}

db_test! {
    async fn an_admin_created_user_gets_the_default_quota(pool: PgPool) {
        let server = Server::with(pool, quota_config(), hasher(4));
        let (_, admin) = server.admin().await;
        let reply = server
            .post(
                "/api/v1/admin/users",
                json!({ "email": "bob@example.com", "username": "bob", "password": PASSWORD, "role": "user" }),
            )
            .session(&admin)
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        assert_eq!(quota_of(server.pool(), "bob").await, Some(QUOTA as i64));
    }
}

db_test! {
    async fn a_default_quota_of_zero_is_stored_as_zero_not_unlimited(pool: PgPool) {
        let mut config = config();
        config.default_quota_bytes = 0;
        let server = Server::with(pool, config, hasher(4));
        server.admin().await;
        assert_eq!(quota_of(server.pool(), "root").await, Some(0));
    }
}
