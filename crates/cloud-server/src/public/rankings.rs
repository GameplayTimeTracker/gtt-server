//! Rankings ([ADR 0076] § Rankings): the sums behind them, cached per window and game ([`super::cache`]), and the
//! ranks.
//!
//! - **The sums** ([`compute`]): one query per window and game, over the `public_*` seconds of the rollup, grouped by
//!   user. Rows of deleted user games do not count. The week sums the rows of today (UTC) and the 6 days before it;
//!   "ever" sums every row and adds the imported offsets of the user games counted: for a game, the not deleted user
//!   games with that catalog game; for every game, every not deleted user game, the unidentified ones too.
//! - **After the cache** ([`ranking`]): the eligible users are read fresh (one query, [`super::eligible_users`]), then a
//!   user with less than [`RANKING_MIN_SECONDS`] of the ranked value leaves, then the ranks: by the ranked value, best
//!   first; ties share a rank (1, 1, 3) and are ordered by username (case folded, then as stored, then by ID). The
//!   answer has the first [`RANKING_MAX_ENTRIES`] and the caller's own entry when it is below them.
//!
//! [ADR 0076]: ../../../../docs/decisions/0076-public-profiles-shared-game-stats-and-rankings.md

use std::{cmp::Ordering, collections::HashMap, sync::Arc};

use protocol::{
    PublicUser, RANKING_MAX_ENTRIES, RANKING_MIN_SECONDS, Ranking, RankingBy, RankingEntry,
    RankingQuery, RankingWindow, WireTime,
};
use sqlx::{PgConnection, PgPool};
use time::Date;
use uuid::Uuid;

use crate::public::{
    Sums,
    cache::{Computed, RankingCache, UserSums},
    eligible_users, format_day, verified_game, week_days,
};

/// The start of a query of the public seconds of the rollup rows of user games that are not deleted, by user (the
/// caller adds the filters and the `GROUP BY`).
macro_rules! day_sums {
    () => {
        "SELECT r.user_id,
                sum(r.public_tracked_seconds)::bigint AS tracked,
                sum(r.public_manual_seconds)::bigint AS manual,
                sum(r.public_imported_seconds)::bigint AS imported
         FROM user_game_daily_totals r
         JOIN user_games ug ON ug.id = r.user_game_id
         WHERE ug.deleted_at IS NULL"
    };
}

/// The week: the rows of the days `$1` to `$2`, every game. No offsets.
const WEEK_EVERY_GAME: &str = concat!(
    day_sums!(),
    " AND r.day BETWEEN $1 AND $2
      GROUP BY r.user_id
      HAVING sum(r.public_tracked_seconds + r.public_manual_seconds + r.public_imported_seconds) > 0"
);

/// The week of the catalog game `$3`.
const WEEK_ONE_GAME: &str = concat!(
    day_sums!(),
    " AND r.game_id = $3 AND r.day BETWEEN $1 AND $2
      GROUP BY r.user_id
      HAVING sum(r.public_tracked_seconds + r.public_manual_seconds + r.public_imported_seconds) > 0"
);

