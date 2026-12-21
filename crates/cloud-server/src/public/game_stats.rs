//! The shared stats of a verified catalog game ([ADR 0076] § Shared stats of a game): the number of players and their
//! summed public seconds by source, for the week and ever, without names.
//!
//! They read the per-game ranking cache of both windows ([`super::rankings::cached`]), then the eligible users (one
//! query for both windows), so they are as old as that cache and eligibility is as fresh as in the ranking. A player
//! counts with at least [`RANKING_MIN_SECONDS`] in the window, of every source.
//!
//! [ADR 0076]: ../../../../docs/decisions/0076-public-profiles-shared-game-stats-and-rankings.md

use std::collections::HashMap;

use protocol::{GameStatsWindow, PublicGame, PublicUser, RANKING_MIN_SECONDS, RankingWindow};
use sqlx::PgPool;
use uuid::Uuid;

use crate::public::{
    add_sources,
    cache::{RankingCache, UserSums},
    eligible_users, rankings, verified_game,
};

/// The stats of one game: the week, and every day plus the offsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedStats {
    pub game: PublicGame,
    pub week: GameStatsWindow,
    pub ever: GameStatsWindow,
}

/// The players and sums of one window, after eligibility and the floor.
pub fn window_stats(users: &[UserSums], eligible: &HashMap<Uuid, PublicUser>) -> GameStatsWindow {
    let mut stats = GameStatsWindow::default();
    for user in users {
        let sources = user.sums.sources();
        if !eligible.contains_key(&user.user_id) || sources.total() < RANKING_MIN_SECONDS {
            continue;
        }
        stats.players = stats.players.saturating_add(1);
        stats.sources = add_sources(stats.sources, sources);
    }
    stats.total_seconds = stats.sources.total();
    stats
}

/// `GET /api/v1/games/{game_id}/stats`: `None` when the ID is not a verified catalog game.
pub async fn shared_stats(
    pool: &PgPool,
    cache: &RankingCache,
    game_id: Uuid,
) -> Result<Option<SharedStats>, sqlx::Error> {
    let game = {
        let mut conn = pool.acquire().await?;
        match verified_game(&mut conn, game_id).await? {
            Some(game) => game,
            None => return Ok(None),
        }
    };
    let week = rankings::cached(pool, cache, RankingWindow::Week, Some(game_id)).await?;
    let ever = rankings::cached(pool, cache, RankingWindow::AllTime, Some(game_id)).await?;
    let mut ids: Vec<Uuid> = week
        .users
        .iter()
        .chain(&ever.users)
        .map(|user| user.user_id)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    let mut conn = pool.acquire().await?;
    let eligible = eligible_users(&mut conn, &ids).await?;
    Ok(Some(SharedStats {
        game,
        week: window_stats(&week.users, &eligible),
        ever: window_stats(&ever.users, &eligible),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::public::Sums;

    #[test]
    fn only_eligible_players_over_the_floor_count() {
        let id = |n: u128| Uuid::from_u128(n);
        let user = |n, tracked, offset| UserSums {
            user_id: id(n),
            sums: Sums {
                tracked,
                offset,
                ..Sums::default()
            },
        };
        let eligible: HashMap<Uuid, PublicUser> = (1..=3)
            .map(|n| {
                (
                    id(n),
                    PublicUser {
                        id: id(n),
                        username: format!("u{n}"),
                        display_name: None,
                        avatar: None,
                    },
                )
            })
            .collect();
        let users = [
            user(1, 100, 0),
            user(2, 30, 30),
            user(3, 59, 0),
            user(4, 1000, 0),
        ];
        let stats = window_stats(&users, &eligible);
        assert_eq!(stats.players, 2);
        assert_eq!(stats.sources.tracked, 130);
        assert_eq!(stats.sources.offset, 30);
        assert_eq!(stats.total_seconds, 160);
    }
}
