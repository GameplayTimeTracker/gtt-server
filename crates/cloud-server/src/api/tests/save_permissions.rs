//! The device permissions and the CSRF route groups of every save route ([ADR 0060], [ADR 0043], [ADR 0051],
//! [ADR 0038]), as one table.
//!
//! [`rows`] has one row per user save route of the ADR 0060 route table. [`want`] says what each kind of caller
//! ([`Cred`]) must get from a row. The test sends every row with every caller that applies, and prints the failures
//! as `row / caller` lines. A route change that drops a check (a missing `RequireDevice`, a route in the wrong CSRF
//! group, a missing ownership check) fails here, even when the single-route tests still pass.
//!
//! [ADR 0038]: ../../../../../docs/decisions/0038-web-sessions-csrf-and-permission-checks.md
//! [ADR 0043]: ../../../../../docs/decisions/0043-desktop-pairing-oauth-devices-token-rotation-revocation.md
//! [ADR 0051]: ../../../../../docs/decisions/0051-m6-security-review-decisions.md
//! [ADR 0060]: ../../../../../docs/decisions/0060-save-storage-routes-limits-timeouts-and-error-codes.md

use axum::{
    body::Body,
    http::{Method, StatusCode},
};
use protocol::UPLOAD_CONTENT_TYPE;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    Call, NoAssets, ORIGIN, Server, hasher,
    pairing::Tokens,
    snapshots::{body, file},
    uploads::{data, sha},
};
use crate::{
    auth::limits::{Clock, Limits},
    testing::{db_test, state_with_config},
};
use std::time::Duration;

const UPLOADS: &str = "/api/v1/uploads";

/// What a route needs from the caller ([ADR 0060] § Routes).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Needs {
    /// A device with `can_upload`.
    DeviceUpload,
    /// A session, or a device with `can_download`.
    EitherDownload,
    /// A session or any device.
    Either,
    /// The cookie only.
    Session,
}

/// The CSRF group the route is registered in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Group {
    Bearer,
    Session,
}

enum Payload {
    None,
    Json(Value),
    /// An upload chunk at offset 0.
    Chunk(Vec<u8>),
}

/// The IDs and credentials of one user (see [`fixture`]).
struct Fix {
    cookie: String,
    full: Tokens,
    no_upload: Tokens,
    no_download: Tokens,
    revoked: Tokens,
    game: Uuid,
    blob: Uuid,
    /// The content of `blob`, and of the file in both snapshots.
    content: Vec<u8>,
    live: Uuid,
    trashed: Uuid,
    /// An upload with no byte sent.
    open_upload: String,
    open_content: Vec<u8>,
    /// A finished upload (of `blob`).
    done_upload: String,
    /// Content that no upload has: for `POST /uploads`.
    fresh_content: Vec<u8>,
}

struct Row {
    name: &'static str,
    method: Method,
    path: fn(&Fix) -> String,
    payload: fn(&Fix) -> Payload,
    needs: Needs,
    group: Group,
    /// The path has an ID of the user's data: another user gets `404`.
    has_id: bool,
    /// The status of an allowed call.
    ok: StatusCode,
}

impl Row {
    fn mutating(&self) -> bool {
        !matches!(self.method, Method::GET | Method::HEAD)
    }

    fn takes_device(&self) -> bool {
        self.needs != Needs::Session
    }

    fn takes_session(&self) -> bool {
        self.needs != Needs::DeviceUpload
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "one argument per column of the table"
)]
fn row(
    name: &'static str,
    method: Method,
    path: fn(&Fix) -> String,
    payload: fn(&Fix) -> Payload,
    needs: Needs,
    group: Group,
    has_id: bool,
    ok: StatusCode,
) -> Row {
    Row {
        name,
        method,
        path,
        payload,
        needs,
        group,
        has_id,
        ok,
    }
}

