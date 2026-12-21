//! The SGDB proxy for the web UI and the desktop, by cookie or bearer token ([`AuthAny`]). Never unauthenticated, so
//! the server is no open proxy for the admin's key.
//!
//! - `GET /api/v1/sgdb/search?term=` and `GET /api/v1/sgdb/games/{sgdb_id}` ([ADR 0046]).
//! - `GET /api/v1/sgdb/games/{sgdb_id}/assets?kind=icon|hero`: the asset list ([`SgdbAssets`], [ADR 0084]).
//! - `GET /api/v1/sgdb/games/{sgdb_id}/assets/{asset_id}/image`: one image, found by its ID in the server's own
//!   cached lists of that game. The route never takes a URL.
//! - `GET /api/v1/sgdb/games/{sgdb_id}/image?kind=icon|hero`: the best image of the kind.
//!
//! - Without a server key: `404 sgdb.disabled` (after the auth check).
//! - 30 requests a minute per user, burst 10: `429 rate_limited`. Search and game lookup count every request, cache
//!   hits included; the asset and image routes count only misses, one unit for each upstream call (an asset list or a
//!   download) that the request may make, so one image request spends up to three. A request that runs out midway is
//!   `429 rate_limited` with `Retry-After`; the lists it fetched stay cached.
//! - An image is served as fetched ([ADR 0081]): `Content-Type` from the format found in the bytes (`image/png`,
//!   `image/jpeg` or `image/webp`), `X-Content-Type-Options: nosniff`, `Content-Security-Policy: sandbox`, its
//!   `Content-Length` and `Cache-Control: private, max-age=86400` (with the [`Cacheable`] marker). An error answer is
//!   `no-store`. A cached image is streamed from its file with the download stall timeout.
//! - `kind`: `icon` or `hero`; missing is `422` with `{ "kind": "validation.required" }`, anything else
//!   `validation.invalid_body`.
//! - `term`: 1 to 100 characters after trim, no control characters. Missing or blank is `validation.required`, too
//!   long `validation.out_of_range`, a control character `validation.invalid_body`.
//! - `sgdb_id` and `asset_id`: a decimal ID from 1 to `MAX_SGDB_ID`. Anything else names nothing: `404 not_found`,
//!   without an upstream request. An ID that SGDB does not know is `404 not_found` too, and so is an asset that is in
//!   neither list of the game, or a game without an asset of the kind.
//!
//! The cache, single-flight and the upstream limit are in [`crate::sgdb_proxy`], the image files in
//! [`crate::sgdb_images`].
//!
//! [ADR 0046]: ../../../../docs/decisions/0046-sgdb-proxy-search-and-game-lookup-in-m6.md
//! [ADR 0081]: ../../../../docs/decisions/0081-s3-owner-decisions-the-fold-sgdb-images-profile-pictures-avatars-and-the-audit-log-view.md
//! [ADR 0082]: ../../../../docs/decisions/0082-c3-wire-types-their-release-and-the-s3-routes.md
//! [ADR 0084]: ../../../../docs/decisions/0084-sgdb-asset-and-image-routes-the-image-cache-and-the-admin-status.md

use std::sync::Arc;

use axum::{
    Json,
    body::Body,
    extract::{Path, RawQuery, State},
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
};
use protocol::{MAX_SGDB_ID, SGDB_TERM_MAX_CHARS, SgdbAssetKind, SgdbAssets, SgdbGame};
use tokio::io::AsyncReadExt;

use crate::{
    AppState,
    auth::AuthAny,
    downloads::{self, DOWNLOAD_CSP},
    error::{ApiError, FieldError},
    hardening::{Cacheable, DOWNLOAD_STALL_TIMEOUT},
    sgdb_proxy::{Charge, Image, ImageBody, SgdbProxy},
};

/// The `Cache-Control` of an image: the bytes of an asset ID do not change, a day keeps a removed asset off a screen
/// within a day, and `private` keeps shared caches out ([ADR 0084]).
///
/// [ADR 0084]: ../../../../docs/decisions/0084-sgdb-asset-and-image-routes-the-image-cache-and-the-admin-status.md
pub const IMAGE_CACHE_CONTROL: &str = "private, max-age=86400";

