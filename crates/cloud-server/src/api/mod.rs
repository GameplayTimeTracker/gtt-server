//! The JSON API under `/api/v1`.
//!
//! | Route                                          | Auth                             | Handler                     |
//! |------------------------------------------------|----------------------------------|-----------------------------|
//! | `GET /api/v1/server-info`                      | none                             | [`server_info::get`]        |
//! | `POST /api/v1/setup`                           | setup token                      | [`setup::setup`]            |
//! | `POST /api/v1/auth/login`                      | email and password               | [`auth::login`]             |
//! | `POST /api/v1/auth/register`                   | none, or an invite token         | [`register::register`]      |
//! | `POST /api/v1/auth/logout`                     | session, password change allowed | [`auth::logout`]            |
//! | `GET /api/v1/me`                               | session, password change allowed | [`me::get`]                 |
//! | `PATCH /api/v1/me`                             | session                          | [`me::update`]              |
//! | `POST /api/v1/me/password`                     | session, password change allowed | [`me::change_password`]     |
//! | `POST /api/v1/me/delete`                       | session                          | [`me::delete`]              |
//! | `GET /api/v1/me/sessions`                      | session                          | [`me::sessions`]            |
//! | `DELETE /api/v1/me/sessions/{id}`              | session                          | [`me::revoke_session`]      |
//! | `GET /api/v1/admin/users`                      | `users.manage`                   | [`admin::list_users`]       |
//! | `POST /api/v1/admin/users`                     | `users.manage`                   | [`admin::create_user`]      |
//! | `PATCH /api/v1/admin/users/{id}`               | `users.manage`                   | [`admin::update_user`]      |
//! | `DELETE /api/v1/admin/users/{id}`              | `users.manage`                   | [`admin::delete_user`]      |
//! | `POST /api/v1/admin/users/{id}/cancel-deletion`| `users.manage`                   | [`admin::cancel_deletion`]  |
//! | `PUT /api/v1/admin/users/{id}/roles`           | `users.manage`                   | [`admin::set_roles`]        |
//! | `POST /api/v1/admin/users/{id}/password-reset` | `users.manage`                   | [`admin::reset_password`]   |
//! | `GET /api/v1/me/storage`                       | session or bearer                | [`storage::me`]             |
//! | `GET /api/v1/me/privacy`                       | session or bearer                | [`privacy::get`]            |
//! | `PATCH /api/v1/me/privacy`                     | session or bearer                | [`privacy::update`]         |
//! | `GET /api/v1/admin/storage`                    | `storage.view`                   | [`storage::admin_overview`] |
//! | `PUT /api/v1/admin/users/{id}/quota`           | `users.manage`                   | [`storage::set_quota`]      |
//! | `GET /api/v1/admin/users/{id}/user-games`      | `files.read_any`                 | [`admin_saves::user_games`] |
//! | `POST /api/v1/admin/user-games/{id}/unlock`    | `files.read_any`                 | [`admin_saves::unlock`]     |
//! | `GET /api/v1/admin/user-games/{id}/snapshots`  | `files.read_any`, unlock         | [`admin_saves::snapshots`]  |
//! | `GET /api/v1/admin/snapshots/{id}`             | `files.read_any`, unlock         | [`admin_saves::manifest`]   |
//! | `GET /api/v1/admin/snapshots/{id}/archive`     | `files.read_any`, unlock         | [`admin_saves::archive`]    |
//! | `GET /api/v1/admin/games`                      | `catalog.merge`                  | [`catalog::list`]           |
//! | `GET /api/v1/admin/games/{id}/merge-preview`   | `catalog.merge`                  | [`catalog::preview`]        |
//! | `POST /api/v1/admin/games/{id}/merge`          | `catalog.merge`                  | [`catalog::merge`]          |
//! | `GET /api/v1/admin/audit`                      | `audit.read`                     | [`audit::list`]             |
//! | `GET /api/v1/admin/audit/export`               | `audit.read`                     | [`audit::export`]           |
//! | `GET /api/v1/admin/roles`                      | `users.manage`                   | [`admin::list_roles`]       |
//! | `GET /api/v1/admin/invites`                    | `users.manage`                   | [`admin::list_invites`]     |
//! | `POST /api/v1/admin/invites`                   | `users.manage`                   | [`admin::create_invite`]    |
//! | `DELETE /api/v1/admin/invites/{id}`            | `users.manage`                   | [`admin::revoke_invite`]    |
//! | `GET /api/v1/admin/settings/registration`      | `server.settings`                | [`admin::get_registration`] |
//! | `PUT /api/v1/admin/settings/registration`      | `server.settings`                | [`admin::set_registration`] |
//! | `GET /api/v1/admin/sgdb`                       | `server.settings`                | [`admin::sgdb_status`]      |
//! | `POST /api/v1/oauth/authorize`                 | session                          | [`oauth::authorize`]        |
//! | `GET /api/v1/devices`                          | session                          | [`devices::list`]           |
//! | `PATCH /api/v1/devices/{id}`                   | session                          | [`devices::update`]         |
//! | `DELETE /api/v1/devices/{id}`                  | session                          | [`devices::revoke`]         |
//! | `GET /api/v1/devices/me`                       | bearer                           | [`devices::me`]             |
//! | `DELETE /api/v1/devices/me`                    | bearer                           | [`devices::revoke_me`]      |
//! | `POST /api/v1/devices/me/games:resolve`        | bearer                           | [`games::resolve`]          |
//! | `POST /api/v1/devices/me/games/{id}:map`       | bearer                           | [`games::map`]              |
//! | `GET /api/v1/user-games`                       | session or bearer                | [`games::list`]             |
//! | `GET /api/v1/user-games/{id}`                  | session                          | [`stats::user_game`]        |
//! | `POST /api/v1/sessions:batch`                  | bearer                           | [`sessions::batch`]         |
//! | `POST /api/v1/sessions:delete`                 | bearer                           | [`sessions::delete`]        |
//! | `GET /api/v1/sessions`                         | session                          | [`sessions::list`]          |
//! | `GET /api/v1/stats/daily`                      | session                          | [`stats::daily`]            |
//! | `GET /api/v1/stats/games`                      | session                          | [`stats::game_totals`]      |
//! | `GET /api/v1/sgdb/search?term=`                | session or bearer                | [`sgdb::search`]            |
//! | `GET /api/v1/sgdb/games/{sgdb_id}`             | session or bearer                | [`sgdb::game`]              |
//! | `GET /api/v1/sgdb/games/{sgdb_id}/assets`      | session or bearer                | [`sgdb::assets`]            |
//! | `GET /api/v1/sgdb/games/{sgdb_id}/assets/{asset_id}/image` | session or bearer    | [`sgdb::asset_image`]       |
//! | `GET /api/v1/sgdb/games/{sgdb_id}/image`       | session or bearer                | [`sgdb::best_image`]        |
//! | `POST /api/v1/uploads`                         | bearer, `can_upload`             | [`uploads::create`]         |
//! | `PATCH /api/v1/uploads/{id}`                   | bearer, `can_upload`             | [`uploads::append`]         |
//! | `HEAD /api/v1/uploads/{id}`                    | bearer, `can_upload`             | [`uploads::head`]           |
//! | `POST /api/v1/uploads/{id}/complete`           | bearer, `can_upload`             | [`uploads::complete`]       |
//! | `POST /api/v1/blobs:check`                     | bearer, `can_upload`             | [`uploads::check`]          |
//! | `POST /api/v1/user-games/{id}/snapshots`       | bearer, `can_upload`             | [`snapshots::commit`]       |
//! | `GET /api/v1/user-games/{id}/snapshots`        | session or bearer, `can_download`| [`snapshots::list`]         |
//! | `GET /api/v1/snapshots/{id}`                   | session or bearer, `can_download`| [`snapshots::manifest`]     |
//! | `DELETE /api/v1/snapshots/{id}`                | session                          | [`snapshots::delete`]       |
//! | `POST /api/v1/snapshots/{id}:undelete`         | session                          | [`snapshots::action`]       |
//! | `POST /api/v1/snapshots/{id}:purge`            | session                          | [`snapshots::action`]       |
//! | `GET /api/v1/snapshots/trash`                  | session                          | [`snapshots::trash`]        |
//! | `GET /api/v1/user-games/{id}/retention`        | session                          | [`retention::get`]          |
//! | `PUT /api/v1/user-games/{id}/retention`        | session                          | [`retention::put`]          |
//! | `GET /api/v1/snapshots/{id}/archive`           | session or bearer, `can_download`| [`downloads::archive`]      |
//! | `GET /api/v1/blobs/{id}`                       | session or bearer, `can_download`| [`downloads::blob`]         |
//! | `PUT /api/v1/presence/{local_game_id}`         | bearer                           | [`presence::put`]           |
//! | `DELETE /api/v1/presence/{local_game_id}`      | bearer                           | [`presence::delete`]        |
//! | `GET /api/v1/presence`                         | `stats.view_public`              | [`presence::feed`]          |
//! | `GET /api/v1/presence/stream`                  | `stats.view_public`              | [`presence::stream`]        |
//! | `GET /api/v1/rankings`                         | `stats.view_public`              | [`public::ranking`]         |
//! | `GET /api/v1/games/{game_id}/stats`            | `stats.view_public`              | [`public::game_stats`]      |
//! | `GET /api/v1/users/{id}`                       | `stats.view_public`              | [`public::profile`]         |
//! | `GET /api/v1/me/pictures`                      | session or bearer                | [`pictures::list`]          |
//! | `POST /api/v1/me/pictures`                     | session or bearer, `can_upload`  | [`pictures::upload`]        |
//! | `PUT /api/v1/me/pictures/current`              | session or bearer, `can_upload`  | [`pictures::pick`]          |
//! | `DELETE /api/v1/me/pictures/current`           | session or bearer, `can_upload`  | [`pictures::remove`]        |
//! | `DELETE /api/v1/me/pictures/{id}`              | session or bearer, `can_upload`  | [`pictures::delete`]        |
//! | `GET /api/v1/pictures/{picture_id}/{size}`     | session or bearer                | [`pictures::image`]         |
//!
//! `GET /api/v1/me` also takes a bearer token ([`crate::auth::AuthAnyAllowingPasswordChange`]); every other route
//! above that needs a session takes only the cookie. `POST /oauth/token` is not under `/api/`: [`crate::oauth::token`].
//!
//! Every route here passes the CSRF check ([`crate::auth::csrf`]). A bearer request without a cookie is exempt, but
//! only on the routes whose every method takes a bearer token ([`bearer_routes`]); on all other routes a made-up
//! bearer header changes nothing. An unknown `/api/...` path falls through to the router's fallback, which answers
//! `404 not_found`.

