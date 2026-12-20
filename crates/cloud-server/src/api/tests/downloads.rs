//! The blob and archive downloads ([ADR 0063]), through the router.
//!
//! [ADR 0063]: ../../../../../docs/decisions/0063-downloads-the-streamed-zip-range-and-headers.md

use std::io::Read as _;

use axum::{
    body::to_bytes,
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use bytes::Bytes;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    NoAssets, Server, hasher,
    pairing::Tokens,
    router_for,
    uploads::{data, sha},
};
use crate::{
    downloads::DownloadSlots,
    hardening::CONTENT_SECURITY_POLICY,
    testing::{db_test, state_with_config},
};

/// Waits until `user` holds `held` slots of `slots`: a download's producer frees its slot when it notices that the
/// body is gone.
async fn wait_held(slots: &DownloadSlots, user: Uuid, held: usize) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while slots.held(user) != held {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} slots held, not {held}", slots.held(user)));
}

fn blob_uri(id: Uuid) -> String {
    format!("/api/v1/blobs/{id}")
}

fn archive_uri(id: Uuid) -> String {
    format!("/api/v1/snapshots/{id}/archive")
}

fn header(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name).map(|value| value.to_str().unwrap())
}

/// The body of a response: its bytes, or `Err` when the stream ended with an error.
pub(super) async fn body_of(response: Response) -> Result<Bytes, axum::Error> {
    to_bytes(response.into_body(), usize::MAX).await
}

/// The JSON of an error answer.
async fn json_of(response: Response) -> Value {
    serde_json::from_slice(&body_of(response).await.unwrap()).unwrap()
}

/// One manifest file of a commit.
pub(super) fn file(path: &str, content: &[u8], mtime: &str) -> Value {
    json!({ "path": path, "sha256": sha(content), "size": content.len(), "mtime": mtime })
}

/// The headers that every download sends ([ADR 0063]); the CSP is exactly `sandbox`, once.
pub(super) fn assert_download_headers(headers: &HeaderMap, content_type: &str) {
    assert_eq!(header(headers, header::CONTENT_TYPE), Some(content_type));
    assert_eq!(
        header(headers, header::X_CONTENT_TYPE_OPTIONS),
        Some("nosniff")
    );
    let csp: Vec<_> = headers
        .get_all(header::CONTENT_SECURITY_POLICY)
        .iter()
        .collect();
    assert_eq!(csp, ["sandbox"]);
    assert_eq!(header(headers, header::CACHE_CONTROL), Some("no-store"));
    assert!(
        header(headers, header::CONTENT_DISPOSITION)
            .unwrap()
            .starts_with("attachment; filename=\"")
    );
}

/// The entries of a zip: name, content, and the extended timestamp, read with the `zip` crate (which checks each
/// CRC-32).
pub(super) fn unzip(bytes: &[u8]) -> Vec<(String, Vec<u8>, Option<u32>)> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    (0..archive.len())
        .map(|index| {
            let mut file = archive.by_index(index).unwrap();
            let timestamp = file.extra_data_fields().find_map(|field| match field {
                zip::extra_fields::ExtraField::ExtendedTimestamp(ts) => ts.mod_time(),
                _ => None,
            });
            let mut data = Vec::new();
            file.read_to_end(&mut data).unwrap();
            (file.name().unwrap().into_owned(), data, timestamp)
        })
        .collect()
}

impl Server {
    fn download(&self, uri: &str, access: &str) -> super::Call {
        self.get(uri).bearer(access)
    }

