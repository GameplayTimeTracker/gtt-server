//! The security headers and the body size limit of [ADR 0039] ([cloud.md § Security headers and request limits]).
//!
//! - [`finish_response`] runs on every response, from the outermost middleware ([`crate::request_context::layer`]),
//!   so it also covers the 404, 405, 408, 413 and 429 answers that no handler wrote. It adds the CSP (unless the
//!   handler set one: the downloads, [ADR 0063]), `nosniff`, `Referrer-Policy`, HSTS over TLS,
//!   `Cache-Control: no-store` under `/api/` (unless the handler set one: the pictures, [ADR 0083], and the SGDB
//!   images, [ADR 0084]), and turns a plain-text 413 or 408 into the JSON error shape. No route
//!   sends CORS headers, and nothing here adds them.
//! - [`BODY_LIMIT`] is the body size limit of every route, [`REQUEST_BODY_TIMEOUT`] and [`REQUEST_TIMEOUT`] the
//!   request timeouts of [ADR 0042]: see [`crate::app`] for the layers. [`DOWNLOAD_STALL_TIMEOUT`] is the stall
//!   timeout of a download body ([ADR 0063]).
//!
//! [ADR 0039]: ../../../docs/decisions/0039-http-hardening-headers-limits-proxies-rate-limits.md
//! [ADR 0042]: ../../../docs/decisions/0042-m5-security-review-decisions.md
//! [ADR 0063]: ../../../docs/decisions/0063-downloads-the-streamed-zip-range-and-headers.md
//! [ADR 0083]: ../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md
//! [ADR 0084]: ../../../docs/decisions/0084-sgdb-asset-and-image-routes-the-image-cache-and-the-admin-status.md
//! [cloud.md § Security headers and request limits]: ../../../docs/architecture/cloud.md#security-headers-and-request-limits

use std::time::Duration;

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::error::ApiError;

/// The body size limit of every route but those that [`body_limit_for`] names: 64 KiB.
///
/// Two layers enforce it ([`crate::app`]): [`limit_body`], router-wide, refuses a larger `Content-Length` before any
/// handler runs and caps a streamed body; axum's `DefaultBodyLimit` is the extractors' limit. A route with a bigger
/// limit is named in [`body_limit_for`] and sets its own `DefaultBodyLimit`; every other route, the fallback
/// included, is safe by default.
pub const BODY_LIMIT: usize = 64 * 1024;

/// The body size limit of the batch routes of [ADR 0047]: 256 KiB. 200 games or 500 sessions do not fit in 64 KiB.
///
/// [ADR 0047]: ../../../docs/decisions/0047-session-sync-outbox-worker-batch-api-tombstones.md
pub const LARGE_BODY_LIMIT: usize = 256 * 1024;

/// The exact paths that get [`LARGE_BODY_LIMIT`], whatever the method.
pub const LARGE_BODY_PATHS: &[&str] =
    &["/api/v1/devices/me/games:resolve", "/api/v1/sessions:batch"];

/// The body size limit of an upload chunk, `PATCH /api/v1/uploads/{id}`: the `chunk_size` of [ADR 0060], 4 MiB.
///
/// [ADR 0060]: ../../../docs/decisions/0060-save-storage-routes-limits-timeouts-and-error-codes.md
pub const UPLOAD_CHUNK_LIMIT: usize = protocol::UPLOAD_CHUNK_SIZE as usize;

/// The body size limit of a snapshot commit, `POST /api/v1/user-games/{id}/snapshots` ([ADR 0060]): 16 MiB.
///
/// [ADR 0060]: ../../../docs/decisions/0060-save-storage-routes-limits-timeouts-and-error-codes.md
pub const SNAPSHOT_COMMIT_LIMIT: usize = 16 * 1024 * 1024;

