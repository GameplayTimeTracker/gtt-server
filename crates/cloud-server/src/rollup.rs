//! The rollup `user_game_daily_totals` ([ADR 0055], [ADR 0074]): one row per user game and UTC day on which a session
//! of that user game overlaps the day. This module is the only code that writes the table.
//!
//! - **The recompute** ([`recompute`]) rewrites the rows of some days of one user game from its sessions. It runs in
//!   the caller's transaction, after the caller's write: it first locks the user game row (`FOR NO KEY UPDATE`), so
//!   two writers, or a writer and a rebuild, cannot each write a row that misses the other's change. Each statement
//!   after the lock reads a fresh snapshot (read committed), so it sees every write that committed before the lock
//!   was granted.
//! - **A day** is `[D 00:00Z, D+1 00:00Z)`. Each session is clipped to it; the overlap rule of [ADR 0010]
//!   ([`stats::attribute`]) runs once over every session and once over the public ones; each source's milliseconds
//!   are rounded down to seconds. `all_session_count` counts the sessions that start on the day (every visibility),
//!   `all_last_ended_at` is the latest end among them. `game_id` is copied from `user_games`. A day that no session
//!   overlaps loses its row.
//! - **The read** is bounded: sessions last at most 7 days, so `started_at > first day − 7 days` on the
//!   `(user_game_id, started_at)` index finds every session that can overlap the days.
//! - **Lock order.** A write that changes several user games collects the days in [`Changes`] and recomputes them
//!   with [`Changes::apply`], which locks the user games in the order of their IDs first. Every write path writes its
//!   sessions first and locks the user games after, and the recompute takes no lock on sessions, so the two kinds of
//!   lock cannot form a cycle. A write that locks several existing sessions locks them in ID order (`sessions:delete`,
//!   a mapping that moves sessions, a new private-mode period), so two such writes cannot wait for each other in a
//!   cycle either. The user row comes before all of them where a path takes it ([`crate::privacy`]).
//! - **Every day** of one user game ([`recompute_user_game`]): after a change of `user_games.game_id` (the catalog
//!   merge, [`crate::catalog`]), and for the rebuild ([`rebuild`], `cloud-server rebuild-totals`). It also deletes the
//!   rows of days that no session overlaps.
//!
//! The write paths ([ADR 0074]): `sessions:batch` and `sessions:delete` ([`crate::api::sessions`]), a mapping that
//! moves sessions ([`crate::games::apply_mapping`], used by `:map` and `games:resolve`), a new private-mode period
//! that stores sessions as `private` ([`crate::privacy::change`], [ADR 0073]), the purge of a deleted user, and the
//! catalog merge, which moves user games to another catalog game and folds a user's two user games into one
//! ([`crate::catalog::merge`]). A new write path must call this module in its transaction and join the consistency
//! test (`crate::api::tests::rollup`).
//!
//! [ADR 0010]: ../../../docs/decisions/0010-rankings-count-every-source.md
//! [ADR 0055]: ../../../docs/decisions/0055-own-totals-from-the-rollup-with-a-consistency-test-and-a-rebuild.md
//! [ADR 0073]: ../../../docs/decisions/0073-effective-visibility-the-private-session-and-private-mode-periods.md
//! [ADR 0074]: ../../../docs/decisions/0074-migration-0004-and-the-rollup.md

use std::collections::{BTreeMap, BTreeSet};

use protocol::SessionSource;
use sqlx::{PgConnection, PgPool};
use thiserror::Error;
use time::{Date, Duration, OffsetDateTime, Time, UtcOffset};
use uuid::Uuid;

use crate::{
    reset_password,
    stats::{self, Interval, Millis},
};

/// The start of a UTC day.
pub fn day_start(day: Date) -> OffsetDateTime {
    day.with_time(Time::MIDNIGHT).assume_utc()
}

/// The UTC date of an instant.
pub fn utc_date(time: OffsetDateTime) -> Date {
    time.to_offset(UtcOffset::UTC).date()
}

/// The UTC days that a session `[start, end)` overlaps: from the day of `start` to the day of the last instant before
/// `end`. An end at midnight does not touch the day it starts. Empty when `end <= start`.
pub fn days_of(start: OffsetDateTime, end: OffsetDateTime) -> BTreeSet<Date> {
    let mut days = BTreeSet::new();
    if end <= start {
        return days;
    }
    let last = utc_date(end - Duration::NANOSECOND);
    let mut day = utc_date(start);
    loop {
        days.insert(day);
        match day.next_day() {
            Some(next) if day < last => day = next,
            _ => break,
        }
    }
    days
}

