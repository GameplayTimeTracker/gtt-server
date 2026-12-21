//! The admin catalog merge ([ADR 0081] § 1, [ADR 0085]): the catalog list of the merge page, the preview, and the
//! merge with the fold of a user's two user games. The routes are in [`crate::api::catalog`].
//!
//! # The merge
//!
//! [`merge`] runs in the caller's transaction, which also writes the audit entry:
//!
//! 1. **Locks**, in this order: the two `games` rows in ID order; the rows of every user with a user game of either
//!    game, in ID order (`FOR NO KEY UPDATE`); the sessions of the folded user games, in ID order (the `UPDATE` that
//!    moves them); then every user game that the merge touches, in ID order (`FOR UPDATE`: the fold deletes rows, and
//!    a move changes `game_id`, a column of the unique index). This is the order of every other write path ([ADR 0079]:
//!    the user row, then sessions, then user games), so a session batch, a presence write, a resolve or map, or a
//!    snapshot commit of an affected user waits for the merge, or the merge waits for it.
//!    - The games take **`FOR NO KEY UPDATE`**, not `FOR UPDATE`: the merge changes no key column of `games`, and
//!      `FOR UPDATE` would also block the foreign key checks (`FOR KEY SHARE`) of every insert that names the game
//!      (a new rollup row of a session batch, for one), which can hold its user row: a cycle with the merge, which
//!      waits for that user row. `FOR NO KEY UPDATE` still conflicts with the `FOR SHARE` of the catalog writers
//!      ([`crate::games::begin_on_game`]), which is what keeps a new user game of the source out.
//!    - Only the user games of the two games are read, after the user locks: no writer can add one meanwhile (the game
//!      locks), and one that a purge deleted while the merge waited is gone from the read.
//! 2. **The redirect.** The source gets `merged_into_game_id = target`, and every row merged into the source is pointed
//!    at the target too, so a redirect is never more than one step. The source's external IDs move to the target.
//! 3. **User games that only move**: every user game of the source that is not folded, deleted ones included, gets
//!    `game_id = target`. A deleted user game is never folded.
//! 4. **The fold**, for each user with a live user game of each game: the target's user game survives with its display
//!    name and retention policies ([ADR 0081]). Every row that references the source's user game moves to it or is
//!    deleted ([`FOLD_STEPS`]; a test compares them with every foreign key into `user_games`):
//!    - the sessions, the imported offsets, the device mappings and the snapshots (live, kept and in the trash) move.
//!      None of their unique keys holds `user_game_id` (migrations 0002 and 0003): `game_sessions` is unique on
//!      `(device_id, local_session_id)` and, for imported ones, `(user_id, local_session_id)`; `imported_offsets` on
//!      `(user_id, legacy_key)`; `device_game_mappings` on `(device_id, local_game_id)`; `save_snapshots` on
//!      `(device_id, client_snapshot_id)`. So a move cannot conflict.
//!    - a live session moves too, but `live_sessions` is keyed by `(device_id, user_game_id)`: when one device has a
//!      live session of both, the one with the later `started_at` stays (the target's on a tie) and the other is
//!      deleted, with an `end` when the feed could have shown it ([`presence::end_sessions`]).
//!    - its admin save unlocks and its rollup rows are deleted, then the user game itself.
//!    - the admin save unlocks of the surviving user game are deleted too: an unlock was confirmed for that user game's
//!      saves, not for the folded snapshots that now belong to it, so an admin needs a new unlock (with its
//!      confirmation) to read them.
//! 5. **The rollup**: every moved user game and every surviving user game of a fold is recomputed for every day
//!    ([`rollup::recompute_user_game`]), so overlapping time counts once and `game_id` is right.
//! 6. **Presence**: a `start` for every public live session that now shows the target ([`presence::announce_sessions`]),
//!    so a client replaces its entry by ID.
//!
//! The counts come back as a [`CatalogMergeResult`]. Retention is not run: the next daily run applies the surviving
//! user game's policies to the moved snapshots.
//!
//! [ADR 0079]: ../../../docs/decisions/0079-s2-security-review-and-implementation-details.md
//! [ADR 0081]: ../../../docs/decisions/0081-s3-owner-decisions-the-fold-sgdb-images-profile-pictures-avatars-and-the-audit-log-view.md
//! [ADR 0085]: ../../../docs/decisions/0085-the-catalog-merge-and-the-fold.md

