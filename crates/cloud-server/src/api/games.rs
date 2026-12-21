//! Game mapping ([ADR 0045]): `POST /api/v1/devices/me/games:resolve` and `POST /api/v1/devices/me/games/{id}:map`
//! (bearer only), and `GET /api/v1/user-games` (cookie or bearer).
//!
//! **Resolve** takes at most 200 items (the route's body limit is 256 KiB, [`crate::hardening`]) and answers one
//! result per item, in order. Each item runs on its own, so an item that fails leaves the earlier ones done.
//!
//! - `rejected validation.invalid_body`: a name that is not 1 to 200 characters after trim or holds a control or
//!   format character, or a `local_game_id` that an earlier item of the same request has (the first one wins).
//! - `rejected games.offset_out_of_range`: an imported offset over 360 000 000 s. Nothing is mapped.
//! - `rejected validation.out_of_range`: a `retention` with a value out of range. Nothing is mapped.
//! - `rejected games.sgdb_unknown`: an SGDB ID of 0 or over `MAX_SGDB_ID`, or one that SGDB does not know.
//! - `mapped`: this device maps the game already, and the item has no SGDB ID or one of the same catalog game (after
//!   merges). Otherwise, with an SGDB ID: the catalog game and the user's user game are found or made, and the mapping
//!   is created or replaced (a replacement moves this device's sessions and offsets).
//! - `needs_decision`: no SGDB ID and no mapping: up to 10 of the user's user games, the most similar name first.
//!
//! The SGDB checks of one resolve call stop after [`LOOKUP_BUDGET`]: the global upstream limit (2 a second) would
//! otherwise make a first sync of 200 identified games outlast the request timeout. Later new IDs are made unverified,
//! as when the proxy cannot answer, and the hourly job checks them. Each SGDB check of a new ID also counts against
//! the user's SGDB limit (ADR 0046); when that is spent, the ID is made unverified the same way.
//!
//! **New catalog rows** count against the user's limit (200 an hour, burst 400, ADR 0045). When it is spent, the call
//! stops at that item and answers `429 rate_limited` with `Retry-After`: the earlier items stay done, and resolve is
//! idempotent, so the desktop's retry goes on from there. `:map` answers the same `429`.
//!
//! **Retention** ([ADR 0062]): the optional `retention` of an item or a `:map` body is checked always, but used only
//! when the call creates the user game. An existing user game keeps its policies; without `retention`, a new one gets
//! the defaults.
//!
//! **Locks** ([ADR 0085]): a call that stores a user game of a catalog game holds the catalog game's row `FOR SHARE`,
//! after merges ([`games::begin_on_game`]), then the user row `FOR SHARE`, then what [`games::apply_mapping`] locks.
//! The catalog merge takes the same rows in the same order, so a resolve or map either commits before the merge reads
//! the user games, or waits and then uses the target and the user games as the merge left them.
//!
//! **Map** with `unidentified` is idempotent: when this device already maps the local game to an unidentified user
//! game, that mapping is kept and returned. Map errors are request errors: another user's or a deleted user game is `404`; an unknown SGDB ID is
//! `422 games.sgdb_unknown`; an offset out of range `422 games.offset_out_of_range`; a bad name, or a `retention` value out of range (the field is
//! `retention.auto.keep_last` and so on), `422 validation.failed`.
//!
//! [ADR 0045]: ../../../../docs/decisions/0045-game-identity-and-mapping.md
//! [ADR 0062]: ../../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md
//! [ADR 0085]: ../../../../docs/decisions/0085-the-catalog-merge-and-the-fold.md

use std::{collections::HashSet, time::Duration};

use axum::{
    Json,
    extract::{Path, State},
};
use protocol::{
    ImportedOffset, MAX_IMPORTED_OFFSET_SECONDS, MapRequest, MapResponse, MapTarget,
    RESOLVE_MAX_ITEMS, ResolveItem, ResolveRequest, ResolveResponse, ResolveResult, UserGame,
    codes,
};
use tokio::time::Instant;
use uuid::Uuid;

use crate::{
    AppState,
    api::ApiJson,
    auth::{AuthAny, AuthDevice, bearer::DeviceUser, validate},
    error::{ApiError, FieldError},
    games::{self, CatalogGame, Lookup, Requester},
    privacy,
};

/// How long one resolve call may spend on SGDB checks of new IDs.
pub const LOOKUP_BUDGET: Duration = Duration::from_secs(10);

/// `GET /api/v1/user-games` (cookie or bearer): the user's user games that are not deleted.
pub async fn list(
    State(state): State<AppState>,
    caller: AuthAny,
) -> Result<Json<Vec<UserGame>>, ApiError> {
    let mut conn = state.db().acquire().await?;
    Ok(Json(
        games::list_user_games(&mut conn, caller.user().id).await?,
    ))
}

/// The field name of a [`protocol::GameRetention::check`] error in a `:map` body.
fn retention_field(field: &str) -> &'static str {
    match field {
        "auto.keep_last" => "retention.auto.keep_last",
        "auto.keep_days" => "retention.auto.keep_days",
        "manual.keep_last" => "retention.manual.keep_last",
        _ => "retention.manual.keep_days",
    }
}