/// Every user save route of ADR 0060, in the order of its table. The admin routes have `admin.rs` and `storage.rs`.
fn rows() -> Vec<Row> {
    use Group::{Bearer, Session};
    use Needs::{DeviceUpload, Either, EitherDownload, Session as CookieOnly};
    use StatusCode as S;
    vec![
        row(
            "POST /uploads",
            Method::POST,
            |_| UPLOADS.into(),
            |f| {
                Payload::Json(
                    json!({ "sha256": sha(&f.fresh_content), "size": f.fresh_content.len() }),
                )
            },
            DeviceUpload,
            Bearer,
            false,
            S::CREATED,
        ),
        row(
            "PATCH /uploads/{id}",
            Method::PATCH,
            |f| format!("{UPLOADS}/{}", f.open_upload),
            |f| Payload::Chunk(f.open_content.clone()),
            DeviceUpload,
            Bearer,
            true,
            S::NO_CONTENT,
        ),
        row(
            "HEAD /uploads/{id}",
            Method::HEAD,
            |f| format!("{UPLOADS}/{}", f.open_upload),
            |_| Payload::None,
            DeviceUpload,
            Bearer,
            true,
            S::OK,
        ),
        row(
            "POST /uploads/{id}/complete",
            Method::POST,
            |f| format!("{UPLOADS}/{}/complete", f.done_upload),
            |_| Payload::None,
            DeviceUpload,
            Bearer,
            true,
            S::OK,
        ),
        row(
            "POST /blobs:check",
            Method::POST,
            |_| "/api/v1/blobs:check".into(),
            |f| Payload::Json(json!({ "hashes": [sha(&f.content), sha(&f.fresh_content)] })),
            DeviceUpload,
            Bearer,
            false,
            S::OK,
        ),
        row(
            "POST /user-games/{id}/snapshots",
            Method::POST,
            |f| format!("/api/v1/user-games/{}/snapshots", f.game),
            |f| {
                Payload::Json(body(
                    Uuid::now_v7(),
                    "2024-07-01T10:00:00Z",
                    vec![file("b.sav", &f.content)],
                ))
            },
            DeviceUpload,
            Bearer,
            true,
            S::CREATED,
        ),
        row(
            "GET /user-games/{id}/snapshots",
            Method::GET,
            |f| format!("/api/v1/user-games/{}/snapshots", f.game),
            |_| Payload::None,
            EitherDownload,
            Bearer,
            true,
            S::OK,
        ),
        row(
            "GET /snapshots/{id}",
            Method::GET,
            |f| format!("/api/v1/snapshots/{}", f.live),
            |_| Payload::None,
            EitherDownload,
            Session,
            true,
            S::OK,
        ),
        row(
            "DELETE /snapshots/{id}",
            Method::DELETE,
            |f| format!("/api/v1/snapshots/{}", f.live),
            |_| Payload::None,
            CookieOnly,
            Session,
            true,
            S::NO_CONTENT,
        ),
        row(
            "POST /snapshots/{id}:undelete",
            Method::POST,
            |f| format!("/api/v1/snapshots/{}:undelete", f.trashed),
            |_| Payload::None,
            CookieOnly,
            Session,
            true,
            S::OK,
        ),
        row(
            "POST /snapshots/{id}:purge",
            Method::POST,
            |f| format!("/api/v1/snapshots/{}:purge", f.trashed),
            |_| Payload::None,
            CookieOnly,
            Session,
            true,
            S::NO_CONTENT,
        ),
        row(
            "GET /snapshots/trash",
            Method::GET,
            |_| "/api/v1/snapshots/trash".into(),
            |_| Payload::None,
            CookieOnly,
            Session,
            false,
            S::OK,
        ),
        row(
            "GET /snapshots/{id}/archive",
            Method::GET,
            |f| format!("/api/v1/snapshots/{}/archive", f.live),
            |_| Payload::None,
            EitherDownload,
            Bearer,
            true,
            S::OK,
        ),
        row(
            "GET /blobs/{id}",
            Method::GET,
            |f| format!("/api/v1/blobs/{}", f.blob),
            |_| Payload::None,
            EitherDownload,
            Bearer,
            true,
            S::OK,
        ),
        row(
            "GET /user-games/{id}/retention",
            Method::GET,
            |f| format!("/api/v1/user-games/{}/retention", f.game),
            |_| Payload::None,
            CookieOnly,
            Session,
            true,
            S::OK,
        ),
        row(
            "PUT /user-games/{id}/retention",
            Method::PUT,
            |f| format!("/api/v1/user-games/{}/retention", f.game),
            |_| {
                Payload::Json(json!({
                    "auto": { "keep_last": null, "keep_days": null, "rule": "and" },
                    "manual": { "keep_last": null, "keep_days": null, "rule": "and" },
                }))
            },
            CookieOnly,
            Session,
            true,
            S::OK,
        ),
        row(
            "GET /me/storage",
            Method::GET,
            |_| "/api/v1/me/storage".into(),
            |_| Payload::None,
            Either,
            Bearer,
            false,
            S::OK,
        ),
    ]
}