    /// Stores `content` as a blob of `user` without the upload routes (which take at most 4 MiB per request): the file
    /// and the row. Returns the blob ID.
    async fn store_blob_directly(&self, user: Uuid, content: &[u8]) -> Uuid {
        let (upload, key, id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::now_v7());
        let blobs = self.state.blobs();
        blobs.create_temp(upload).await.unwrap();
        blobs
            .write_temp(upload, 0, Bytes::copy_from_slice(content))
            .await
            .unwrap();
        blobs.promote(upload, key).await.unwrap();
        sqlx::query(
            "INSERT INTO blobs (id, user_id, sha256, size, storage_key, unreferenced_since, created_at)
             VALUES ($1, $2, $3, $4, $5, now(), now())",
        )
        .bind(id)
        .bind(user)
        .bind(sha(content))
        .bind(content.len() as i64)
        .bind(key)
        .execute(self.pool())
        .await
        .unwrap();
        id
    }

    /// The path of a blob's file.
    async fn blob_file(&self, blob: Uuid) -> std::path::PathBuf {
        let key = self.blob_row(blob).await.storage_key;
        self.state
            .config()
            .data_dir
            .join("blobs")
            .join(&key.simple().to_string()[..2])
            .join(key.to_string())
    }

    /// Cuts a blob's file to `len` bytes.
    async fn cut_blob_file(&self, blob: Uuid, len: u64) {
        std::fs::OpenOptions::new()
            .write(true)
            .open(self.blob_file(blob).await)
            .unwrap()
            .set_len(len)
            .unwrap();
    }

    /// Alice with a device and a user game named `game`, and a snapshot of `files` (path, content, mtime) whose blobs
    /// are uploaded. Returns Alice's ID, the tokens, the cookie and the snapshot ID.
    async fn alice_snapshot(
        &self,
        game: &str,
        files: &[(&str, &[u8], &str)],
    ) -> (Uuid, Tokens, String, Uuid) {
        let (alice, cookie) = self.logged_in("alice@example.com", "alice").await;
        let tokens = self.pair(&cookie, None).await;
        let user_game = self.new_user_game(&tokens.access, game).await;
        for (_, content, _) in files {
            self.upload_all(&tokens.access, content).await;
        }
        let manifest = files
            .iter()
            .map(|(path, content, mtime)| file(path, content, mtime))
            .collect();
        let snapshot = self
            .commit_snapshot(&tokens.access, user_game, "2024-06-01T10:20:30Z", manifest)
            .await;
        (alice, tokens, cookie, snapshot)
    }

    pub(super) async fn commit_snapshot(
        &self,
        access: &str,
        user_game: Uuid,
        created_at: &str,
        files: Vec<Value>,
    ) -> Uuid {
        let body = json!({
            "client_snapshot_id": Uuid::now_v7(),
            "created_at": created_at,
            "trigger": "manual",
            "files": files,
        });
        let reply = self.commit(access, user_game, body).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        reply.json["id"].as_str().unwrap().parse().unwrap()
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Blobs

db_test! {
    async fn a_blob_downloads_whole_with_the_download_headers(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens) = server.uploader("alice").await;
        let content = data(1000, 1);
        // Just uploaded, so no snapshot references it: the owner may still download it.
        let blob = server.upload_all(&tokens.access, &content).await;
        assert!(server.blob_row(blob).await.unreferenced_since.is_some());

        let response = server.download(&blob_uri(blob), &tokens.access).send_raw().await;
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers().clone();
        assert_download_headers(&headers, "application/octet-stream");
        let hash = sha(&content);
        assert_eq!(header(&headers, header::CONTENT_LENGTH), Some("1000"));
        assert_eq!(header(&headers, header::ACCEPT_RANGES), Some("bytes"));
        assert_eq!(header(&headers, header::ETAG), Some(format!("\"{hash}\"").as_str()));
        assert_eq!(
            header(&headers, header::CONTENT_DISPOSITION),
            Some(format!("attachment; filename=\"{hash}\"; filename*=UTF-8''{hash}").as_str())
        );
        assert_eq!(header(&headers, header::CONTENT_RANGE), None);
        assert_eq!(body_of(response).await.unwrap(), content);
    }
}

db_test! {
    async fn one_range_of_each_form_answers_206(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens) = server.uploader("alice").await;
        let content = data(1000, 2);
        let blob = server.upload_all(&tokens.access, &content).await;
        for (range, start, end) in [
            ("bytes=0-9", 0, 9),
            ("bytes=990-", 990, 999),
            ("bytes=-5", 995, 999),
            ("bytes=995-5000", 995, 999),
            ("bytes=500-500", 500, 500),
        ] {
            let response = server
                .download(&blob_uri(blob), &tokens.access)
                .header("range", range)
                .send_raw()
                .await;
            assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT, "{range}");
            let headers = response.headers().clone();
            assert_download_headers(&headers, "application/octet-stream");
            assert_eq!(
                header(&headers, header::CONTENT_RANGE),
                Some(format!("bytes {start}-{end}/1000").as_str()),
                "{range}"
            );
            assert_eq!(
                header(&headers, header::CONTENT_LENGTH),
                Some((end - start + 1).to_string().as_str())
            );
            assert_eq!(header(&headers, header::ETAG), Some(format!("\"{}\"", sha(&content)).as_str()));
            assert_eq!(body_of(response).await.unwrap(), content[start..=end], "{range}");
        }
    }
}