fn millis(time: OffsetDateTime) -> Millis {
    i64::try_from(time.unix_timestamp_nanos() / 1_000_000).unwrap_or(i64::MAX)
}

/// The days to recompute, per user game.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    days: BTreeMap<Uuid, BTreeSet<Date>>,
}

impl Changes {
    pub fn new() -> Self {
        Self::default()
    }

    /// The days of a session `[start, end)` of a user game.
    pub fn add_session(&mut self, user_game_id: Uuid, start: OffsetDateTime, end: OffsetDateTime) {
        let days = days_of(start, end);
        if !days.is_empty() {
            self.days.entry(user_game_id).or_default().extend(days);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.days.is_empty()
    }

    pub fn days(&self) -> &BTreeMap<Uuid, BTreeSet<Date>> {
        &self.days
    }

    /// Locks every user game in ID order, then recomputes its days. Run it in the transaction of the write.
    pub async fn apply(&self, conn: &mut PgConnection) -> Result<Recomputed, sqlx::Error> {
        let mut total = Recomputed::default();
        if self.days.is_empty() {
            return Ok(total);
        }
        let ids: Vec<Uuid> = self.days.keys().copied().collect();
        lock_user_games(conn, &ids).await?;
        for (&user_game_id, days) in &self.days {
            total += recompute(conn, user_game_id, days).await?;
        }
        Ok(total)
    }
}

/// Locks user game rows (`FOR NO KEY UPDATE`) in the order of their IDs, whatever the order of `ids`. Unknown IDs are
/// skipped.
pub async fn lock_user_games(conn: &mut PgConnection, ids: &[Uuid]) -> Result<(), sqlx::Error> {
    // The sort runs below the row locks, so the rows are locked in ID order.
    sqlx::query("SELECT id FROM user_games WHERE id = ANY($1) ORDER BY id FOR NO KEY UPDATE")
        .bind(ids)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// What a recompute wrote.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Recomputed {
    /// Rows inserted or rewritten.
    pub written: u64,
    /// Rows deleted.
    pub deleted: u64,
}

impl std::ops::AddAssign for Recomputed {
    fn add_assign(&mut self, other: Self) {
        self.written += other.written;
        self.deleted += other.deleted;
    }
}

/// A session as the recompute reads it.
struct Session {
    started_at: OffsetDateTime,
    ended_at: OffsetDateTime,
    source: SessionSource,
    public: bool,
}

type SessionRow = (OffsetDateTime, OffsetDateTime, String, String);

fn session_from(row: SessionRow) -> Session {
    let (started_at, ended_at, source, visibility) = row;
    Session {
        started_at,
        ended_at,
        // The columns' CHECKs allow only these values.
        source: SessionSource::parse(&source).unwrap_or(SessionSource::Tracked),
        public: visibility == "public",
    }
}

/// Locks the user game row and returns its user and catalog game.
async fn lock(
    conn: &mut PgConnection,
    user_game_id: Uuid,
) -> Result<(Uuid, Option<Uuid>), sqlx::Error> {
    sqlx::query_as("SELECT user_id, game_id FROM user_games WHERE id = $1 FOR NO KEY UPDATE")
        .bind(user_game_id)
        .fetch_one(&mut *conn)
        .await
}

/// Recomputes the rows of `days` of one user game from its sessions. Run it in the transaction of the write that
/// changed them. See the module docs.
pub async fn recompute(
    conn: &mut PgConnection,
    user_game_id: Uuid,
    days: &BTreeSet<Date>,
) -> Result<Recomputed, sqlx::Error> {
    let (Some(&first), Some(&last)) = (days.first(), days.last()) else {
        return Ok(Recomputed::default());
    };
    let (user_id, game_id) = lock(conn, user_game_id).await?;
    let from = day_start(first);
    let to = day_start(last) + Duration::DAY;
    let sessions: Vec<Session> = sqlx::query_as::<_, SessionRow>(
        "SELECT started_at, ended_at, source, visibility FROM game_sessions
         WHERE user_game_id = $1
           AND started_at > $2 - interval '7 days'
           AND started_at < $3
           AND ended_at > $2",
    )
    .bind(user_game_id)
    .bind(from)
    .bind(to)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(session_from)
    .collect();
    write_days(conn, user_id, user_game_id, game_id, &sessions, days).await
}

/// Recomputes every day of one user game and deletes the rows of the days that no session overlaps. For a change of
/// `user_games.game_id` and for the rebuild. Run it in a transaction.
pub async fn recompute_user_game(
    conn: &mut PgConnection,
    user_game_id: Uuid,
) -> Result<Recomputed, sqlx::Error> {
    let (user_id, game_id) = lock(conn, user_game_id).await?;
    let sessions: Vec<Session> = sqlx::query_as::<_, SessionRow>(
        "SELECT started_at, ended_at, source, visibility FROM game_sessions WHERE user_game_id = $1",
    )
    .bind(user_game_id)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(session_from)
    .collect();
    let days: BTreeSet<Date> = sessions
        .iter()
        .flat_map(|s| days_of(s.started_at, s.ended_at))
        .collect();
    let day_list: Vec<Date> = days.iter().copied().collect();
    let outside = sqlx::query(
        "DELETE FROM user_game_daily_totals WHERE user_game_id = $1 AND NOT (day = ANY($2::date[]))",
    )
    .bind(user_game_id)
    .bind(&day_list)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    let mut done = write_days(conn, user_id, user_game_id, game_id, &sessions, &days).await?;
    done.deleted += outside;
    Ok(done)
}

/// One day's sessions, clipped to the day.
#[derive(Default)]
struct DayAcc {
    all: Vec<Interval>,
    public: Vec<Interval>,
    count: i32,
    last: Option<OffsetDateTime>,
}

/// One row's values.
struct DayRow {
    day: Date,
    public: [i64; 3],
    all: [i64; 3],
    count: i32,
    last: Option<OffsetDateTime>,
}

fn seconds(ms: Millis) -> i64 {
    ms.max(0) / 1000
}

/// The rows of `days` from `sessions`, and the days that get no row. Sessions outside the days add nothing.
fn compute_days(sessions: &[Session], days: &BTreeSet<Date>) -> (Vec<DayRow>, Vec<Date>) {
    let mut acc: BTreeMap<Date, DayAcc> = BTreeMap::new();
    for session in sessions {
        let start_day = utc_date(session.started_at);
        for day in days_of(session.started_at, session.ended_at) {
            if !days.contains(&day) {
                continue;
            }
            let begin = millis(day_start(day));
            let end = begin + 86_400_000;
            let interval = Interval {
                start: millis(session.started_at).max(begin),
                end: millis(session.ended_at).min(end),
                source: session.source,
            };
            let entry = acc.entry(day).or_default();
            entry.all.push(interval);
            if session.public {
                entry.public.push(interval);
            }
            if day == start_day {
                entry.count = entry.count.saturating_add(1);
                entry.last = entry.last.max(Some(session.ended_at));
            }
        }
    }
    let mut rows = Vec::with_capacity(acc.len());
    let mut empty = Vec::new();
    for &day in days {
        match acc.remove(&day) {
            Some(entry) => {
                let all = stats::attribute(&entry.all);
                let public = stats::attribute(&entry.public);
                rows.push(DayRow {
                    day,
                    public: [
                        seconds(public.tracked),
                        seconds(public.manual),
                        seconds(public.imported),
                    ],
                    all: [
                        seconds(all.tracked),
                        seconds(all.manual),
                        seconds(all.imported),
                    ],
                    count: entry.count,
                    last: entry.last,
                });
            }
            None => empty.push(day),
        }
    }
    (rows, empty)
}

async fn write_days(
    conn: &mut PgConnection,
    user_id: Uuid,
    user_game_id: Uuid,
    game_id: Option<Uuid>,
    sessions: &[Session],
    days: &BTreeSet<Date>,
) -> Result<Recomputed, sqlx::Error> {
    let (rows, empty) = compute_days(sessions, days);
    let mut done = Recomputed::default();
    if !empty.is_empty() {
        done.deleted = sqlx::query(
            "DELETE FROM user_game_daily_totals WHERE user_game_id = $1 AND day = ANY($2::date[])",
        )
        .bind(user_game_id)
        .bind(&empty)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    }
    if !rows.is_empty() {
        let column = |f: &dyn Fn(&DayRow) -> i64| rows.iter().map(f).collect::<Vec<i64>>();
        done.written = sqlx::query(
            "INSERT INTO user_game_daily_totals
                (user_id, user_game_id, game_id, day,
                 public_tracked_seconds, public_manual_seconds, public_imported_seconds,
                 all_tracked_seconds, all_manual_seconds, all_imported_seconds,
                 all_session_count, all_last_ended_at)
             SELECT $1, $2, $3, d.day, d.pt, d.pm, d.pi, d.at, d.am, d.ai, d.count, d.last
             FROM UNNEST($4::date[], $5::bigint[], $6::bigint[], $7::bigint[], $8::bigint[], $9::bigint[],
                         $10::bigint[], $11::integer[], $12::timestamptz[])
                  AS d (day, pt, pm, pi, at, am, ai, count, last)
             ON CONFLICT (user_game_id, day) DO UPDATE SET
                 user_id = EXCLUDED.user_id,
                 game_id = EXCLUDED.game_id,
                 public_tracked_seconds = EXCLUDED.public_tracked_seconds,
                 public_manual_seconds = EXCLUDED.public_manual_seconds,
                 public_imported_seconds = EXCLUDED.public_imported_seconds,
                 all_tracked_seconds = EXCLUDED.all_tracked_seconds,
                 all_manual_seconds = EXCLUDED.all_manual_seconds,
                 all_imported_seconds = EXCLUDED.all_imported_seconds,
                 all_session_count = EXCLUDED.all_session_count,
                 all_last_ended_at = EXCLUDED.all_last_ended_at",
        )
        .bind(user_id)
        .bind(user_game_id)
        .bind(game_id)
        .bind(rows.iter().map(|r| r.day).collect::<Vec<_>>())
        .bind(column(&|r| r.public[0]))
        .bind(column(&|r| r.public[1]))
        .bind(column(&|r| r.public[2]))
        .bind(column(&|r| r.all[0]))
        .bind(column(&|r| r.all[1]))
        .bind(column(&|r| r.all[2]))
        .bind(rows.iter().map(|r| r.count).collect::<Vec<_>>())
        .bind(rows.iter().map(|r| r.last).collect::<Vec<_>>())
        .execute(&mut *conn)
        .await?
        .rows_affected();
    }
    Ok(done)
}

// ---------------------------------------------------------------------------------------------------------------
// The rebuild

/// Why [`rebuild`] did nothing. The text is for the operator.
#[derive(Debug, Error)]
pub enum RebuildError {
    #[error("{0}")]
    NotReady(String),
    #[error("no user has this email or username")]
    UnknownUser,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl From<sqlx::Error> for RebuildError {
    fn from(error: sqlx::Error) -> Self {
        Self::Other(error.into())
    }
}

impl From<reset_password::ResetError> for RebuildError {
    fn from(error: reset_password::ResetError) -> Self {
        match error {
            reset_password::ResetError::NotReady(text) => Self::NotReady(text),
            reset_password::ResetError::UnknownUser => Self::UnknownUser,
            reset_password::ResetError::Other(error) => Self::Other(error),
        }
    }
}

/// What [`rebuild`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rebuilt {
    pub user_games: u64,
    pub rows: Recomputed,
}

/// `cloud-server rebuild-totals [<email-or-username>]` ([ADR 0055], [ADR 0074]): checks that the database has exactly
/// this binary's migrations, then recomputes every day of every user game of every user that is not deleted, or of
/// the user named by `who` (email with `@`, else username, as `reset-password` finds them), one user game per
/// transaction under the recompute's lock. Safe while the server runs: the rollup holds only derived data. Writes no
/// audit row.
///
/// [ADR 0055]: ../../../docs/decisions/0055-own-totals-from-the-rollup-with-a-consistency-test-and-a-rebuild.md
/// [ADR 0074]: ../../../docs/decisions/0074-migration-0004-and-the-rollup.md
pub async fn rebuild(pool: &PgPool, who: Option<&str>) -> Result<Rebuilt, RebuildError> {
    let mut conn = pool.acquire().await?;
    reset_password::check_schema(&mut conn).await?;
    let user = match who {
        None => None,
        Some(who) => Some(
            reset_password::find_user(&mut conn, who)
                .await?
                .ok_or(RebuildError::UnknownUser)?
                .0,
        ),
    };
    // Tombstones have no user games after the purge; a purge that stopped half-way is the purge's to finish.
    let user_games: Vec<Uuid> = sqlx::query_scalar(
        "SELECT ug.id FROM user_games ug JOIN users u ON u.id = ug.user_id
         WHERE u.deleted_at IS NULL AND ($1::uuid IS NULL OR ug.user_id = $1)
         ORDER BY ug.id",
    )
    .bind(user)
    .fetch_all(&mut *conn)
    .await?;
    drop(conn);
    let mut rebuilt = Rebuilt::default();
    for user_game_id in user_games {
        let mut tx = pool.begin().await?;
        rebuilt.rows += recompute_user_game(&mut tx, user_game_id).await?;
        tx.commit().await?;
        rebuilt.user_games += 1;
    }
    Ok(rebuilt)
}

/// The text that `main` prints on stdout after a rebuild.
pub fn report(rebuilt: &Rebuilt) -> String {
    format!(
        "Rebuilt the daily totals of {} user game(s): {} row(s) written, {} row(s) deleted.\n",
        rebuilt.user_games, rebuilt.rows.written, rebuilt.rows.deleted
    )
}

#[cfg(test)]
mod tests {
    use time::format_description::well_known::Rfc3339;

