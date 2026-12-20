//! Privacy settings, private-mode periods and the effective visibility of synced sessions ([ADR 0073]).
//!
//! - **The settings**: `users.default_visibility` (`public` | `private`) and `users.private_mode_until`: `NULL` (off),
//!   `infinity` (on until turned off) or the end of a timed private session. A time in the past reads as off. The
//!   user is private at time `t` when the default is `private` or `private_mode_until > t`.
//! - **The periods** (`private_mode_periods`): every span in which the user is private, whatever the reason.
//!   [`change`] is the only code that writes them, once per change of the settings, under `FOR NO KEY UPDATE` on the
//!   user row (ADR 0073 § Periods, steps 1–4).
//! - **When the private span grows** (a period is inserted, or the current one gets a later or no end), the same
//!   transaction stores as `private` every `public` session of the user that overlaps the added span and recomputes
//!   the rollup of their days ([`crate::rollup`]), and sets every `public` live session of the user to `private`,
//!   with an `end` event for each one of an identified game ([`crate::presence::notify_hidden`], sent when the
//!   transaction commits).
//!   Ending or shortening a period changes no stored session.
//! - **Sessions** ([`crate::api::sessions`]): a synced session is stored `public` only when the desktop sent `public`
//!   and no period of the user overlaps `[started_at, ended_at)` ([`overlaps_a_period`]).
//!
//! **Clock.** [`change`] reads the time with `clock_timestamp()` after it holds the user row, truncated to the
//! millisecond, and at least 1 ms after the start of the user's latest period. `now()` would be the start of the
//! transaction, which can be earlier than a change that committed while this one waited for the lock.
//!
//! **Lock order**: the user row, then `game_sessions` rows (in ID order here), then `user_games` rows in ID order (the
//! rollup), then `live_sessions` rows in ID order. The presence `PUT` also takes the user row first
//! ([`crate::presence::put_live`]). `sessions:batch` takes `FOR SHARE` on the user row before it reads the periods and inserts, and then
//! follows the same order, so a batch and a change of the settings serialize on the user row and cannot wait for
//! each other in a cycle. The other write paths of sessions (`sessions:delete`, a mapping that moves sessions) take
//! no user row lock: they hold session rows, then user games, and never wait for the user row.
//!
//! **The guarantee**: in every committed state, no `public` session of a user overlaps a period of that user. A batch
//! that commits first is seen by the change, whose update of the sessions runs after the batch's commit; a change
//! that commits first is seen by the batch, whose read of the periods runs after it. Sessions stored before S2 keep
//! their M6 visibility. Migration 0004 gives a user who was private when it ran a period from then on.
//!
//! [ADR 0073]: ../../../docs/decisions/0073-effective-visibility-the-private-session-and-private-mode-periods.md

use protocol::{
    PrivacySettings, PrivacyUpdate, PrivateSession, PrivateSessionRequest, Visibility, WireTime,
};
use sqlx::PgConnection;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::{presence, rollup::Changes};

/// The private session as stored, read at a time: a timed one whose end has passed is [`Stored::Off`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stored {
    Off,
    On,
    Until(OffsetDateTime),
}

impl Stored {
    /// From `private_mode_until IS NOT NULL AND = 'infinity'` and the finite value, read at `now`.
    fn read(infinite: bool, until: Option<OffsetDateTime>, now: OffsetDateTime) -> Self {
        match (infinite, until) {
            (true, _) => Self::On,
            (false, Some(until)) if until > now => Self::Until(until),
            _ => Self::Off,
        }
    }
}

/// The end of the private state: the user is public, private with no known end, or private until a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Public,
    Open,
    At(OffsetDateTime),
}

fn end_of(default: Visibility, session: Stored) -> End {
    match (default, session) {
        (Visibility::Private, _) | (_, Stored::On) => End::Open,
        (Visibility::Public, Stored::Until(until)) => End::At(until),
        (Visibility::Public, Stored::Off) => End::Public,
    }
}

fn settings_of(default: Visibility, session: Stored) -> PrivacySettings {
    let private_session = match session {
        Stored::Off => PrivateSession::Off,
        Stored::On => PrivateSession::On,
        // Stored times are whole milliseconds and in range; the floor of the conversion keeps any other value.
        Stored::Until(until) => match WireTime::try_from(until) {
            Ok(until) => PrivateSession::Until { until },
            Err(_) => PrivateSession::On,
        },
    };
    let effective_visibility = if end_of(default, session) == End::Public {
        Visibility::Public
    } else {
        Visibility::Private
    };
    PrivacySettings {
        default_visibility: default,
        private_session,
        effective_visibility,
    }
}

