//! Presence ([ADR 0072], [ADR 0075]): the desktop's live sessions and the web UI's "now playing" feed. The logic is
//! in [`crate::presence`].
//!
//! - `PUT /api/v1/presence/{local_game_id}` (a device, the bearer CSRF group): a [`PresenceUpdate`]; the start and
//!   every heartbeat. `started_at` more than 5 minutes ahead or more than 7 days old is `422` with
//!   `started_at: validation.out_of_range`; a game without a mapping on this device, or a deleted user game, is
//!   `409 games.not_mapped`; a new live session of a user with 16 is `409 presence.too_many`. Answers
//!   [`PresenceAck`] with the stored visibility. One transaction ([`presence::put_live`]).
//! - `DELETE /api/v1/presence/{local_game_id}` (a device): `204`, also when nothing is live or the game is not mapped.
//! - A `local_game_id` that is not a UUID is `404 not_found` on both, as on `:map`.
//! - Both count against one limit per device ([`crate::auth::limits`]): 30 at once, then one more every 2 s (30 a
//!   minute), per replica; over it, `429 rate_limited` with `Retry-After`. The desktop sends one `PUT` per running
//!   game a minute.
//! - `GET /api/v1/presence` (a session, `stats.view_public`): the [`PresenceFeed`].
//! - `GET /api/v1/presence/stream` (a session, `stats.view_public`): `text/event-stream`, see
//!   [`crate::presence`]. The stream slot is taken first (`429 rate_limited` with `Retry-After: 5` over 4 streams of
//!   the user, `503 presence.busy` with `Retry-After: 30` over 256 on the replica), then the broadcast channel is
//!   subscribed, then the snapshot read, so no event falls between the snapshot and the stream. `X-Accel-Buffering:
//!   no` keeps nginx from buffering the stream; `Cache-Control: no-store` is on every API answer.
//!
//! [ADR 0072]: ../../../../docs/decisions/0072-c2-social-wire-types-their-release-and-the-s2-routes.md
//! [ADR 0075]: ../../../../docs/decisions/0075-presence-the-sse-feed-and-the-relay-between-replicas.md

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use protocol::{PresenceAck, PresenceFeed, PresenceUpdate, WireTime};
use uuid::Uuid;

use crate::{
    AppState,
    api::ApiJson,
    auth::{AuthDevice, RequirePermission, StatsViewPublic},
    error::{ApiError, FieldError},
    presence,
};

/// The path's local game; `404` when it is not a UUID.
fn local_game(id: &str) -> Result<Uuid, ApiError> {
    Uuid::try_parse(id).map_err(|_| ApiError::NotFound)
}

/// `PUT /api/v1/presence/{local_game_id}` (bearer). See the module docs.
pub async fn put(
    State(state): State<AppState>,
    AuthDevice(device): AuthDevice,
    Path(local_game_id): Path<String>,
    ApiJson(body): ApiJson<PresenceUpdate>,
) -> Result<Json<PresenceAck>, ApiError> {
    state.limits().check_presence(device.device_id)?;
    let local_game_id = local_game(&local_game_id)?;
    if let Err((field, _)) = body.check(WireTime::now()) {
        return Err(ApiError::field(field, FieldError::OutOfRange));
    }
    let mut tx = state.db().begin().await?;
    let visibility = presence::put_live(
        &mut tx,
        device.user.id,
        device.device_id,
        local_game_id,
        &body,
    )
    .await?;
    // The event goes out with the commit.
    tx.commit().await?;
    Ok(Json(PresenceAck { visibility }))
}

/// `DELETE /api/v1/presence/{local_game_id}` (bearer). See the module docs.
pub async fn delete(
    State(state): State<AppState>,
    AuthDevice(device): AuthDevice,
    Path(local_game_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.limits().check_presence(device.device_id)?;
    let local_game_id = local_game(&local_game_id)?;
    let mut tx = state.db().begin().await?;
    presence::delete_live(&mut tx, device.user.id, device.device_id, local_game_id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/v1/presence` (cookie, `stats.view_public`): the public live sessions, newest start first.
pub async fn feed(
    State(state): State<AppState>,
    _caller: RequirePermission<StatsViewPublic>,
) -> Result<Json<PresenceFeed>, ApiError> {
    Ok(Json(presence::read_feed(state.db()).await?))
}

/// `GET /api/v1/presence/stream` (cookie, `stats.view_public`). See the module docs.
pub async fn stream(
    State(state): State<AppState>,
    caller: RequirePermission<StatsViewPublic>,
) -> Result<Response, ApiError> {
    let hub = state.presence();
    let slot = hub.try_stream_slot(caller.user.id)?;
    let events = hub.subscribe();
    let snapshot = hub.read_feed(state.db()).await?;
    let body = hub.open_stream(state.db().clone(), events, snapshot, slot);
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(response)
}
