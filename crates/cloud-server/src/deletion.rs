//! Deleting users ([ADR 0056], [ADR 0077]): the request, the cancel and the hourly purge into a tombstone.
//!
//! # The request and the cancel
//!
//! [`request`] serves `DELETE /api/v1/admin/users/{id}` and `POST /api/v1/me/delete`; [`cancel`] serves
//! `POST /api/v1/admin/users/{id}/cancel-deletion`. Both run in the caller's transaction and take the locks of a
//! disable, in this order: the advisory lock [`users::ADMIN_GUARD_LOCK_KEY`], then the user row `FOR NO KEY UPDATE`.
//! The request then revokes the sessions and devices and deletes the live sessions (with their `end` events), so its
//! lock order is: the advisory lock, the user row, `auth_sessions` and `devices` rows, `live_sessions` rows. A
//! heartbeat ([`crate::presence::put_live`]) locks the user row before the device row, the same order.
//!
//! # The purge
//!
//! [`purge_due`] runs hourly under the job lock [`jobs::USER_PURGE`], one user at a time, each in its own transaction
//! ([`purge_user`]):
//!
//! 1. The user row `FOR UPDATE`, with the check that the deletion is still pending and old enough: a cancel that got
//!    the row first is kept, and a cancel that comes later waits for the purge and then finds a tombstone (`404`).
//! 2. The files ([`delete_files`]): every blob file of the user and the temp file of every upload of the user, then
//!    the user's picture folder `avatars/<user_id>/` ([ADR 0083], [`PictureStore::delete_user`]). A file or folder
//!    that is already gone is not an error; any other failure ends this user's purge, which the next run tries again.
//! 3. The rows ([`delete_rows`]), children first, in the order of [`PURGE_STEPS`], then the tombstone: `deleted_at`
//!    set, the login columns and the display name cleared. Then the audit row `user.purge`, with no actor and the
//!    counts.
//!
//! The files go before the rows, as [ADR 0077] says. The row lock is taken before the files rather than after them,
//! so a cancel can never keep a user whose files are gone. A run that fails after step 2 leaves rows without files,
//! of a user who is still pending past the purge time: the next run finds the user again and deletes the rest. A
//! cancel of such a user, or of any user whose purge is due, is refused with `409 users.purge_due` ([`cancel`]).
//!
//! **Accepted:** the purge holds the user row lock and an open transaction (one pool connection) through the file
//! I/O of step 2. A user with many blobs keeps the transaction open for as long as their files take to delete; only
//! a write that locks that user row (a cancel, for one) waits for it, and the purge runs one user at a time.
//!
//! Every foreign key that points at a row the purge deletes is in [`PURGED_REFERENCES`]; a test compares that list
//! with the database's catalog, so a new foreign key fails it until the purge handles it.
//!
//! [ADR 0056]: ../../../docs/decisions/0056-disabled-and-deleted-users.md
//! [ADR 0077]: ../../../docs/decisions/0077-disabling-and-deleting-users-as-built.md
//! [ADR 0083]: ../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md

use std::{net::IpAddr, sync::Arc};

use serde_json::{Map, Value, json};
use sqlx::{PgConnection, PgPool};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use crate::{
    BlobStore,
    api::types::AdminUser,
    audit,
    auth::session,
    devices,
    error::ApiError,
    jobs,
    pictures::PictureStore,
    presence,
    users::{self, purge_after},
};

/// The role that the last-admin guard protects.
const ADMIN_ROLE: &str = "admin";

/// Who asked for a deletion: the `via` of the audit row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    /// An admin, through `DELETE /api/v1/admin/users/{id}`.
    Admin,
    /// The user, through `POST /api/v1/me/delete`.
    SelfService,
}

impl Via {
    fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::SelfService => "self",
        }
    }
}

fn rfc3339(time: OffsetDateTime) -> Result<String, ApiError> {
    time.format(&Rfc3339).map_err(ApiError::internal)
}

