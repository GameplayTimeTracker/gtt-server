//! What users see of each other ([ADR 0072], [ADR 0076]): rankings, the shared stats of a game and public profiles.
//! Every route takes only the cookie and `stats.view_public`, and is in the session CSRF group. The reads are in
//! [`crate::public`]; this module parses the requests and builds the answers.
//!
//! - `GET /api/v1/rankings?window=week|all_time&game_id=&by=total|tracked`: a [`Ranking`]. A `window` or `by` that is
//!   not one of its values, a `game_id` that is not a UUID, a missing `window` or an unknown parameter is `422` with
//!   `query: validation.invalid_body`; a `game_id` that is not a verified catalog game is `404 not_found`.
//! - `GET /api/v1/games/{game_id}/stats`: [`GameStats`] of a verified catalog game; any other ID, or one that is not a
//!   UUID, is `404 not_found`.
//! - `GET /api/v1/users/{id}`: a [`PublicProfile`]; an unknown, ineligible or deleted user, or an ID that is not a
//!   UUID, is `404 not_found`, except the caller's own profile ([`crate::public::profiles`]).
//!
//! [ADR 0072]: ../../../../docs/decisions/0072-c2-social-wire-types-their-release-and-the-s2-routes.md
//! [ADR 0076]: ../../../../docs/decisions/0076-public-profiles-shared-game-stats-and-rankings.md

use axum::{
    Json,
    extract::{Path, Query, State, rejection::QueryRejection},
};
use protocol::{GameStats, PublicProfile, PublicProfileGame, PublicTotals, Ranking, RankingQuery};
use uuid::Uuid;

use crate::{
    AppState,
    auth::{RequirePermission, StatsViewPublic},
    error::{ApiError, FieldError},
    public::{game_stats, profiles, rankings},
};

/// A path ID; `404` when it is not a UUID.
fn path_id(id: &str) -> Result<Uuid, ApiError> {
    Uuid::try_parse(id).map_err(|_| ApiError::NotFound)
}

/// `GET /api/v1/rankings` (cookie, `stats.view_public`). See the module docs.
pub async fn ranking(
    State(state): State<AppState>,
    caller: RequirePermission<StatsViewPublic>,
    query: Result<Query<RankingQuery>, QueryRejection>,
) -> Result<Json<Ranking>, ApiError> {
    let Query(query) = query.map_err(|_| ApiError::field("query", FieldError::InvalidBody))?;
    rankings::ranking(state.db(), state.rankings(), caller.user.id, query)
        .await?
        .map(Json)
        .ok_or(ApiError::NotFound)
}

/// `GET /api/v1/games/{game_id}/stats` (cookie, `stats.view_public`). See the module docs.
pub async fn game_stats(
    State(state): State<AppState>,
    _caller: RequirePermission<StatsViewPublic>,
    Path(game_id): Path<String>,
) -> Result<Json<GameStats>, ApiError> {
    let game_id = path_id(&game_id)?;
    let stats = game_stats::shared_stats(state.db(), state.rankings(), game_id)
        .await?
        .ok_or(ApiError::NotFound)?;
    Ok(Json(GameStats {
        game: stats.game,
        week: stats.week,
        all_time: stats.ever,
    }))
}

/// `GET /api/v1/users/{id}` (cookie, `stats.view_public`). See the module docs.
pub async fn profile(
    State(state): State<AppState>,
    caller: RequirePermission<StatsViewPublic>,
    Path(id): Path<String>,
) -> Result<Json<PublicProfile>, ApiError> {
    let id = path_id(&id)?;
    let today = state.rankings().today();
    let mut conn = state.db().acquire().await?;
    let profile = profiles::profile(&mut conn, id, caller.user.id, today)
        .await?
        .ok_or(ApiError::NotFound)?;
    Ok(Json(PublicProfile {
        user: profile.user,
        member_since: profile.member_since,
        visible_to_others: profile.visible_to_others,
        now_playing: profile.now_playing,
        totals: PublicTotals {
            week: profile.week,
            all_time: profile.ever,
        },
        games: profile
            .games
            .into_iter()
            .map(|game| PublicProfileGame {
                game: game.game,
                week: game.week,
                all_time: game.ever,
            })
            .collect(),
    }))
}