fn offset_in_range(offset: Option<ImportedOffset>) -> bool {
    offset.is_none_or(|offset| offset.seconds <= MAX_IMPORTED_OFFSET_SECONDS)
}

/// The per-request state of a resolve call.
struct Resolver<'a> {
    state: &'a AppState,
    device: &'a DeviceUser,
    deadline: Instant,
    /// The user's user games for candidates, loaded on first need; dropped when an item makes a new user game.
    user_games: Option<Vec<UserGame>>,
}

impl Resolver<'_> {
    fn lookup(&self) -> Lookup<'_> {
        match self.state.sgdb() {
            None => Lookup::Off,
            Some(_) if Instant::now() >= self.deadline => Lookup::BudgetSpent,
            Some(proxy) => Lookup::Proxy(proxy),
        }
    }

    async fn resolve(
        &mut self,
        item: ResolveItem,
        seen: &mut HashSet<Uuid>,
    ) -> Result<ResolveResult, ApiError> {
        let local_game_id = item.local_game_id;
        let rejected = |code: &str| ResolveResult::Rejected {
            local_game_id,
            code: code.to_owned(),
        };
        if !seen.insert(local_game_id) {
            return Ok(rejected(codes::VALIDATION_INVALID_BODY));
        }
        let Ok(name) = validate::game_name(&item.name) else {
            return Ok(rejected(codes::VALIDATION_INVALID_BODY));
        };
        if !offset_in_range(item.imported) {
            return Ok(rejected(codes::GAMES_OFFSET_OUT_OF_RANGE));
        }
        if item
            .retention
            .is_some_and(|retention| retention.check().is_err())
        {
            return Ok(rejected(codes::VALIDATION_OUT_OF_RANGE));
        }
        let (user_id, device_id) = (self.device.user.id, self.device.device_id);

        // The user row first (`FOR SHARE`): a catalog merge that folds this user's user games holds it, so the mapping
        // read here is the one after the fold.
        let mut tx = self.state.db().begin().await?;
        privacy::share_user(&mut tx, user_id).await?;
        let mapped = games::current_mapping(&mut tx, device_id, local_game_id).await?;
        if let Some((user_game, mapped_game)) = mapped {
            let same = match item.sgdb_id {
                None => true,
                Some(sgdb_id) => {
                    mapped_game.is_some()
                        && games::catalog_game(&mut tx, sgdb_id).await? == mapped_game
                }
            };
            if same {
                if let Some(offset) = item.imported {
                    games::store_offset(&mut tx, user_id, device_id, user_game, offset).await?;
                }
                let result = self.mapped(&mut tx, local_game_id, user_game).await?;
                tx.commit().await?;
                return Ok(result);
            }
        }
        tx.rollback().await?;

        let Some(sgdb_id) = item.sgdb_id else {
            let candidates = match &self.user_games {
                Some(list) => games::rank_candidates(&name, list),
                None => {
                    let mut conn = self.state.db().acquire().await?;
                    let list = games::list_user_games(&mut conn, user_id).await?;
                    let ranked = games::rank_candidates(&name, &list);
                    self.user_games = Some(list);
                    ranked
                }
            };
            return Ok(ResolveResult::NeedsDecision {
                local_game_id,
                candidates,
            });
        };
        let requester = Requester {
            limits: self.state.limits(),
            user_id,
        };
        let game = match games::find_or_create_game(
            self.state.db(),
            self.lookup(),
            Some(requester),
            sgdb_id,
            &name,
        )
        .await?
        {
            CatalogGame::Game(game) => game,
            CatalogGame::Unknown => return Ok(rejected(codes::GAMES_SGDB_UNKNOWN)),
        };
        // The catalog game `FOR SHARE`, after merges, then the user row: the order of the catalog merge (ADR 0085).
        let (mut tx, game) = games::begin_on_game(self.state.db(), game).await?;
        privacy::share_user(&mut tx, user_id).await?;
        let user_game =
            games::user_game_for(&mut tx, user_id, game, &name, item.retention.as_ref()).await?;
        games::apply_mapping(
            &mut tx,
            user_id,
            device_id,
            local_game_id,
            user_game,
            item.imported,
        )
        .await?;
        let result = self.mapped(&mut tx, local_game_id, user_game).await?;
        tx.commit().await?;
        self.user_games = None;
        Ok(result)
    }

    async fn mapped(
        &self,
        conn: &mut sqlx::PgConnection,
        local_game_id: Uuid,
        user_game: Uuid,
    ) -> Result<ResolveResult, ApiError> {
        let user_game = games::load_user_game(conn, self.device.user.id, user_game)
            .await?
            .ok_or_else(|| ApiError::internal(anyhow::anyhow!("a mapped user game vanished")))?;
        Ok(ResolveResult::Mapped {
            local_game_id,
            user_game,
        })
    }
}