use std::collections::{BTreeSet, HashMap};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use protocol::{CatalogFold, CatalogMergePreview, CatalogMergeResult, CatalogPage, WireTime};
use sqlx::{PgConnection, Row, postgres::PgRow};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{error::ApiError, presence, rollup};

/// The longest text filter of the catalog list, in characters.
pub const QUERY_MAX_CHARS: usize = 200;

/// The columns of a [`protocol::CatalogGame`], and `sort_name` (the cursor's key), `FROM games g`.
macro_rules! select_games {
    () => {
        "SELECT g.id, g.name, g.release_year, g.verified_at IS NOT NULL AS verified, g.merged_into_game_id,
                g.created_at, lower(g.name) AS sort_name,
                coalesce((SELECT array_agg(e.external_id::bigint ORDER BY e.external_id::bigint)
                          FROM game_external_ids e WHERE e.game_id = g.id AND e.provider = 'sgdb'),
                         '{}'::bigint[]) AS sgdb_ids,
                (SELECT count(*) FROM user_games ug WHERE ug.game_id = g.id AND ug.deleted_at IS NULL)
                    AS user_game_count
         FROM games g"
    };
}

fn wire_time(time: OffsetDateTime) -> Result<WireTime, ApiError> {
    WireTime::try_from(time).map_err(|error| ApiError::internal(anyhow::anyhow!("{error}")))
}

fn count(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn game_from_row(row: &PgRow) -> Result<protocol::CatalogGame, ApiError> {
    let sgdb_ids: Vec<i64> = row.try_get("sgdb_ids")?;
    let user_game_count: i64 = row.try_get("user_game_count")?;
    Ok(protocol::CatalogGame {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        release_year: row.try_get("release_year")?,
        // The column's CHECK allows only positive decimal IDs.
        sgdb_ids: sgdb_ids
            .into_iter()
            .filter_map(|id| u64::try_from(id).ok())
            .collect(),
        verified: row.try_get("verified")?,
        user_game_count: u32::try_from(user_game_count).unwrap_or(u32::MAX),
        merged_into_game_id: row.try_get("merged_into_game_id")?,
        created_at: wire_time(row.try_get("created_at")?)?,
    })
}

// ---------------------------------------------------------------------------------------------------------------
// The list

/// The checked query of the catalog list ([`list`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListFilter {
    /// A text that the name must contain, case ignored; trimmed, never empty.
    pub q: Option<String>,
    /// List merged games too.
    pub merged: bool,
    /// Only unverified games.
    pub unverified: bool,
    /// The `(lower(name), id)` of the last game of the previous page.
    pub after: Option<(String, Uuid)>,
    /// 1 to [`protocol::CATALOG_PAGE_MAX`].
    pub limit: u32,
}

/// The opaque cursor of the catalog list: base64url of `<id>.<lower(name)>`. A UUID has no `.`.
pub fn encode_cursor(sort_name: &str, id: Uuid) -> String {
    URL_SAFE_NO_PAD.encode(format!("{id}.{sort_name}"))
}

/// The key of a cursor from [`encode_cursor`]; `None` when it does not decode.
pub fn decode_cursor(cursor: &str) -> Option<(String, Uuid)> {
    let text = String::from_utf8(URL_SAFE_NO_PAD.decode(cursor).ok()?).ok()?;
    let (id, name) = text.split_once('.')?;
    Some((name.to_owned(), Uuid::try_parse(id).ok()?))
}

