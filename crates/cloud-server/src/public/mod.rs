//! What users see of each other ([ADR 0073], [ADR 0076]): the reads behind the presence feed ([`feed`]), the rankings
//! ([`rankings`]), the shared stats of a game ([`game_stats`]) and the public profiles ([`profiles`]), with the
//! per-replica cache of the ranking sums ([`cache`]).
//!
//! Every read here keeps only **eligible users** ([`eligible_user!`]): active, not deleted, without a pending
//! deletion, and with `default_visibility = 'public'`. A game is shown only when it is identified, by the rule of
//! [ADR 0071] ([`public_game_columns!`]). Only public play counts: the code here reads the `public_*` set of the
//! rollup and never the columns that count every visibility, which serve only the user's own totals ([ADR 0074]).
//! A unit test below reads the source of every file here and fails when the prefix of those columns appears in it
//! ([ADR 0076] § Keeping them out); so a helper that a module here needs lives here too, and the window that counts
//! every day is called "ever" in the code here (the API's name for it has that prefix).
//!
//! [ADR 0071]: ../../../docs/decisions/0071-s2-owner-decisions-deleted-user-game-saves-unverified-games-and-the-rolling-week.md
//! [ADR 0073]: ../../../docs/decisions/0073-effective-visibility-the-private-session-and-private-mode-periods.md
//! [ADR 0074]: ../../../docs/decisions/0074-migration-0004-and-the-rollup.md
//! [ADR 0076]: ../../../docs/decisions/0076-public-profiles-shared-game-stats-and-rankings.md

pub mod cache;
pub mod feed;
pub mod game_stats;
pub mod profiles;
pub mod rankings;

use std::collections::HashMap;

use protocol::{PeriodTotals, PublicGame, PublicUser, SourceSeconds};
use sqlx::{PgConnection, Row, postgres::PgRow};
use time::{Date, Duration};
use uuid::Uuid;

/// The SQL condition of an eligible user, on the `users` row aliased `u` ([ADR 0073] § Reading). A macro, so
/// `concat!` builds static SQL with it.
///
/// [ADR 0073]: ../../../docs/decisions/0073-effective-visibility-the-private-session-and-private-mode-periods.md
macro_rules! eligible_user {
    () => {
        "(u.is_active AND u.deleted_at IS NULL AND u.deletion_requested_at IS NULL
          AND u.default_visibility = 'public')"
    };
}
pub(crate) use eligible_user;

/// The SQL condition of a user who is private now, on the `users` row aliased `u`: a private default, or a private
/// session that runs ([`crate::privacy::is_private_now`]).
macro_rules! private_now {
    () => {
        "(u.default_visibility = 'private' OR coalesce(u.private_mode_until > clock_timestamp(), false))"
    };
}
pub(crate) use private_now;

/// The columns of a [`protocol::PublicGame`], on the user game aliased `ug` joined to its catalog game `g` (an inner
/// join: an unidentified game has no row): the catalog game's ID, its name when it is verified or else the player's
/// own display name of the user game ([ADR 0071]), whether it is verified, and its SGDB ID as the catalog stores it
/// (decimal text; the first by ID, as for the user's own games; `NULL` for a game without one). Read them with
/// [`public_game_from_row`].
///
/// [ADR 0071]: ../../../docs/decisions/0071-s2-owner-decisions-deleted-user-game-saves-unverified-games-and-the-rolling-week.md
macro_rules! public_game_columns {
    () => {
        "g.id AS game_id,
         CASE WHEN g.verified_at IS NOT NULL THEN g.name ELSE ug.display_name END AS game_name,
         g.verified_at IS NOT NULL AS game_verified,
         (SELECT e.external_id FROM game_external_ids e
          WHERE e.game_id = g.id AND e.provider = 'sgdb' ORDER BY e.id LIMIT 1) AS game_sgdb_id"
    };
}
pub(crate) use public_game_columns;

