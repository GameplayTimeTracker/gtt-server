//! Retention ([ADR 0062] § Retention): moves the snapshots that a game's two policies expire to the trash.
//!
//! - The decision is [`protocol::snapshots_to_expire`] on the game's live snapshots (their `client_created_at`) and
//!   the server's clock. Expired snapshots get `deleted_at = now()`: retention never deletes a snapshot for good.
//! - Each run is one transaction that first locks the `user_games` row (`FOR UPDATE`), so two runs for one game (a
//!   commit's and the daily job's, or a policy change's) take turns, and the second one sees what the first moved.
//! - The policies are the columns of `user_games` ([`load_retention`]). A game mapped before S1 has the column
//!   defaults, which are [`GameRetention::default`].
//! - Runs: after each commit ([`run_for_game`], called by [`crate::api::snapshots::commit`]), after a policy change
//!   ([`save_and_run`], in the same transaction as the save), and daily for every game with live snapshots
//!   ([`run_all`], [`spawn_daily`]). A policy change with `dry_run` counts with [`count_for_policy`] and writes
//!   nothing.
//!
//! [ADR 0062]: ../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md

use protocol::{
    GameRetention, RetentionCandidate, RetentionPolicy, RetentionRule, SnapshotTrigger, WireTime,
    snapshots_to_expire,
};
use sqlx::{PgConnection, PgPool, Row, postgres::PgRow};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::jobs;

/// `SELECT` the columns of the two policies `FROM user_games`, for [`retention_from_row`]. A macro, so `concat!` can
/// build static SQL with it.
macro_rules! select_policies {
    () => {
        "SELECT auto_keep_last, auto_keep_days, auto_keep_rule, manual_keep_last, manual_keep_days, manual_keep_rule
         FROM user_games"
    };
}

fn policy_from_row(row: &PgRow, prefix: &str) -> Result<RetentionPolicy, sqlx::Error> {
    let number = |column: &str| -> Result<Option<u32>, sqlx::Error> {
        Ok(row
            .try_get::<Option<i32>, _>(format!("{prefix}_{column}").as_str())?
            // The columns' CHECKs keep them in 1 to 3 650.
            .and_then(|value| u32::try_from(value).ok()))
    };
    let rule: String = row.try_get(format!("{prefix}_keep_rule").as_str())?;
    Ok(RetentionPolicy {
        keep_last: number("keep_last")?,
        keep_days: number("keep_days")?,
        rule: RetentionRule::parse(&rule).ok_or_else(|| {
            sqlx::Error::Decode(format!("unknown retention rule {rule:?}").into())
        })?,
    })
}

/// The two policies from a row of [`select_policies`].
fn retention_from_row(row: &PgRow) -> Result<GameRetention, sqlx::Error> {
    Ok(GameRetention {
        auto: policy_from_row(row, "auto")?,
        manual: policy_from_row(row, "manual")?,
    })
}

/// The policies of a live user game of `user_id`, without a lock. `None` when the user has no such live user game.
///
/// # Errors
///
/// A database error, or a rule value that the columns' `CHECK` should have refused.
pub async fn load_retention(
    conn: &mut PgConnection,
    user_id: Uuid,
    user_game_id: Uuid,
) -> Result<Option<GameRetention>, sqlx::Error> {
    sqlx::query(concat!(
        select_policies!(),
        " WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL"
    ))
    .bind(user_game_id)
    .bind(user_id)
    .fetch_optional(conn)
    .await?
    .as_ref()
    .map(retention_from_row)
    .transpose()
}

/// The policies of a user game, with its row locked for the rest of the transaction.
async fn lock_retention(
    conn: &mut PgConnection,
    user_game_id: Uuid,
) -> Result<Option<GameRetention>, sqlx::Error> {
    sqlx::query(concat!(select_policies!(), " WHERE id = $1 FOR UPDATE"))
        .bind(user_game_id)
        .fetch_optional(conn)
        .await?
        .as_ref()
        .map(retention_from_row)
        .transpose()
}

