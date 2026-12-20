//! `GET` and `PATCH /api/v1/me/privacy` ([ADR 0072], [ADR 0073]): the cookie or a bearer token, in the bearer CSRF
//! group; a user with `must_change_password` is refused, as on the other "either" routes.
//!
//! - `GET` answers the [`PrivacySettings`]; a timed private session whose end has passed reads as `off`.
//! - `PATCH` takes a [`PrivacyUpdate`]: a missing field stays as it is, an update without fields changes nothing.
//!   `hours` outside 1 to 168 is `422` with `private_session.hours: validation.out_of_range`; an unknown field is
//!   `validation.invalid_body` on `body`. The change and its effects run in one transaction ([`privacy::change`]).
//!   No audit row, like the other changes of the user's own profile.
//!
//! [ADR 0072]: ../../../../docs/decisions/0072-c2-social-wire-types-their-release-and-the-s2-routes.md
//! [ADR 0073]: ../../../../docs/decisions/0073-effective-visibility-the-private-session-and-private-mode-periods.md

use axum::{Json, extract::State};
use protocol::{PrivacySettings, PrivacyUpdate, codes};

use crate::{
    AppState,
    api::ApiJson,
    auth::AuthAny,
    error::{ApiError, FieldError},
    privacy,
};

/// `GET /api/v1/me/privacy` (cookie or bearer).
pub async fn get(
    State(state): State<AppState>,
    caller: AuthAny,
) -> Result<Json<PrivacySettings>, ApiError> {
    let mut conn = state.db().acquire().await?;
    let settings = privacy::settings(&mut conn, caller.user().id)
        .await?
        .ok_or(ApiError::Unauthenticated)?;
    Ok(Json(settings))
}

/// `PATCH /api/v1/me/privacy` (cookie or bearer). See the module docs.
pub async fn update(
    State(state): State<AppState>,
    caller: AuthAny,
    ApiJson(body): ApiJson<PrivacyUpdate>,
) -> Result<Json<PrivacySettings>, ApiError> {
    if let Err((field, code)) = body.check() {
        let error = if code == codes::VALIDATION_OUT_OF_RANGE {
            FieldError::OutOfRange
        } else {
            FieldError::InvalidBody
        };
        return Err(ApiError::field(field, error));
    }
    let mut tx = state.db().begin().await?;
    let changed = privacy::change(&mut tx, caller.user().id, &body)
        .await?
        .ok_or(ApiError::Unauthenticated)?;
    tx.commit().await?;
    // S2 presence: publish an `end` event to the feed for each of `changed.hidden_live_sessions` (ADR 0075).
    Ok(Json(changed.settings))
}