/// A kind of caller.
#[derive(Clone, Copy, Debug)]
enum Cred {
    /// No credential, with the CSRF header and `Origin`.
    Anon,
    /// A device with both flags, as the desktop sends it (no CSRF header, no `Origin`) on the bearer group; with both
    /// on the session group, so that the auth outcome shows and not the CSRF check.
    Full,
    NoUpload,
    NoDownload,
    Revoked,
    /// The session cookie, with the CSRF header and `Origin`.
    Cookie,
    /// The session cookie without the CSRF header, on a mutating route.
    CookieNoCsrf,
    /// A device token and the cookie, without the CSRF header, on a mutating route.
    TokenAndCookieNoCsrf,
    /// A made-up bearer header, no cookie, no CSRF header.
    FakeBearer,
    /// A real device token, no cookie, no CSRF header, on a mutating route of the session group.
    TokenNoCsrf,
    /// Another user's device (both flags) and cookie.
    OtherDevice,
    OtherCookie,
    /// A user who must change the password: a device and the cookie.
    MustChangeDevice,
    MustChangeCookie,
}

const CREDS: [Cred; 14] = [
    Cred::Anon,
    Cred::Full,
    Cred::NoUpload,
    Cred::NoDownload,
    Cred::Revoked,
    Cred::Cookie,
    Cred::CookieNoCsrf,
    Cred::TokenAndCookieNoCsrf,
    Cred::FakeBearer,
    Cred::TokenNoCsrf,
    Cred::OtherDevice,
    Cred::OtherCookie,
    Cred::MustChangeDevice,
    Cred::MustChangeCookie,
];

impl Cred {
    /// `false` for a caller that a row does not use (the CSRF probes only make sense on some rows).
    fn applies(self, row: &Row) -> bool {
        match self {
            Self::CookieNoCsrf | Self::TokenAndCookieNoCsrf => row.mutating(),
            Self::TokenNoCsrf => row.mutating() && row.group == Group::Session,
            _ => true,
        }
    }
}

