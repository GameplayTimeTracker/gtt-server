//! Resumable uploads and `blobs:check` ([ADR 0060], [ADR 0061]).
//!
//! [ADR 0060]: ../../../../../docs/decisions/0060-save-storage-routes-limits-timeouts-and-error-codes.md
//! [ADR 0061]: ../../../../../docs/decisions/0061-uploads-the-blob-store-and-quotas.md

use std::{io, sync::Arc, time::Duration};

use axum::{
    body::Body,
    http::{Method, StatusCode},
};
use protocol::{UPLOAD_CHUNK_SIZE, UPLOAD_CONTENT_TYPE};
use serde_json::{Value, json};
use sha2::Digest;
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use super::{Call, NoAssets, Reply, Server, config, hasher, pairing::Tokens, router_for};
use crate::{
    AppState, LocalBlobStore,
    config::Redacted,
    slots::Slots,
    storage::{BlobRead, BoxFuture, StoredFile, VolumeSpace, read_all},
    testing::{db_test, state_with_config},
    uploads::EMPTY_SHA256,
};

const UPLOADS: &str = "/api/v1/uploads";
const CHECK: &str = "/api/v1/blobs:check";

/// The test config, with no free space needed: the test machine's temp folder may have less than 2 GiB.
pub(super) fn upload_config() -> crate::Config {
    let mut config = config();
    config.min_free_bytes = 0;
    config
}

pub(super) fn sha(data: &[u8]) -> String {
    hex::encode(sha2::Sha256::digest(data))
}

/// `len` bytes that are not all alike.
pub(super) fn data(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u64 * 131 + u64::from(seed) * 7 % 251) as u8)
        .collect()
}

fn upload_uri(id: &str) -> String {
    format!("{UPLOADS}/{id}")
}

/// The upload ID of a `201`.
fn upload_id(reply: &Reply) -> String {
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
    reply.json["upload_id"].as_str().unwrap().to_owned()
}

fn header<'a>(reply: &'a Reply, name: &str) -> Option<&'a str> {
    reply.headers.get(name).map(|value| value.to_str().unwrap())
}

impl Server {
    pub(super) fn uploads(pool: PgPool) -> Self {
        Self::with(pool, upload_config(), hasher(4))
    }

    /// A user with a paired device. Returns the user ID and the tokens.
    pub(super) async fn uploader(&self, name: &str) -> (Uuid, Tokens) {
        let (user, cookie) = self.logged_in(&format!("{name}@example.com"), name).await;
        (user, self.pair(&cookie, None).await)
    }

    fn create_call(&self, access: &str, sha256: &str, size: u64) -> Call {
        self.post(UPLOADS, json!({ "sha256": sha256, "size": size }))
            .bearer(access)
    }

    pub(super) async fn create(&self, access: &str, content: &[u8]) -> Reply {
        self.create_call(access, &sha(content), content.len() as u64)
            .send()
            .await
    }

    fn chunk(&self, access: &str, upload: &str, offset: u64, bytes: &[u8]) -> Call {
        self.call(Method::PATCH, &upload_uri(upload))
            .bearer(access)
            .header("upload-offset", &offset.to_string())
            .raw_body_as(Body::from(bytes.to_vec()), Some(UPLOAD_CONTENT_TYPE))
    }

    fn head_call(&self, access: &str, upload: &str) -> Call {
        self.call(Method::HEAD, &upload_uri(upload)).bearer(access)
    }

    fn complete_call(&self, access: &str, upload: &str) -> Call {
        self.call(Method::POST, &format!("{}/complete", upload_uri(upload)))
            .bearer(access)
    }

    /// Uploads `content` in one chunk; returns the blob ID.
    pub(super) async fn upload_all(&self, access: &str, content: &[u8]) -> Uuid {
        let reply = self.create(access, content).await;
        if reply.status == StatusCode::OK {
            return reply.json["blob_id"].as_str().unwrap().parse().unwrap();
        }
        let upload = upload_id(&reply);
        let reply = self.chunk(access, &upload, 0, content).send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        self.upload_row(&upload).await.blob_id.unwrap()
    }

    async fn upload_row(&self, id: &str) -> UploadRow {
        sqlx::query_as(
            "SELECT status, received_size, blob_id FROM upload_sessions WHERE id = $1::uuid",
        )
        .bind(id)
        .fetch_one(self.pool())
        .await
        .unwrap()
    }

    pub(super) async fn blob_row(&self, id: Uuid) -> BlobRow {
        sqlx::query_as(
            "SELECT user_id, sha256::text AS sha256, size, storage_key, unreferenced_since FROM blobs WHERE id = $1",
        )
        .bind(id)
        .fetch_one(self.pool())
        .await
        .unwrap()
    }

    pub(super) async fn blob_content(&self, id: Uuid) -> Vec<u8> {
        let key = self.blob_row(id).await.storage_key;
        read_all(self.state.blobs().open_blob(key, 0, None).await.unwrap())
            .await
            .unwrap()
    }

    async fn temp_files(&self) -> Vec<Uuid> {
        let mut ids: Vec<Uuid> = self
            .state
            .blobs()
            .list_temps()
            .await
            .unwrap()
            .into_iter()
            .map(|file| file.id)
            .collect();
        ids.sort();
        ids
    }

    pub(super) async fn set_quota(&self, user: Uuid, quota: Option<i64>) {
        sqlx::query("UPDATE users SET storage_quota_bytes = $2 WHERE id = $1")
            .bind(user)
            .bind(quota)
            .execute(self.pool())
            .await
            .unwrap();
    }

    /// A second "replica": its own app state (chunk slots, rate limits) on the same database and data folder.
    async fn replica(&self) -> Server {
        let mut config = upload_config();
        config.database = Redacted::new(sqlx::postgres::PgConnectOptions::clone(
            &self.pool().connect_options(),
        ));
        let data_dir = self.state.config().data_dir.clone();
        config.data_dir = data_dir.clone();
        let blobs = LocalBlobStore::open(data_dir).await.unwrap();
        let state = AppState::new(
            self.pool().clone(),
            config,
            hasher(4),
            NoAssets,
            Arc::new(blobs),
        );
        Server {
            router: router_for(state.clone()),
            state,
        }
    }
}

#[derive(Debug, sqlx::FromRow)]
struct UploadRow {
    status: String,
    received_size: i64,
    blob_id: Option<Uuid>,
}