/// A `LIKE` pattern that matches names containing `text`: `\`, `%` and `_` are escaped.
fn contains_pattern(text: &str) -> String {
    let mut pattern = String::with_capacity(text.len() + 2);
    pattern.push('%');
    for c in text.chars() {
        if matches!(c, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push('%');
    pattern
}

/// One page of the catalog, ordered by the lower-cased name, then the ID.
pub async fn list(conn: &mut PgConnection, filter: &ListFilter) -> Result<CatalogPage, ApiError> {
    let pattern = filter.q.as_deref().map(contains_pattern);
    let rows = sqlx::query(concat!(
        select_games!(),
        " WHERE ($1::text IS NULL OR g.name ILIKE $1 ESCAPE '\\')
            AND ($2 OR g.merged_into_game_id IS NULL)
            AND (NOT $3 OR g.verified_at IS NULL)
            AND ($4::text IS NULL OR (lower(g.name), g.id) > ($4::text, $5::uuid))
          ORDER BY lower(g.name), g.id
          LIMIT $6"
    ))
    .bind(pattern)
    .bind(filter.merged)
    .bind(filter.unverified)
    .bind(filter.after.as_ref().map(|(name, _)| name.as_str()))
    .bind(filter.after.as_ref().map(|&(_, id)| id))
    .bind(i64::from(filter.limit) + 1)
    .fetch_all(&mut *conn)
    .await?;
    let limit = filter.limit as usize;
    let mut games = Vec::with_capacity(rows.len().min(limit));
    let mut last = None;
    for row in rows.iter().take(limit) {
        let game = game_from_row(row)?;
        last = Some((row.try_get::<String, _>("sort_name")?, game.id));
        games.push(game);
    }
    let next_after = if rows.len() > limit {
        last.map(|(name, id)| encode_cursor(&name, id))
    } else {
        None
    };
    Ok(CatalogPage { games, next_after })
}

async fn load_game(
    conn: &mut PgConnection,
    game_id: Uuid,
) -> Result<protocol::CatalogGame, ApiError> {
    let row = sqlx::query(concat!(select_games!(), " WHERE g.id = $1"))
        .bind(game_id)
        .fetch_one(&mut *conn)
        .await?;
    game_from_row(&row)
}

// ---------------------------------------------------------------------------------------------------------------
// The checks and the plan

/// The checks of the preview and the merge: both games exist (`404`), they differ (`409 catalog.same_game`), and
/// neither is merged (`409 catalog.already_merged`). With `lock`, both rows are locked `FOR NO KEY UPDATE`, in ID
/// order, and checked under the lock.
async fn check(
    conn: &mut PgConnection,
    source: Uuid,
    target: Uuid,
    lock: bool,
) -> Result<(), ApiError> {
    let sql = if lock {
        // The sort runs below the row locks, so the rows are locked in ID order.
        "SELECT id, merged_into_game_id FROM games WHERE id = ANY($1) ORDER BY id FOR NO KEY UPDATE"
    } else {
        "SELECT id, merged_into_game_id FROM games WHERE id = ANY($1)"
    };
    let rows: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(sql)
        .bind([source, target])
        .fetch_all(&mut *conn)
        .await?;
    let merged_into = |id: Uuid| rows.iter().find(|(game, _)| *game == id).map(|(_, m)| *m);
    let (Some(from), Some(into)) = (merged_into(source), merged_into(target)) else {
        return Err(ApiError::NotFound);
    };
    if source == target {
        return Err(ApiError::CatalogSameGame);
    }
    if from.is_some() || into.is_some() {
        return Err(ApiError::CatalogAlreadyMerged);
    }
    Ok(())
}

/// One user's two user games that the merge folds into one.
#[derive(Debug, Clone)]
struct Fold {
    user_id: Uuid,
    username: String,
    /// The user's live user game of the target, which survives.
    kept: Uuid,
    kept_name: String,
    /// The user's live user game of the source, which is folded into `kept` and deleted.
    folded: Uuid,
    folded_name: String,
}

/// What a merge does with the user games of the two games.
#[derive(Debug, Clone, Default)]
struct Plan {
    /// The user games of the source that only move, deleted ones included, in ID order.
    moved: Vec<Uuid>,
    /// By username, then user ID.
    folds: Vec<Fold>,
}

/// Reads the user games of both games. A source's user game is folded when it is live and its user has a live user
/// game of the target; every other one of the source only moves.
async fn plan(conn: &mut PgConnection, source: Uuid, target: Uuid) -> Result<Plan, sqlx::Error> {
    type PlanRow = (Uuid, Uuid, Uuid, bool, String, String);
    let rows: Vec<PlanRow> = sqlx::query_as(
        "SELECT ug.id, ug.user_id, ug.game_id, ug.deleted_at IS NOT NULL, ug.display_name, u.username
         FROM user_games ug JOIN users u ON u.id = ug.user_id
         WHERE ug.game_id = ANY($1)
         ORDER BY ug.id",
    )
    .bind([source, target])
    .fetch_all(&mut *conn)
    .await?;
    // The unique index allows one live user game per user and catalog game.
    let kept: HashMap<Uuid, (Uuid, &str)> = rows
        .iter()
        .filter(|(_, _, game, deleted, _, _)| *game == target && !deleted)
        .map(|(id, user, _, _, name, _)| (*user, (*id, name.as_str())))
        .collect();
    let mut plan = Plan::default();
    for (id, user, game, deleted, name, username) in &rows {
        if *game != source {
            continue;
        }
        match kept.get(user) {
            Some(&(kept, kept_name)) if !deleted => plan.folds.push(Fold {
                user_id: *user,
                username: username.clone(),
                kept,
                kept_name: kept_name.to_owned(),
                folded: *id,
                folded_name: name.clone(),
            }),
            _ => plan.moved.push(*id),
        }
    }
    plan.folds.sort_by(|a, b| {
        a.username
            .cmp(&b.username)
            .then_with(|| a.user_id.cmp(&b.user_id))
    });
    Ok(plan)
}

/// `GET /api/v1/admin/games/{id}/merge-preview?into=`: what [`merge`] would do now. Writes and locks nothing; the
/// same errors as the merge.
pub async fn preview(
    conn: &mut PgConnection,
    source: Uuid,
    target: Uuid,
) -> Result<CatalogMergePreview, ApiError> {
    check(conn, source, target, false).await?;
    let plan = plan(conn, source, target).await?;
    Ok(CatalogMergePreview {
        from: load_game(conn, source).await?,
        into: load_game(conn, target).await?,
        user_games_moved: count(plan.moved.len()),
        folds: plan
            .folds
            .into_iter()
            .map(|fold| CatalogFold {
                user_id: fold.user_id,
                username: fold.username,
                kept_display_name: fold.kept_name,
                folded_display_name: fold.folded_name,
            })
            .collect(),
    })
}

// ---------------------------------------------------------------------------------------------------------------
// The merge

/// Moves the sessions of the folded user games (`$1`) to the surviving ones (`$2`, same position), locking them in ID
/// order first, as every write that locks several sessions does.
const FOLD_SESSIONS: &str = "UPDATE game_sessions t SET user_game_id = m.kept
     FROM unnest($1::uuid[], $2::uuid[]) AS m (folded, kept)
     WHERE t.user_game_id = m.folded
       AND t.id IN (SELECT id FROM game_sessions WHERE user_game_id = ANY($1) ORDER BY id FOR NO KEY UPDATE)";

/// The live session of a device that loses to the other one of the same device: the earlier `started_at`; the folded
/// one on a tie.
const FOLD_LIVE_LOSERS: &str =
    "SELECT CASE WHEN f.started_at > k.started_at THEN k.id ELSE f.id END
     FROM unnest($1::uuid[], $2::uuid[]) AS m (folded, kept)
     JOIN live_sessions f ON f.user_game_id = m.folded
     JOIN live_sessions k ON k.user_game_id = m.kept AND k.device_id = f.device_id";

/// Moves the live sessions of the folded user games that are left after [`FOLD_LIVE_LOSERS`] went.
const FOLD_LIVE_SESSIONS: &str = "UPDATE live_sessions t SET user_game_id = m.kept
     FROM unnest($1::uuid[], $2::uuid[]) AS m (folded, kept)
     WHERE t.user_game_id = m.folded
     RETURNING t.id";

/// What a step of [`FOLD_STEPS`] does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FoldStep {
    /// Moves the rows: `$1` the folded user games, `$2` the surviving ones, in the same order.
    Move,
    /// Deletes the rows of the folded user games, `$1`.
    Delete,
    /// Deletes the rows of the folded user games, `$1`, and of the surviving ones, `$2`.
    DeleteBoth,
    /// Runs on its own in [`merge`]: the sessions (before the user game locks) and the live sessions (after the
    /// conflicts).
    Own,
}

/// Every statement of the fold, by the table whose references to `user_games` it handles. The ones that are not
/// [`FoldStep::Own`] run in this order.
pub(crate) const FOLD_STEPS: &[(&str, FoldStep, &str)] = &[
    ("game_sessions", FoldStep::Own, FOLD_SESSIONS),
    ("live_sessions", FoldStep::Own, FOLD_LIVE_SESSIONS),
    (
        "imported_offsets",
        FoldStep::Move,
        "UPDATE imported_offsets t SET user_game_id = m.kept
         FROM unnest($1::uuid[], $2::uuid[]) AS m (folded, kept) WHERE t.user_game_id = m.folded",
    ),
    (
        "device_game_mappings",
        FoldStep::Move,
        "UPDATE device_game_mappings t SET user_game_id = m.kept
         FROM unnest($1::uuid[], $2::uuid[]) AS m (folded, kept) WHERE t.user_game_id = m.folded",
    ),
    (
        "save_snapshots",
        FoldStep::Move,
        "UPDATE save_snapshots t SET user_game_id = m.kept
         FROM unnest($1::uuid[], $2::uuid[]) AS m (folded, kept) WHERE t.user_game_id = m.folded",
    ),
    (
        "admin_save_unlocks",
        FoldStep::DeleteBoth,
        "DELETE FROM admin_save_unlocks WHERE user_game_id = ANY($1) OR user_game_id = ANY($2)",
    ),
    (
        "user_game_daily_totals",
        FoldStep::Delete,
        "DELETE FROM user_game_daily_totals WHERE user_game_id = ANY($1)",
    ),
];

/// The statements of the redirect, by the table and column whose references to `games` they handle. `$1` is the
/// source, `$2` the target. `user_game_daily_totals.game_id` is copied from `user_games` by the recompute.
pub(crate) const REDIRECT_STEPS: &[(&str, &str, &str)] = &[
    (
        "games",
        "merged_into_game_id",
        "UPDATE games SET merged_into_game_id = $2, updated_at = now()
         WHERE merged_into_game_id = $1 OR id = $1",
    ),
    (
        "game_external_ids",
        "game_id",
        "UPDATE game_external_ids SET game_id = $2 WHERE game_id = $1",
    ),
    (
        "user_games",
        "game_id",
        // The user games that only move, as `$3`; checked against the source.
        "UPDATE user_games SET game_id = $2, updated_at = now() WHERE id = ANY($3) AND game_id = $1",
    ),
    (
        "user_game_daily_totals",
        "game_id",
        "rollup::recompute_user_game",
    ),
];

/// Merges the catalog game `source` into `target`, in the caller's transaction. See the module docs. `404` for an
/// unknown game, `409 catalog.same_game`, `409 catalog.already_merged`.
pub async fn merge(
    conn: &mut PgConnection,
    source: Uuid,
    target: Uuid,
) -> Result<CatalogMergeResult, ApiError> {
    // 1. The locks: the games, the users, then (below) the sessions and the user games.
    check(conn, source, target, true).await?;
    let users: Vec<Uuid> =
        sqlx::query_scalar("SELECT DISTINCT user_id FROM user_games WHERE game_id = ANY($1)")
            .bind([source, target])
            .fetch_all(&mut *conn)
            .await?;
    sqlx::query("SELECT id FROM users WHERE id = ANY($1) ORDER BY id FOR NO KEY UPDATE")
        .bind(&users)
        .execute(&mut *conn)
        .await?;
    let plan = plan(conn, source, target).await?;
    let folded: Vec<Uuid> = plan.folds.iter().map(|fold| fold.folded).collect();
    let kept: Vec<Uuid> = plan.folds.iter().map(|fold| fold.kept).collect();

    // 4a. The sessions of the folds move first: they are locked before the user games.
    if !folded.is_empty() {
        sqlx::query(FOLD_SESSIONS)
            .bind(&folded)
            .bind(&kept)
            .execute(&mut *conn)
            .await?;
    }
    let touched: BTreeSet<Uuid> = plan
        .moved
        .iter()
        .chain(&folded)
        .chain(&kept)
        .copied()
        .collect();
    let touched: Vec<Uuid> = touched.into_iter().collect();
    sqlx::query("SELECT id FROM user_games WHERE id = ANY($1) ORDER BY id FOR UPDATE")
        .bind(&touched)
        .execute(&mut *conn)
        .await?;

    // 4b. The rest of the fold.
    let mut announce: Vec<Uuid> = Vec::new();
    if !folded.is_empty() {
        let losers: Vec<Uuid> = sqlx::query_scalar(FOLD_LIVE_LOSERS)
            .bind(&folded)
            .bind(&kept)
            .fetch_all(&mut *conn)
            .await?;
        presence::end_sessions(conn, &losers).await?;
        announce = sqlx::query_scalar(FOLD_LIVE_SESSIONS)
            .bind(&folded)
            .bind(&kept)
            .fetch_all(&mut *conn)
            .await?;
        for &(_, step, sql) in FOLD_STEPS {
            match step {
                FoldStep::Own => {}
                FoldStep::Move | FoldStep::DeleteBoth => {
                    sqlx::query(sql)
                        .bind(&folded)
                        .bind(&kept)
                        .execute(&mut *conn)
                        .await?;
                }
                FoldStep::Delete => {
                    sqlx::query(sql).bind(&folded).execute(&mut *conn).await?;
                }
            }
        }
        // Nothing references them any more.
        sqlx::query("DELETE FROM user_games WHERE id = ANY($1)")
            .bind(&folded)
            .execute(&mut *conn)
            .await?;
    }

    // 2. and 3. The redirect and the user games that only move.
    let mut external_ids_moved = 0;
    for &(table, _, sql) in REDIRECT_STEPS {
        match table {
            "user_game_daily_totals" => {}
            "user_games" => {
                sqlx::query(sql)
                    .bind(source)
                    .bind(target)
                    .bind(&plan.moved)
                    .execute(&mut *conn)
                    .await?;
            }
            _ => {
                let affected = sqlx::query(sql)
                    .bind(source)
                    .bind(target)
                    .execute(&mut *conn)
                    .await?
                    .rows_affected();
                if table == "game_external_ids" {
                    external_ids_moved = affected;
                }
            }
        }
    }

    // 5. The rollup of every user game that moved or took a fold, every day, in ID order (all locked above).
    let recomputed: BTreeSet<Uuid> = plan.moved.iter().chain(&kept).copied().collect();
    for &user_game_id in &recomputed {
        rollup::recompute_user_game(conn, user_game_id).await?;
    }

    // 6. Presence: the live sessions that now show the target.
    let moved_live: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM live_sessions WHERE user_game_id = ANY($1)")
            .bind(&plan.moved)
            .fetch_all(&mut *conn)
            .await?;
    announce.extend(moved_live);
    announce.sort_unstable();
    presence::announce_sessions(conn, &announce).await?;

    Ok(CatalogMergeResult {
        into_game_id: target,
        user_games_moved: count(plan.moved.len()),
        user_games_folded: count(plan.folds.len()),
        external_ids_moved: u32::try_from(external_ids_moved).unwrap_or(u32::MAX),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors_round_trip_and_bad_ones_do_not_decode() {
        let id = Uuid::now_v7();
        for name in ["hades", "", "a.b.c", "ｈａｄｅｓ 2: ünïcode"] {
            assert_eq!(
                decode_cursor(&encode_cursor(name, id)),
                Some((name.to_owned(), id))
            );
        }
        assert_eq!(decode_cursor("not base64 !"), None);
        assert_eq!(decode_cursor(&URL_SAFE_NO_PAD.encode("no-dot")), None);
        assert_eq!(decode_cursor(&URL_SAFE_NO_PAD.encode("x.hades")), None);
    }

    #[test]
    fn the_text_filter_escapes_like_wildcards() {
        assert_eq!(contains_pattern("hades"), "%hades%");
        assert_eq!(contains_pattern(r"100%_a\b"), r"%100\%\_a\\b%");
    }
}
