//! The retention policies of a user game ([ADR 0062] § Retention, [ADR 0060]):
//!
//! - `GET /api/v1/user-games/{id}/retention` ([`get`]): the [`GameRetention`] from the columns of `user_games`.
//! - `PUT /api/v1/user-games/{id}/retention` ([`put`]): a [`RetentionUpdateRequest`]. The ranges are checked first
//!   ([`GameRetention::check`]): one out of range is `422 validation.failed` with the field path (`auto.keep_last`, …)
//!   and `validation.out_of_range`. With `dry_run`, the answer's `trashed` is how many snapshots the policies would
//!   move to the trash, and nothing is saved. Otherwise the policies are saved and retention runs with them, in one
//!   transaction ([`crate::retention::save_and_run`]), and `trashed` is what it moved.
//!
//! Both take the cookie only. Another user's user game, a deleted one and a malformed ID are `404`.
//!
//! [ADR 0060]: ../../../../docs/decisions/0060-save-storage-routes-limits-timeouts-and-error-codes.md
//! [ADR 0062]: ../../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md

use axum::{
    Json,
    extract::{Path, State},
};
use protocol::{GameRetention, RetentionUpdateRequest, RetentionUpdateResponse};
use uuid::Uuid;

use crate::{
    AppState,
    api::ApiJson,
    auth::AuthUser,
    error::{ApiError, FieldError},
    retention,
};

fn parse_id(id: &str) -> Result<Uuid, ApiError> {
    Uuid::try_parse(id).map_err(|_| ApiError::NotFound)
}

/// `GET /api/v1/user-games/{id}/retention` (cookie). See the module docs.
pub async fn get(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<Json<GameRetention>, ApiError> {
    let user_game_id = parse_id(&id)?;
    let mut conn = state.db().acquire().await?;
    retention::load_retention(&mut conn, user.user.id, user_game_id)
        .await?
        .map(Json)
        .ok_or(ApiError::NotFound)
}

/// `PUT /api/v1/user-games/{id}/retention` (cookie). See the module docs.
pub async fn put(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<RetentionUpdateRequest>,
) -> Result<Json<RetentionUpdateResponse>, ApiError> {
    let user_game_id = parse_id(&id)?;
    let policies = body.retention();
    policies
        .check()
        .map_err(|field| ApiError::field(field, FieldError::OutOfRange))?;
    let trashed = if body.dry_run {
        let mut conn = state.db().acquire().await?;
        // The ownership check; the stored policies are not needed.
        retention::load_retention(&mut conn, user.user.id, user_game_id)
            .await?
            .ok_or(ApiError::NotFound)?;
        retention::count_for_policy(&mut conn, user_game_id, &policies).await?
    } else {
        retention::save_and_run(state.db(), user.user.id, user_game_id, &policies)
            .await?
            .ok_or(ApiError::NotFound)?
    };
    Ok(Json(RetentionUpdateResponse {
        retention: policies,
        trashed,
    }))
}
