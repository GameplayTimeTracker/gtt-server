//! The user's own stats ([ADR 0048]), cookie only: `GET /api/v1/user-games/{id}`, `GET /api/v1/stats/games` and
//! `GET /api/v1/stats/daily`. Every query is scoped by the user; another user's or a deleted user game is `404`.
//!
//! - **Totals** count the user's sessions of every visibility, read from the rollup's `all_*` columns
//!   ([`crate::rollup`], [ADR 0055], [ADR 0074]): within one user game and UTC day the overlap rule of [ADR 0010]
//!   applies, each source rounded down to whole seconds; each source's total is the sum of its days, and the total is
//!   their sum plus the imported offsets. A total can be less than one merged over all time by under a second per
//!   day. `session_count` is the number of sessions (each counted on the day it starts), `last_played` the latest
//!   `ended_at`.
//! - **Daily** ([ADR 0098]): `from` to `to`, `YYYY-MM-DD`, both included, in the IANA zone `tz` (bundled database, DST
//!   included, [ADR 0022]), cut into days, weeks or months; split into the ten games with the most time and one number
//!   for the others. Overlapping play of one game counts once. Offsets have no date and never appear, and neither do
//!   deleted user games. The rows are read as a stream in the order of their start ([`crate::stats::Split`]), so the
//!   memory grows with the games and the buckets, not with the sessions. A request takes a slot ([`crate::slots`]) and
//!   its statement has a time limit ([`DAILY_STATEMENT_TIMEOUT`]), because the work grows with the user's history.
//! - `GET /api/v1/stats/games?tz=` checks `tz` like the daily stats, but all-time totals have no day boundary, so it
//!   changes nothing in the answer.
//!
//! Errors: a bad date is `validation.invalid_body` on its field, an unknown zone `validation.time_zone_unknown` on
//! `tz`. `validation.out_of_range` is on `from` when it is after `to`, on `to` for more than 7320 days, and on `unit`
//! for more than 400 buckets. No slot is `429 rate_limited`, a statement that runs too long `408 request.timeout`.
//!
//! [ADR 0010]: ../../../../docs/decisions/0010-rankings-count-every-source.md
//! [ADR 0022]: ../../../../docs/decisions/0022-time-zones-and-dst-for-stats.md
//! [ADR 0048]: ../../../../docs/decisions/0048-the-m6-web-ui-games-sessions-stats-devices-consent.md
//! [ADR 0055]: ../../../../docs/decisions/0055-own-totals-from-the-rollup-with-a-consistency-test-and-a-rebuild.md
//! [ADR 0074]: ../../../../docs/decisions/0074-migration-0004-and-the-rollup.md
//! [ADR 0098]: ../../../../docs/decisions/0098-stats-over-long-ranges-buckets-and-the-split-per-game.md

use std::{collections::HashMap, time::Duration};

use axum::{
    Json,
    extract::{Path, Query, State, rejection::QueryRejection},
};
use futures_util::TryStreamExt;
use protocol::{
    DailyStats, DailyStatsQuery, GameTotals, GameTotalsQuery, SESSION_MAX_SECONDS, Totals,
    UserGameDetail, WireTime,
};
use sqlx::{PgConnection, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    AppState,
    auth::AuthUser,
    error::{ApiError, FieldError, FieldErrors},
    games,
    slots::Slot,
    stats::{self, Buckets, Millis, Split},
};

/// The longest that the statement of the daily stats may run. With the waits for a slot and for a connection (5 s each)
/// it stays under [`crate::hardening::REQUEST_TIMEOUT`], so the statement never outlives its request by much.
const DAILY_STATEMENT_TIMEOUT: Duration = Duration::from_secs(15);

/// `Retry-After` of a request for the daily stats that found no slot.
const DAILY_RETRY_AFTER_SECS: u64 = 1;

/// The rows after which reading the sessions lets other tasks run. Rows arrive faster than they are used, so the loop
/// alone would keep a worker thread for long, and with it perhaps the only thread that watches the sockets.
const ROWS_PER_TURN: usize = 1000;

/// The SQLSTATE `query_canceled`: here, the statement timeout.
const QUERY_CANCELED: &str = "57014";

fn millis(time: OffsetDateTime) -> Millis {
    i64::try_from(time.unix_timestamp_nanos() / 1_000_000).unwrap_or(i64::MAX)
}

fn instant(ms: Millis) -> Result<OffsetDateTime, ApiError> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .map_err(|error| ApiError::internal(anyhow::anyhow!("{error}")))
}

fn query_error(_: QueryRejection) -> ApiError {
    ApiError::field("query", FieldError::InvalidBody)
}

/// A user game's sums over its rollup rows.
type RollupSums = (Uuid, i64, i64, i64, i64, Option<OffsetDateTime>);