db_test! {
    async fn a_range_outside_the_blob_is_416_and_several_ranges_are_the_whole_blob(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens) = server.uploader("alice").await;
        let content = data(1000, 3);
        let blob = server.upload_all(&tokens.access, &content).await;
        for range in ["bytes=1000-", "bytes=1000-1001", "bytes=-0"] {
            let response = server
                .download(&blob_uri(blob), &tokens.access)
                .header("range", range)
                .send_raw()
                .await;
            assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE, "{range}");
            assert_eq!(header(response.headers(), header::CONTENT_RANGE), Some("bytes */1000"));
            // An error answer gets the site's CSP.
            assert_eq!(
                header(response.headers(), header::CONTENT_SECURITY_POLICY),
                Some(CONTENT_SECURITY_POLICY)
            );
            assert_eq!(json_of(response).await["code"], "request.range_not_satisfiable");
        }
        for range in ["bytes=0-1,5-6", "bytes=5-1", "items=0-1", "bytes=x-"] {
            let response = server
                .download(&blob_uri(blob), &tokens.access)
                .header("range", range)
                .send_raw()
                .await;
            assert_eq!(response.status(), StatusCode::OK, "{range}");
            assert_eq!(header(response.headers(), header::CONTENT_RANGE), None);
            assert_eq!(body_of(response).await.unwrap(), content, "{range}");
        }
    }
}

db_test! {
    async fn another_users_or_an_unknown_blob_is_404(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, alice) = server.uploader("alice").await;
        let (_, bob) = server.uploader("bob").await;
        let blob = server.upload_all(&alice.access, &data(10, 4)).await;
        // Bob has the same bytes: his own blob row, but Alice's ID stays hers.
        server.upload_all(&bob.access, &data(10, 4)).await;
        for (uri, access) in [
            (blob_uri(blob), &bob.access),
            (blob_uri(Uuid::now_v7()), &alice.access),
            ("/api/v1/blobs/not-a-uuid".to_owned(), &alice.access),
        ] {
            let reply = server.download(&uri, access).send().await;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{uri}");
            assert_eq!(reply.code(), "not_found");
        }
    }
}

db_test! {
    async fn a_device_needs_can_download_and_a_session_or_a_token_is_needed(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens, _, snapshot) = server
            .alice_snapshot("Hades", &[("a.sav", b"abc", "2024-05-01T08:00:00Z")])
            .await;
        let blob = server.upload_all(&tokens.access, b"abc").await;
        server.set_device_flag(tokens.device, "can_download", false).await;
        for uri in [blob_uri(blob), archive_uri(snapshot)] {
            let reply = server.download(&uri, &tokens.access).send().await;
            assert_eq!(reply.status, StatusCode::FORBIDDEN, "{uri}");
            assert_eq!(reply.code(), "devices.download_not_allowed");
            let reply = server.get(&uri).send().await;
            assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{uri}");
        }
    }
}