#[derive(Debug, sqlx::FromRow)]
pub(super) struct BlobRow {
    user_id: Uuid,
    sha256: String,
    size: i64,
    pub(super) storage_key: Uuid,
    pub(super) unreferenced_since: Option<OffsetDateTime>,
}

fn assert_tus(reply: &Reply) {
    assert_eq!(header(reply, "tus-resumable"), Some("1.0.0"), "{reply:?}");
}

// ---------------------------------------------------------------------------------------------------------------
// The happy path

db_test! {
    async fn an_upload_in_several_chunks_stores_the_blob(pool: PgPool) {
        let server = Server::uploads(pool);
        let (user, tokens) = server.uploader("alice").await;
        let content = data(2500, 1);

        let reply = server.create(&tokens.access, &content).await;
        assert_tus(&reply);
        let upload = upload_id(&reply);
        assert_eq!(reply.json["status"], "created");
        assert_eq!(reply.json["offset"], 0);
        assert_eq!(reply.json["chunk_size"], UPLOAD_CHUNK_SIZE);
        let expires_at = OffsetDateTime::parse(
            reply.json["expires_at"].as_str().unwrap(),
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap();
        let hours = (expires_at - OffsetDateTime::now_utc()).whole_minutes();
        assert!((23 * 60..=24 * 60).contains(&hours), "{hours}");
        assert_eq!(server.temp_files().await, [upload.parse::<Uuid>().unwrap()]);

        for (offset, end) in [(0, 1000), (1000, 2000)] {
            let reply = server.chunk(&tokens.access, &upload, offset as u64, &content[offset..end]).send().await;
            assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
            assert_eq!(header(&reply, "upload-offset"), Some(end.to_string().as_str()));
            assert_tus(&reply);
        }
        let row = server.upload_row(&upload).await;
        assert_eq!((row.status.as_str(), row.received_size), ("open", 2000));

        // The last chunk completes the upload; the answer is still 204.
        let reply = server.chunk(&tokens.access, &upload, 2000, &content[2000..]).send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        assert_eq!(header(&reply, "upload-offset"), Some("2500"));
        let row = server.upload_row(&upload).await;
        assert_eq!(row.status, "completed");
        let blob_id = row.blob_id.unwrap();
        let blob = server.blob_row(blob_id).await;
        assert_eq!((blob.user_id, blob.sha256.as_str(), blob.size), (user, sha(&content).as_str(), 2500));
        assert!(blob.unreferenced_since.is_some(), "a new blob is unreferenced");
        assert_eq!(server.blob_content(blob_id).await, content);
        assert!(server.temp_files().await.is_empty(), "the temp file became the blob");

        // `/complete` is idempotent, and a create of the same file is answered with the blob.
        for _ in 0..2 {
            let reply = server.complete_call(&tokens.access, &upload).send().await;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
            assert_eq!(reply.json, json!({ "blob_id": blob_id }));
            assert_tus(&reply);
        }
        let reply = server.create(&tokens.access, &content).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json, json!({ "status": "exists", "blob_id": blob_id }));
    }
}

db_test! {
    async fn a_whole_chunk_is_accepted_and_one_byte_more_is_too_large(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens) = server.uploader("alice").await;
        let chunk = UPLOAD_CHUNK_SIZE as usize;
        let content = data(chunk + 10, 2);
        let upload = upload_id(&server.create(&tokens.access, &content).await);

        // One byte over the chunk size: with a Content-Length (refused before the handler) and streamed.
        let over = &content[..chunk + 1];
        let reply = server
            .chunk(&tokens.access, &upload, 0, over)
            .header("content-length", &over.len().to_string())
            .send()
            .await;
        reply.assert_error(StatusCode::PAYLOAD_TOO_LARGE, "request.too_large");
        assert_tus(&reply);
        let reply = server.chunk(&tokens.access, &upload, 0, over).send().await;
        reply.assert_error(StatusCode::PAYLOAD_TOO_LARGE, "request.too_large");
        assert_eq!(server.upload_row(&upload).await.received_size, 0);

        let reply = server.chunk(&tokens.access, &upload, 0, &content[..chunk]).send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        let reply = server.chunk(&tokens.access, &upload, chunk as u64, &content[chunk..]).send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        let blob = server.upload_row(&upload).await.blob_id.unwrap();
        assert_eq!(server.blob_content(blob).await, content);
    }
}

db_test! {
    async fn head_answers_the_offset_and_the_length(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens) = server.uploader("alice").await;
        let content = data(100, 3);
        let upload = upload_id(&server.create(&tokens.access, &content).await);
        server.chunk(&tokens.access, &upload, 0, &content[..40]).send().await;

        let reply = server.head_call(&tokens.access, &upload).send().await;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(header(&reply, "upload-offset"), Some("40"));
        assert_eq!(header(&reply, "upload-length"), Some("100"));
        assert_eq!(header(&reply, "cache-control"), Some("no-store"));
        assert_tus(&reply);

        server.chunk(&tokens.access, &upload, 40, &content[40..]).send().await;
        let reply = server.head_call(&tokens.access, &upload).send().await;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(header(&reply, "upload-offset"), Some("100"));
        assert_eq!(header(&reply, "upload-length"), Some("100"));
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Create

db_test! {
    async fn exists_refreshes_a_set_unreferenced_since_only(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens) = server.uploader("alice").await;
        let old = data(10, 4);
        let referenced = data(11, 5);
        let old_blob = server.upload_all(&tokens.access, &old).await;
        let referenced_blob = server.upload_all(&tokens.access, &referenced).await;
        sqlx::query("UPDATE blobs SET unreferenced_since = now() - interval '23 hours' WHERE id = $1")
            .bind(old_blob)
            .execute(server.pool())
            .await
            .unwrap();
        sqlx::query("UPDATE blobs SET unreferenced_since = NULL WHERE id = $1")
            .bind(referenced_blob)
            .execute(server.pool())
            .await
            .unwrap();

        for (content, blob) in [(&old, old_blob), (&referenced, referenced_blob)] {
            let reply = server.create(&tokens.access, content).await;
            assert_eq!(reply.json, json!({ "status": "exists", "blob_id": blob }));
        }
        let since = server.blob_row(old_blob).await.unreferenced_since.unwrap();
        assert!(OffsetDateTime::now_utc() - since < time::Duration::minutes(1), "{since}");
        assert_eq!(server.blob_row(referenced_blob).await.unreferenced_since, None);
    }
}