/// The user's settings columns: the default, whether `private_mode_until` is `infinity`, its finite value.
type SettingsRow = (String, bool, Option<OffsetDateTime>);

/// The columns of a [`SettingsRow`]. A macro, so `concat!` can build static SQL with it.
macro_rules! settings_columns {
    () => {
        "default_visibility, coalesce(private_mode_until = 'infinity', false),
         CASE WHEN private_mode_until <> 'infinity' THEN private_mode_until END"
    };
}

fn visibility(text: &str) -> Visibility {
    // The column's CHECK allows only `public` and `private`.
    Visibility::parse(text).unwrap_or(Visibility::Private)
}

/// The user's settings now (`GET /api/v1/me/privacy`). `None` for an unknown user.
pub async fn settings(
    conn: &mut PgConnection,
    user_id: Uuid,
) -> Result<Option<PrivacySettings>, sqlx::Error> {
    let row: Option<(String, bool, Option<OffsetDateTime>, OffsetDateTime)> =
        sqlx::query_as(concat!(
            "SELECT ",
            settings_columns!(),
            ", clock_timestamp() FROM users WHERE id = $1"
        ))
        .bind(user_id)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row.map(|(default, infinite, until, now)| {
        settings_of(visibility(&default), Stored::read(infinite, until, now))
    }))
}

/// `true` when the user is private now: the default is `private`, or a private session runs. An unknown user is
/// private.
pub async fn is_private_now(conn: &mut PgConnection, user_id: Uuid) -> Result<bool, sqlx::Error> {
    let private: Option<bool> = sqlx::query_scalar(
        "SELECT default_visibility = 'private' OR coalesce(private_mode_until > clock_timestamp(), false)
         FROM users WHERE id = $1",
    )
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(private.unwrap_or(true))
}

/// What [`change`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed {
    /// The settings after the change.
    pub settings: PrivacySettings,
    /// The live sessions that were `public` and are now `private`. [`change`] sent an `end` event for each one of an
    /// identified game in the transaction, so the feed gets them when it commits ([ADR 0075]).
    ///
    /// [ADR 0075]: ../../../docs/decisions/0075-presence-the-sse-feed-and-the-relay-between-replicas.md
    pub hidden_live_sessions: Vec<Uuid>,
    /// The stored sessions that were `public` and are now `private`.
    pub hidden_sessions: u64,
}

/// Applies a settings change (ADR 0073 § Periods), in the caller's transaction, which must commit it. `update` must
/// have passed [`PrivacyUpdate::check`]. `None` for an unknown user. See the module docs for the lock order.
pub async fn change(
    conn: &mut PgConnection,
    user_id: Uuid,
    update: &PrivacyUpdate,
) -> Result<Option<Changed>, sqlx::Error> {
    // The user row first: two changes, and a change and a batch, serialize here.
    let Some((default, infinite, until)) = sqlx::query_as::<_, SettingsRow>(concat!(
        "SELECT ",
        settings_columns!(),
        " FROM users WHERE id = $1 FOR NO KEY UPDATE"
    ))
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?
    else {
        return Ok(None);
    };
    // The time after the lock, on whole milliseconds like every wire time, and after the latest period's start.
    let now: OffsetDateTime = sqlx::query_scalar(
        "SELECT greatest(
             date_trunc('milliseconds', clock_timestamp()),
             (SELECT max(started_at) + interval '1 millisecond' FROM private_mode_periods WHERE user_id = $1))",
    )
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await?;

    let old_default = visibility(&default);
    let old_session = Stored::read(infinite, until, now);
    let new_default = update.default_visibility.unwrap_or(old_default);
    let new_session = match update.private_session {
        None => old_session,
        Some(PrivateSessionRequest::Off {}) => Stored::Off,
        Some(PrivateSessionRequest::On {}) => Stored::On,
        Some(PrivateSessionRequest::For { hours }) => {
            Stored::Until(now + Duration::hours(i64::from(hours)))
        }
    };
    let changed = Changed {
        settings: settings_of(new_default, new_session),
        hidden_live_sessions: Vec::new(),
        hidden_sessions: 0,
    };
    if new_default == old_default && new_session == old_session {
        return Ok(Some(changed));
    }

    // An unchanged private session keeps its column as it is (a past end still reads as off).
    let (mode, until) = match new_session {
        Stored::Off => ("off", None),
        Stored::On => ("on", None),
        Stored::Until(until) => ("until", Some(until)),
    };
    sqlx::query(
        "UPDATE users SET
             default_visibility = $2,
             private_mode_until = CASE
                 WHEN $5 THEN private_mode_until
                 WHEN $3 = 'off' THEN NULL
                 WHEN $3 = 'on' THEN 'infinity'
                 ELSE $4 END,
             updated_at = now()
         WHERE id = $1",
    )
    .bind(user_id)
    .bind(new_default.as_str())
    .bind(mode)
    .bind(until)
    .bind(new_session == old_session)
    .execute(&mut *conn)
    .await?;

    let grown = write_period(conn, user_id, now, end_of(new_default, new_session)).await?;
    let mut changed = changed;
    if let Some((from, to)) = grown {
        changed.hidden_sessions = hide_sessions(conn, user_id, from, to).await?;
        let hidden = hide_live_sessions(conn, user_id).await?;
        let shown: Vec<Uuid> = hidden
            .iter()
            .filter(|(_, shown)| *shown)
            .map(|&(id, _)| id)
            .collect();
        presence::notify_hidden(conn, user_id, &shown).await?;
        changed.hidden_live_sessions = hidden.into_iter().map(|(id, _)| id).collect();
    }
    Ok(Some(changed))
}

