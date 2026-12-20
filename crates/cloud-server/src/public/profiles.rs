//! Public profiles ([ADR 0076] § Public profiles), not cached: each one is a sum over at most one rollup row per day
//! of the user's history.
//!
//! - **Who**: an eligible user ([`super::eligible_user!`]). Any other ID, deleted, disabled, pending deletion or with
//!   a private default, is `None` (the route's `404`), except the caller's own profile while the caller is active:
//!   then the only reason left is the private default, and the profile is built as for others, with
//!   `visible_to_others: false`. It shows the public numbers as stored, which are what others would see if the default
//!   were public; `now_playing` is empty, as the feed shows nothing of the user.
//! - **Totals**: the public seconds by source of every not deleted user game, the unidentified ones too, for the week
//!   and ever, with the imported offsets in "ever".
//! - **Games**: each identified, not deleted user game with public time (ever) or an offset, named by the rule of
//!   [ADR 0071] ([`super::public_game_columns!`]), with its week and ever; the most played (ever, every source) first,
//!   then by name and catalog ID.
//! - **Now playing**: [`super::feed::live_entries`] of the user.
//!
//! [ADR 0071]: ../../../../docs/decisions/0071-s2-owner-decisions-deleted-user-game-saves-unverified-games-and-the-rolling-week.md
//! [ADR 0076]: ../../../../docs/decisions/0076-public-profiles-shared-game-stats-and-rankings.md

use protocol::{LivePresence, PeriodTotals, PublicGame, PublicUser, WireTime};
use sqlx::{PgConnection, Row};
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::public::{
    Sums, eligible_user,
    feed::{Scope, live_entries},
    period, public_game_columns, week_days,
};

/// One game of a [`Profile`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileGame {
    pub game: PublicGame,
    pub week: PeriodTotals,
    pub ever: PeriodTotals,
}

/// A public profile, before it becomes the API's shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub user: PublicUser,
    pub member_since: WireTime,
    pub visible_to_others: bool,
    pub now_playing: Vec<LivePresence>,
    pub week: PeriodTotals,
    pub ever: PeriodTotals,
    pub games: Vec<ProfileGame>,
}

/// The user row: the public names, when the account was made, whether the user is eligible, and whether the user is
/// active (not disabled, not deleted, no pending deletion).
type UserRow = (
    Uuid,
    Option<String>,
    Option<String>,
    OffsetDateTime,
    bool,
    bool,
);

/// The sums of each not deleted user game of the user with a rollup row or an offset: the week (`$2` to `$3`) and
/// every day, and the offsets.
const GAME_SUMS: &str = concat!(
    "WITH d AS (
       SELECT r.user_game_id,
              sum(r.public_tracked_seconds)::bigint AS tracked,
              sum(r.public_manual_seconds)::bigint AS manual,
              sum(r.public_imported_seconds)::bigint AS imported,
              coalesce(sum(r.public_tracked_seconds) FILTER (WHERE r.day BETWEEN $2 AND $3), 0)::bigint
                AS week_tracked,
              coalesce(sum(r.public_manual_seconds) FILTER (WHERE r.day BETWEEN $2 AND $3), 0)::bigint
                AS week_manual,
              coalesce(sum(r.public_imported_seconds) FILTER (WHERE r.day BETWEEN $2 AND $3), 0)::bigint
                AS week_imported
       FROM user_game_daily_totals r
       WHERE r.user_id = $1
       GROUP BY r.user_game_id
     ),
     o AS (
       SELECT io.user_game_id, sum(io.seconds)::bigint AS seconds
       FROM imported_offsets io
       WHERE io.user_id = $1
       GROUP BY io.user_game_id
     )
     SELECT ug.id, ",
    public_game_columns!(),
    ",
            coalesce(d.tracked, 0)::bigint AS tracked,
            coalesce(d.manual, 0)::bigint AS manual,
            coalesce(d.imported, 0)::bigint AS imported,
            coalesce(d.week_tracked, 0)::bigint AS week_tracked,
            coalesce(d.week_manual, 0)::bigint AS week_manual,
            coalesce(d.week_imported, 0)::bigint AS week_imported,
            coalesce(o.seconds, 0)::bigint AS offset_seconds,
            o.user_game_id IS NOT NULL AS has_offset
     FROM user_games ug
     LEFT JOIN d ON d.user_game_id = ug.id
     LEFT JOIN o ON o.user_game_id = ug.id
     LEFT JOIN games g ON g.id = ug.game_id
     WHERE ug.user_id = $1 AND ug.deleted_at IS NULL
       AND (d.user_game_id IS NOT NULL OR o.user_game_id IS NOT NULL)"
);

/// The profile of `user_id` as `caller` sees it, with the week that ends `today`; `None` for the route's `404`.
pub async fn profile(
    conn: &mut PgConnection,
    user_id: Uuid,
    caller: Uuid,
    today: Date,
) -> Result<Option<Profile>, sqlx::Error> {
    let row: Option<UserRow> = sqlx::query_as(concat!(
        "SELECT u.id, u.username, u.display_name, u.created_at, ",
        eligible_user!(),
        " AS eligible,
          (u.is_active AND u.deleted_at IS NULL AND u.deletion_requested_at IS NULL) AS active
          FROM users u WHERE u.id = $1"
    ))
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((id, Some(username), display_name, created_at, eligible, active)) = row else {
        return Ok(None);
    };
    let visible_to_others = eligible;
    if !eligible && !(active && id == caller) {
        return Ok(None);
    }

    let (first, last) = week_days(today);
    let rows = sqlx::query(GAME_SUMS)
        .bind(id)
        .bind(first)
        .bind(last)
        .fetch_all(&mut *conn)
        .await?;
    let mut week = Sums::default();
    let mut ever = Sums::default();
    let mut games: Vec<(i64, ProfileGame)> = Vec::new();
    for row in rows {
        let offset: i64 = row.try_get("offset_seconds")?;
        let game_week = Sums {
            tracked: row.try_get("week_tracked")?,
            manual: row.try_get("week_manual")?,
            imported: row.try_get("week_imported")?,
            offset: 0,
        };
        let game_ever = Sums {
            tracked: row.try_get("tracked")?,
            manual: row.try_get("manual")?,
            imported: row.try_get("imported")?,
            offset,
        };
        week.add(&game_week);
        ever.add(&game_ever);
        let game_id: Option<Uuid> = row.try_get("game_id")?;
        let has_offset: bool = row.try_get("has_offset")?;
        let played = game_ever.tracked + game_ever.manual + game_ever.imported > 0;
        if let Some(game_id) = game_id
            && (played || has_offset)
        {
            games.push((
                game_ever.total(),
                ProfileGame {
                    game: PublicGame {
                        game_id,
                        name: row.try_get("game_name")?,
                        verified: row.try_get("game_verified")?,
                    },
                    week: period(&game_week),
                    ever: period(&game_ever),
                },
            ));
        }
    }
    games.sort_by(|(a_total, a), (b_total, b)| {
        b_total
            .cmp(a_total)
            .then_with(|| a.game.name.cmp(&b.game.name))
            .then_with(|| a.game.game_id.cmp(&b.game.game_id))
    });

    let now_playing = live_entries(conn, Scope::User(id)).await?;
    Ok(Some(Profile {
        user: PublicUser {
            id,
            username,
            display_name,
        },
        member_since: WireTime::try_from(created_at)
            .map_err(|error| sqlx::Error::Decode(error.to_string().into()))?,
        visible_to_others,
        now_playing,
        week: period(&week),
        ever: period(&ever),
        games: games.into_iter().map(|(_, game)| game).collect(),
    }))
}