db_test! {
    async fn a_size_of_zero_stores_the_empty_blob_at_once(pool: PgPool) {
        let server = Server::uploads(pool);
        let (user, tokens) = server.uploader("alice").await;
        let reply = server.create_call(&tokens.access, EMPTY_SHA256, 0).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json["status"], "exists");
        let blob: Uuid = reply.json["blob_id"].as_str().unwrap().parse().unwrap();
        let row = server.blob_row(blob).await;
        assert_eq!((row.user_id, row.size), (user, 0));
        assert_eq!(server.blob_content(blob).await, b"");
        assert!(server.temp_files().await.is_empty());
        assert_eq!(server.count("SELECT count(*) FROM upload_sessions").await, 0);

        let again = server.create_call(&tokens.access, EMPTY_SHA256, 0).send().await;
        assert_eq!(again.json, json!({ "status": "exists", "blob_id": blob }));

        // An empty file has exactly one hash.
        let reply = server.create_call(&tokens.access, &sha(b"x"), 0).send().await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "uploads.hash_mismatch");
        assert_eq!(server.count("SELECT count(*) FROM blobs").await, 1);
    }
}

db_test! {
    async fn a_repeated_create_answers_the_open_upload_at_its_offset(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens) = server.uploader("alice").await;
        let content = data(300, 6);
        let upload = upload_id(&server.create(&tokens.access, &content).await);
        server.chunk(&tokens.access, &upload, 0, &content[..120]).send().await;

        let reply = server.create(&tokens.access, &content).await;
        assert_eq!(upload_id(&reply), upload);
        assert_eq!(reply.json["offset"], 120);
        assert_eq!(server.count("SELECT count(*) FROM upload_sessions").await, 1);

        // The same hash with another size is another upload.
        let other = server.create_call(&tokens.access, &sha(&content), 301).send().await;
        assert_ne!(upload_id(&other), upload);
    }
}

db_test! {
    async fn create_validates_the_hash_and_the_size(pool: PgPool) {
        let mut config = upload_config();
        config.max_blob_bytes = 1024 * 1024;
        let server = Server::with(pool, config, hasher(4));
        let (_, tokens) = server.uploader("alice").await;
        let hash = sha(b"x");

        let reply = server.create_call(&tokens.access, &hash, 1024 * 1024 + 1).send().await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "uploads.blob_too_large");
        assert_tus(&reply);
        let reply = server.create_call(&tokens.access, &hash, 1024 * 1024).send().await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);

        for bad in [hash.to_uppercase(), hash[..63].to_owned(), format!("{hash}0"), "g".repeat(64)] {
            let reply = server.create_call(&tokens.access, &bad, 1).send().await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
            assert_eq!(reply.json["details"], json!({ "sha256": "validation.sha256_invalid" }));
        }
        for body in [json!({ "sha256": hash, "size": -1 }), json!({ "sha256": hash }), json!({ "sha256": hash, "size": 1, "x": 1 })] {
            let reply = server.post(UPLOADS, body).bearer(&tokens.access).send().await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
            assert_eq!(reply.json["details"], json!({ "body": "validation.invalid_body" }));
        }
    }
}

db_test! {
    async fn at_most_eight_uploads_are_open(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens) = server.uploader("alice").await;
        let mut uploads = Vec::new();
        for seed in 0..8 {
            uploads.push(upload_id(&server.create(&tokens.access, &data(10, seed)).await));
        }
        let reply = server.create(&tokens.access, &data(10, 100)).await;
        reply.assert_error(StatusCode::CONFLICT, "uploads.too_many_open");
        assert_tus(&reply);

        // An upload past its expiry does not count, even before the job marks it.
        sqlx::query("UPDATE upload_sessions SET expires_at = now() - interval '1 second' WHERE id = $1::uuid")
            .bind(&uploads[0])
            .execute(server.pool())
            .await
            .unwrap();
        let reply = server.create(&tokens.access, &data(10, 100)).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        // A repeated create does not answer it either.
        let reply = server.create(&tokens.access, &data(10, 0)).await;
        reply.assert_error(StatusCode::CONFLICT, "uploads.too_many_open");
    }
}

db_test! {
    async fn the_quota_counts_stored_blobs_and_open_uploads(pool: PgPool) {
        let server = Server::uploads(pool);
        let (user, tokens) = server.uploader("alice").await;
        server.set_quota(user, Some(1000)).await;
        server.upload_all(&tokens.access, &data(200, 1)).await;
        upload_id(&server.create(&tokens.access, &data(300, 2)).await);

        // 200 stored + 300 reserved + 600 > 1000.
        let reply = server.create(&tokens.access, &data(600, 3)).await;
        reply.assert_error(StatusCode::FORBIDDEN, "storage.quota_exceeded");
        assert_eq!(
            reply.json["details"],
            json!({ "quota_bytes": 1000, "used_bytes": 200, "reserved_bytes": 300 })
        );
        assert_tus(&reply);
        // Exactly up to the quota is fine.
        let reply = server.create(&tokens.access, &data(500, 4)).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);

        // A quota of 0 refuses everything but the empty blob; NULL is unlimited.
        server.set_quota(user, Some(0)).await;
        let reply = server.create(&tokens.access, &data(1, 5)).await;
        reply.assert_error(StatusCode::FORBIDDEN, "storage.quota_exceeded");
        let reply = server.create_call(&tokens.access, EMPTY_SHA256, 0).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        server.set_quota(user, None).await;
        let reply = server.create_call(&tokens.access, &sha(b"big"), 4 << 30).send().await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
    }
}

db_test! {
    async fn parallel_creates_cannot_together_go_over_the_quota(pool: PgPool) {
        let server = Arc::new(Server::uploads(pool));
        let (user, tokens) = server.uploader("alice").await;
        server.set_quota(user, Some(1000)).await;
        let mut tasks = Vec::new();
        for seed in 0..6 {
            let server = server.clone();
            let access = tokens.access.clone();
            tasks.push(tokio::spawn(async move { server.create(&access, &data(300, seed)).await }));
        }
        let mut created = 0;
        for task in tasks {
            let reply = task.await.unwrap();
            match reply.status {
                StatusCode::CREATED => created += 1,
                _ => reply.assert_error(StatusCode::FORBIDDEN, "storage.quota_exceeded"),
            }
        }
        assert_eq!(created, 3);
        assert_eq!(server.count("SELECT count(*) FROM upload_sessions").await, 3);
        assert_eq!(server.temp_files().await.len(), 3);
    }
}