db_test! {
    async fn the_session_cookie_downloads_both(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens, cookie, snapshot) = server
            .alice_snapshot("Hades", &[("a.sav", b"abc", "2024-05-01T08:00:00Z")])
            .await;
        let blob = server.upload_all(&tokens.access, b"abc").await;
        let response = server.get(&blob_uri(blob)).session(&cookie).send_raw().await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body_of(response).await.unwrap(), &b"abc"[..]);
        let response = server.get(&archive_uri(snapshot)).session(&cookie).send_raw().await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(unzip(&body_of(response).await.unwrap())[0].1, b"abc");
    }
}

db_test! {
    async fn a_blob_file_that_is_short_before_the_head_is_500_and_after_it_breaks_the_body(pool: PgPool) {
        let server = Server::uploads(pool);
        let (alice, tokens) = server.uploader("alice").await;
        let content = data(2 * 1024 * 1024, 5);
        let blob = server.store_blob_directly(alice, &content).await;

        // The head is sent, the body not read yet: the producer waits on the full channel.
        let response = server.download(&blob_uri(blob), &tokens.access).send_raw().await;
        assert_eq!(response.status(), StatusCode::OK);
        server.cut_blob_file(blob, 100).await;
        assert!(body_of(response).await.is_err());

        // Now the file is shorter than the row before anything is sent.
        let reply = server.download(&blob_uri(blob), &tokens.access).send().await;
        assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
        std::fs::remove_file(server.blob_file(blob).await).unwrap();
        let reply = server.download(&blob_uri(blob), &tokens.access).send().await;
        assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Archives

db_test! {
    async fn an_archive_has_the_snapshot_files_names_and_times(pool: PgPool) {
        let server = Server::uploads(pool);
        let big = data(300_000, 6);
        let files: [(&str, &[u8], &str); 3] = [
            ("slot1.sav", b"first", "2024-05-01T08:00:07.250Z"),
            ("Saves/Ōkami 大神.sav", &big, "2023-01-02T03:04:05Z"),
            ("Saves/a.sav", b"", "2024-05-02T00:00:00Z"),
        ];
        let (_, tokens, _, snapshot) = server.alice_snapshot("Hades", &files).await;

        let response = server.download(&archive_uri(snapshot), &tokens.access).send_raw().await;
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers().clone();
        assert_download_headers(&headers, "application/zip");
        assert_eq!(
            header(&headers, header::CONTENT_DISPOSITION),
            Some("attachment; filename=\"Hades-20240601-102030.zip\"; filename*=UTF-8''Hades-20240601-102030.zip")
        );
        assert_eq!(header(&headers, header::CONTENT_LENGTH), None, "chunked");
        assert_eq!(header(&headers, header::ACCEPT_RANGES), None);

        let entries = unzip(&body_of(response).await.unwrap());
        // In path order, byte-wise: upper-case `S` before lower-case `s`.
        assert_eq!(
            entries,
            vec![
                ("Saves/a.sav".to_owned(), Vec::new(), Some(1_714_608_000)),
                ("Saves/Ōkami 大神.sav".to_owned(), big, Some(1_672_628_645)),
                ("slot1.sav".to_owned(), b"first".to_vec(), Some(1_714_550_407)),
            ]
        );
    }
}

db_test! {
    async fn the_archive_name_of_a_game_with_quotes_slashes_and_unicode_is_safe(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens, _, snapshot) = server
            .alice_snapshot("Ōkami \"HD\" / AC\\DC: 100%", &[("a.sav", b"abc", "2024-05-01T08:00:00Z")])
            .await;
        let response = server.download(&archive_uri(snapshot), &tokens.access).send_raw().await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            header(response.headers(), header::CONTENT_DISPOSITION),
            Some(
                "attachment; filename=\"_kami__HD____AC_DC__100_-20240601-102030.zip\"; \
                 filename*=UTF-8''%C5%8Ckami%20%22HD%22%20_%20AC_DC%3A%20100%25-20240601-102030.zip"
            )
        );
    }
}