/// Requests the deletion of `user_id`, in the caller's transaction: the user is disabled at once, every session and
/// device revoked, the live sessions deleted with their `end` events, and the audit row `user.delete_request` written
/// with `actor` and `ip`. A user whose deletion is already pending is returned as it is, with no audit row. Returns the
/// user as the admin pages show it.
///
/// `404` for an unknown user or a tombstone, `409 users.last_admin` for the last active admin. The caller refuses an
/// admin's request for their own account (`users.cannot_disable_self`) before this.
pub async fn request(
    conn: &mut PgConnection,
    user_id: Uuid,
    actor: Uuid,
    via: Via,
    ip: Option<IpAddr>,
    trash_days: u32,
) -> Result<AdminUser, ApiError> {
    users::lock_admin_guard(conn).await?;
    let before = users::load_for_admin(conn, user_id, true, trash_days)
        .await?
        .ok_or(ApiError::NotFound)?;
    if before.deletion_requested_at.is_some() {
        return Ok(before);
    }
    if before.is_active
        && before.roles.iter().any(|role| role == ADMIN_ROLE)
        && users::other_active_admins(conn, user_id).await? == 0
    {
        return Err(ApiError::LastAdmin);
    }
    let requested_at: OffsetDateTime = sqlx::query_scalar(
        "UPDATE users SET is_active = false, deletion_requested_at = now(), updated_at = now()
         WHERE id = $1
         RETURNING deletion_requested_at",
    )
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await?;
    session::revoke_all(conn, user_id).await?;
    devices::revoke_all(conn, user_id).await?;
    // `revoke_all` of the devices already deleted the live sessions; this states the rule on its own (ADR 0077).
    presence::end_user(conn, user_id).await?;
    audit::record(
        conn,
        audit::Entry {
            actor_user_id: Some(actor),
            action: "user.delete_request",
            target: Some(("user", user_id)),
            details: Some(json!({
                "via": via.as_str(),
                "purge_after": rfc3339(purge_after(requested_at, trash_days))?,
            })),
            ip,
        },
    )
    .await?;
    users::load_for_admin(conn, user_id, false, trash_days)
        .await?
        .ok_or(ApiError::NotFound)
}

/// Cancels the pending deletion of `user_id`, in the caller's transaction, under the same locks as [`request`]: the
/// user is active again; the sessions and devices stay revoked. Audit `user.delete_cancel` with `actor`. `404` for an
/// unknown user or a tombstone, `409 users.deletion_not_pending` when no deletion is pending, `409 users.purge_due`
/// once the purge is due (`deletion_requested_at` more than `trash_days` days before the transaction's `now()`, the
/// purge's own condition): a purge that deleted the files and then failed leaves the user pending, and a cancel then
/// would keep an account whose saves are gone.
pub async fn cancel(
    conn: &mut PgConnection,
    user_id: Uuid,
    actor: Uuid,
    ip: Option<IpAddr>,
    trash_days: u32,
) -> Result<AdminUser, ApiError> {
    users::lock_admin_guard(conn).await?;
    let before = users::load_for_admin(conn, user_id, true, trash_days)
        .await?
        .ok_or(ApiError::NotFound)?;
    let Some(requested_at) = before.deletion_requested_at else {
        return Err(ApiError::DeletionNotPending);
    };
    let due: bool = sqlx::query_scalar("SELECT $1 < now() - make_interval(days => $2)")
        .bind(requested_at)
        .bind(i32::try_from(trash_days).unwrap_or(i32::MAX))
        .fetch_one(&mut *conn)
        .await?;
    if due {
        return Err(ApiError::PurgeDue);
    }
    sqlx::query(
        "UPDATE users SET is_active = true, deletion_requested_at = NULL, updated_at = now() WHERE id = $1",
    )
    .bind(user_id)
    .execute(&mut *conn)
    .await?;
    audit::record(
        conn,
        audit::Entry {
            actor_user_id: Some(actor),
            action: "user.delete_cancel",
            target: Some(("user", user_id)),
            details: Some(json!({ "deletion_requested_at": rfc3339(requested_at)? })),
            ip,
        },
    )
    .await?;
    users::load_for_admin(conn, user_id, false, trash_days)
        .await?
        .ok_or(ApiError::NotFound)
}