db_test! {
    async fn a_full_disk_refuses_new_uploads(pool: PgPool) {
        let mut config = upload_config();
        config.min_free_bytes = (1 << 53) - 1;
        let server = Server::with(pool, config, hasher(4));
        let (_, tokens) = server.uploader("alice").await;
        let reply = server.create(&tokens.access, &data(10, 1)).await;
        reply.assert_error(StatusCode::SERVICE_UNAVAILABLE, "storage.disk_full");
        assert_eq!(header(&reply, "retry-after"), Some("600"));
        assert_tus(&reply);
        assert_eq!(server.count("SELECT count(*) FROM upload_sessions").await, 0);
        assert!(server.temp_files().await.is_empty());
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Append

db_test! {
    async fn a_chunk_at_the_wrong_offset_or_past_the_size_is_refused(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens) = server.uploader("alice").await;
        let content = data(100, 1);
        let upload = upload_id(&server.create(&tokens.access, &content).await);
        server.chunk(&tokens.access, &upload, 0, &content[..50]).send().await;

        for offset in [0, 49, 51, 100] {
            let reply = server.chunk(&tokens.access, &upload, offset, &content[50..60]).send().await;
            reply.assert_error(StatusCode::CONFLICT, "uploads.offset_mismatch");
            assert_eq!(reply.json["details"], json!({ "offset": 50 }));
            assert_eq!(header(&reply, "upload-offset"), Some("50"));
            assert_tus(&reply);
        }
        let reply = server.chunk(&tokens.access, &upload, 50, &data(51, 9)).send().await;
        reply.assert_error(StatusCode::PAYLOAD_TOO_LARGE, "uploads.size_exceeded");
        assert_eq!(server.upload_row(&upload).await.received_size, 50);

        // An empty chunk is fine and changes nothing.
        let reply = server.chunk(&tokens.access, &upload, 50, b"").send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        assert_eq!(header(&reply, "upload-offset"), Some("50"));
    }
}

db_test! {
    async fn a_chunk_needs_its_content_type_offset_and_tus_version(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens) = server.uploader("alice").await;
        let content = data(10, 1);
        let upload = upload_id(&server.create(&tokens.access, &content).await);
        let patch = || server.call(Method::PATCH, &upload_uri(&upload)).bearer(&tokens.access);

        for content_type in [None, Some("application/octet-stream"), Some("application/json")] {
            let reply = patch()
                .header("upload-offset", "0")
                .raw_body_as(Body::from(content.clone()), content_type)
                .send()
                .await;
            reply.assert_error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "uploads.content_type");
            assert_tus(&reply);
        }
        let reply = patch()
            .raw_body_as(Body::from(content.clone()), Some(UPLOAD_CONTENT_TYPE))
            .send()
            .await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
        assert_eq!(reply.json["details"], json!({ "upload_offset": "validation.required" }));
        for bad in ["-1", "x", "", "1.0", " 0"] {
            let reply = patch()
                .header("upload-offset", bad)
                .raw_body_as(Body::from(content.clone()), Some(UPLOAD_CONTENT_TYPE))
                .send()
                .await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
            assert_eq!(reply.json["details"], json!({ "upload_offset": "validation.invalid_body" }), "{bad:?}");
        }

        // `Tus-Resumable` may be left out; another version is refused on every upload route.
        for version in ["0.2.2", "1.0", ""] {
            let reply = server.chunk(&tokens.access, &upload, 0, &content).header("tus-resumable", version).send().await;
            reply.assert_error(StatusCode::PRECONDITION_FAILED, "uploads.tus_version");
            assert_tus(&reply);
            let reply = server.create_call(&tokens.access, &sha(b"y"), 1).header("tus-resumable", version).send().await;
            reply.assert_error(StatusCode::PRECONDITION_FAILED, "uploads.tus_version");
            let reply = server.complete_call(&tokens.access, &upload).header("tus-resumable", version).send().await;
            reply.assert_error(StatusCode::PRECONDITION_FAILED, "uploads.tus_version");
            let reply = server.head_call(&tokens.access, &upload).header("tus-resumable", version).send().await;
            assert_eq!(reply.status, StatusCode::PRECONDITION_FAILED);
        }
        let reply = patch()
            .header("upload-offset", "0")
            .header("tus-resumable", "1.0.0")
            .raw_body_as(Body::from(content.clone()), Some("Application/Offset+Octet-Stream; x=y"))
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
    }
}

db_test! {
    async fn a_hash_mismatch_fails_the_upload_and_deletes_its_file(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens) = server.uploader("alice").await;
        let content = data(64, 1);
        let reply = server.create_call(&tokens.access, &sha(&data(64, 2)), 64).send().await;
        let upload = upload_id(&reply);

        let reply = server.chunk(&tokens.access, &upload, 0, &content).send().await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "uploads.hash_mismatch");
        assert_tus(&reply);
        assert_eq!(server.upload_row(&upload).await.status, "failed");
        assert!(server.temp_files().await.is_empty());
        assert_eq!(server.count("SELECT count(*) FROM blobs").await, 0);

        let reply = server.chunk(&tokens.access, &upload, 64, b"").send().await;
        reply.assert_error(StatusCode::CONFLICT, "uploads.not_open");
        assert_eq!(reply.json["details"], json!({ "status": "failed" }));
        let reply = server.complete_call(&tokens.access, &upload).send().await;
        reply.assert_error(StatusCode::CONFLICT, "uploads.not_open");
        let reply = server.head_call(&tokens.access, &upload).send().await;
        assert_eq!(reply.status, StatusCode::CONFLICT);
        // A failed upload does not hold the quota: a new create of the same hash makes a new upload.
        let reply = server.create_call(&tokens.access, &sha(&data(64, 2)), 64).send().await;
        assert_ne!(upload_id(&reply), upload);
    }
}