pub mod admin;
pub mod admin_saves;
pub mod audit;
pub mod auth;
pub mod catalog;
pub mod devices;
pub mod downloads;
pub mod games;
pub mod me;
pub mod oauth;
pub mod pictures;
pub mod presence;
pub mod privacy;
pub mod public;
pub mod register;
pub mod retention;
pub mod server_info;
pub mod sessions;
pub mod setup;
pub mod sgdb;
pub mod snapshots;
pub mod stats;
pub mod storage;
pub mod types;
pub mod uploads;

use axum::{
    Router,
    extract::{
        DefaultBodyLimit, FromRequest, Request,
        rejection::{BytesRejection, JsonRejection},
    },
    middleware,
    routing::{delete, get, patch, post, put},
};
use serde::de::DeserializeOwned;

use crate::{
    AppState,
    auth::csrf,
    error::{ApiError, FieldError},
    hardening,
};

/// The `/api/v1` routes, with the CSRF check: [`session_routes`] and [`bearer_routes`].
pub fn router(state: AppState) -> Router<AppState> {
    session_routes(state.clone()).merge(bearer_routes(state))
}

/// The routes where no mutating method takes a bearer token: the full CSRF check ([`csrf::require`]), a bearer
/// header or not. A route that takes only a cookie, or no credential (login, register, setup), goes here.
fn session_routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/server-info", get(server_info::get))
        .route("/api/v1/setup", post(setup::setup))
        .route("/api/v1/auth/login", post(auth::login))
        .route("/api/v1/auth/register", post(register::register))
        .route("/api/v1/auth/logout", post(auth::logout))
        // `GET` takes a bearer token too, but `GET` is never checked; `PATCH` takes only the cookie.
        .route("/api/v1/me", get(me::get).patch(me::update))
        .route("/api/v1/me/password", post(me::change_password))
        .route("/api/v1/me/delete", post(me::delete))
        .route("/api/v1/me/sessions", get(me::sessions))
        .route("/api/v1/me/sessions/{id}", delete(me::revoke_session))
        .route(
            "/api/v1/admin/users",
            get(admin::list_users).post(admin::create_user),
        )
        .route(
            "/api/v1/admin/users/{id}",
            patch(admin::update_user).delete(admin::delete_user),
        )
        .route(
            "/api/v1/admin/users/{id}/cancel-deletion",
            post(admin::cancel_deletion),
        )
        .route("/api/v1/admin/users/{id}/roles", put(admin::set_roles))
        .route(
            "/api/v1/admin/users/{id}/password-reset",
            post(admin::reset_password),
        )
        .route("/api/v1/admin/storage", get(storage::admin_overview))
        .route("/api/v1/admin/users/{id}/quota", put(storage::set_quota))
        // Admin save access (ADR 0064): cookie only; the unlock is a cookie `POST`, so it gets the full CSRF check.
        .route(
            "/api/v1/admin/users/{id}/user-games",
            get(admin_saves::user_games),
        )
        .route(
            "/api/v1/admin/user-games/{id}/unlock",
            post(admin_saves::unlock),
        )
        .route(
            "/api/v1/admin/user-games/{id}/snapshots",
            get(admin_saves::snapshots),
        )
        .route("/api/v1/admin/snapshots/{id}", get(admin_saves::manifest))
        .route(
            "/api/v1/admin/snapshots/{id}/archive",
            get(admin_saves::archive),
        )
        // The catalog merge (ADR 0085): cookie only; the merge is a cookie `POST`, so it gets the full CSRF check.
        .route("/api/v1/admin/games", get(catalog::list))
        .route(
            "/api/v1/admin/games/{id}/merge-preview",
            get(catalog::preview),
        )
        .route("/api/v1/admin/games/{id}/merge", post(catalog::merge))
        .route("/api/v1/admin/audit", get(audit::list))
        .route("/api/v1/admin/audit/export", get(audit::export))
        .route("/api/v1/admin/roles", get(admin::list_roles))
        .route(
            "/api/v1/admin/invites",
            get(admin::list_invites).post(admin::create_invite),
        )
        .route("/api/v1/admin/invites/{id}", delete(admin::revoke_invite))
        .route(
            "/api/v1/admin/settings/registration",
            get(admin::get_registration).put(admin::set_registration),
        )
        .route("/api/v1/admin/sgdb", get(admin::sgdb_status))
        .route("/api/v1/oauth/authorize", post(oauth::authorize))
        .route("/api/v1/devices", get(devices::list))
        // `/api/v1/devices/me` (in [`bearer_routes`]) is a static segment, and wins over `{id}`.
        .route(
            "/api/v1/devices/{id}",
            patch(devices::update).delete(devices::revoke),
        )
        .route("/api/v1/user-games/{id}", get(stats::user_game))
        .route(
            "/api/v1/user-games/{id}/retention",
            get(retention::get).put(retention::put),
        )
        .route("/api/v1/sessions", get(sessions::list))
        .route("/api/v1/stats/daily", get(stats::daily))
        .route("/api/v1/stats/games", get(stats::game_totals))
        // The feed and its stream take only the cookie (ADR 0072). `stream` is a static segment and wins over the
        // device's `{local_game_id}` in [`bearer_routes`].
        .route("/api/v1/presence", get(presence::feed))
        .route("/api/v1/presence/stream", get(presence::stream))
        // Rankings, shared stats and profiles take only the cookie too (ADR 0072, 0076).
        .route("/api/v1/rankings", get(public::ranking))
        .route("/api/v1/games/{game_id}/stats", get(public::game_stats))
        .route("/api/v1/users/{id}", get(public::profile))
        // `GET` takes a bearer token too, but `GET` is never checked. `{target}` is the snapshot ID, or
        // `<id>:undelete` and `<id>:purge` for the cookie-only actions that share the path (ADR 0060), which is why
        // it is in this group. `trash` is a static segment and wins over `{target}`.
        .route("/api/v1/snapshots/trash", get(snapshots::trash))
        .route(
            "/api/v1/snapshots/{target}",
            get(snapshots::manifest)
                .delete(snapshots::delete)
                .post(snapshots::action),
        )
        // `route_layer`: only matched routes. An unknown path stays a 404. A wrong method on a known path gets the
        // CSRF check too, so a `PUT` there is `403 csrf.rejected`, and only a request that passes it gets the 405
        // (ADR 0042 accepts this).
        .route_layer(middleware::from_fn_with_state(state, csrf::require))
}

