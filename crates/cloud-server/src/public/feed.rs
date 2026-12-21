//! The public live sessions: the entries of the presence feed ([ADR 0075]), also the `now_playing` of a public
//! profile ([ADR 0076]).
//!
//! An entry is a live session stored `public`, of an eligible user who is not private now ([ADR 0073]), whose user
//! game is identified and not deleted ([ADR 0071]). The device is never named. Newest start first, then by ID.
//!
//! [ADR 0071]: ../../../../docs/decisions/0071-s2-owner-decisions-deleted-user-game-saves-unverified-games-and-the-rolling-week.md
//! [ADR 0073]: ../../../../docs/decisions/0073-effective-visibility-the-private-session-and-private-mode-periods.md
//! [ADR 0075]: ../../../../docs/decisions/0075-presence-the-sse-feed-and-the-relay-between-replicas.md
//! [ADR 0076]: ../../../../docs/decisions/0076-public-profiles-shared-game-stats-and-rankings.md

use protocol::{LivePresence, PublicUser, WireTime};
use sqlx::{PgConnection, Row, postgres::PgRow};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::public::{eligible_user, private_now, public_game_columns, public_game_from_row};

/// Which public live sessions to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The whole feed.
    Everyone,
    /// One user's: the `now_playing` of a profile.
    User(Uuid),
    /// One live session: the entry of a `start` event, read in the transaction of the write.
    Session(Uuid),
}

/// The public live sessions of `scope`, newest start first. A live session that is not public, or whose user or game
/// may not be shown, is left out.
pub async fn live_entries(
    conn: &mut PgConnection,
    scope: Scope,
) -> Result<Vec<LivePresence>, sqlx::Error> {
    let (user_id, session_id) = match scope {
        Scope::Everyone => (None, None),
        Scope::User(id) => (Some(id), None),
        Scope::Session(id) => (None, Some(id)),
    };
    let rows = sqlx::query(concat!(
        "SELECT ls.id, ls.started_at, u.id AS user_id, u.username, u.display_name, ",
        public_game_columns!(),
        " FROM live_sessions ls
          JOIN users u ON u.id = ls.user_id
          JOIN user_games ug ON ug.id = ls.user_game_id
          JOIN games g ON g.id = ug.game_id
          WHERE ls.visibility = 'public' AND ug.deleted_at IS NULL AND ",
        eligible_user!(),
        " AND NOT ",
        private_now!(),
        " AND ($1::uuid IS NULL OR ls.user_id = $1)
          AND ($2::uuid IS NULL OR ls.id = $2)
          ORDER BY ls.started_at DESC, ls.id DESC"
    ))
    .bind(user_id)
    .bind(session_id)
    .fetch_all(&mut *conn)
    .await?;
    rows.iter().map(entry_from_row).collect()
}

fn entry_from_row(row: &PgRow) -> Result<LivePresence, sqlx::Error> {
    let started_at: OffsetDateTime = row.try_get("started_at")?;
    Ok(LivePresence {
        id: row.try_get("id")?,
        user: PublicUser {
            id: row.try_get("user_id")?,
            username: row.try_get("username")?,
            display_name: row.try_get("display_name")?,
            // Pictures come with the picture routes (ADR 0083).
            avatar: None,
        },
        // An inner join: always identified.
        game: public_game_from_row(row)?
            .ok_or_else(|| sqlx::Error::Decode("a live session without a catalog game".into()))?,
        // Stored from a wire time, so always in range.
        started_at: WireTime::try_from(started_at)
            .map_err(|error| sqlx::Error::Decode(error.to_string().into()))?,
    })
}