/// Every day, plus the offsets of the user games counted. A user with only an offset counts too.
macro_rules! ever_sums {
    ($day_filter:literal, $offset_filter:literal) => {
        concat!(
            "WITH d AS (",
            day_sums!(),
            $day_filter,
            " GROUP BY r.user_id),
             o AS (
               SELECT io.user_id, sum(io.seconds)::bigint AS seconds
               FROM imported_offsets io
               JOIN user_games ug ON ug.id = io.user_game_id
               WHERE ug.deleted_at IS NULL",
            $offset_filter,
            " GROUP BY io.user_id)
             SELECT coalesce(d.user_id, o.user_id) AS user_id,
                    coalesce(d.tracked, 0)::bigint AS tracked,
                    coalesce(d.manual, 0)::bigint AS manual,
                    coalesce(d.imported, 0)::bigint AS imported,
                    coalesce(o.seconds, 0)::bigint AS offset_seconds
             FROM d FULL JOIN o ON o.user_id = d.user_id
             WHERE coalesce(d.tracked, 0) + coalesce(d.manual, 0) + coalesce(d.imported, 0)
                   + coalesce(o.seconds, 0) > 0"
        )
    };
}

/// Every day of every game, with every offset of a not deleted user game.
const EVER_EVERY_GAME: &str = ever_sums!("", "");
/// Every day of the catalog game `$1`, with the offsets of the user games of it.
const EVER_ONE_GAME: &str = ever_sums!(" AND r.game_id = $1", " AND ug.game_id = $1");

type SumRow = (Uuid, i64, i64, i64, i64);

/// The sums of one window and game, for every user with public time in it (or, ever, an offset), before eligibility.
pub async fn compute(
    conn: &mut PgConnection,
    window: RankingWindow,
    game: Option<Uuid>,
    today: Date,
) -> Result<Vec<UserSums>, sqlx::Error> {
    let rows: Vec<SumRow> = match window {
        RankingWindow::Week => {
            let (first, last) = week_days(today);
            let query = match game {
                Some(game) => sqlx::query_as(WEEK_ONE_GAME)
                    .bind(first)
                    .bind(last)
                    .bind(game),
                None => sqlx::query_as(WEEK_EVERY_GAME).bind(first).bind(last),
            };
            let rows: Vec<(Uuid, i64, i64, i64)> = query.fetch_all(&mut *conn).await?;
            rows.into_iter()
                .map(|(user, tracked, manual, imported)| (user, tracked, manual, imported, 0))
                .collect()
        }
        RankingWindow::AllTime => match game {
            Some(game) => {
                sqlx::query_as(EVER_ONE_GAME)
                    .bind(game)
                    .fetch_all(&mut *conn)
                    .await?
            }
            None => {
                sqlx::query_as(EVER_EVERY_GAME)
                    .fetch_all(&mut *conn)
                    .await?
            }
        },
    };
    Ok(rows
        .into_iter()
        .map(|(user_id, tracked, manual, imported, offset)| UserSums {
            user_id,
            sums: Sums {
                tracked,
                manual,
                imported,
                offset,
            },
        })
        .collect())
}

/// The cached sums of one window and game, computed on a miss ([`RankingCache::get_or_compute`]).
pub async fn cached(
    pool: &PgPool,
    cache: &RankingCache,
    window: RankingWindow,
    game: Option<Uuid>,
) -> Result<Arc<Computed>, sqlx::Error> {
    cache
        .get_or_compute((window, game), |today| async move {
            let mut conn = pool.acquire().await?;
            compute(&mut conn, window, game, today).await
        })
        .await
}

/// The value a ranking is by.
fn ranked_value(by: RankingBy, sums: &Sums) -> u32 {
    let sources = sums.sources();
    match by {
        RankingBy::Total => sources.total(),
        RankingBy::Tracked => sources.tracked,
    }
}

fn by_username(a: &PublicUser, b: &PublicUser) -> Ordering {
    a.username
        .to_lowercase()
        .cmp(&b.username.to_lowercase())
        .then_with(|| a.username.cmp(&b.username))
        .then_with(|| a.id.cmp(&b.id))
}

/// The ranked entries of the eligible users with at least [`RANKING_MIN_SECONDS`] of the ranked value, best first,
/// every one of them.
pub fn rank(
    users: &[UserSums],
    eligible: &HashMap<Uuid, PublicUser>,
    by: RankingBy,
) -> Vec<RankingEntry> {
    let mut ranked: Vec<(u32, &PublicUser, &Sums)> = users
        .iter()
        .filter_map(|user| {
            let public = eligible.get(&user.user_id)?;
            let value = ranked_value(by, &user.sums);
            (value >= RANKING_MIN_SECONDS).then_some((value, public, &user.sums))
        })
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| by_username(a.1, b.1)));
    let mut entries = Vec::with_capacity(ranked.len());
    let mut rank = 0;
    let mut previous = None;
    for (index, (value, user, sums)) in ranked.into_iter().enumerate() {
        if previous != Some(value) {
            rank = u32::try_from(index + 1).unwrap_or(u32::MAX);
            previous = Some(value);
        }
        let sources = sums.sources();
        entries.push(RankingEntry {
            rank,
            user: user.clone(),
            total_seconds: sources.total(),
            sources,
        });
    }
    entries
}

/// Cuts the ranked entries to the first [`RANKING_MAX_ENTRIES`], and returns the caller's own entry when it is below
/// them.
pub fn cut(
    mut entries: Vec<RankingEntry>,
    caller: Uuid,
) -> (Vec<RankingEntry>, Option<RankingEntry>) {
    let max = usize::try_from(RANKING_MAX_ENTRIES).unwrap_or(usize::MAX);
    let me = entries
        .iter()
        .skip(max)
        .find(|entry| entry.user.id == caller)
        .cloned();
    entries.truncate(max);
    (entries, me)
}