/// Steps 2–4 of ADR 0073 § Periods. Returns the span by which the private time grew, `[from, to)` with `None` for no
/// end, if it grew.
async fn write_period(
    conn: &mut PgConnection,
    user_id: Uuid,
    now: OffsetDateTime,
    end: End,
) -> Result<Option<(OffsetDateTime, Option<OffsetDateTime>)>, sqlx::Error> {
    let end_time = match end {
        End::At(at) => Some(at),
        End::Public | End::Open => None,
    };
    // At most one period is current; the latest one if a bug ever left two.
    let current: Option<(OffsetDateTime, Option<OffsetDateTime>)> = sqlx::query_as(
        "SELECT started_at, ended_at FROM private_mode_periods
         WHERE user_id = $1 AND started_at <= $2 AND (ended_at IS NULL OR ended_at > $2)
         ORDER BY started_at DESC LIMIT 1",
    )
    .bind(user_id)
    .bind(now)
    .fetch_optional(&mut *conn)
    .await?;
    let set_end = async |conn: &mut PgConnection, started_at, ended_at: Option<OffsetDateTime>| {
        sqlx::query(
            "UPDATE private_mode_periods SET ended_at = $3 WHERE user_id = $1 AND started_at = $2",
        )
        .bind(user_id)
        .bind(started_at)
        .bind(ended_at)
        .execute(conn)
        .await
    };
    match (current, end) {
        (None, End::Public) => Ok(None),
        (None, End::Open | End::At(_)) => {
            sqlx::query(
                "INSERT INTO private_mode_periods (user_id, started_at, ended_at) VALUES ($1, $2, $3)",
            )
            .bind(user_id)
            .bind(now)
            .bind(end_time)
            .execute(&mut *conn)
            .await?;
            Ok(Some((now, end_time)))
        }
        (Some((started_at, _)), End::Public) => {
            set_end(conn, started_at, Some(now)).await?;
            Ok(None)
        }
        (Some((started_at, old_end)), End::Open | End::At(_)) => {
            if old_end == end_time {
                return Ok(None);
            }
            set_end(conn, started_at, end_time).await?;
            // Grown when it had an end, and the new one is later or none.
            Ok(match (old_end, end_time) {
                (Some(old), None) => Some((old, None)),
                (Some(old), Some(new)) if new > old => Some((old, Some(new))),
                _ => None,
            })
        }
    }
}

/// Stores as `private` every `public` session of the user that overlaps `[from, to)`, locking them in ID order, and
/// recomputes the rollup of their days. Returns how many.
async fn hide_sessions(
    conn: &mut PgConnection,
    user_id: Uuid,
    from: OffsetDateTime,
    to: Option<OffsetDateTime>,
) -> Result<u64, sqlx::Error> {
    // A session lasts at most 7 days, so `started_at` bounds the read on the `(user_id, started_at)` index.
    let hidden: Vec<(Uuid, OffsetDateTime, OffsetDateTime)> = sqlx::query_as(
        "UPDATE game_sessions SET visibility = 'private'
         WHERE id IN (
             SELECT id FROM game_sessions
             WHERE user_id = $1 AND visibility = 'public'
               AND started_at > $2 - interval '7 days' AND ended_at > $2
               AND ($3::timestamptz IS NULL OR started_at < $3)
             ORDER BY id
             FOR NO KEY UPDATE)
           AND visibility = 'public'
         RETURNING user_game_id, started_at, ended_at",
    )
    .bind(user_id)
    .bind(from)
    .bind(to)
    .fetch_all(&mut *conn)
    .await?;
    let mut changes = Changes::new();
    for &(user_game_id, started_at, ended_at) in &hidden {
        changes.add_session(user_game_id, started_at, ended_at);
    }
    changes.apply(conn).await?;
    Ok(hidden.len() as u64)
}