db_test! {
    async fn an_upload_past_its_expiry_takes_no_more_chunks(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens) = server.uploader("alice").await;
        let content = data(20, 1);
        let upload = upload_id(&server.create(&tokens.access, &content).await);
        sqlx::query("UPDATE upload_sessions SET expires_at = now() - interval '1 second' WHERE id = $1::uuid")
            .bind(&upload)
            .execute(server.pool())
            .await
            .unwrap();

        let reply = server.head_call(&tokens.access, &upload).send().await;
        assert_eq!(reply.status, StatusCode::CONFLICT);
        let reply = server.chunk(&tokens.access, &upload, 0, &content).send().await;
        reply.assert_error(StatusCode::CONFLICT, "uploads.not_open");
        assert_eq!(reply.json["details"], json!({ "status": "expired" }));
        assert_eq!(server.upload_row(&upload).await.status, "expired");
        assert!(server.temp_files().await.is_empty());
    }
}

db_test! {
    async fn a_completed_upload_takes_no_more_chunks(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens) = server.uploader("alice").await;
        let content = data(20, 1);
        let upload = upload_id(&server.create(&tokens.access, &content).await);
        server.chunk(&tokens.access, &upload, 0, &content).send().await;
        let reply = server.chunk(&tokens.access, &upload, 0, &content).send().await;
        reply.assert_error(StatusCode::CONFLICT, "uploads.not_open");
        assert_eq!(reply.json["details"], json!({ "status": "completed" }));
    }
}

db_test! {
    async fn complete_before_the_last_byte_names_the_offset(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens) = server.uploader("alice").await;
        let content = data(20, 1);
        let upload = upload_id(&server.create(&tokens.access, &content).await);
        server.chunk(&tokens.access, &upload, 0, &content[..5]).send().await;
        let reply = server.complete_call(&tokens.access, &upload).send().await;
        reply.assert_error(StatusCode::CONFLICT, "uploads.offset_mismatch");
        assert_eq!(header(&reply, "upload-offset"), Some("5"));
        assert_eq!(server.upload_row(&upload).await.status, "open");
    }
}

db_test! {
    async fn complete_recovers_an_upload_whose_last_answer_was_lost(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens) = server.uploader("alice").await;
        let content = data(20, 1);
        let upload = upload_id(&server.create(&tokens.access, &content).await);
        // The last PATCH arrived and completed the upload, but its answer was lost: the client knows only the upload.
        server.chunk(&tokens.access, &upload, 0, &content).send().await;
        let reply = server.head_call(&tokens.access, &upload).send().await;
        assert_eq!(header(&reply, "upload-offset"), header(&reply, "upload-length"));
        let reply = server.complete_call(&tokens.access, &upload).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        let blob: Uuid = reply.json["blob_id"].as_str().unwrap().parse().unwrap();
        assert_eq!(server.blob_content(blob).await, content);
    }
}

db_test! {
    async fn completion_checks_the_quota_again(pool: PgPool) {
        let server = Server::uploads(pool);
        let (user, tokens) = server.uploader("alice").await;
        let content = data(100, 1);
        let upload = upload_id(&server.create(&tokens.access, &content).await);
        // An admin lowers the quota during the upload.
        server.set_quota(user, Some(99)).await;
        let reply = server.chunk(&tokens.access, &upload, 0, &content).send().await;
        reply.assert_error(StatusCode::FORBIDDEN, "storage.quota_exceeded");
        assert_eq!(
            reply.json["details"],
            json!({ "quota_bytes": 99, "used_bytes": 0, "reserved_bytes": 100 })
        );
        assert_eq!(server.upload_row(&upload).await.status, "failed");
        assert!(server.temp_files().await.is_empty());
        assert_eq!(server.count("SELECT count(*) FROM blobs").await, 0);
    }
}

db_test! {
    async fn two_uploads_of_one_hash_store_one_blob(pool: PgPool) {
        let server = Arc::new(Server::uploads(pool));
        let (_, tokens) = server.uploader("alice").await;
        let content = data(5000, 1);
        let first = upload_id(&server.create(&tokens.access, &content).await);
        // A second open upload of the same hash, as a repeated create never makes one: a copy of the row.
        let second = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO upload_sessions (id, user_id, device_id, expected_size, expected_sha256, received_size,
                                          hash_state, status, expires_at, created_at)
             SELECT $2, user_id, device_id, expected_size, expected_sha256, received_size, hash_state, status,
                    expires_at, created_at
             FROM upload_sessions WHERE id = $1::uuid",
        )
        .bind(&first)
        .bind(second)
        .execute(server.pool())
        .await
        .unwrap();
        server.state.blobs().create_temp(second).await.unwrap();

        let send = |upload: String| {
            let server = server.clone();
            let access = tokens.access.clone();
            let content = content.clone();
            tokio::spawn(async move { server.chunk(&access, &upload, 0, &content).send().await })
        };
        let (a, b) = (send(first.clone()), send(second.to_string()));
        for reply in [a.await.unwrap(), b.await.unwrap()] {
            assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        }
        let (a, b) = (server.upload_row(&first).await, server.upload_row(&second.to_string()).await);
        assert_eq!((a.status.as_str(), b.status.as_str()), ("completed", "completed"));
        assert_eq!(a.blob_id, b.blob_id);
        assert_eq!(server.count("SELECT count(*) FROM blobs").await, 1);
        assert_eq!(server.state.blobs().list_blobs().await.unwrap().len(), 1);
        assert!(server.temp_files().await.is_empty());
        assert_eq!(server.blob_content(a.blob_id.unwrap()).await, content);
    }
}

db_test! {
    async fn of_two_chunks_at_one_offset_exactly_one_wins(pool: PgPool) {
        let server = Arc::new(Server::uploads(pool));
        let (_, tokens) = server.uploader("alice").await;
        let content = data(1000, 1);
        let upload = upload_id(&server.create(&tokens.access, &content).await);
        let send = || {
            let server = server.clone();
            let access = tokens.access.clone();
            let upload = upload.clone();
            let chunk = content[..400].to_vec();
            tokio::spawn(async move { server.chunk(&access, &upload, 0, &chunk).send().await })
        };
        let (a, b) = (send(), send());
        let mut statuses = [a.await.unwrap(), b.await.unwrap()];
        statuses.sort_by_key(|reply| reply.status);
        assert_eq!(statuses[0].status, StatusCode::NO_CONTENT);
        statuses[1].assert_error(StatusCode::CONFLICT, "uploads.offset_mismatch");
        assert_eq!(header(&statuses[1], "upload-offset"), Some("400"));
        assert_eq!(server.upload_row(&upload).await.received_size, 400);

        // The upload goes on as if one chunk had come.
        let reply = server.chunk(&tokens.access, &upload, 400, &content[400..]).send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        let blob = server.upload_row(&upload).await.blob_id.unwrap();
        assert_eq!(server.blob_content(blob).await, content);
    }
}