/// The [`PublicGame`] of a row with the [`public_game_columns!`]. `game_id` is read as an `Option` so that a row whose
/// user game is not identified gives `None`.
pub fn public_game_from_row(row: &PgRow) -> Result<Option<PublicGame>, sqlx::Error> {
    let Some(game_id) = row.try_get::<Option<Uuid>, _>("game_id")? else {
        return Ok(None);
    };
    Ok(Some(PublicGame {
        game_id,
        name: row.try_get("game_name")?,
        verified: row.try_get("game_verified")?,
        sgdb_id: sgdb_id(row.try_get("game_sgdb_id")?),
    }))
}

/// An SGDB ID as the catalog stores it (decimal text, checked by the schema) as a number.
fn sgdb_id(external_id: Option<String>) -> Option<u64> {
    external_id.and_then(|id| id.parse().ok())
}

/// Public seconds by source as the database sums them, before they become the API's `u32`s.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sums {
    pub tracked: i64,
    pub manual: i64,
    pub imported: i64,
    /// The imported offsets; `0` in a week.
    pub offset: i64,
}

impl Sums {
    /// The sources, each saturating at `u32::MAX` ([ADR 0072] § Sizes).
    ///
    /// [ADR 0072]: ../../../docs/decisions/0072-c2-social-wire-types-their-release-and-the-s2-routes.md
    pub fn sources(&self) -> SourceSeconds {
        SourceSeconds {
            tracked: saturate(self.tracked),
            manual: saturate(self.manual),
            imported: saturate(self.imported),
            offset: saturate(self.offset),
        }
    }

    /// The sum of the four.
    pub fn total(&self) -> i64 {
        self.tracked
            .saturating_add(self.manual)
            .saturating_add(self.imported)
            .saturating_add(self.offset)
    }

    /// Adds another set, source by source.
    pub fn add(&mut self, other: &Sums) {
        self.tracked = self.tracked.saturating_add(other.tracked);
        self.manual = self.manual.saturating_add(other.manual);
        self.imported = self.imported.saturating_add(other.imported);
        self.offset = self.offset.saturating_add(other.offset);
    }
}

/// A sum of seconds as a `u32`, saturating; a negative sum (never stored) is `0`.
pub fn saturate(seconds: i64) -> u32 {
    u32::try_from(seconds.max(0)).unwrap_or(u32::MAX)
}

/// Adds two sets of sources, each saturating.
pub fn add_sources(a: SourceSeconds, b: SourceSeconds) -> SourceSeconds {
    SourceSeconds {
        tracked: a.tracked.saturating_add(b.tracked),
        manual: a.manual.saturating_add(b.manual),
        imported: a.imported.saturating_add(b.imported),
        offset: a.offset.saturating_add(b.offset),
    }
}

/// A [`PeriodTotals`] of these sums.
pub fn period(sums: &Sums) -> PeriodTotals {
    let sources = sums.sources();
    PeriodTotals {
        total_seconds: sources.total(),
        sources,
    }
}

/// The first and the last UTC day of the week that ends `today`: today and the 6 days before it ([ADR 0071]).
///
/// [ADR 0071]: ../../../docs/decisions/0071-s2-owner-decisions-deleted-user-game-saves-unverified-games-and-the-rolling-week.md
pub fn week_days(today: Date) -> (Date, Date) {
    let first = today
        .checked_sub(Duration::days(i64::from(protocol::RANKING_WEEK_DAYS) - 1))
        .unwrap_or(Date::MIN);
    (first, today)
}

/// A day as `YYYY-MM-DD`.
pub fn format_day(day: Date) -> String {
    format!(
        "{:04}-{:02}-{:02}",
        day.year(),
        u8::from(day.month()),
        day.day()
    )
}

/// Of these users, the eligible ones ([`eligible_user!`]), read now, with their public names: the eligibility that
/// every public read applies after the cache ([ADR 0076] § The cache). One query.
///
/// [ADR 0076]: ../../../docs/decisions/0076-public-profiles-shared-game-stats-and-rankings.md
pub async fn eligible_users(
    conn: &mut PgConnection,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, PublicUser>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, String, Option<String>, Option<Uuid>)> = sqlx::query_as(concat!(
        "SELECT u.id, u.username, u.display_name, u.profile_picture_id FROM users u WHERE u.id = ANY($1) AND ",
        eligible_user!()
    ))
    .bind(ids)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, username, display_name, avatar)| {
            (
                id,
                PublicUser {
                    id,
                    username,
                    display_name,
                    // Every logged-in user sees the current picture of an eligible user (ADR 0081 § 4).
                    avatar,
                },
            )
        })
        .collect())
}