/// `GET /api/v1/rankings`: `None` when `game_id` is not a verified catalog game.
pub async fn ranking(
    pool: &PgPool,
    cache: &RankingCache,
    caller: Uuid,
    query: RankingQuery,
) -> Result<Option<Ranking>, sqlx::Error> {
    let by = query.by.unwrap_or_default();
    let game = match query.game_id {
        Some(id) => {
            let mut conn = pool.acquire().await?;
            match verified_game(&mut conn, id).await? {
                Some(game) => Some(game),
                None => return Ok(None),
            }
        }
        None => None,
    };
    let computed = cached(pool, cache, query.window, query.game_id).await?;
    let ids: Vec<Uuid> = computed.users.iter().map(|user| user.user_id).collect();
    let mut conn = pool.acquire().await?;
    let eligible = eligible_users(&mut conn, &ids).await?;
    let (entries, me) = cut(rank(&computed.users, &eligible, by), caller);
    let (from_day, to_day) = match query.window {
        RankingWindow::Week => {
            let (first, last) = week_days(computed.today);
            (Some(format_day(first)), Some(format_day(last)))
        }
        RankingWindow::AllTime => (None, None),
    };
    Ok(Some(Ranking {
        window: query.window,
        by,
        game,
        from_day,
        to_day,
        computed_at: WireTime::try_from(computed.computed_at)
            .map_err(|error| sqlx::Error::Decode(error.to_string().into()))?,
        entries,
        me,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u32) -> Uuid {
        Uuid::from_u128(u128::from(n))
    }

    fn user(n: u32, name: &str) -> PublicUser {
        PublicUser {
            id: id(n),
            username: name.to_owned(),
            display_name: None,
            avatar: None,
        }
    }

    fn sums(n: u32, tracked: i64, manual: i64) -> UserSums {
        UserSums {
            user_id: id(n),
            sums: Sums {
                tracked,
                manual,
                ..Sums::default()
            },
        }
    }

    fn ranks(entries: &[RankingEntry]) -> Vec<(u32, &str)> {
        entries
            .iter()
            .map(|entry| (entry.rank, entry.user.username.as_str()))
            .collect()
    }

    #[test]
    fn ties_share_a_rank_and_order_by_username() {
        let eligible: HashMap<Uuid, PublicUser> = [
            user(1, "dora"),
            user(2, "Bob"),
            user(3, "alice"),
            user(4, "carl"),
            user(5, "eve"),
        ]
        .into_iter()
        .map(|user| (user.id, user))
        .collect();
        let users = [
            sums(1, 100, 0),
            sums(2, 600, 0),
            sums(3, 600, 0),
            sums(4, 0, 600),
            sums(5, 59, 0),
            // Not eligible.
            sums(6, 9000, 0),
        ];
        let total = rank(&users, &eligible, RankingBy::Total);
        assert_eq!(
            ranks(&total),
            vec![(1, "alice"), (1, "Bob"), (1, "carl"), (4, "dora")]
        );
        assert_eq!(total[0].total_seconds, 600);
        let tracked = rank(&users, &eligible, RankingBy::Tracked);
        assert_eq!(ranks(&tracked), vec![(1, "alice"), (1, "Bob"), (3, "dora")]);
        // The entry's total is every source, whatever the ranking is by.
        let users = [sums(4, 60, 600)];
        let tracked = rank(&users, &eligible, RankingBy::Tracked);
        assert_eq!(tracked[0].total_seconds, 660);
    }

    #[test]
    fn the_cut_keeps_a_hundred_and_the_caller_below_them() {
        let entries: Vec<RankingEntry> = (0..105)
            .map(|n| RankingEntry {
                rank: n + 1,
                user: user(n, &format!("u{n:03}")),
                total_seconds: 60,
                sources: Default::default(),
            })
            .collect();
        let (top, me) = cut(entries.clone(), id(102));
        assert_eq!(top.len(), 100);
        assert_eq!(me.unwrap().rank, 103);
        let (_, me) = cut(entries.clone(), id(99));
        assert_eq!(me, None);
        let (_, me) = cut(entries, id(500));
        assert_eq!(me, None);
    }
}