db_test! {
    async fn the_hash_state_survives_a_change_of_replica(pool: PgPool) {
        let first = Server::uploads(pool);
        let second = first.replica().await;
        let (_, tokens) = first.uploader("alice").await;
        let content = data(1000, 7);
        let upload = upload_id(&first.create(&tokens.access, &content).await);
        for (index, start) in (0..1000).step_by(130).enumerate() {
            let server = if index % 2 == 0 { &first } else { &second };
            let end = (start + 130).min(1000);
            let reply = server.chunk(&tokens.access, &upload, start as u64, &content[start..end]).send().await;
            assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        }
        let blob = first.upload_row(&upload).await.blob_id.unwrap();
        assert_eq!(second.blob_content(blob).await, content);
    }
}

db_test! {
    async fn a_chunk_without_a_free_slot_is_busy(pool: PgPool) {
        let state = state_with_config(pool, upload_config(), hasher(4), NoAssets)
            .with_chunk_slots(Slots::new(3, 2, Duration::from_millis(50)));
        let server = Server { router: router_for(state.clone()), state };
        let (alice, tokens) = server.uploader("alice").await;
        let content = data(10, 1);
        let upload = upload_id(&server.create(&tokens.access, &content).await);

        // Alice's own two slots are taken.
        let held = [
            server.state.chunk_slots().acquire(alice).await.unwrap(),
            server.state.chunk_slots().acquire(alice).await.unwrap(),
        ];
        let reply = server.chunk(&tokens.access, &upload, 0, &content).send().await;
        reply.assert_error(StatusCode::SERVICE_UNAVAILABLE, "uploads.busy");
        assert_eq!(header(&reply, "retry-after"), Some("1"));
        assert_tus(&reply);
        drop(held);

        // Every slot of the replica is taken by others.
        let others: Vec<_> = slots_of_others(&server, 3).await;
        let reply = server.chunk(&tokens.access, &upload, 0, &content).send().await;
        reply.assert_error(StatusCode::SERVICE_UNAVAILABLE, "uploads.busy");
        drop(others);

        let reply = server.chunk(&tokens.access, &upload, 0, &content).send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
    }
}

/// `n` slots of the replica, each held by another user.
async fn slots_of_others(server: &Server, n: usize) -> Vec<crate::slots::Slot> {
    let mut slots = Vec::new();
    for _ in 0..n {
        slots.push(
            server
                .state
                .chunk_slots()
                .acquire(Uuid::new_v4())
                .await
                .unwrap(),
        );
    }
    slots
}

// ---------------------------------------------------------------------------------------------------------------
// Who may call

db_test! {
    async fn another_users_upload_and_a_malformed_id_are_not_found(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, alice) = server.uploader("alice").await;
        let (_, bob) = server.uploader("bob").await;
        let content = data(10, 1);
        let upload = upload_id(&server.create(&alice.access, &content).await);

        for id in [upload.as_str(), "not-a-uuid", "00000000-0000-0000-0000-000000000000"] {
            let reply = server.chunk(&bob.access, id, 0, &content).send().await;
            reply.assert_error(StatusCode::NOT_FOUND, "not_found");
            assert_tus(&reply);
            let reply = server.complete_call(&bob.access, id).send().await;
            reply.assert_error(StatusCode::NOT_FOUND, "not_found");
            let reply = server.head_call(&bob.access, id).send().await;
            assert_eq!(reply.status, StatusCode::NOT_FOUND);
        }
        // Bob's create of the same file is his own upload.
        assert_ne!(upload_id(&server.create(&bob.access, &content).await), upload);
        assert_eq!(server.upload_row(&upload).await.received_size, 0);
    }
}

db_test! {
    async fn every_route_needs_a_device_that_may_upload(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens) = server.uploader("alice").await;
        let content = data(10, 1);
        let upload = upload_id(&server.create(&tokens.access, &content).await);
        sqlx::query("UPDATE devices SET can_upload = false WHERE id = $1")
            .bind(tokens.device)
            .execute(server.pool())
            .await
            .unwrap();

        let calls = [
            server.create_call(&tokens.access, &sha(b"y"), 1),
            server.chunk(&tokens.access, &upload, 0, &content),
            server.head_call(&tokens.access, &upload),
            server.complete_call(&tokens.access, &upload),
            server.post(CHECK, json!({ "hashes": [] })).bearer(&tokens.access),
        ];
        for call in calls {
            let reply = call.send().await;
            assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.json);
            if !reply.json.is_null() {
                assert_eq!(reply.code(), "devices.upload_not_allowed");
            }
        }
        // The flag is read at each request: allowed again at once.
        sqlx::query("UPDATE devices SET can_upload = true WHERE id = $1")
            .bind(tokens.device)
            .execute(server.pool())
            .await
            .unwrap();
        let reply = server.chunk(&tokens.access, &upload, 0, &content).send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
    }
}