/// The routes whose every method takes a bearer token ([`crate::auth::AuthDevice`] or [`crate::auth::AuthAny`]):
/// the CSRF check with the bearer exemption ([`csrf::require_allowing_bearer`], ADR 0043). Only these routes skip
/// the check for `Authorization: Bearer` without a `Cookie`, so a page cannot add a made-up bearer header to skip
/// the `Origin` check on login, register or setup (DNS rebinding, ADR 0042 L3). A route with a cookie-only method
/// never goes here.
fn bearer_routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/devices/me",
            get(devices::me).delete(devices::revoke_me),
        )
        // 256 KiB for the extractor too; `hardening::limit_body` lets the body through (ADR 0047).
        .route(
            "/api/v1/devices/me/games:resolve",
            post(games::resolve).layer(DefaultBodyLimit::max(hardening::LARGE_BODY_LIMIT)),
        )
        // `{target}` is `<local_game_id>:map`; the handler takes the suffix off.
        .route("/api/v1/devices/me/games/{target}", post(games::map))
        .route("/api/v1/user-games", get(games::list))
        .route("/api/v1/me/storage", get(storage::me))
        // Either credential on both methods (ADR 0072): the desktop reads it on every sync and sets the private
        // session from the tray. A cookie `PATCH` still gets the full CSRF check.
        .route(
            "/api/v1/me/privacy",
            get(privacy::get).patch(privacy::update),
        )
        .route(
            "/api/v1/sessions:batch",
            post(sessions::batch).layer(DefaultBodyLimit::max(hardening::LARGE_BODY_LIMIT)),
        )
        .route("/api/v1/sessions:delete", post(sessions::delete))
        // Presence (ADR 0072, 0075): a device only, on both methods.
        .route(
            "/api/v1/presence/{local_game_id}",
            put(presence::put).delete(presence::delete),
        )
        .route("/api/v1/sgdb/search", get(sgdb::search))
        .route("/api/v1/sgdb/games/{sgdb_id}", get(sgdb::game))
        // ADR 0084: the asset list and the images, found by asset ID, never by URL.
        .route("/api/v1/sgdb/games/{sgdb_id}/assets", get(sgdb::assets))
        .route(
            "/api/v1/sgdb/games/{sgdb_id}/assets/{asset_id}/image",
            get(sgdb::asset_image),
        )
        .route("/api/v1/sgdb/games/{sgdb_id}/image", get(sgdb::best_image))
        // The tus routes (ADR 0061): the version check first; `Tus-Resumable` on every answer comes from
        // `request_context::layer`. A chunk is read by the handler itself, up to the chunk size.
        .route(
            "/api/v1/uploads",
            post(uploads::create).layer(middleware::from_fn(uploads::require_tus_version)),
        )
        .route(
            "/api/v1/uploads/{id}",
            patch(uploads::append)
                .head(uploads::head)
                .layer(DefaultBodyLimit::max(hardening::UPLOAD_CHUNK_LIMIT))
                .layer(middleware::from_fn(uploads::require_tus_version)),
        )
        .route(
            "/api/v1/uploads/{id}/complete",
            post(uploads::complete).layer(middleware::from_fn(uploads::require_tus_version)),
        )
        .route(
            "/api/v1/blobs:check",
            post(uploads::check).layer(DefaultBodyLimit::max(hardening::LARGE_BODY_LIMIT)),
        )
        // The commit takes only a device; the list takes either. 16 MiB for the commit's extractor too.
        .route(
            "/api/v1/user-games/{id}/snapshots",
            post(snapshots::commit)
                .layer(DefaultBodyLimit::max(hardening::SNAPSHOT_COMMIT_LIMIT))
                .get(snapshots::list),
        )
        // The downloads (ADR 0063).
        .route("/api/v1/snapshots/{id}/archive", get(downloads::archive))
        .route("/api/v1/blobs/{id}", get(downloads::blob))
        // Profile pictures (ADR 0082): either credential on every method, since the desktop syncs the picture both
        // ways; a device needs `can_upload` for the writes. The upload is a raw body of up to 10 MiB, read by the
        // handler itself; `hardening::limit_body` lets it through. `current` is a static segment and wins over `{id}`.
        .route(
            "/api/v1/me/pictures",
            get(pictures::list)
                .post(pictures::upload)
                .layer(DefaultBodyLimit::max(hardening::PICTURE_UPLOAD_LIMIT)),
        )
        .route(
            "/api/v1/me/pictures/current",
            put(pictures::pick).delete(pictures::remove),
        )
        .route("/api/v1/me/pictures/{id}", delete(pictures::delete))
        .route("/api/v1/pictures/{picture_id}/{size}", get(pictures::image))
        .route_layer(middleware::from_fn_with_state(
            state,
            csrf::require_allowing_bearer,
        ))
}