/// The IDs of the live snapshots of the game that `retention` expires now.
async fn expired_ids(
    conn: &mut PgConnection,
    user_game_id: Uuid,
    retention: &GameRetention,
) -> Result<Vec<Uuid>, sqlx::Error> {
    let rows: Vec<(Uuid, String, OffsetDateTime, bool)> = sqlx::query_as(
        "SELECT id, trigger, client_created_at, kept FROM save_snapshots
         WHERE user_game_id = $1 AND deleted_at IS NULL",
    )
    .bind(user_game_id)
    .fetch_all(conn)
    .await?;
    let candidates = rows
        .into_iter()
        .map(|(id, trigger, created_at, kept)| {
            Ok(RetentionCandidate {
                id,
                trigger: SnapshotTrigger::parse(&trigger).ok_or_else(|| {
                    sqlx::Error::Decode(format!("unknown snapshot trigger {trigger:?}").into())
                })?,
                created_at: WireTime::try_from(created_at)
                    .map_err(|error| sqlx::Error::Decode(Box::new(error)))?,
                kept,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    Ok(snapshots_to_expire(&candidates, retention, WireTime::now()))
}

/// Moves what `retention` expires to the trash, in the caller's transaction, which must hold the `user_games` row
/// lock. Returns the count.
async fn expire_locked(
    conn: &mut PgConnection,
    user_game_id: Uuid,
    retention: &GameRetention,
) -> Result<u32, sqlx::Error> {
    let expired = expired_ids(conn, user_game_id, retention).await?;
    if expired.is_empty() {
        return Ok(0);
    }
    let moved = sqlx::query(
        "UPDATE save_snapshots SET deleted_at = now() WHERE id = ANY($1) AND deleted_at IS NULL",
    )
    .bind(&expired)
    .execute(conn)
    .await?
    .rows_affected();
    Ok(u32::try_from(moved).unwrap_or(u32::MAX))
}

/// Runs retention for one user game in its own transaction; returns how many snapshots it moved to the trash. A user
/// game that does not exist moves nothing.
///
/// # Errors
///
/// A database error. The commit logs it and still answers `201` ([ADR 0062] § The commit).
///
/// [ADR 0062]: ../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md
pub async fn run_for_game(pool: &PgPool, user_game_id: Uuid) -> Result<u32, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let Some(retention) = lock_retention(&mut tx, user_game_id).await? else {
        return Ok(0);
    };
    let moved = expire_locked(&mut tx, user_game_id, &retention).await?;
    tx.commit().await?;
    Ok(moved)
}

/// How many live snapshots of the game `retention` would move to the trash now. Writes nothing: the dry run of a
/// policy change.
///
/// # Errors
///
/// A database error.
pub async fn count_for_policy(
    conn: &mut PgConnection,
    user_game_id: Uuid,
    retention: &GameRetention,
) -> Result<u32, sqlx::Error> {
    let expired = expired_ids(conn, user_game_id, retention).await?;
    Ok(u32::try_from(expired.len()).unwrap_or(u32::MAX))
}

/// Saves the policies of a live user game of `user_id` and runs retention with them, in one transaction. `None`
/// when the user has no such live user game (nothing is written); else the number of snapshots moved to the trash.
///
/// # Errors
///
/// A database error.
pub async fn save_and_run(
    pool: &PgPool,
    user_id: Uuid,
    user_game_id: Uuid,
    retention: &GameRetention,
) -> Result<Option<u32>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let found: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM user_games WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(user_game_id)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?;
    if found.is_none() {
        return Ok(None);
    }
    let number = |value: Option<u32>| value.map(|n| i32::try_from(n).unwrap_or(i32::MAX));
    sqlx::query(
        "UPDATE user_games
         SET auto_keep_last = $2, auto_keep_days = $3, auto_keep_rule = $4,
             manual_keep_last = $5, manual_keep_days = $6, manual_keep_rule = $7
         WHERE id = $1",
    )
    .bind(user_game_id)
    .bind(number(retention.auto.keep_last))
    .bind(number(retention.auto.keep_days))
    .bind(retention.auto.rule.as_str())
    .bind(number(retention.manual.keep_last))
    .bind(number(retention.manual.keep_days))
    .bind(retention.manual.rule.as_str())
    .execute(&mut *tx)
    .await?;
    let moved = expire_locked(&mut tx, user_game_id, retention).await?;
    tx.commit().await?;
    Ok(Some(moved))
}

/// What one run of [`run_all`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetentionReport {
    /// User games that retention ran for.
    pub games: u64,
    /// Snapshots moved to the trash.
    pub trashed: u64,
    /// User games whose run failed (each logged).
    pub failed: u64,
}

/// The daily run: retention for every user game that has live snapshots, one game (one transaction) at a time. A
/// game whose run fails is logged and skipped; the others still run.
///
/// # Errors
///
/// Only the query of the game list; each game's own failure is counted in the report.
pub async fn run_all(pool: &PgPool) -> anyhow::Result<RetentionReport> {
    let games: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT user_game_id FROM save_snapshots WHERE deleted_at IS NULL ORDER BY user_game_id",
    )
    .fetch_all(pool)
    .await?;
    let mut report = RetentionReport::default();
    for user_game_id in games {
        match run_for_game(pool, user_game_id).await {
            Ok(moved) => {
                report.games += 1;
                report.trashed += u64::from(moved);
            }
            Err(error) => {
                report.failed += 1;
                tracing::warn!(
                    %user_game_id,
                    error = format!("{error:#}"),
                    "retention for a game failed"
                );
            }
        }
    }
    Ok(report)
}

/// Starts the daily retention job ([`jobs::RETENTION`]), the first run about 10 minutes after the start.
pub fn spawn_daily(pool: PgPool) -> tokio::task::JoinHandle<()> {
    let job_pool = pool.clone();
    jobs::spawn(pool, jobs::RETENTION, move || {
        let pool = job_pool.clone();
        async move {
            let report = run_all(&pool).await?;
            tracing::info!(
                games = report.games,
                trashed = report.trashed,
                failed = report.failed,
                "retention ran"
            );
            Ok(())
        }
    })
}