// ---------------------------------------------------------------------------------------------------------------------
// The purge
// ---------------------------------------------------------------------------------------------------------------------

/// Every foreign key that references a row the purge deletes, as `(table, column, referenced table)`. The purge
/// deletes or clears each of them before the rows they reference ([`PURGE_STEPS`]), except `audit_log.actor_user_id`:
/// the `users` row stays as the tombstone, so the audit log keeps every row.
pub const PURGED_REFERENCES: &[(&str, &str, &str)] = &[
    ("admin_save_unlocks", "admin_user_id", "users"),
    ("admin_save_unlocks", "user_game_id", "user_games"),
    ("audit_log", "actor_user_id", "users"),
    ("auth_sessions", "device_id", "devices"),
    ("auth_sessions", "user_id", "users"),
    ("blobs", "user_id", "users"),
    ("device_game_mappings", "device_id", "devices"),
    ("device_game_mappings", "user_game_id", "user_games"),
    ("devices", "user_id", "users"),
    ("game_sessions", "device_id", "devices"),
    ("game_sessions", "user_game_id", "user_games"),
    ("game_sessions", "user_id", "users"),
    ("imported_offsets", "device_id", "devices"),
    ("imported_offsets", "user_game_id", "user_games"),
    ("imported_offsets", "user_id", "users"),
    ("invites", "created_by_user_id", "users"),
    ("invites", "used_by_user_id", "users"),
    ("live_sessions", "device_id", "devices"),
    ("live_sessions", "user_game_id", "user_games"),
    ("live_sessions", "user_id", "users"),
    ("oauth_authorization_codes", "user_id", "users"),
    ("oauth_refresh_grace", "session_id", "auth_sessions"),
    ("private_mode_periods", "user_id", "users"),
    ("profile_pictures", "user_id", "users"),
    ("save_snapshot_entries", "blob_id", "blobs"),
    ("save_snapshot_entries", "snapshot_id", "save_snapshots"),
    ("save_snapshots", "device_id", "devices"),
    ("save_snapshots", "user_game_id", "user_games"),
    ("save_snapshots", "user_id", "users"),
    ("upload_sessions", "blob_id", "blobs"),
    ("upload_sessions", "device_id", "devices"),
    ("upload_sessions", "user_id", "users"),
    ("user_game_daily_totals", "user_game_id", "user_games"),
    ("user_game_daily_totals", "user_id", "users"),
    ("user_games", "user_id", "users"),
    ("user_roles", "user_id", "users"),
    ("users", "profile_picture_id", "profile_pictures"),
];

/// The user's user games, devices, blobs and snapshots, for the statements of [`PURGE_STEPS`]. `$1` is the user.
macro_rules! user_games {
    () => {
        "(SELECT id FROM user_games WHERE user_id = $1)"
    };
}
macro_rules! user_devices {
    () => {
        "(SELECT id FROM devices WHERE user_id = $1)"
    };
}
macro_rules! user_blobs {
    () => {
        "(SELECT id FROM blobs WHERE user_id = $1)"
    };
}