fn clamp_u32(value: i64) -> u32 {
    u32::try_from(value.max(0)).unwrap_or(u32::MAX)
}

/// The totals of the user's user games (all, or one), by user game ID, from the rollup's `all_*` columns and the
/// imported offsets ([ADR 0074]). A user game without rollup rows or offsets has no entry.
///
/// [ADR 0074]: ../../../../docs/decisions/0074-migration-0004-and-the-rollup.md
async fn totals(
    conn: &mut PgConnection,
    user_id: Uuid,
    only: Option<Uuid>,
) -> Result<HashMap<Uuid, Totals>, ApiError> {
    let rows: Vec<RollupSums> = sqlx::query_as(
        "SELECT user_game_id, sum(all_tracked_seconds)::bigint, sum(all_manual_seconds)::bigint,
                sum(all_imported_seconds)::bigint, sum(all_session_count)::bigint, max(all_last_ended_at)
         FROM user_game_daily_totals
         WHERE user_id = $1 AND ($2::uuid IS NULL OR user_game_id = $2)
         GROUP BY user_game_id",
    )
    .bind(user_id)
    .bind(only)
    .fetch_all(&mut *conn)
    .await?;
    let offsets: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT user_game_id, sum(seconds)::bigint FROM imported_offsets
         WHERE user_id = $1 AND ($2::uuid IS NULL OR user_game_id = $2)
         GROUP BY user_game_id",
    )
    .bind(user_id)
    .bind(only)
    .fetch_all(&mut *conn)
    .await?;

    let mut by_game: HashMap<Uuid, Totals> = HashMap::new();
    for (user_game, tracked, manual, imported, count, last) in rows {
        let last_played = last
            .map(|time| {
                WireTime::try_from(time)
                    .map_err(|error| ApiError::internal(anyhow::anyhow!("{error}")))
            })
            .transpose()?;
        let totals = by_game.entry(user_game).or_default();
        totals.sources.tracked = clamp_u32(tracked);
        totals.sources.manual = clamp_u32(manual);
        totals.sources.imported = clamp_u32(imported);
        totals.session_count = clamp_u32(count);
        totals.last_played = last_played;
    }
    for (user_game, seconds) in offsets {
        by_game.entry(user_game).or_default().sources.offset = clamp_u32(seconds);
    }
    for totals in by_game.values_mut() {
        totals.total_seconds = totals.sources.total();
    }
    Ok(by_game)
}