#[derive(Debug)]
enum Want {
    Ok,
    Error(StatusCode, &'static str),
}

const UNAUTHENTICATED: Want = Want::Error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
const CSRF: Want = Want::Error(StatusCode::FORBIDDEN, "csrf.rejected");
const NOT_FOUND: Want = Want::Error(StatusCode::NOT_FOUND, "not_found");
const PASSWORD_CHANGE: Want = Want::Error(StatusCode::FORBIDDEN, "auth.password_change_required");

/// A device with these flags calls the row.
fn device_outcome(row: &Row, can_upload: bool, can_download: bool) -> Want {
    if !row.takes_device() {
        return UNAUTHENTICATED;
    }
    match row.needs {
        Needs::DeviceUpload if !can_upload => {
            Want::Error(StatusCode::FORBIDDEN, "devices.upload_not_allowed")
        }
        Needs::EitherDownload if !can_download => {
            Want::Error(StatusCode::FORBIDDEN, "devices.download_not_allowed")
        }
        _ => Want::Ok,
    }
}

fn session_outcome(row: &Row) -> Want {
    if row.takes_session() {
        Want::Ok
    } else {
        UNAUTHENTICATED
    }
}

fn want(row: &Row, cred: Cred) -> Want {
    match cred {
        Cred::Anon | Cred::Revoked => UNAUTHENTICATED,
        Cred::Full => device_outcome(row, true, true),
        Cred::NoUpload => device_outcome(row, false, true),
        Cred::NoDownload => device_outcome(row, true, false),
        Cred::Cookie => session_outcome(row),
        Cred::CookieNoCsrf | Cred::TokenAndCookieNoCsrf | Cred::TokenNoCsrf => CSRF,
        // The made-up header skips the check only on the bearer group, and then it fails to authenticate.
        Cred::FakeBearer if row.mutating() && row.group == Group::Session => CSRF,
        Cred::FakeBearer => UNAUTHENTICATED,
        Cred::OtherDevice => match device_outcome(row, true, true) {
            Want::Ok if row.has_id => NOT_FOUND,
            other => other,
        },
        Cred::OtherCookie => match session_outcome(row) {
            Want::Ok if row.has_id => NOT_FOUND,
            other => other,
        },
        Cred::MustChangeDevice if row.takes_device() => PASSWORD_CHANGE,
        Cred::MustChangeCookie if row.takes_session() => PASSWORD_CHANGE,
        Cred::MustChangeDevice | Cred::MustChangeCookie => UNAUTHENTICATED,
    }
}

/// The users that every fixture shares.
struct Others {
    bob: Tokens,
    bob_cookie: String,
    carol: Tokens,
    carol_cookie: String,
}

/// A server on a manual clock: this test sends thousands of requests from one IP, so the clock moves on before
/// every case ([`Server::fresh_limits`]).
fn server(pool: PgPool) -> Server {
    let state = state_with_config(pool, super::uploads::upload_config(), hasher(4), NoAssets)
        .with_limits(Limits::new(Clock::manual()));
    Server {
        router: super::router_for(state.clone()),
        state,
    }
}

impl Server {
    /// Lets every rate limit recover.
    fn fresh_limits(&self) {
        self.clock().advance(Duration::from_secs(3600));
    }

    async fn put_chunk(&self, access: &str, upload: &str, bytes: &[u8]) -> StatusCode {
        self.call(Method::PATCH, &format!("{UPLOADS}/{upload}"))
            .bearer(access)
            .header("upload-offset", "0")
            .raw_body_as(Body::from(bytes.to_vec()), Some(UPLOAD_CONTENT_TYPE))
            .send()
            .await
            .status
    }

    /// An upload of `content`; the ID, with the bytes sent when `send` is set.
    async fn upload(&self, access: &str, content: &[u8], send: bool) -> String {
        let reply = self
            .post(
                UPLOADS,
                json!({ "sha256": sha(content), "size": content.len() }),
            )
            .bearer(access)
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        let id = reply.json["upload_id"].as_str().unwrap().to_owned();
        if send {
            assert_eq!(
                self.put_chunk(access, &id, content).await,
                StatusCode::NO_CONTENT
            );
        }
        id
    }
}

/// A new user `u<n>` with four devices, one user game, one blob, one live and one trashed snapshot, and two uploads.
async fn fixture(server: &Server, n: u8) -> Fix {
    server.fresh_limits();
    let (_, cookie) = server
        .logged_in(&format!("u{n}@example.com"), &format!("u{n}"))
        .await;
    let full = server.pair(&cookie, None).await;
    let no_upload = server.pair(&cookie, None).await;
    let no_download = server.pair(&cookie, None).await;
    let revoked = server.pair(&cookie, None).await;
    server
        .set_device_flag(no_upload.device, "can_upload", false)
        .await;
    server
        .set_device_flag(no_download.device, "can_download", false)
        .await;
    let reply = server
        .delete(&format!("/api/v1/devices/{}", revoked.device))
        .session(&cookie)
        .send()
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);