/// The statements of the purge, in order, children first, each with the name of its count in the `user.purge` audit
/// row; `$1` is the user. A row of another user that references a row of this one (only an admin's save unlock of
/// this user's game can, by design) goes too, so no foreign key can stop the purge. The live sessions go first through
/// [`presence::end_user`], with their `end` events; the statement here deletes what that leaves.
pub const PURGE_STEPS: &[(&str, &str)] = &[
    (
        "profile_pictures",
        // The composite foreign key lets only the user's own row point at the user's pictures; NO ACTION is checked
        // at the end of the statement, after the update has cleared it.
        "WITH cleared AS (
             UPDATE users SET profile_picture_id = NULL, profile_picture_updated_at = NULL WHERE id = $1
         )
         DELETE FROM profile_pictures WHERE user_id = $1",
    ),
    (
        "admin_save_unlocks",
        concat!(
            "DELETE FROM admin_save_unlocks WHERE admin_user_id = $1 OR user_game_id IN ",
            user_games!()
        ),
    ),
    (
        "upload_sessions",
        concat!(
            "DELETE FROM upload_sessions WHERE user_id = $1 OR device_id IN ",
            user_devices!(),
            " OR blob_id IN ",
            user_blobs!()
        ),
    ),
    (
        "save_snapshot_entries",
        concat!(
            "DELETE FROM save_snapshot_entries
             WHERE snapshot_id IN (SELECT id FROM save_snapshots
                                   WHERE user_id = $1 OR user_game_id IN ",
            user_games!(),
            " OR device_id IN ",
            user_devices!(),
            ") OR blob_id IN ",
            user_blobs!()
        ),
    ),
    (
        "save_snapshots",
        concat!(
            "DELETE FROM save_snapshots WHERE user_id = $1 OR user_game_id IN ",
            user_games!(),
            " OR device_id IN ",
            user_devices!()
        ),
    ),
    ("blobs", "DELETE FROM blobs WHERE user_id = $1"),
    (
        "user_game_daily_totals",
        concat!(
            "DELETE FROM user_game_daily_totals WHERE user_id = $1 OR user_game_id IN ",
            user_games!()
        ),
    ),
    (
        "live_sessions",
        concat!(
            "DELETE FROM live_sessions WHERE user_id = $1 OR device_id IN ",
            user_devices!(),
            " OR user_game_id IN ",
            user_games!()
        ),
    ),
    (
        "game_sessions",
        concat!(
            "DELETE FROM game_sessions WHERE user_id = $1 OR user_game_id IN ",
            user_games!(),
            " OR device_id IN ",
            user_devices!()
        ),
    ),
    (
        "imported_offsets",
        concat!(
            "DELETE FROM imported_offsets WHERE user_id = $1 OR user_game_id IN ",
            user_games!(),
            " OR device_id IN ",
            user_devices!()
        ),
    ),
    (
        "device_game_mappings",
        concat!(
            "DELETE FROM device_game_mappings WHERE device_id IN ",
            user_devices!(),
            " OR user_game_id IN ",
            user_games!()
        ),
    ),
    ("user_games", "DELETE FROM user_games WHERE user_id = $1"),
    (
        "private_mode_periods",
        "DELETE FROM private_mode_periods WHERE user_id = $1",
    ),
    (
        "oauth_refresh_grace",
        concat!(
            "DELETE FROM oauth_refresh_grace
             WHERE session_id IN (SELECT id FROM auth_sessions WHERE user_id = $1 OR device_id IN ",
            user_devices!(),
            ")"
        ),
    ),
    (
        "auth_sessions",
        concat!(
            "DELETE FROM auth_sessions WHERE user_id = $1 OR device_id IN ",
            user_devices!()
        ),
    ),
    (
        "oauth_authorization_codes",
        "DELETE FROM oauth_authorization_codes WHERE user_id = $1",
    ),
    ("devices", "DELETE FROM devices WHERE user_id = $1"),
    (
        "invites",
        "DELETE FROM invites WHERE created_by_user_id = $1",
    ),
    // An invite that the user redeemed stays, without the user (ADR 0077).
    (
        "invites_redeemed",
        "UPDATE invites SET used_by_user_id = NULL WHERE used_by_user_id = $1",
    ),
    ("user_roles", "DELETE FROM user_roles WHERE user_id = $1"),
];

/// What [`delete_files`] deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeletedFiles {
    pub blobs: u64,
    pub temps: u64,
}