db_test! {
    async fn a_session_cookie_is_not_enough_and_a_bearer_needs_no_csrf_header(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let tokens = server.pair(&cookie, None).await;
        let content = data(10, 1);
        let upload = upload_id(&server.create(&tokens.access, &content).await);

        let calls: Vec<Call> = vec![
            server.post(UPLOADS, json!({ "sha256": sha(b"y"), "size": 1 })),
            server
                .call(Method::PATCH, &upload_uri(&upload))
                .header("upload-offset", "0")
                .raw_body_as(Body::from(content.clone()), Some(UPLOAD_CONTENT_TYPE)),
            server.call(Method::HEAD, &upload_uri(&upload)),
            server.call(Method::POST, &format!("{}/complete", upload_uri(&upload))),
            server.post(CHECK, json!({ "hashes": [] })),
        ];
        for call in calls {
            // With the Origin and the CSRF header, so the CSRF check passes: the cookie alone is not a device.
            let reply = call.session(&cookie).send().await;
            assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.json);
        }

        // The bearer calls of these tests send no Origin and no CSRF header: the bearer group exempts them.
        let reply = server.chunk(&tokens.access, &upload, 0, &content).send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        let reply = server.post(CHECK, json!({ "hashes": [] })).bearer(&tokens.access).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// blobs:check

db_test! {
    async fn blobs_check_names_the_missing_hashes_once_in_order(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, alice) = server.uploader("alice").await;
        let (_, bob) = server.uploader("bob").await;
        let stored = data(10, 1);
        let blob = server.upload_all(&alice.access, &stored).await;
        let bobs = data(10, 2);
        server.upload_all(&bob.access, &bobs).await;
        let (m1, m2) = (sha(b"m1"), sha(b"m2"));

        let reply = server
            .post(CHECK, json!({ "hashes": [m2, sha(&stored), m1, sha(&bobs), m2] }))
            .bearer(&alice.access)
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        // Bob's blob is not Alice's.
        assert_eq!(reply.json, json!({ "missing": [m2, m1, sha(&bobs)] }));

        // A blob that a client is told about gets a fresh `unreferenced_since`.
        sqlx::query("UPDATE blobs SET unreferenced_since = now() - interval '23 hours' WHERE id = $1")
            .bind(blob)
            .execute(server.pool())
            .await
            .unwrap();
        let reply = server.post(CHECK, json!({ "hashes": [sha(&stored)] })).bearer(&alice.access).send().await;
        assert_eq!(reply.json, json!({ "missing": [] }));
        let since = server.blob_row(blob).await.unreferenced_since.unwrap();
        assert!(OffsetDateTime::now_utc() - since < time::Duration::minutes(1), "{since}");
        // One that something references keeps NULL.
        sqlx::query("UPDATE blobs SET unreferenced_since = NULL WHERE id = $1")
            .bind(blob)
            .execute(server.pool())
            .await
            .unwrap();
        server.post(CHECK, json!({ "hashes": [sha(&stored)] })).bearer(&alice.access).send().await;
        assert_eq!(server.blob_row(blob).await.unreferenced_since, None);

        let reply = server.post(CHECK, json!({ "hashes": [] })).bearer(&alice.access).send().await;
        assert_eq!(reply.json, json!({ "missing": [] }));
    }
}

db_test! {
    async fn blobs_check_takes_at_most_a_thousand_valid_hashes(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens) = server.uploader("alice").await;
        let hashes: Vec<Value> = (0..1000).map(|i| json!(sha(&i.to_string().into_bytes()))).collect();
        let reply = server.post(CHECK, json!({ "hashes": hashes })).bearer(&tokens.access).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json["missing"].as_array().unwrap().len(), 1000);

        let mut more = hashes.clone();
        more.push(json!(sha(b"one more")));
        let reply = server.post(CHECK, json!({ "hashes": more })).bearer(&tokens.access).send().await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
        assert_eq!(reply.json["details"], json!({ "hashes": "validation.out_of_range" }));

        let reply = server
            .post(CHECK, json!({ "hashes": [sha(b"a"), sha(b"b").to_uppercase()] }))
            .bearer(&tokens.access)
            .send()
            .await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
        assert_eq!(reply.json["details"], json!({ "hashes": "validation.sha256_invalid" }));
        // Not an upload route: no tus header.
        assert_eq!(header(&reply, "tus-resumable"), None);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The security review (ADR 0066): free space, ambiguous commits, uncancellable writes

db_test! {
    async fn the_free_space_check_counts_the_open_uploads_of_every_user(pool: PgPool) {
        let mut config = upload_config();
        config.min_free_bytes = 1;
        let server = Server::with(pool, config, hasher(4));
        let (_, alice) = server.uploader("alice").await;
        let (bob, _) = server.uploader("bob").await;
        let reply = server.create(&alice.access, &data(10, 1)).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);

        // Bob's open upload still has to come and is larger than any volume: no room for Alice's next one.
        let bobs = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO upload_sessions (id, user_id, device_id, expected_size, expected_sha256, received_size,
                                          hash_state, status, expires_at, created_at)
             VALUES ($1, $2, (SELECT id FROM devices WHERE user_id = $2 LIMIT 1), $3, repeat('b', 64), 0, '\\x00',
                     'open', now() + interval '1 hour', now())",
        )
        .bind(bobs)
        .bind(bob)
        .bind((1_i64 << 53) - 1)
        .execute(server.pool())
        .await
        .unwrap();
        let reply = server.create(&alice.access, &data(10, 2)).await;
        reply.assert_error(StatusCode::SERVICE_UNAVAILABLE, "storage.disk_full");

        // Only the bytes still to come count, and only of open uploads that have not expired.
        sqlx::query("UPDATE upload_sessions SET received_size = expected_size - 1 WHERE id = $1")
            .bind(bobs)
            .execute(server.pool())
            .await
            .unwrap();
        let reply = server.create(&alice.access, &data(10, 2)).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        sqlx::query("UPDATE upload_sessions SET received_size = 0, expires_at = now() - interval '1 hour' WHERE id = $1")
            .bind(bobs)
            .execute(server.pool())
            .await
            .unwrap();
        let reply = server.create(&alice.access, &data(10, 3)).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
    }
}

db_test! {
    async fn a_patch_at_offset_0_makes_a_missing_temp_file(pool: PgPool) {
        // A create whose commit failed ambiguously keeps its temp file, but a row without a file must still work.
        let server = Server::uploads(pool);
        let (_, tokens) = server.uploader("alice").await;
        let content = data(100, 1);
        let upload = upload_id(&server.create(&tokens.access, &content).await);
        assert!(server.state.blobs().delete_temp(upload.parse().unwrap()).await.unwrap());

        let reply = server.chunk(&tokens.access, &upload, 0, &content).send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        let row = server.upload_row(&upload).await;
        assert_eq!(row.status, "completed");
        assert_eq!(server.blob_content(row.blob_id.unwrap()).await, content);
    }
}

db_test! {
    async fn a_patch_past_offset_0_without_a_temp_file_is_an_error(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens) = server.uploader("alice").await;
        let content = data(100, 1);
        let upload = upload_id(&server.create(&tokens.access, &content).await);
        let reply = server.chunk(&tokens.access, &upload, 0, &content[..50]).send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        assert!(server.state.blobs().delete_temp(upload.parse().unwrap()).await.unwrap());

        let reply = tokio::time::timeout(
            Duration::from_secs(10),
            server.chunk(&tokens.access, &upload, 50, &content[50..]).send(),
        )
        .await
        .expect("an answer, not a hang");
        reply.assert_error(StatusCode::INTERNAL_SERVER_ERROR, "internal");
        let row = server.upload_row(&upload).await;
        assert_eq!((row.status.as_str(), row.received_size), ("open", 50));
        assert!(server.temp_files().await.is_empty(), "nothing is made at a later offset");
    }
}