/// The proxy, after the per-user limit; `sgdb.disabled` without a key.
fn proxy(state: &AppState, caller: &AuthAny) -> Result<Arc<SgdbProxy>, ApiError> {
    let proxy = state.sgdb().cloned().ok_or(ApiError::SgdbDisabled)?;
    state.limits().check_sgdb(caller.user().id)?;
    Ok(proxy)
}

/// The proxy without spending the per-user limit: the asset and image routes spend it on a miss ([`charge`]).
fn proxy_on_miss(state: &AppState) -> Result<Arc<SgdbProxy>, ApiError> {
    state.sgdb().cloned().ok_or(ApiError::SgdbDisabled)
}

/// The caller's per-user limit: one unit for each miss of the request.
fn charge<'a>(state: &'a AppState, caller: &AuthAny) -> Charge<'a> {
    let user_id = caller.user().id;
    Charge::new(move || state.limits().check_sgdb(user_id))
}

/// An SGDB ID from the path: digits only (`+5` or ` 5` name nothing), 1 to `MAX_SGDB_ID`; else `404`.
fn parse_sgdb_id(id: &str) -> Result<u64, ApiError> {
    id.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| id.parse::<u64>().ok())
        .flatten()
        .filter(|id| (1..=MAX_SGDB_ID).contains(id))
        .ok_or(ApiError::NotFound)
}

/// The checked `kind` of the query string.
fn kind(query: Option<&str>) -> Result<SgdbAssetKind, ApiError> {
    let value = query.and_then(|query| {
        url::form_urlencoded::parse(query.as_bytes())
            .find(|(key, _)| key == "kind")
            .map(|(_, value)| value.into_owned())
    });
    match value.as_deref() {
        None | Some("") => Err(ApiError::field("kind", FieldError::Required)),
        Some(value) => SgdbAssetKind::parse(value)
            .ok_or_else(|| ApiError::field("kind", FieldError::InvalidBody)),
    }
}

/// An image as fetched, with its exact type and the headers of [`IMAGE_CACHE_CONTROL`]. A cached image is streamed from
/// its open file.
fn image_response(image: Image) -> Response {
    let headers = [
        (
            header::CONTENT_TYPE,
            HeaderValue::from_static(image.format.mime()),
        ),
        (
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ),
        (
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(DOWNLOAD_CSP),
        ),
        (
            header::CACHE_CONTROL,
            HeaderValue::from_static(IMAGE_CACHE_CONTROL),
        ),
        (header::CONTENT_LENGTH, HeaderValue::from(image.len)),
    ];
    let body = match image.body {
        ImageBody::Fetched(bytes) => Body::from(bytes),
        ImageBody::Cached { file, storage_key } => downloads::stream_body(
            DOWNLOAD_STALL_TIMEOUT,
            file.take(image.len),
            image.len,
            None,
            "sgdb image",
            storage_key,
        ),
    };
    let mut response = (headers, body).into_response();
    // Only this answer keeps its `Cache-Control`; every error is `no-store` ([`Cacheable`]).
    response.extensions_mut().insert(Cacheable);
    response
}

/// The checked `term` of the query string.
fn term(query: Option<&str>) -> Result<String, ApiError> {
    let term = query
        .map(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .find(|(key, _)| key == "term")
                .map(|(_, value)| value.into_owned())
        })
        .unwrap_or_default()
        .unwrap_or_default();
    let term = term.trim();
    if term.is_empty() {
        return Err(ApiError::field("term", FieldError::Required));
    }
    if term.chars().count() > SGDB_TERM_MAX_CHARS {
        return Err(ApiError::field("term", FieldError::OutOfRange));
    }
    if term.chars().any(char::is_control) {
        return Err(ApiError::field("term", FieldError::InvalidBody));
    }
    Ok(term.to_owned())
}

/// `GET /api/v1/sgdb/search?term=`: SGDB's games for a name.
pub async fn search(
    State(state): State<AppState>,
    caller: AuthAny,
    RawQuery(query): RawQuery,
) -> Result<Json<Vec<SgdbGame>>, ApiError> {
    let proxy = proxy(&state, &caller)?;
    let term = term(query.as_deref())?;
    Ok(Json(proxy.search(&term).await?))
}