/// `Json<T>`, with a body that does not parse answered in the API's error shape: `422 validation.failed` with
/// `{ "body": "validation.invalid_body" }`. A body over the limit is `413 request.too_large`, a body that stalls
/// longer than [`crate::hardening::REQUEST_BODY_TIMEOUT`] is `408 request.timeout`.
#[derive(Debug, Clone)]
pub struct ApiJson<T>(pub T);

impl<T, S> FromRequest<S> for ApiJson<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        match axum::Json::<T>::from_request(request, state).await {
            Ok(axum::Json(value)) => Ok(Self(value)),
            Err(JsonRejection::BytesRejection(error)) => Err(body_rejection(error)),
            Err(_) => Err(ApiError::field("body", FieldError::InvalidBody)),
        }
    }
}

/// A body that could not be read: over the limit `413 request.too_large`, stalled `408 request.timeout`, anything else
/// `422` with `{ "body": "validation.invalid_body" }`.
pub(crate) fn body_rejection(error: BytesRejection) -> ApiError {
    if error.status() == axum::http::StatusCode::PAYLOAD_TOO_LARGE {
        ApiError::TooLarge
    } else if is_body_timeout(&error) {
        ApiError::Timeout
    } else {
        ApiError::field("body", FieldError::InvalidBody)
    }
}

/// A body that a handler read itself (an upload chunk) and could not: over the limit `413 request.too_large`,
/// stalled `408 request.timeout`, anything else `422` with `{ "body": "validation.invalid_body" }`.
pub(crate) fn body_read_error(error: &(dyn std::error::Error + 'static)) -> ApiError {
    let mut current = Some(error);
    while let Some(error) = current {
        if error.is::<http_body_util::LengthLimitError>() {
            return ApiError::TooLarge;
        }
        current = error.source();
    }
    if is_body_timeout(error) {
        ApiError::Timeout
    } else {
        ApiError::field("body", FieldError::InvalidBody)
    }
}

/// `true` when reading the body failed because it stalled ([`tower_http::timeout::RequestBodyTimeoutLayer`]).
fn is_body_timeout(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(error);
    while let Some(error) = current {
        if error.is::<tower_http::timeout::TimeoutError>() {
            return true;
        }
        current = error.source();
    }
    false
}

#[cfg(test)]
mod tests;