/// The body size limit of a picture upload, `POST /api/v1/me/pictures` ([ADR 0082]): 10 MiB.
///
/// [ADR 0082]: ../../../docs/decisions/0082-c3-wire-types-their-release-and-the-s3-routes.md
pub const PICTURE_UPLOAD_LIMIT: usize = protocol::PICTURE_MAX_BYTES as usize;

/// One segment of a [`BodyLimitRoute`] pattern.
#[derive(Debug, Clone, Copy)]
enum Segment {
    /// This exact text.
    Exact(&'static str),
    /// A path parameter: an ID. Matches a non-empty segment of ASCII letters, digits and `-` only, so `.`, `..` and
    /// percent-encoded text never match (every ID of the API is a UUID).
    Id,
}

/// A route with its own body limit: a method and a path pattern, matched segment by segment.
struct BodyLimitRoute {
    method: Method,
    segments: &'static [Segment],
    limit: usize,
}

/// The routes whose limit depends on the method or has an ID in the path ([ADR 0060] § Body limits). A route that
/// takes a raw path of [`LARGE_BODY_PATHS`] needs no entry here.
///
/// [ADR 0060]: ../../../docs/decisions/0060-save-storage-routes-limits-timeouts-and-error-codes.md
const BODY_LIMIT_ROUTES: &[BodyLimitRoute] = {
    use Segment::{Exact, Id};
    &[
        BodyLimitRoute {
            method: Method::PATCH,
            segments: &[Exact("api"), Exact("v1"), Exact("uploads"), Id],
            limit: UPLOAD_CHUNK_LIMIT,
        },
        BodyLimitRoute {
            method: Method::POST,
            segments: &[
                Exact("api"),
                Exact("v1"),
                Exact("user-games"),
                Id,
                Exact("snapshots"),
            ],
            limit: SNAPSHOT_COMMIT_LIMIT,
        },
        BodyLimitRoute {
            method: Method::POST,
            segments: &[Exact("api"), Exact("v1"), Exact("blobs:check")],
            limit: LARGE_BODY_LIMIT,
        },
        BodyLimitRoute {
            method: Method::POST,
            segments: &[Exact("api"), Exact("v1"), Exact("me"), Exact("pictures")],
            limit: PICTURE_UPLOAD_LIMIT,
        },
    ]
};

/// `true` when `path` (with its leading `/`) has exactly the segments of `pattern`.
fn matches_segments(path: &str, pattern: &[Segment]) -> bool {
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    let mut segments = rest.split('/');
    for expected in pattern {
        let Some(segment) = segments.next() else {
            return false;
        };
        let ok = match expected {
            Segment::Exact(text) => segment == *text,
            Segment::Id => {
                !segment.is_empty()
                    && segment
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            }
        };
        if !ok {
            return false;
        }
    }
    segments.next().is_none()
}

/// The body size limit of a request: [`LARGE_BODY_LIMIT`] for the paths of [`LARGE_BODY_PATHS`], the limit of the
/// matching [`BODY_LIMIT_ROUTES`] entry (method and path), else [`BODY_LIMIT`]. The path is the raw request path, as
/// the router matches it.
pub fn body_limit_for(method: &Method, path: &str) -> usize {
    if LARGE_BODY_PATHS.contains(&path) {
        return LARGE_BODY_LIMIT;
    }
    BODY_LIMIT_ROUTES
        .iter()
        .find(|route| route.method == *method && matches_segments(path, route.segments))
        .map_or(BODY_LIMIT, |route| route.limit)
}

/// `true` for the paths of the tus upload routes, `/api/v1/uploads`, `/api/v1/uploads/{id}` and
/// `/api/v1/uploads/{id}/complete`: their answers carry `Tus-Resumable: 1.0.0` ([ADR 0061]), errors included, so
/// [`crate::request_context::layer`] adds it to every answer, also those of the outer layers (413, 429, 408).
///
/// [ADR 0061]: ../../../docs/decisions/0061-uploads-the-blob-store-and-quotas.md
pub fn is_upload_path(path: &str) -> bool {
    use Segment::{Exact, Id};
    const PATTERNS: &[&[Segment]] = &[
        &[Exact("api"), Exact("v1"), Exact("uploads")],
        &[Exact("api"), Exact("v1"), Exact("uploads"), Id],
        &[
            Exact("api"),
            Exact("v1"),
            Exact("uploads"),
            Id,
            Exact("complete"),
        ],
    ];
    PATTERNS
        .iter()
        .any(|pattern| matches_segments(path, pattern))
}

/// The router-wide body limit ([`body_limit_for`]): a declared `Content-Length` over it is `413 request.too_large`
/// at once; a streamed body is cut at the limit, and the extractor answers `413` too.
pub async fn limit_body(request: Request, next: Next) -> Response {
    let limit = body_limit_for(request.method(), request.uri().path());
    let declared = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    if declared.is_some_and(|length| length > limit as u64) {
        return ApiError::TooLarge.into_response();
    }
    let request = request.map(|body| Body::new(http_body_util::Limited::new(body, limit)));
    next.run(request).await
}

/// The longest pause between two parts of a request body. A body that stalls longer ends the request with
/// `408 request.timeout`.
pub const REQUEST_BODY_TIMEOUT: Duration = Duration::from_secs(10);

/// The longest time a request may take, from its head to its answer: `408 request.timeout` after that. The longest
/// legitimate wait of an M5 request is the per-email login delay (5 s), a pooled connection (5 s) and a hashing slot.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// The longest wait for a download client to take the next part of the body ([ADR 0060] § Timeouts). The download
/// routes produce their body through a bounded channel ([`crate::downloads`]); when one send waits this long, the
/// producer stops and the response ends with an error. [`REQUEST_TIMEOUT`] covers only the work up to the response
/// head.
///
/// [ADR 0060]: ../../../docs/decisions/0060-save-storage-routes-limits-timeouts-and-error-codes.md
pub const DOWNLOAD_STALL_TIMEOUT: Duration = Duration::from_secs(30);

/// The site's CSP. A response whose handler set its own CSP keeps it ([`finish_response`]).
pub const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; img-src 'self' data:; object-src 'none'; \
     base-uri 'none'; frame-ancestors 'none'; form-action 'self'";
pub const STRICT_TRANSPORT_SECURITY: &str = "max-age=31536000";

/// Adds the security headers to a response. `tls` is the request's TLS status, `is_api` is true for a path under `/api`
/// ([`crate::web::is_api_path`]).
///
/// A CSP that the handler set stays as it is: the downloads send `Content-Security-Policy: sandbox` ([ADR 0063]),
/// which the site's policy must not replace. Every other response gets [`CONTENT_SECURITY_POLICY`].
///
/// [ADR 0063]: ../../../docs/decisions/0063-downloads-the-streamed-zip-range-and-headers.md
pub fn finish_response(response: Response, tls: bool, is_api: bool) -> Response {
    let mut response = plain_errors_as_json(response);
    let headers = response.headers_mut();
    if !headers.contains_key(header::CONTENT_SECURITY_POLICY) {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(CONTENT_SECURITY_POLICY),
        );
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if tls {
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static(STRICT_TRANSPORT_SECURITY),
        );
    }
    // API answers hold personal data. The web UI's files keep their own cache headers. A `Cache-Control` that the
    // handler set stays: a picture never changes behind its ID, so its route sends `private, max-age=31536000,
    // immutable` ([ADR 0083]), and the SGDB images send `private, max-age=86400` ([ADR 0084]); every other API
    // handler that sets one sends `no-store`.
    if is_api && !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

/// A `413` or `408` that is not already JSON becomes `413 request.too_large` or `408 request.timeout` in the API's
/// error shape. The plain 413s come from axum
/// extractors other than [`crate::api::ApiJson`]; the plain 408 from the `TimeoutLayer` of [`REQUEST_TIMEOUT`].
fn plain_errors_as_json(response: Response) -> Response {
    let error = match response.status() {
        StatusCode::PAYLOAD_TOO_LARGE => ApiError::TooLarge,
        StatusCode::REQUEST_TIMEOUT => ApiError::Timeout,
        _ => return response,
    };
    let is_json = response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|value| value.as_bytes().starts_with(b"application/json"));
    if is_json {
        response
    } else {
        error.into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0190f5c2-8d4e-7abc-9def-0123456789ab";

    #[test]
    fn the_exact_large_paths_get_256_kib_for_every_method() {
        for method in [Method::POST, Method::PUT, Method::GET] {
            assert_eq!(
                body_limit_for(&method, "/api/v1/sessions:batch"),
                LARGE_BODY_LIMIT
            );
            assert_eq!(
                body_limit_for(&method, "/api/v1/devices/me/games:resolve"),
                LARGE_BODY_LIMIT
            );
        }
        assert_eq!(
            body_limit_for(&Method::POST, "/api/v1/sessions:batch/"),
            BODY_LIMIT
        );
    }

    #[test]
    fn only_a_patch_of_an_upload_gets_the_chunk_size() {
        let path = format!("/api/v1/uploads/{ID}");
        assert_eq!(body_limit_for(&Method::PATCH, &path), 4 * 1024 * 1024);
        for method in [Method::POST, Method::PUT, Method::HEAD, Method::DELETE] {
            assert_eq!(body_limit_for(&method, &path), BODY_LIMIT, "{method}");
        }
        assert_eq!(body_limit_for(&Method::POST, "/api/v1/uploads"), BODY_LIMIT);
        assert_eq!(
            body_limit_for(&Method::PATCH, "/api/v1/uploads"),
            BODY_LIMIT
        );
        assert_eq!(
            body_limit_for(&Method::POST, &format!("/api/v1/uploads/{ID}/complete")),
            BODY_LIMIT
        );
    }

    #[test]
    fn the_snapshot_commit_and_blobs_check_have_their_limits() {
        assert_eq!(
            body_limit_for(&Method::POST, &format!("/api/v1/user-games/{ID}/snapshots")),
            16 * 1024 * 1024
        );
        assert_eq!(
            body_limit_for(&Method::GET, &format!("/api/v1/user-games/{ID}/snapshots")),
            BODY_LIMIT
        );
        assert_eq!(
            body_limit_for(&Method::POST, "/api/v1/blobs:check"),
            LARGE_BODY_LIMIT
        );
        assert_eq!(
            body_limit_for(&Method::PUT, "/api/v1/blobs:check"),
            BODY_LIMIT
        );
    }

    #[test]
    fn the_patterns_match_exact_segments_only() {
        for path in [
            format!("/api/v1/uploads/{ID}/x"),
            format!("/api/v1/uploads/{ID}/"),
            "/api/v1/uploads/".to_owned(),
            "/api/v1//uploads/x".to_owned(),
            format!("//api/v1/uploads/{ID}"),
            format!("api/v1/uploads/{ID}"),
            format!("/api/v1/uploads/{ID}?x=1"),
            "/api/v1/uploads/..".to_owned(),
            "/api/v1/uploads/.".to_owned(),
            "/api/v1/uploads/%2e%2e".to_owned(),
            "/api/v1/uploads/../sessions:batch".to_owned(),
            format!("/api/v1/x/../uploads/{ID}"),
            format!("/api/v2/uploads/{ID}"),
            format!("/API/v1/uploads/{ID}"),
            format!("/api/v1/uploadsx/{ID}"),
            "/api/v1/uploads/a.b".to_owned(),
        ] {
            assert_eq!(body_limit_for(&Method::PATCH, &path), BODY_LIMIT, "{path}");
        }
        for path in [
            format!("/api/v1/user-games/{ID}/snapshots/"),
            "/api/v1/user-games/../snapshots".to_owned(),
            "/api/v1/user-games//snapshots".to_owned(),
            format!("/api/v1/user-games/{ID}/snapshots/x"),
        ] {
            assert_eq!(body_limit_for(&Method::POST, &path), BODY_LIMIT, "{path}");
        }
        assert_eq!(
            body_limit_for(&Method::POST, "/api/v1/blobs:check/x"),
            BODY_LIMIT
        );
        assert_eq!(
            body_limit_for(&Method::POST, "/api/v1/blobs%3acheck"),
            BODY_LIMIT
        );
    }

    #[test]
    fn a_csp_that_the_handler_set_is_kept_and_any_other_response_gets_the_sites() {
        let csp = |response: Response| -> Vec<String> {
            response
                .headers()
                .get_all(header::CONTENT_SECURITY_POLICY)
                .iter()
                .map(|value| value.to_str().unwrap().to_owned())
                .collect()
        };
        let plain = finish_response(StatusCode::OK.into_response(), false, true);
        assert_eq!(csp(plain), [CONTENT_SECURITY_POLICY]);
        let download = finish_response(
            ([(header::CONTENT_SECURITY_POLICY, "sandbox")], "file").into_response(),
            false,
            true,
        );
        assert_eq!(
            download.headers()[header::X_CONTENT_TYPE_OPTIONS],
            "nosniff"
        );
        assert_eq!(csp(download), ["sandbox"]);
    }

    #[test]
    fn a_cache_control_that_the_handler_set_is_kept_and_any_other_api_answer_gets_no_store() {
        let cache = |response: &Response| {
            response
                .headers()
                .get(header::CACHE_CONTROL)
                .map(|value| value.to_str().unwrap().to_owned())
        };
        let plain = finish_response(StatusCode::OK.into_response(), false, true);
        assert_eq!(cache(&plain).as_deref(), Some("no-store"));
        let picture = finish_response(
            (
                [(
                    header::CACHE_CONTROL,
                    "private, max-age=31536000, immutable",
                )],
                "webp",
            )
                .into_response(),
            false,
            true,
        );
        assert_eq!(
            cache(&picture).as_deref(),
            Some("private, max-age=31536000, immutable")
        );
        // Outside `/api/` the layer adds none.
        let page = finish_response(StatusCode::OK.into_response(), false, false);
        assert_eq!(cache(&page), None);
    }

    #[test]
    fn only_a_picture_upload_gets_10_mib() {
        assert_eq!(
            body_limit_for(&Method::POST, "/api/v1/me/pictures"),
            10 * 1024 * 1024
        );
        for method in [Method::GET, Method::PUT, Method::PATCH, Method::DELETE] {
            assert_eq!(
                body_limit_for(&method, "/api/v1/me/pictures"),
                BODY_LIMIT,
                "{method}"
            );
        }
        for path in [
            "/api/v1/me/pictures/current",
            "/api/v1/me/pictures/",
            "/api/v1/me/pictures/x",
        ] {
            assert_eq!(body_limit_for(&Method::POST, path), BODY_LIMIT, "{path}");
        }
    }

    #[test]
    fn the_upload_paths_are_the_three_tus_routes() {
        assert!(is_upload_path("/api/v1/uploads"));
        assert!(is_upload_path(&format!("/api/v1/uploads/{ID}")));
        assert!(is_upload_path(&format!("/api/v1/uploads/{ID}/complete")));
        assert!(is_upload_path("/api/v1/uploads/not-a-uuid"));
        for path in [
            "/api/v1/uploads/",
            "/api/v1/blobs:check",
            "/api/v1/uploads/x/y",
            "/api/v1/uploads/../x",
            "/api/v1/uploadsx",
        ] {
            assert!(!is_upload_path(path), "{path}");
        }
    }
}