    use super::*;

    /// An RFC 3339 time.
    fn t(text: &str) -> OffsetDateTime {
        OffsetDateTime::parse(text, &Rfc3339).unwrap()
    }

    /// A date as `YYYY-MM-DD`.
    fn d(text: &str) -> Date {
        t(&format!("{text}T00:00:00Z")).date()
    }

    #[test]
    fn a_session_touches_the_utc_days_it_overlaps() {
        // Within one day.
        assert_eq!(
            days_of(t("2026-01-01T10:00:00Z"), t("2026-01-01T11:00:00Z")),
            BTreeSet::from([d("2026-01-01")])
        );
        // Across midnight.
        assert_eq!(
            days_of(t("2026-01-01T23:30:00Z"), t("2026-01-02T00:30:00Z")),
            BTreeSet::from([d("2026-01-01"), d("2026-01-02")])
        );
        // An end exactly at midnight does not touch the next day; a start at midnight is in its day.
        assert_eq!(
            days_of(t("2026-01-01T22:00:00Z"), t("2026-01-02T00:00:00Z")),
            BTreeSet::from([d("2026-01-01")])
        );
        assert_eq!(
            days_of(t("2026-01-02T00:00:00Z"), t("2026-01-02T00:00:00.001Z")),
            BTreeSet::from([d("2026-01-02")])
        );
        // Seven days from midday: eight days; from midnight to midnight: seven.
        let days = days_of(t("2026-02-26T12:00:00Z"), t("2026-03-05T12:00:00Z"));
        assert_eq!(days.len(), 8);
        assert_eq!(days.first(), Some(&d("2026-02-26")));
        assert_eq!(days.last(), Some(&d("2026-03-05")));
        assert_eq!(
            days_of(t("2026-03-01T00:00:00Z"), t("2026-03-08T00:00:00Z")).len(),
            7
        );
        // Another offset is read in UTC.
        assert_eq!(
            days_of(
                t("2026-01-02T00:30:00+01:00"),
                t("2026-01-02T01:30:00+01:00")
            ),
            BTreeSet::from([d("2026-01-01"), d("2026-01-02")])
        );
        // Empty and reversed.
        assert!(days_of(t("2026-01-01T10:00:00Z"), t("2026-01-01T10:00:00Z")).is_empty());
        assert!(days_of(t("2026-01-01T10:00:00Z"), t("2026-01-01T09:00:00Z")).is_empty());
    }