    let game = server.new_user_game(&full.access, "Hades").await;
    let content = data(100, n);
    let done_upload = server.upload(&full.access, &content, true).await;
    let blob: Uuid = sqlx::query_scalar("SELECT blob_id FROM upload_sessions WHERE id = $1::uuid")
        .bind(&done_upload)
        .fetch_one(server.pool())
        .await
        .unwrap();
    // The newest snapshot never expires, so the live one is the newer.
    let trashed = server
        .commit_new(
            &full.access,
            game,
            "2024-05-01T10:00:00Z",
            vec![file("a.sav", &content)],
        )
        .await;
    let live = server
        .commit_new(
            &full.access,
            game,
            "2024-06-01T10:00:00Z",
            vec![file("a.sav", &content)],
        )
        .await;
    server.trash(trashed).await;
    let open_content = data(200, n.wrapping_add(100));
    let open_upload = server.upload(&full.access, &open_content, false).await;
    Fix {
        cookie,
        full,
        no_upload,
        no_download,
        revoked,
        game,
        blob,
        content,
        live,
        trashed,
        open_upload,
        open_content,
        done_upload,
        fresh_content: data(300, n.wrapping_add(50)),
    }
}

/// The request of `row` with the credential of `cred`.
fn request(server: &Server, row: &Row, fix: &Fix, others: &Others, cred: Cred) -> Call {
    let mut call = server.call(row.method.clone(), &(row.path)(fix));
    call = match (row.payload)(fix) {
        Payload::None => call,
        Payload::Json(value) => call.json(value),
        Payload::Chunk(bytes) => call
            .header("upload-offset", "0")
            .raw_body_as(Body::from(bytes), Some(UPLOAD_CONTENT_TYPE)),
    };
    // A device call, with the CSRF header and `Origin` on the session group (they show the auth outcome there).
    let device = |call: Call, access: &str| {
        let mut call = call.bearer(access);
        if row.group == Group::Session {
            call.csrf = true;
            call.origin = Some(ORIGIN.to_owned());
        }
        call
    };
    match cred {
        Cred::Anon => call,
        Cred::Full => device(call, &fix.full.access),
        Cred::NoUpload => device(call, &fix.no_upload.access),
        Cred::NoDownload => device(call, &fix.no_download.access),
        Cred::Revoked => device(call, &fix.revoked.access),
        Cred::Cookie => call.session(&fix.cookie),
        Cred::CookieNoCsrf => call.session(&fix.cookie).without_csrf_header(),
        Cred::TokenAndCookieNoCsrf => call.bearer(&fix.full.access).session(&fix.cookie),
        Cred::FakeBearer => call.bearer("made-up-token"),
        Cred::TokenNoCsrf => call.bearer(&fix.full.access),
        Cred::OtherDevice => device(call, &others.bob.access),
        Cred::OtherCookie => call.session(&others.bob_cookie),
        Cred::MustChangeDevice => device(call, &others.carol.access),
        Cred::MustChangeCookie => call.session(&others.carol_cookie),
    }
}