/// Sets every live session of the user to `private`, locking them in ID order ([`crate::presence`]). Returns the IDs
/// of the ones that were `public`, each with whether its game is identified, so the feed may have shown it.
async fn hide_live_sessions(
    conn: &mut PgConnection,
    user_id: Uuid,
) -> Result<Vec<(Uuid, bool)>, sqlx::Error> {
    sqlx::query_as(
        "UPDATE live_sessions SET visibility = 'private'
         WHERE id IN (
             SELECT id FROM live_sessions WHERE user_id = $1 AND visibility = 'public' ORDER BY id FOR UPDATE)
           AND visibility = 'public'
         RETURNING id, EXISTS (
             SELECT 1 FROM user_games ug WHERE ug.id = live_sessions.user_game_id AND ug.game_id IS NOT NULL)",
    )
    .bind(user_id)
    .fetch_all(&mut *conn)
    .await
}

/// Takes `FOR SHARE` on the user row: a batch holds it while it reads the periods and stores its sessions, so a
/// settings change ([`change`], `FOR NO KEY UPDATE`) waits for it, or it waits for the change.
pub async fn share_user(conn: &mut PgConnection, user_id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR SHARE")
        .bind(user_id)
        .execute(conn)
        .await?;
    Ok(())
}

/// For each span `[start, end)`, `true` when a period of the user overlaps it (a period is `[started_at, ended_at)`,
/// with no end when `ended_at` is `NULL`). One query for all spans. Run it after [`share_user`] in the same
/// transaction.
pub async fn overlaps_a_period(
    conn: &mut PgConnection,
    user_id: Uuid,
    spans: &[(OffsetDateTime, OffsetDateTime)],
) -> Result<Vec<bool>, sqlx::Error> {
    if spans.is_empty() {
        return Ok(Vec::new());
    }
    let starts: Vec<OffsetDateTime> = spans.iter().map(|s| s.0).collect();
    let ends: Vec<OffsetDateTime> = spans.iter().map(|s| s.1).collect();
    let hit: Vec<bool> = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM private_mode_periods p
             WHERE p.user_id = $1 AND p.started_at < span.ended_at
               AND (p.ended_at IS NULL OR p.ended_at > span.started_at))
         FROM UNNEST($2::timestamptz[], $3::timestamptz[]) WITH ORDINALITY AS span (started_at, ended_at, n)
         ORDER BY span.n",
    )
    .bind(user_id)
    .bind(&starts)
    .bind(&ends)
    .fetch_all(&mut *conn)
    .await?;
    Ok(hit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(text: &str) -> OffsetDateTime {
        OffsetDateTime::from(text.parse::<WireTime>().unwrap())
    }

    #[test]
    fn the_end_of_the_private_state() {
        let at = t("2026-12-20T18:00:00Z");
        assert_eq!(end_of(Visibility::Public, Stored::Off), End::Public);
        assert_eq!(end_of(Visibility::Public, Stored::On), End::Open);
        assert_eq!(end_of(Visibility::Public, Stored::Until(at)), End::At(at));
        for session in [Stored::Off, Stored::On, Stored::Until(at)] {
            assert_eq!(end_of(Visibility::Private, session), End::Open);
        }
    }

    #[test]
    fn a_past_end_reads_as_off() {
        let now = t("2026-12-20T12:00:00Z");
        let past = t("2026-12-20T11:59:59.999Z");
        assert_eq!(Stored::read(false, Some(past), now), Stored::Off);
        assert_eq!(Stored::read(false, Some(now), now), Stored::Off);
        assert_eq!(Stored::read(false, None, now), Stored::Off);
        assert_eq!(Stored::read(true, None, now), Stored::On);
        let later = now + Duration::hours(1);
        assert_eq!(Stored::read(false, Some(later), now), Stored::Until(later));
        let settings = settings_of(Visibility::Public, Stored::read(false, Some(past), now));
        assert_eq!(settings.private_session, PrivateSession::Off);
        assert_eq!(settings.effective_visibility, Visibility::Public);
    }
}