/// A catalog game that has shared stats and a ranking: verified and not merged into another one. Named by the catalog
/// ([ADR 0071]). `None` for any other ID.
///
/// [ADR 0071]: ../../../docs/decisions/0071-s2-owner-decisions-deleted-user-game-saves-unverified-games-and-the-rolling-week.md
pub async fn verified_game(
    conn: &mut PgConnection,
    game_id: Uuid,
) -> Result<Option<PublicGame>, sqlx::Error> {
    let row: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT g.name,
                (SELECT e.external_id FROM game_external_ids e
                 WHERE e.game_id = g.id AND e.provider = 'sgdb' ORDER BY e.id LIMIT 1)
         FROM games g
         WHERE g.id = $1 AND g.verified_at IS NOT NULL AND g.merged_into_game_id IS NULL",
    )
    .bind(game_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map(|(name, external_id)| PublicGame {
        game_id,
        name,
        verified: true,
        sgdb_id: sgdb_id(external_id),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every file of this folder, with its source text ([ADR 0076] § Keeping them out).
    ///
    /// [ADR 0076]: ../../../docs/decisions/0076-public-profiles-shared-game-stats-and-rankings.md
    const SOURCES: &[(&str, &str)] = &[
        ("cache.rs", include_str!("cache.rs")),
        ("feed.rs", include_str!("feed.rs")),
        ("game_stats.rs", include_str!("game_stats.rs")),
        ("mod.rs", include_str!("mod.rs")),
        ("profiles.rs", include_str!("profiles.rs")),
        ("rankings.rs", include_str!("rankings.rs")),
    ];

    #[test]
    fn no_public_module_names_a_column_of_every_visibility() {
        // Built from two pieces, so this file does not contain it.
        let prefix = concat!("al", "l_");
        for (name, text) in SOURCES {
            for (number, line) in text.lines().enumerate() {
                assert!(
                    !line.contains(prefix),
                    "src/public/{name}:{}: `{prefix}` in a public module: {line}",
                    number + 1
                );
            }
        }
    }

    /// The files outside this folder that build public answers from its reads: the routes of rankings, game stats and
    /// profiles, and the presence feed and its events.
    const BUILDERS: &[(&str, &str)] = &[
        ("src/api/public.rs", include_str!("../api/public.rs")),
        ("src/api/presence.rs", include_str!("../api/presence.rs")),
        ("src/presence.rs", include_str!("../presence.rs")),
    ];

    #[test]
    fn no_file_that_builds_public_answers_names_a_column_of_every_visibility() {
        let prefix = concat!("al", "l_");
        // The wire name of the all-time window (a field of `PublicTotals`, a `window` of the rankings) is not a column.
        let wire_name = concat!("al", "l_time");
        for (name, text) in BUILDERS {
            for (number, line) in text.lines().enumerate() {
                assert!(
                    !line.replace(wire_name, "").contains(prefix),
                    "{name}:{}: `{prefix}` in a file that builds public answers: {line}",
                    number + 1
                );
            }
        }
    }

    #[test]
    fn the_source_test_reads_every_file_of_the_folder() {
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/src/public");
        let mut files: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        files.sort();
        let listed: Vec<&str> = SOURCES.iter().map(|(name, _)| *name).collect();
        assert_eq!(files, listed, "add every file of src/public to SOURCES");
    }

    #[test]
    fn sums_saturate_and_the_week_has_seven_days() {
        let sums = Sums {
            tracked: i64::from(u32::MAX) + 5,
            manual: 1,
            imported: 0,
            offset: -3,
        };
        let sources = sums.sources();
        assert_eq!(sources.tracked, u32::MAX);
        assert_eq!(sources.offset, 0);
        assert_eq!(period(&sums).total_seconds, u32::MAX);
        let today = Date::from_calendar_date(2026, time::Month::March, 3).unwrap();
        let (first, last) = week_days(today);
        assert_eq!(format_day(first), "2026-02-25");
        assert_eq!(format_day(last), "2026-03-03");
    }
}