/// Step 2 of the purge: deletes every blob file of the user and the temp file of every upload of the user. A file that
/// is already gone is not an error; any other failure is.
pub(crate) async fn delete_files(
    conn: &mut PgConnection,
    store: &dyn BlobStore,
    user_id: Uuid,
) -> anyhow::Result<DeletedFiles> {
    let storage_keys: Vec<Uuid> =
        sqlx::query_scalar("SELECT storage_key FROM blobs WHERE user_id = $1 ORDER BY id")
            .bind(user_id)
            .fetch_all(&mut *conn)
            .await?;
    let uploads: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM upload_sessions WHERE user_id = $1 ORDER BY id")
            .bind(user_id)
            .fetch_all(&mut *conn)
            .await?;
    let mut deleted = DeletedFiles::default();
    for key in storage_keys {
        if store.delete_blob(key).await.map_err(|error| {
            anyhow::Error::new(error).context(format!("cannot delete the blob file {key}"))
        })? {
            deleted.blobs += 1;
        }
    }
    for upload in uploads {
        if store.delete_temp(upload).await.map_err(|error| {
            anyhow::Error::new(error)
                .context(format!("cannot delete the temp file of upload {upload}"))
        })? {
            deleted.temps += 1;
        }
    }
    Ok(deleted)
}

/// Step 3 of the purge, in the caller's transaction: every row of the user in the order of [`PURGE_STEPS`], then the
/// tombstone. Returns the count of each step.
pub(crate) async fn delete_rows(
    conn: &mut PgConnection,
    user_id: Uuid,
) -> Result<Map<String, Value>, sqlx::Error> {
    let mut counts = Map::new();
    for (name, sql) in PURGE_STEPS {
        let mut affected = 0;
        if *name == "live_sessions" {
            // With their `end` events. Normally none: the request deleted them, and a revoked device cannot start one.
            affected += presence::end_user(conn, user_id).await?;
        }
        affected += sqlx::query(*sql)
            .bind(user_id)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        counts.insert((*name).to_owned(), json!(affected));
    }
    sqlx::query(
        "UPDATE users
         SET deleted_at = now(), is_active = false, email = NULL, username = NULL, password_hash = NULL,
             display_name = NULL, profile_picture_id = NULL, profile_picture_updated_at = NULL,
             private_mode_until = NULL, updated_at = now()
         WHERE id = $1",
    )
    .bind(user_id)
    .execute(&mut *conn)
    .await?;
    Ok(counts)
}

/// Step 1 of the purge: locks the user row and checks that the deletion is still pending and was requested before
/// `cutoff`. `false` when it is not (a cancel won, or another run purged it).
pub(crate) async fn lock_due(
    conn: &mut PgConnection,
    user_id: Uuid,
    cutoff: OffsetDateTime,
) -> Result<bool, sqlx::Error> {
    let due: Option<bool> = sqlx::query_scalar(
        "SELECT deleted_at IS NULL AND deletion_requested_at IS NOT NULL AND deletion_requested_at < $2
         FROM users WHERE id = $1 FOR UPDATE",
    )
    .bind(user_id)
    .bind(cutoff)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(due == Some(true))
}