/// `GET /api/v1/user-games/{id}` (cookie): the user game with its totals.
pub async fn user_game(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<Json<UserGameDetail>, ApiError> {
    let id = Uuid::try_parse(&id).map_err(|_| ApiError::NotFound)?;
    let mut conn = state.db().acquire().await?;
    let user_game = games::load_user_game(&mut conn, user.user.id, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    let totals = totals(&mut conn, user.user.id, Some(id))
        .await?
        .remove(&id)
        .unwrap_or_default();
    Ok(Json(UserGameDetail { user_game, totals }))
}

/// `GET /api/v1/stats/games?tz=` (cookie): the totals of every user game that is not deleted, in the order of the
/// user games list.
pub async fn game_totals(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    query: Result<Query<GameTotalsQuery>, QueryRejection>,
) -> Result<Json<Vec<GameTotals>>, ApiError> {
    let Query(query) = query.map_err(query_error)?;
    stats::time_zone(&query.tz).map_err(|error| ApiError::field("tz", error))?;
    let mut conn = state.db().acquire().await?;
    let user_games = games::list_user_games(&mut conn, user.user.id).await?;
    let mut totals = totals(&mut conn, user.user.id, None).await?;
    Ok(Json(
        user_games
            .into_iter()
            .map(|game| GameTotals {
                user_game_id: game.id,
                totals: totals.remove(&game.id).unwrap_or_default(),
            })
            .collect(),
    ))
}

/// `GET /api/v1/stats/daily?from=&to=&tz=&unit=&week_start=` (cookie): the range in buckets, split per game.
pub async fn daily(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    query: Result<Query<DailyStatsQuery>, QueryRejection>,
) -> Result<Json<DailyStats>, ApiError> {
    let Query(query) = query.map_err(query_error)?;
    let mut errors = FieldErrors::new();
    let from = stats::parse_date(&query.from)
        .map_err(|e| errors.insert("from", e))
        .ok();
    let to = stats::parse_date(&query.to)
        .map_err(|e| errors.insert("to", e))
        .ok();
    let zone = stats::time_zone(&query.tz)
        .map_err(|e| errors.insert("tz", e))
        .ok();
    let (Some(from), Some(to), Some(zone)) = (from, to, zone) else {
        return Err(ApiError::Validation(errors));
    };
    let buckets = Buckets::new(from, to, query.unit, query.week_start, &zone)
        .map_err(|(field, error)| ApiError::field(field, error))?;

    let user_id = user.user.id;
    let slot = state
        .stats_slots()
        .acquire(user_id)
        .await
        .ok_or(ApiError::RateLimited {
            retry_after_secs: DAILY_RETRY_AFTER_SECS,
        })?;
    // A task of its own, which owns the slot: when the client goes away, axum drops this handler, but the statement
    // runs on until its connection has read every row. The slot must stay taken until then, or a client that
    // disconnects again and again could take every connection of the pool.
    let split = tokio::spawn(read_sessions(
        state.db().clone(),
        user_id,
        buckets,
        slot,
        DAILY_STATEMENT_TIMEOUT,
    ))
    .await
    .map_err(ApiError::internal)??;
    Ok(Json(split.finish()))
}

/// Splits the user's sessions in the range of `buckets`, read as a stream. The connection and the slot are free when
/// it returns.
async fn read_sessions(
    pool: PgPool,
    user_id: Uuid,
    buckets: Buckets,
    _slot: Slot,
    statement_timeout: Duration,
) -> Result<Split, ApiError> {
    let (start, end) = (buckets.start(), buckets.end());
    // A session that ends after the start of the range began less than the longest session before it. The index on
    // (user_id, started_at) can use this bound; `ended_at > $3` alone would read the user's whole history before the
    // range.
    let earliest_start = start - Millis::from(SESSION_MAX_SECONDS) * 1000;
    let mut split = Split::new(buckets);
    let mut tx = pool.begin().await?;
    // Only for this transaction, so the connection goes back to the pool as it was.
    sqlx::query("SELECT set_config('statement_timeout', $1, true)")
        .bind(statement_timeout.as_millis().to_string())
        .execute(&mut *tx)
        .await?;
    {
        // `NOT IN` with the few deleted games, not a join with all live ones: Postgres hashes the list once, whatever
        // it guesses about the number of sessions. With a join it can choose one index lookup per session.
        let mut rows = sqlx::query_as::<_, (Uuid, OffsetDateTime, OffsetDateTime)>(
            "SELECT user_game_id, started_at, ended_at FROM game_sessions
             WHERE user_id = $1
               AND started_at > $2
               AND started_at < $4
               AND ended_at > $3
               AND user_game_id NOT IN (SELECT id FROM user_games WHERE user_id = $1 AND deleted_at IS NOT NULL)
             ORDER BY started_at",
        )
        .bind(user_id)
        .bind(instant(earliest_start)?)
        .bind(instant(start)?)
        .bind(instant(end)?)
        .fetch(&mut *tx);
        let mut read = 0usize;
        while let Some((user_game, started_at, ended_at)) =
            rows.try_next().await.map_err(statement_error)?
        {
            split.add(user_game, millis(started_at), millis(ended_at));
            read += 1;
            if read.is_multiple_of(ROWS_PER_TURN) {
                tokio::task::yield_now().await;
            }
        }
    }
    tx.commit().await?;
    Ok(split)
}

/// The statement timeout is `408 request.timeout`, like a request that takes too long as a whole.
fn statement_error(error: sqlx::Error) -> ApiError {
    let canceled = error
        .as_database_error()
        .and_then(|error| error.code())
        .is_some_and(|code| code == QUERY_CANCELED);
    if canceled {
        ApiError::Timeout
    } else {
        error.into()
    }
}

#[cfg(test)]
mod tests {
    use protocol::{StatsUnit, WeekStart};

    use super::*;
    use crate::{slots::Slots, testing::db_test};

    db_test! {
        async fn a_slow_statement_is_a_timeout_and_leaves_the_connection_clean(pool: PgPool) {
            let day = stats::parse_date("2026-01-01").unwrap();
            let read = || async {
                let zone = stats::time_zone("UTC").unwrap();
                let buckets = Buckets::new(day, day, StatsUnit::Day, WeekStart::Monday, &zone).unwrap();
                let user = Uuid::now_v7();
                let slot = Slots::stats(10).acquire(user).await.unwrap();
                read_sessions(pool.clone(), user, buckets, slot, Duration::from_millis(100)).await
            };
            assert!(read().await.unwrap().finish().games.is_empty());
            let mut lock = pool.begin().await.unwrap();
            sqlx::query("LOCK TABLE game_sessions IN ACCESS EXCLUSIVE MODE").execute(&mut *lock).await.unwrap();
            assert!(matches!(read().await, Err(ApiError::Timeout)));
            lock.rollback().await.unwrap();
            // The limit was the transaction's: no connection of the pool keeps it.
            let mut connections = Vec::new();
            for _ in 0..pool.size() {
                let mut conn = pool.acquire().await.unwrap();
                let limit: String = sqlx::query_scalar("SHOW statement_timeout").fetch_one(&mut *conn).await.unwrap();
                assert_eq!(limit, "0");
                connections.push(conn);
            }
        }
    }
}