db_test! {
    async fn every_save_route_checks_the_device_permissions_and_its_csrf_group(pool: PgPool) {
        let server = server(pool);
        let (_, bob_cookie) = server.logged_in("bob@example.com", "bob").await;
        let bob = server.pair(&bob_cookie, None).await;
        let (carol_id, carol_cookie) = server.logged_in("carol@example.com", "carol").await;
        let carol = server.pair(&carol_cookie, None).await;
        sqlx::query("UPDATE users SET must_change_password = true WHERE id = $1")
            .bind(carol_id)
            .execute(server.pool())
            .await
            .unwrap();
        let others = Others { bob, bob_cookie, carol, carol_cookie };

        let rows = rows();
        let mut next = 0u8;
        let mut cases = 0;
        let mut failures = Vec::new();
        for row in &rows {
            // Calls that must fail change nothing, so they share one fixture; every call that may succeed (and so
            // may change the fixture) gets its own.
            next += 1;
            let shared = fixture(&server, next).await;
            for cred in CREDS.into_iter().filter(|cred| cred.applies(row)) {
                let expected = want(row, cred);
                let fix = if matches!(expected, Want::Ok) {
                    next += 1;
                    fixture(&server, next).await
                } else {
                    clone_fix(&shared)
                };
                server.fresh_limits();
                let reply = request(&server, row, &fix, &others, cred).send().await;
                cases += 1;
                let label = format!("{} / {cred:?}", row.name);
                match expected {
                    Want::Ok => {
                        if reply.status != row.ok {
                            failures.push(format!("{label}: want {}, got {} {}", row.ok, reply.status, reply.json));
                        }
                    }
                    Want::Error(status, code) => {
                        // A `HEAD` answer has no body, so no code.
                        let code_ok = row.method == Method::HEAD || reply.code() == code;
                        if reply.status != status || !code_ok {
                            failures.push(format!("{label}: want {status} {code}, got {} {}", reply.status, reply.json));
                        }
                    }
                }
            }
        }
        println!("{cases} cases over {} routes", rows.len());
        assert!(failures.is_empty(), "{} of {cases} cases failed:\n{}", failures.len(), failures.join("\n"));
    }
}

fn clone_fix(fix: &Fix) -> Fix {
    let tokens = |t: &Tokens| Tokens {
        access: t.access.clone(),
        refresh: t.refresh.clone(),
        device: t.device,
    };
    Fix {
        cookie: fix.cookie.clone(),
        full: tokens(&fix.full),
        no_upload: tokens(&fix.no_upload),
        no_download: tokens(&fix.no_download),
        revoked: tokens(&fix.revoked),
        game: fix.game,
        blob: fix.blob,
        content: fix.content.clone(),
        live: fix.live,
        trashed: fix.trashed,
        open_upload: fix.open_upload.clone(),
        open_content: fix.open_content.clone(),
        done_upload: fix.done_upload.clone(),
        fresh_content: fix.fresh_content.clone(),
    }
}

db_test! {
    async fn a_permission_flag_is_read_at_request_time(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let tokens = server.pair(&cookie, None).await;
        let game = server.new_user_game(&tokens.access, "Hades").await;
        let snapshot = server
            .commit_new(&tokens.access, game, "2024-06-01T10:00:00Z", vec![])
            .await;
        let device_uri = format!("/api/v1/devices/{}", tokens.device);
        let create = |content: &'static [u8]| {
            server
                .post(UPLOADS, json!({ "sha256": sha(content), "size": content.len() }))
                .bearer(&tokens.access)
        };
        let manifest = || server.get(&format!("/api/v1/snapshots/{snapshot}")).bearer(&tokens.access);
        let set = |flag: &'static str, value: bool| {
            server.patch(&device_uri, json!({ flag: value })).session(&cookie)
        };

        assert_eq!(create(b"one").send().await.status, StatusCode::CREATED);
        assert_eq!(manifest().send().await.status, StatusCode::OK);

        // Upload off: the same token is refused on the next call; the download still works.
        let reply = set("can_upload", false).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        create(b"two").send().await.assert_error(StatusCode::FORBIDDEN, "devices.upload_not_allowed");
        assert_eq!(manifest().send().await.status, StatusCode::OK);

        // Download off, upload on.
        assert_eq!(set("can_upload", true).send().await.status, StatusCode::OK);
        assert_eq!(set("can_download", false).send().await.status, StatusCode::OK);
        assert_eq!(create(b"two").send().await.status, StatusCode::CREATED);
        manifest().send().await.assert_error(StatusCode::FORBIDDEN, "devices.download_not_allowed");

        // Both on again.
        assert_eq!(set("can_download", true).send().await.status, StatusCode::OK);
        assert_eq!(manifest().send().await.status, StatusCode::OK);
    }
}