/// Purges one user whose deletion was requested before `cutoff`, in one transaction. See the module docs. `false` when
/// the user is no longer due.
pub async fn purge_user(
    pool: &PgPool,
    store: &dyn BlobStore,
    pictures: &PictureStore,
    user_id: Uuid,
    cutoff: OffsetDateTime,
) -> anyhow::Result<bool> {
    let mut tx = pool.begin().await?;
    if !lock_due(&mut tx, user_id, cutoff).await? {
        return Ok(false);
    }
    let files = delete_files(&mut tx, store, user_id).await?;
    pictures.delete_user(user_id).await.map_err(|error| {
        anyhow::Error::new(error).context(format!("cannot delete the pictures of user {user_id}"))
    })?;
    let mut counts = delete_rows(&mut tx, user_id).await?;
    counts.insert(
        "files".to_owned(),
        json!({ "blobs": files.blobs, "temps": files.temps }),
    );
    audit::record(
        &mut tx,
        audit::Entry {
            actor_user_id: None,
            action: "user.purge",
            target: Some(("user", user_id)),
            details: Some(Value::Object(counts)),
            ip: None,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// What one run of [`purge_due`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PurgeReport {
    /// Users purged into tombstones.
    pub purged: u64,
    /// Users whose purge failed; the next run tries them again.
    pub failed: u64,
}

/// One run of the purge job: every user whose deletion was requested more than `trash_days` days before `now`, oldest
/// request first, one at a time. A failed user is logged and left to the next run; the others still go.
pub async fn purge_due(
    pool: &PgPool,
    store: &dyn BlobStore,
    pictures: &PictureStore,
    trash_days: u32,
    now: OffsetDateTime,
) -> anyhow::Result<PurgeReport> {
    let cutoff = now - time::Duration::days(i64::from(trash_days));
    let due: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM users
         WHERE deleted_at IS NULL AND deletion_requested_at < $1
         ORDER BY deletion_requested_at, id",
    )
    .bind(cutoff)
    .fetch_all(pool)
    .await?;
    let mut report = PurgeReport::default();
    for user_id in due {
        match purge_user(pool, store, pictures, user_id, cutoff).await {
            Ok(true) => report.purged += 1,
            Ok(false) => {}
            Err(error) => {
                report.failed += 1;
                tracing::warn!(
                    user = %user_id,
                    error = format!("{error:#}"),
                    "cannot purge a deleted user; the next run tries again"
                );
            }
        }
    }
    Ok(report)
}

/// Starts the hourly purge of deleted users ([`jobs::USER_PURGE`]).
pub fn spawn_purge(
    pool: PgPool,
    store: Arc<dyn BlobStore>,
    pictures: PictureStore,
    trash_days: u32,
) -> tokio::task::JoinHandle<()> {
    let job_pool = pool.clone();
    jobs::spawn(pool, jobs::USER_PURGE, move || {
        let pool = job_pool.clone();
        let store = store.clone();
        let pictures = pictures.clone();
        async move {
            let report = purge_due(
                &pool,
                store.as_ref(),
                &pictures,
                trash_days,
                OffsetDateTime::now_utc(),
            )
            .await?;
            if report.purged > 0 || report.failed > 0 {
                tracing::info!(
                    purged = report.purged,
                    failed = report.failed,
                    "purged deleted users"
                );
            }
            Ok(())
        }
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use sqlx::PgPool;

    use super::*;
    use crate::testing::db_test;

    db_test! {
        /// Every foreign key in the schema that points at `users`, `user_games`, `devices`, `blobs`, `auth_sessions`,
        /// `save_snapshots` or `profile_pictures` is in [`PURGED_REFERENCES`], and the other way round: a new one must
        /// join the purge. A composite key is named by its first column (`users.profile_picture_id`).
        async fn every_foreign_key_into_purged_rows_is_handled(pool: PgPool) {
            let actual: BTreeSet<(String, String, String)> = sqlx::query_as(
                "SELECT cl.relname::text, a.attname::text, ref.relname::text
                 FROM pg_constraint c
                 JOIN pg_class cl ON cl.oid = c.conrelid
                 JOIN pg_class ref ON ref.oid = c.confrelid
                 JOIN pg_namespace n ON n.oid = cl.relnamespace
                 JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = c.conkey[1]
                 WHERE c.contype = 'f' AND n.nspname = current_schema()
                   AND ref.relname IN ('users', 'user_games', 'devices', 'blobs', 'auth_sessions', 'save_snapshots',
                                       'profile_pictures')",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
            .into_iter()
            .collect();
            let expected: BTreeSet<(String, String, String)> = PURGED_REFERENCES
                .iter()
                .map(|(t, c, r)| ((*t).to_owned(), (*c).to_owned(), (*r).to_owned()))
                .collect();
            assert_eq!(actual, expected);
            // Each referencing table (but the audit log, which stays) has a step.
            for (table, _, _) in PURGED_REFERENCES {
                if *table == "audit_log" {
                    continue;
                }
                assert!(
                    PURGE_STEPS
                        .iter()
                        .any(|(_, sql)| sql.split_whitespace().any(|word| word == *table)),
                    "no purge step for {table}"
                );
            }
        }
    }
}
