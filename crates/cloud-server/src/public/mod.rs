//! What users see of each other ([ADR 0073], [ADR 0076]): the reads behind the presence feed, and later the public
//! profiles, the shared game stats and the rankings.
//!
//! Every read here keeps only **eligible users** ([`eligible_user!`]): active, not deleted, without a pending
//! deletion, and with `default_visibility = 'public'`. A game is shown only when it is identified, by the rule of
//! [ADR 0071] ([`public_game_columns!`]). Only public play counts: the code here reads the `public_*` set of the
//! rollup and never the columns that count every visibility, which serve only the user's own totals ([ADR 0074]).
//!
//! [ADR 0071]: ../../../docs/decisions/0071-s2-owner-decisions-deleted-user-game-saves-unverified-games-and-the-rolling-week.md
//! [ADR 0073]: ../../../docs/decisions/0073-effective-visibility-the-private-session-and-private-mode-periods.md
//! [ADR 0074]: ../../../docs/decisions/0074-migration-0004-and-the-rollup.md
//! [ADR 0076]: ../../../docs/decisions/0076-public-profiles-shared-game-stats-and-rankings.md

pub mod feed;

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
/// own display name of the user game ([ADR 0071]), and whether it is verified.
///
/// [ADR 0071]: ../../../docs/decisions/0071-s2-owner-decisions-deleted-user-game-saves-unverified-games-and-the-rolling-week.md
macro_rules! public_game_columns {
    () => {
        "g.id AS game_id,
         CASE WHEN g.verified_at IS NOT NULL THEN g.name ELSE ug.display_name END AS game_name,
         g.verified_at IS NOT NULL AS game_verified"
    };
}
pub(crate) use public_game_columns;