db_test! {
    async fn a_trashed_another_users_or_an_unknown_snapshot_has_no_archive(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens, _, snapshot) = server
            .alice_snapshot("Hades", &[("a.sav", b"abc", "2024-05-01T08:00:00Z")])
            .await;
        let (_, bob) = server.uploader("bob").await;
        for (uri, access) in [
            (archive_uri(snapshot), &bob.access),
            (archive_uri(Uuid::now_v7()), &tokens.access),
            ("/api/v1/snapshots/x/archive".to_owned(), &tokens.access),
        ] {
            let reply = server.download(&uri, access).send().await;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{uri}");
        }
        server.trash(snapshot).await;
        let reply = server.download(&archive_uri(snapshot), &tokens.access).send().await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert_eq!(reply.code(), "not_found");
    }
}

db_test! {
    async fn a_user_runs_two_archive_downloads_at_once(pool: PgPool) {
        let server = Server::uploads(pool);
        let big = data(1024 * 1024, 7);
        let (alice, tokens, _, snapshot) = server
            .alice_snapshot("Hades", &[("big.sav", &big, "2024-05-01T08:00:00Z")])
            .await;
        let download = || server.download(&archive_uri(snapshot), &tokens.access).send_raw();

        // Two bodies that nobody reads yet hold both slots.
        let first = download().await;
        let second = download().await;
        assert_eq!((first.status(), second.status()), (StatusCode::OK, StatusCode::OK));
        let third = download().await;
        assert_eq!(third.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(header(third.headers(), header::RETRY_AFTER), Some("5"));
        assert_eq!(json_of(third).await["code"], "rate_limited");

        // A body read to its end frees its slot; so does a body that is dropped.
        assert_eq!(unzip(&body_of(first).await.unwrap())[0].1, big);
        let again = download().await;
        assert_eq!(again.status(), StatusCode::OK);
        assert_eq!(download().await.status(), StatusCode::TOO_MANY_REQUESTS);
        drop(second);
        wait_held(server.state.download_slots(), alice, 1).await;
        let last = download().await;
        assert_eq!(last.status(), StatusCode::OK);
        assert_eq!(server.state.download_slots().held(alice), 2);
        drop((again, last));

        // Blobs have no such limit.
        let blob = server.upload_all(&tokens.access, &big).await;
        let mut blobs = Vec::new();
        for _ in 0..3 {
            blobs.push(server.download(&blob_uri(blob), &tokens.access).send_raw().await);
        }
        assert!(blobs.iter().all(|response| response.status() == StatusCode::OK));
    }
}

db_test! {
    async fn the_archive_limit_comes_from_the_app_state(pool: PgPool) {
        let state = state_with_config(pool, super::uploads::upload_config(), hasher(4), NoAssets)
            .with_download_slots(DownloadSlots::new(1));
        let server = Server {
            router: router_for(state.clone()),
            state,
        };
        let (alice, tokens, _, snapshot) = server
            .alice_snapshot("Hades", &[("a.sav", &data(512 * 1024, 8), "2024-05-01T08:00:00Z")])
            .await;
        let first = server.download(&archive_uri(snapshot), &tokens.access).send_raw().await;
        assert_eq!(first.status(), StatusCode::OK);
        let reply = server.download(&archive_uri(snapshot), &tokens.access).send().await;
        assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
        drop(first);
        wait_held(server.state.download_slots(), alice, 0).await;
        let reply = server.download(&archive_uri(snapshot), &tokens.access).send().await;
        assert_eq!(reply.status, StatusCode::OK);
    }
}

db_test! {
    async fn a_blob_file_cut_short_breaks_the_archive(pool: PgPool) {
        let server = Server::uploads(pool);
        let (good, bad) = (data(200_000, 9), data(3 * 1024 * 1024, 10));
        let (_, tokens, _, snapshot) = server
            .alice_snapshot(
                "Hades",
                &[("a.sav", &good, "2024-05-01T08:00:00Z"), ("b.sav", &bad, "2024-05-01T08:00:00Z")],
            )
            .await;
        let bad_blob = server.upload_all(&tokens.access, &bad).await;
        server.cut_blob_file(bad_blob, 1000).await;
        let response = server.download(&archive_uri(snapshot), &tokens.access).send_raw().await;
        assert_eq!(response.status(), StatusCode::OK, "the head goes before the files are read");
        assert!(body_of(response).await.is_err());

        // A missing file breaks it too.
        std::fs::remove_file(server.blob_file(bad_blob).await).unwrap();
        let response = server.download(&archive_uri(snapshot), &tokens.access).send_raw().await;
        assert!(body_of(response).await.is_err());
    }
}

db_test! {
    async fn a_64_mib_archive_streams(pool: PgPool) {
        let server = Server::uploads(pool);
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let tokens = server.pair(&cookie, None).await;
        let user_game = server.new_user_game(&tokens.access, "Big").await;
        let mut contents = Vec::new();
        let mut manifest = Vec::new();
        for index in 0..4u8 {
            let content = data(16 * 1024 * 1024, index);
            server.store_blob_directly(alice, &content).await;
            manifest.push(file(&format!("part{index}.bin"), &content, "2024-05-01T08:00:00Z"));
            contents.push(content);
        }
        let snapshot = server
            .commit_snapshot(&tokens.access, user_game, "2024-06-01T10:20:30Z", manifest)
            .await;
        let response = server.download(&archive_uri(snapshot), &tokens.access).send_raw().await;
        assert_eq!(response.status(), StatusCode::OK);
        let entries = unzip(&body_of(response).await.unwrap());
        assert_eq!(entries.len(), 4);
        for (index, (name, content, _)) in entries.into_iter().enumerate() {
            assert_eq!(name, format!("part{index}.bin"));
            assert!(content == contents[index], "part{index}");
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The CSP

db_test! {
    async fn a_normal_answer_keeps_the_site_csp(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let reply = server.get("/api/v1/me").session(&cookie).send().await;
        assert_eq!(reply.status, StatusCode::OK);
        let csp: Vec<_> = reply.headers.get_all(header::CONTENT_SECURITY_POLICY).iter().collect();
        assert_eq!(csp, [CONTENT_SECURITY_POLICY]);
    }
}

db_test! {
    async fn the_blob_download_limit_comes_from_the_app_state(pool: PgPool) {
        let state = state_with_config(pool, super::uploads::upload_config(), hasher(4), NoAssets)
            .with_blob_download_slots(DownloadSlots::new(1));
        let server = Server {
            router: router_for(state.clone()),
            state,
        };
        let content = data(512 * 1024, 11);
        let (alice, tokens, _, _) = server
            .alice_snapshot("Hades", &[("a.sav", &content, "2024-05-01T08:00:00Z")])
            .await;
        let blob = server.upload_all(&tokens.access, &content).await;
        let first = server.download(&blob_uri(blob), &tokens.access).send_raw().await;
        assert_eq!(first.status(), StatusCode::OK);
        let reply = server.download(&blob_uri(blob), &tokens.access).send().await;
        assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(reply.json["code"], "rate_limited");
        assert_eq!(reply.headers.get(header::RETRY_AFTER).unwrap(), "5");
        // The archive slots are their own.
        drop(first);
        wait_held(server.state.blob_download_slots(), alice, 0).await;
        let reply = server.download(&blob_uri(blob), &tokens.access).send().await;
        assert_eq!(reply.status, StatusCode::OK);
    }
}