/// `GET /api/v1/sgdb/games/{sgdb_id}`: one SGDB game.
pub async fn game(
    State(state): State<AppState>,
    caller: AuthAny,
    Path(id): Path<String>,
) -> Result<Json<SgdbGame>, ApiError> {
    let proxy = proxy(&state, &caller)?;
    // Digits only: `+5` or ` 5` name no game either.
    let id = id
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| id.parse::<u64>().ok())
        .flatten()
        .ok_or(ApiError::NotFound)?;
    Ok(Json(proxy.game(id).await?))
}

/// `GET /api/v1/sgdb/games/{sgdb_id}/assets?kind=icon|hero`: the PNG, JPEG and WebP assets of one kind, without
/// their URLs.
pub async fn assets(
    State(state): State<AppState>,
    caller: AuthAny,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Json<SgdbAssets>, ApiError> {
    let proxy = proxy_on_miss(&state)?;
    let id = parse_sgdb_id(&id)?;
    let kind = kind(query.as_deref())?;
    let assets = proxy.assets(id, kind, &charge(&state, &caller)).await?;
    Ok(Json(SgdbAssets {
        assets: assets.iter().map(|asset| asset.to_protocol()).collect(),
    }))
}

/// `GET /api/v1/sgdb/games/{sgdb_id}/assets/{asset_id}/image`: one image, as fetched.
pub async fn asset_image(
    State(state): State<AppState>,
    caller: AuthAny,
    Path((id, asset_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let proxy = proxy_on_miss(&state)?;
    let id = parse_sgdb_id(&id)?;
    let asset_id = parse_sgdb_id(&asset_id)?;
    let image = proxy.image(id, asset_id, &charge(&state, &caller)).await?;
    Ok(image_response(image))
}

/// `GET /api/v1/sgdb/games/{sgdb_id}/image?kind=icon|hero`: the best image of the kind, as fetched.
pub async fn best_image(
    State(state): State<AppState>,
    caller: AuthAny,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Response, ApiError> {
    let proxy = proxy_on_miss(&state)?;
    let id = parse_sgdb_id(&id)?;
    let kind = kind(query.as_deref())?;
    let image = proxy.best_image(id, kind, &charge(&state, &caller)).await?;
    Ok(image_response(image))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kind_and_the_ids_are_checked() {
        assert_eq!(kind(Some("kind=icon")).unwrap(), SgdbAssetKind::Icon);
        assert_eq!(kind(Some("x=1&kind=hero")).unwrap(), SgdbAssetKind::Hero);
        let code = |query: Option<&str>| match kind(query) {
            Err(ApiError::Validation(fields)) => fields["kind"],
            other => panic!("{other:?}"),
        };
        assert_eq!(code(None), FieldError::Required);
        assert_eq!(code(Some("kind=")), FieldError::Required);
        assert_eq!(code(Some("kind=grid")), FieldError::InvalidBody);
        assert_eq!(code(Some("kind=Icon")), FieldError::InvalidBody);

        assert_eq!(parse_sgdb_id("5").unwrap(), 5);
        assert_eq!(
            parse_sgdb_id(&MAX_SGDB_ID.to_string()).unwrap(),
            MAX_SGDB_ID
        );
        for bad in ["0", "", "+5", " 5", "abc", "99999999999999999999"] {
            assert!(
                matches!(parse_sgdb_id(bad), Err(ApiError::NotFound)),
                "{bad}"
            );
        }
        assert!(parse_sgdb_id(&(MAX_SGDB_ID + 1).to_string()).is_err());
    }

    #[test]
    fn the_term_is_trimmed_and_checked() {
        assert_eq!(term(Some("term=%20Hades%20")).unwrap(), "Hades");
        assert_eq!(term(Some("x=1&term=a+b")).unwrap(), "a b");
        let code = |query: Option<&str>| match term(query) {
            Err(ApiError::Validation(fields)) => fields["term"],
            other => panic!("{other:?}"),
        };
        assert_eq!(code(None), FieldError::Required);
        assert_eq!(code(Some("other=1")), FieldError::Required);
        assert_eq!(code(Some("term=%20%20")), FieldError::Required);
        assert_eq!(
            code(Some(&format!("term={}", "é".repeat(101)))),
            FieldError::OutOfRange
        );
        assert!(term(Some(&format!("term={}", "é".repeat(100)))).is_ok());
        assert_eq!(code(Some("term=a%07b")), FieldError::InvalidBody);
    }
}