/// `POST /api/v1/devices/me/games:resolve` (bearer). See the module docs.
pub async fn resolve(
    State(state): State<AppState>,
    AuthDevice(device): AuthDevice,
    ApiJson(body): ApiJson<ResolveRequest>,
) -> Result<Json<ResolveResponse>, ApiError> {
    if body.games.len() > RESOLVE_MAX_ITEMS {
        return Err(ApiError::field("games", FieldError::OutOfRange));
    }
    let mut resolver = Resolver {
        state: &state,
        device: &device,
        deadline: Instant::now() + LOOKUP_BUDGET,
        user_games: None,
    };
    let mut seen = HashSet::new();
    let mut results = Vec::with_capacity(body.games.len());
    for item in body.games {
        results.push(resolver.resolve(item, &mut seen).await?);
    }
    Ok(Json(ResolveResponse { results }))
}

/// The user's live user game with this ID, if any; with `lock`, its row is locked (`FOR NO KEY UPDATE`).
async fn live_user_game(
    conn: &mut sqlx::PgConnection,
    user_id: Uuid,
    id: Uuid,
    lock: bool,
) -> Result<Option<Uuid>, sqlx::Error> {
    let sql = if lock {
        "SELECT id FROM user_games WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL FOR NO KEY UPDATE"
    } else {
        "SELECT id FROM user_games WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL"
    };
    sqlx::query_scalar(sql)
        .bind(id)
        .bind(user_id)
        .fetch_optional(&mut *conn)
        .await
}

/// `POST /api/v1/devices/me/games/{local_game_id}:map` (bearer): the user's decision. Creates or replaces the mapping.
pub async fn map(
    State(state): State<AppState>,
    AuthDevice(device): AuthDevice,
    Path(target): Path<String>,
    ApiJson(body): ApiJson<MapRequest>,
) -> Result<Json<MapResponse>, ApiError> {
    let local_game_id = target
        .strip_suffix(":map")
        .and_then(|id| Uuid::try_parse(id).ok())
        .ok_or(ApiError::NotFound)?;
    let name = validate::game_name(&body.name).map_err(|error| ApiError::field("name", error))?;
    if !offset_in_range(body.imported) {
        return Err(ApiError::GamesOffsetOutOfRange);
    }
    if let Some(Err(field)) = body.retention.map(|retention| retention.check()) {
        return Err(ApiError::field(
            retention_field(field),
            FieldError::OutOfRange,
        ));
    }
    let user_id = device.user.id;
    let retention = body.retention.as_ref();

    let catalog = match body.target {
        MapTarget::SgdbId(sgdb_id) => {
            let lookup = state
                .sgdb()
                .map_or(Lookup::Off, |proxy| Lookup::Proxy(proxy));
            let requester = Requester {
                limits: state.limits(),
                user_id,
            };
            match games::find_or_create_game(state.db(), lookup, Some(requester), sgdb_id, &name)
                .await?
            {
                CatalogGame::Game(game) => Some(game),
                CatalogGame::Unknown => return Err(ApiError::GamesSgdbUnknown),
            }
        }
        _ => None,
    };

    // The catalog game `FOR SHARE`, after merges, then the user row (`FOR SHARE`): the order of the catalog merge,
    // which holds both while it moves and folds user games (ADR 0085). After the user row, a user game that a merge
    // folded is gone (`404`), and a merged catalog game is not used.
    let (mut tx, catalog) = match catalog {
        Some(game) => {
            let (tx, game) = games::begin_on_game(state.db(), game).await?;
            (tx, Some(game))
        }
        None => (state.db().begin().await?, None),
    };
    privacy::share_user(&mut tx, user_id).await?;
    let user_game = match (body.target, catalog) {
        (MapTarget::UserGameId(id), _) => {
            // Checked again under its row lock after the mapping, so it cannot be deleted under the new mapping. The
            // lock comes after the sessions move: every write path writes sessions first and locks user games after,
            // in ID order (crate::rollup).
            live_user_game(&mut tx, user_id, id, false)
                .await?
                .ok_or(ApiError::NotFound)?
        }
        (MapTarget::SgdbId(_), Some(game)) => {
            games::user_game_for(&mut tx, user_id, game, &name, retention).await?
        }
        (MapTarget::Unidentified, _) | (MapTarget::SgdbId(_), None) => {
            // Idempotent: a game that this device already maps to an unidentified user game keeps it, so a blind
            // retry leaves no orphan user game.
            match games::current_mapping(&mut tx, device.device_id, local_game_id).await? {
                Some((user_game, None)) => user_game,
                _ => games::create_unidentified(&mut tx, user_id, &name, retention).await?,
            }
        }
    };
    games::apply_mapping(
        &mut tx,
        user_id,
        device.device_id,
        local_game_id,
        user_game,
        body.imported,
    )
    .await?;
    if matches!(body.target, MapTarget::UserGameId(_)) {
        live_user_game(&mut tx, user_id, user_game, true)
            .await?
            .ok_or(ApiError::NotFound)?;
    }
    let user_game = games::load_user_game(&mut tx, user_id, user_game)
        .await?
        .ok_or_else(|| ApiError::internal(anyhow::anyhow!("a mapped user game vanished")))?;
    tx.commit().await?;
    Ok(Json(MapResponse {
        local_game_id,
        user_game,
    }))
}