    #[test]
    fn days_are_clipped_merged_and_counted_by_their_start() {
        let s = |start: OffsetDateTime, end: OffsetDateTime, source, public| Session {
            started_at: start,
            ended_at: end,
            source,
            public,
        };
        let sessions = [
            // 22:00–02:00 across midnight, private tracked.
            s(
                t("2026-01-01T22:00:00Z"),
                t("2026-01-02T02:00:00Z"),
                SessionSource::Tracked,
                false,
            ),
            // A public manual one that overlaps it on the 2nd, 01:00–03:00.
            s(
                t("2026-01-02T01:00:00Z"),
                t("2026-01-02T03:00:00Z"),
                SessionSource::Manual,
                true,
            ),
            // Below one second on the 3rd.
            s(
                t("2026-01-03T05:00:00Z"),
                t("2026-01-03T05:00:00.999Z"),
                SessionSource::Imported,
                true,
            ),
        ];
        let days = BTreeSet::from([
            d("2026-01-01"),
            d("2026-01-02"),
            d("2026-01-03"),
            d("2026-01-04"),
        ]);
        let (rows, empty) = compute_days(&sessions, &days);
        assert_eq!(empty, [d("2026-01-04")]);
        let row = |day: Date| rows.iter().find(|r| r.day == day).unwrap();
        let first = row(d("2026-01-01"));
        assert_eq!(
            (first.all, first.public, first.count),
            ([7200, 0, 0], [0, 0, 0], 1)
        );
        assert_eq!(first.last, Some(t("2026-01-02T02:00:00Z")));
        let second = row(d("2026-01-02"));
        assert_eq!(
            (second.all, second.public, second.count),
            ([7200, 3600, 0], [0, 7200, 0], 1)
        );
        assert_eq!(second.last, Some(t("2026-01-02T03:00:00Z")));
        let third = row(d("2026-01-03"));
        assert_eq!(
            (third.all, third.public, third.count),
            ([0, 0, 0], [0, 0, 0], 1)
        );
    }
}