impl Server {
    /// Makes the open upload look as if every byte of `content` had arrived (the stored offset and hash state), with
    /// the temp file holding `on_disk`: the state a stale write leaves when it cuts the file after a later chunk.
    async fn fake_received(&self, upload: &str, content: &[u8], on_disk: &[u8]) {
        let state =
            crate::uploads::update_hash_state(&crate::uploads::new_hash_state(), content).unwrap();
        sqlx::query(
            "UPDATE upload_sessions SET received_size = $2, hash_state = $3 WHERE id = $1::uuid",
        )
        .bind(upload)
        .bind(content.len() as i64)
        .bind(state)
        .execute(self.pool())
        .await
        .unwrap();
        let id: Uuid = upload.parse().unwrap();
        self.state.blobs().delete_temp(id).await.unwrap();
        self.state
            .blobs()
            .write_temp(id, 0, bytes::Bytes::copy_from_slice(on_disk))
            .await
            .unwrap();
    }
}

db_test! {
    async fn completion_fails_an_upload_whose_temp_file_has_the_wrong_length(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, tokens) = server.uploader("alice").await;
        let content = data(100, 1);

        // Cut short behind the server's back: the hash state is right, the file is not.
        let upload = upload_id(&server.create(&tokens.access, &content).await);
        server.chunk(&tokens.access, &upload, 0, &content[..50]).send().await;
        server.fake_received(&upload, &content, &content[..60]).await;
        let reply = server.complete_call(&tokens.access, &upload).send().await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "uploads.hash_mismatch");
        assert_eq!(server.upload_row(&upload).await.status, "failed");
        assert!(server.temp_files().await.is_empty());
        assert_eq!(server.count("SELECT count(*) FROM blobs").await, 0);

        // Longer is wrong too; the right length completes.
        let upload = upload_id(&server.create(&tokens.access, &content).await);
        let mut longer = content.clone();
        longer.push(0);
        server.fake_received(&upload, &content, &longer).await;
        let reply = server.complete_call(&tokens.access, &upload).send().await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "uploads.hash_mismatch");
        let upload = upload_id(&server.create(&tokens.access, &content).await);
        server.fake_received(&upload, &content, &content).await;
        let reply = server.complete_call(&tokens.access, &upload).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(server.upload_row(&upload).await.status, "completed");
    }
}

/// A blob store whose temp writes take `delay`: a request can be dropped in the middle of one.
struct SlowWrites {
    inner: LocalBlobStore,
    delay: Duration,
}

impl crate::BlobStore for SlowWrites {
    fn create_temp(&self, upload_id: Uuid) -> BoxFuture<'_, io::Result<()>> {
        self.inner.create_temp(upload_id)
    }

    fn write_temp(
        &self,
        upload_id: Uuid,
        offset: u64,
        bytes: bytes::Bytes,
    ) -> BoxFuture<'_, io::Result<()>> {
        Box::pin(async move {
            tokio::time::sleep(self.delay).await;
            self.inner.write_temp(upload_id, offset, bytes).await
        })
    }

    fn temp_len(&self, upload_id: Uuid) -> BoxFuture<'_, io::Result<u64>> {
        self.inner.temp_len(upload_id)
    }

    fn read_temp(&self, upload_id: Uuid) -> BoxFuture<'_, io::Result<Vec<u8>>> {
        self.inner.read_temp(upload_id)
    }

    fn promote(&self, upload_id: Uuid, storage_key: Uuid) -> BoxFuture<'_, io::Result<()>> {
        self.inner.promote(upload_id, storage_key)
    }

    fn open_blob(
        &self,
        storage_key: Uuid,
        start: u64,
        len: Option<u64>,
    ) -> BoxFuture<'_, io::Result<BlobRead>> {
        self.inner.open_blob(storage_key, start, len)
    }

    fn delete_blob(&self, storage_key: Uuid) -> BoxFuture<'_, io::Result<bool>> {
        self.inner.delete_blob(storage_key)
    }

    fn delete_temp(&self, upload_id: Uuid) -> BoxFuture<'_, io::Result<bool>> {
        self.inner.delete_temp(upload_id)
    }

    fn list_blobs(&self) -> BoxFuture<'_, io::Result<Vec<StoredFile>>> {
        self.inner.list_blobs()
    }

    fn list_temps(&self) -> BoxFuture<'_, io::Result<Vec<StoredFile>>> {
        self.inner.list_temps()
    }

    fn space(&self) -> BoxFuture<'_, io::Result<VolumeSpace>> {
        self.inner.space()
    }
}

db_test! {
    async fn a_dropped_patch_still_finishes_its_locked_write(pool: PgPool) {
        let inner = LocalBlobStore::temp();
        let mut config = upload_config();
        config.data_dir = inner.data_dir().to_owned();
        let blobs = SlowWrites { inner, delay: Duration::from_millis(500) };
        let state = AppState::new(pool, config, hasher(4), NoAssets, Arc::new(blobs));
        let server = Server { router: router_for(state.clone()), state };
        let (_, tokens) = server.uploader("alice").await;
        let content = data(100, 1);
        let upload = upload_id(&server.create(&tokens.access, &content).await);

        // The request goes away while its chunk is being written (the 30 s limit, or a disconnect).
        let dropped = tokio::time::timeout(
            Duration::from_millis(100),
            server.chunk(&tokens.access, &upload, 0, &content[..50]).send(),
        )
        .await;
        assert!(dropped.is_err(), "the request was dropped mid-write");
        // The spawned task keeps the row lock to its end: the write, the hash state and the commit all happen.
        let start = std::time::Instant::now();
        loop {
            if server.upload_row(&upload).await.received_size == 50 {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "the write did not finish");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(server.state.blobs().read_temp(upload.parse().unwrap()).await.unwrap(), &content[..50]);
        let reply = server.chunk(&tokens.access, &upload, 50, &content[50..]).send().await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.json);
        let row = server.upload_row(&upload).await;
        assert_eq!(row.status, "completed");
        assert_eq!(server.blob_content(row.blob_id.unwrap()).await, content);
    }
}
