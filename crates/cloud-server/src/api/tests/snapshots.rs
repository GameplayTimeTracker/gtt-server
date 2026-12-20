//! The snapshot commit, the snapshot list and the manifest ([ADR 0060], [ADR 0062]).
//!
//! [ADR 0060]: ../../../../../docs/decisions/0060-save-storage-routes-limits-timeouts-and-error-codes.md
//! [ADR 0062]: ../../../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md

use std::{
    pin::Pin,
    task::{Context, Poll},
    time::{Duration, Instant},
};

use axum::{body::Body, http::StatusCode};
use bytes::Bytes;
use protocol::{MANIFEST_MAX_FILES, SNAPSHOT_PATH_MAX_BYTES};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    NoAssets, Reply, Server, hasher,
    pairing::Tokens,
    router_for,
    uploads::{data, sha, upload_config},
};
use crate::{
    api::storage::SNAPSHOT_ENTRY_QUOTA_BYTES,
    hardening::SNAPSHOT_COMMIT_LIMIT,
    slots::Slots,
    testing::{db_test, state_with_config},
};

const MTIME: &str = "2024-05-01T08:00:00.000Z";

fn snapshots_uri(user_game: impl std::fmt::Display) -> String {
    format!("/api/v1/user-games/{user_game}/snapshots")
}

fn manifest_uri(snapshot: impl std::fmt::Display) -> String {
    format!("/api/v1/snapshots/{snapshot}")
}

/// One manifest file for `content`.
pub(super) fn file(path: &str, content: &[u8]) -> Value {
    json!({ "path": path, "sha256": sha(content), "size": content.len(), "mtime": MTIME })
}

pub(super) fn body(key: Uuid, created_at: &str, files: Vec<Value>) -> Value {
    json!({ "client_snapshot_id": key, "created_at": created_at, "trigger": "auto", "files": files })
}

pub(super) fn id_of(reply: &Reply) -> Uuid {
    reply.json["id"].as_str().unwrap().parse().unwrap()
}

impl Server {
    /// A new unidentified user game, mapped by this device.
    pub(super) async fn new_user_game(&self, access: &str, name: &str) -> Uuid {
        let reply = self
            .post(
                &format!("/api/v1/devices/me/games/{}:map", Uuid::now_v7()),
                json!({ "unidentified": true, "name": name }),
            )
            .bearer(access)
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        reply.json["user_game"]["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    }

    pub(super) async fn commit(&self, access: &str, user_game: Uuid, body: Value) -> Reply {
        self.post(&snapshots_uri(user_game), body)
            .bearer(access)
            .send()
            .await
    }

    /// Commits and checks the `201`; returns the snapshot ID.
    pub(super) async fn commit_new(
        &self,
        access: &str,
        user_game: Uuid,
        created_at: &str,
        files: Vec<Value>,
    ) -> Uuid {
        let reply = self
            .commit(access, user_game, body(Uuid::now_v7(), created_at, files))
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        id_of(&reply)
    }

    pub(super) async fn set_device_flag(&self, device: Uuid, column: &str, value: bool) {
        let sql = match column {
            "can_upload" => "UPDATE devices SET can_upload = $2 WHERE id = $1",
            _ => "UPDATE devices SET can_download = $2 WHERE id = $1",
        };
        sqlx::query(sql)
            .bind(device)
            .bind(value)
            .execute(self.pool())
            .await
            .unwrap();
    }

    pub(super) async fn trash(&self, snapshot: Uuid) {
        sqlx::query("UPDATE save_snapshots SET deleted_at = now() WHERE id = $1")
            .bind(snapshot)
            .execute(self.pool())
            .await
            .unwrap();
    }

    /// Alice with a device, a cookie and a user game.
    pub(super) async fn alice_game(&self) -> (Uuid, String, Tokens, Uuid) {
        let (alice, cookie) = self.logged_in("alice@example.com", "alice").await;
        let tokens = self.pair(&cookie, None).await;
        let game = self.new_user_game(&tokens.access, "Hades").await;
        (alice, cookie, tokens, game)
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Commit

db_test! {
    async fn a_commit_stores_the_snapshot_and_a_retry_answers_it(pool: PgPool) {
        let server = Server::uploads(pool);
        let (alice, _, tokens, game) = server.alice_game().await;
        let (one, two) = (data(100, 1), data(250, 2));
        let blob_one = server.upload_all(&tokens.access, &one).await;
        let blob_two = server.upload_all(&tokens.access, &two).await;
        assert!(server.blob_row(blob_one).await.unreferenced_since.is_some());

        let key = Uuid::now_v7();
        let request = body(
            key,
            "2024-06-01T10:00:00Z",
            vec![file("slot1.sav", &one), file("dir/slot2.sav", &two), file("dir/copy.sav", &one)],
        );
        let reply = server.commit(&tokens.access, game, request.clone()).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        let id = id_of(&reply);
        assert_eq!(id.get_version_num(), 7);
        let device_name: String = sqlx::query_scalar("SELECT name FROM devices WHERE id = $1")
            .bind(tokens.device)
            .fetch_one(server.pool())
            .await
            .unwrap();
        let snapshot = &reply.json;
        assert_eq!(snapshot["user_game_id"], json!(game));
        assert_eq!(snapshot["device_id"], json!(tokens.device));
        assert_eq!(snapshot["device_name"], json!(device_name));
        assert_eq!(snapshot["trigger"], "auto");
        assert_eq!(snapshot["file_count"], 3);
        assert_eq!(snapshot["total_size"], 450);
        assert_eq!(snapshot["created_at"], "2024-06-01T10:00:00.000Z");
        assert!(snapshot["uploaded_at"].is_string());
        assert_eq!(snapshot["deleted_at"], Value::Null);
        assert_eq!(snapshot["kept"], false);

        // The blobs are referenced now; the entries name them.
        for blob in [blob_one, blob_two] {
            assert_eq!(server.blob_row(blob).await.unreferenced_since, None);
        }
        let entries: Vec<(String, Uuid)> = sqlx::query_as(
            "SELECT path, blob_id FROM save_snapshot_entries WHERE snapshot_id = $1 ORDER BY path",
        )
        .bind(id)
        .fetch_all(server.pool())
        .await
        .unwrap();
        assert_eq!(
            entries,
            [
                ("dir/copy.sav".to_owned(), blob_one),
                ("dir/slot2.sav".to_owned(), blob_two),
                ("slot1.sav".to_owned(), blob_one),
            ]
        );
        let row: (Uuid, String) =
            sqlx::query_as("SELECT user_id, trigger FROM save_snapshots WHERE id = $1")
                .bind(id)
                .fetch_one(server.pool())
                .await
                .unwrap();
        assert_eq!(row, (alice, "auto".to_owned()));

        // A retry answers the stored snapshot with 200.
        let retry = server.commit(&tokens.access, game, request.clone()).await;
        assert_eq!(retry.status, StatusCode::OK, "{}", retry.json);
        assert_eq!(retry.json, reply.json);

        // Also once it is in the trash.
        server.trash(id).await;
        let retry = server.commit(&tokens.access, game, request.clone()).await;
        assert_eq!(retry.status, StatusCode::OK, "{}", retry.json);
        assert_eq!(id_of(&retry), id);
        assert!(retry.json["deleted_at"].is_string(), "{}", retry.json);

        // The key is per device: under another user game of the user, the stored snapshot is answered as it is.
        let other = server.new_user_game(&tokens.access, "Celeste").await;
        let retry = server.commit(&tokens.access, other, request).await;
        assert_eq!(retry.status, StatusCode::OK, "{}", retry.json);
        assert_eq!(id_of(&retry), id);
        assert_eq!(retry.json["user_game_id"], json!(game));
        assert_eq!(server.count("SELECT count(*) FROM save_snapshots").await, 1);
    }
}

db_test! {
    async fn an_empty_manifest_is_a_valid_snapshot(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, cookie, tokens, game) = server.alice_game().await;
        let reply = server.commit(&tokens.access, game, body(Uuid::now_v7(), "2024-06-01T10:00:00Z", vec![])).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        assert_eq!((reply.json["file_count"].clone(), reply.json["total_size"].clone()), (json!(0), json!(0)));

        let manifest = server.get(&manifest_uri(id_of(&reply))).session(&cookie).send().await;
        assert_eq!(manifest.status, StatusCode::OK, "{}", manifest.json);
        assert_eq!(manifest.json["files"], json!([]));
        assert_eq!(manifest.json["snapshot"], reply.json);
    }
}

db_test! {
    async fn missing_blobs_are_listed_once_in_manifest_order_and_another_users_blob_is_missing(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, _, tokens, game) = server.alice_game().await;
        let (_, bob) = server.uploader("bob").await;
        let (have, gone_one, gone_two, bobs) = (data(10, 1), data(20, 2), data(30, 3), data(40, 4));
        let blob = server.upload_all(&tokens.access, &have).await;
        server.upload_all(&bob.access, &bobs).await;

        let reply = server
            .commit(
                &tokens.access,
                game,
                body(
                    Uuid::now_v7(),
                    "2024-06-01T10:00:00Z",
                    vec![
                        file("a", &have),
                        file("b", &gone_two),
                        file("c", &bobs),
                        file("d", &gone_one),
                        file("e", &gone_two),
                    ],
                ),
            )
            .await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "snapshots.missing_blobs");
        assert_eq!(reply.json["details"], json!({ "missing": [sha(&gone_two), sha(&bobs), sha(&gone_one)] }));
        assert_eq!(server.count("SELECT count(*) FROM save_snapshots").await, 0);
        // Nothing was written: the blob is still unreferenced.
        assert!(server.blob_row(blob).await.unreferenced_since.is_some());
    }
}

db_test! {
    async fn a_size_other_than_the_blobs_is_a_size_mismatch(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, _, tokens, game) = server.alice_game().await;
        let content = data(64, 1);
        server.upload_all(&tokens.access, &content).await;
        let mut wrong = file("b", &content);
        wrong["size"] = json!(65);
        let reply = server
            .commit(
                &tokens.access,
                game,
                body(Uuid::now_v7(), "2024-06-01T10:00:00Z", vec![file("a", &content), wrong, file("c", &content)]),
            )
            .await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "snapshots.invalid_manifest");
        assert_eq!(reply.json["details"], json!({ "reason": "size_mismatch", "index": 1 }));
        assert_eq!(server.count("SELECT count(*) FROM save_snapshots").await, 0);
    }
}

db_test! {
    async fn every_manifest_problem_is_reported_through_the_route(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, _, tokens, game) = server.alice_game().await;
        let content = data(8, 1);
        server.upload_all(&tokens.access, &content).await;
        let at = "2024-06-01T10:00:00Z";
        let future = (time::OffsetDateTime::now_utc() + time::Duration::minutes(10))
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();

        let cases = [
            (body(Uuid::now_v7(), at, vec![file("ok", &content), file("a/../b", &content)]), json!({ "reason": "path_invalid", "index": 1 })),
            (body(Uuid::now_v7(), at, vec![file("CON.txt", &content)]), json!({ "reason": "path_invalid", "index": 0 })),
            (body(Uuid::now_v7(), at, vec![file("ok", &content), file("save?.dat", &content)]), json!({ "reason": "path_invalid", "index": 1 })),
            (body(Uuid::now_v7(), at, vec![file("ok", &content), file("a/COM0.sav", &content)]), json!({ "reason": "path_invalid", "index": 1 })),
            (body(Uuid::now_v7(), at, vec![file("x", &content), file("Save", &content), file("save", &content)]), json!({ "reason": "path_conflict", "index": 2 })),
            (body(Uuid::now_v7(), at, vec![file("save", &content), file("save/slot1", &content)]), json!({ "reason": "path_conflict", "index": 1 })),
            (body(Uuid::now_v7(), &future, vec![file("a", &content)]), json!({ "reason": "created_at_in_future" })),
            (body(Uuid::now_v7(), "1999-12-31T23:59:59.999Z", vec![file("a", &content)]), json!({ "reason": "created_at_too_old" })),
        ];
        for (request, details) in cases {
            let reply = server.commit(&tokens.access, game, request).await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "snapshots.invalid_manifest");
            assert_eq!(reply.json["details"], details);
        }

        // One file more than the limit, of a hash the user does not even have: the count comes first. About 14 MiB.
        let tiny = json!({ "sha256": "0".repeat(64), "size": 1, "mtime": MTIME });
        let files: Vec<Value> = (0..=MANIFEST_MAX_FILES)
            .map(|i| {
                let mut f = tiny.clone();
                f["path"] = json!(format!("f{i}"));
                f
            })
            .collect();
        let reply = server.commit(&tokens.access, game, body(Uuid::now_v7(), at, files)).await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "snapshots.invalid_manifest");
        assert_eq!(reply.json["details"], json!({ "reason": "too_many_files" }));

        // A hash that is not 64 lower-case hex digits, and a wrong shape.
        let mut bad = file("a", &content);
        bad["sha256"] = json!("A".repeat(64));
        let reply = server.commit(&tokens.access, game, body(Uuid::now_v7(), at, vec![bad])).await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
        assert_eq!(reply.json["details"], json!({ "files": "validation.sha256_invalid" }));
        let mut extra = body(Uuid::now_v7(), at, vec![]);
        extra["device_id"] = json!(Uuid::now_v7());
        let reply = server.commit(&tokens.access, game, extra).await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
        assert_eq!(reply.json["details"], json!({ "body": "validation.invalid_body" }));

        assert_eq!(server.count("SELECT count(*) FROM save_snapshots").await, 0);
    }
}

db_test! {
    async fn the_commit_needs_a_live_user_game_of_the_caller_and_a_device_that_may_upload(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, cookie, tokens, game) = server.alice_game().await;
        let (_, bob) = server.uploader("bob").await;
        let bobs_game = server.new_user_game(&bob.access, "Celeste").await;
        let request = || body(Uuid::now_v7(), "2024-06-01T10:00:00Z", vec![]);

        // Another user's user game, an unknown one and a malformed ID.
        let reply = server.commit(&tokens.access, bobs_game, request()).await;
        reply.assert_error(StatusCode::NOT_FOUND, "not_found");
        let reply = server.commit(&tokens.access, Uuid::now_v7(), request()).await;
        reply.assert_error(StatusCode::NOT_FOUND, "not_found");
        let reply = server.post(&snapshots_uri("not-a-uuid"), request()).bearer(&tokens.access).send().await;
        reply.assert_error(StatusCode::NOT_FOUND, "not_found");

        // A deleted user game.
        let deleted = server.new_user_game(&tokens.access, "Old").await;
        sqlx::query("UPDATE user_games SET deleted_at = now() WHERE id = $1")
            .bind(deleted)
            .execute(server.pool())
            .await
            .unwrap();
        let reply = server.commit(&tokens.access, deleted, request()).await;
        reply.assert_error(StatusCode::NOT_FOUND, "not_found");

        // The cookie is not enough: the commit takes only a device.
        let reply = server.post(&snapshots_uri(game), request()).session(&cookie).send().await;
        reply.assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");

        // A device without `can_upload`.
        server.set_device_flag(tokens.device, "can_upload", false).await;
        let reply = server.commit(&tokens.access, game, request()).await;
        reply.assert_error(StatusCode::FORBIDDEN, "devices.upload_not_allowed");
        assert_eq!(server.count("SELECT count(*) FROM save_snapshots").await, 0);
    }
}

db_test! {
    async fn a_body_over_16_mib_is_too_large(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, _, tokens, game) = server.alice_game().await;
        let over = vec![b' '; SNAPSHOT_COMMIT_LIMIT + 1];
        // With a Content-Length (refused before the handler), and streamed.
        let reply = server
            .post(&snapshots_uri(game), json!({}))
            .bearer(&tokens.access)
            .header("content-length", &over.len().to_string())
            .raw_body(Body::from(over.clone()))
            .send()
            .await;
        reply.assert_error(StatusCode::PAYLOAD_TOO_LARGE, "request.too_large");
        let reply = server
            .post(&snapshots_uri(game), json!({}))
            .bearer(&tokens.access)
            .raw_body(Body::from(over))
            .send()
            .await;
        reply.assert_error(StatusCode::PAYLOAD_TOO_LARGE, "request.too_large");
    }
}

db_test! {
    async fn a_large_manifest_commits_and_reads_back_in_time(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, cookie, tokens, game) = server.alice_game().await;
        let contents = [data(10, 1), data(20, 2), data(30, 3)];
        for content in &contents {
            server.upload_all(&tokens.access, content).await;
        }
        const FILES: usize = 20_000;
        let files: Vec<Value> = (0..FILES)
            .map(|i| file(&format!("saves/slot{i:05}.sav"), &contents[i % 3]))
            .collect();

        let start = Instant::now();
        let reply = server.commit(&tokens.access, game, body(Uuid::now_v7(), "2024-06-01T10:00:00Z", files)).await;
        let commit_time = start.elapsed();
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        assert_eq!(reply.json["file_count"], FILES);
        assert_eq!(reply.json["total_size"], (0..FILES).map(|i| [10, 20, 30][i % 3]).sum::<usize>());

        let start = Instant::now();
        let manifest = server.get(&manifest_uri(id_of(&reply))).session(&cookie).send().await;
        let read_time = start.elapsed();
        assert_eq!(manifest.status, StatusCode::OK);
        let listed = manifest.json["files"].as_array().unwrap();
        assert_eq!(listed.len(), FILES);
        assert_eq!(listed[0]["path"], "saves/slot00000.sav");
        assert_eq!(listed[FILES - 1]["path"], format!("saves/slot{:05}.sav", FILES - 1));
        eprintln!("{FILES} files: commit {commit_time:?}, manifest {read_time:?}");
        // Generous for a debug build on a busy machine; a regression to one insert per row takes far longer.
        assert!(commit_time < Duration::from_secs(20), "{commit_time:?}");
        assert!(read_time < Duration::from_secs(20), "{read_time:?}");
    }
}

db_test! {
    async fn two_commits_of_the_same_key_at_once_store_one_snapshot(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, _, tokens, game) = server.alice_game().await;
        let content = data(32, 1);
        server.upload_all(&tokens.access, &content).await;
        let request = body(Uuid::now_v7(), "2024-06-01T10:00:00Z", vec![file("a", &content)]);
        let empty = body(Uuid::now_v7(), "2024-06-01T10:00:00Z", vec![]);

        // With a blob (the second waits on the blob lock) and without (it waits on the unique key).
        for request in [request, empty] {
            let (first, second) = tokio::join!(
                server.commit(&tokens.access, game, request.clone()),
                server.commit(&tokens.access, game, request.clone()),
            );
            let mut statuses = [first.status, second.status];
            statuses.sort();
            assert_eq!(statuses, [StatusCode::OK, StatusCode::CREATED], "{} {}", first.json, second.json);
            assert_eq!(id_of(&first), id_of(&second));
        }
        assert_eq!(server.count("SELECT count(*) FROM save_snapshots").await, 2);
        assert_eq!(server.count("SELECT count(*) FROM save_snapshot_entries").await, 1);
    }
}

/// A body that never sends anything: a handler that reads it before it takes its slot would hang.
struct Silent;

impl http_body::Body for Silent {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        Poll::Pending
    }
}

db_test! {
    async fn a_commit_without_a_slot_is_busy_before_its_body_is_read(pool: PgPool) {
        let state = state_with_config(pool, upload_config(), hasher(4), NoAssets)
            .with_commit_slots(Slots::new(3, 1, Duration::from_millis(50)));
        let server = Server { router: router_for(state.clone()), state };
        let (alice, _, tokens, game) = server.alice_game().await;
        let held = server.state.commit_slots().acquire(alice).await.unwrap();

        // The body never comes: the answer must not wait for it.
        let reply = tokio::time::timeout(
            Duration::from_secs(5),
            server.post(&snapshots_uri(game), json!({})).bearer(&tokens.access).raw_body(Body::new(Silent)).send(),
        )
        .await
        .expect("the slot is taken before the body is read");
        reply.assert_error(StatusCode::SERVICE_UNAVAILABLE, "snapshots.busy");
        assert_eq!(reply.headers.get("retry-after").unwrap(), "1");

        // Another user has slots of their own; the user's slot comes back when it is dropped.
        drop(held);
        let reply = server.commit(&tokens.access, game, body(Uuid::now_v7(), "2024-06-01T10:00:00Z", vec![])).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
    }
}

db_test! {
    async fn the_review_worst_case_manifest_is_answered_quickly(pool: PgPool) {
        // ADR 0066 § H1: deep paths of single-letter folders, as many as fit in 16 MiB (about 14 400). Valid paths,
        // but the blob was never uploaded.
        let server = Server::uploads(pool);
        let (_, _, tokens, game) = server.alice_game().await;
        let content = data(10, 1);
        let mut files: Vec<Value> = (0..14_400)
            .map(|i| {
                let path = format!("{i:06}{}", "/a".repeat((SNAPSHOT_PATH_MAX_BYTES - 6) / 2));
                assert_eq!(path.len(), SNAPSHOT_PATH_MAX_BYTES);
                json!({ "path": path, "sha256": sha(&content), "size": 10, "mtime": MTIME })
            })
            .collect();
        let mut request = body(Uuid::now_v7(), "2024-06-01T10:00:00Z", files.clone());
        while serde_json::to_vec(&request).unwrap().len() > SNAPSHOT_COMMIT_LIMIT {
            files.truncate(files.len() - 100);
            request = body(Uuid::now_v7(), "2024-06-01T10:00:00Z", files.clone());
        }
        assert!(files.len() >= 14_000, "{}", files.len());

        let start = Instant::now();
        let reply = server.commit(&tokens.access, game, request).await;
        let elapsed = start.elapsed();
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "snapshots.missing_blobs");
        assert_eq!(reply.json["details"]["missing"], json!([sha(&content)]));
        eprintln!("{} deep paths answered in {elapsed:?}", files.len());
        // Generous for a debug build on a busy machine; the old check took about 13 s in a release build.
        assert!(elapsed < Duration::from_secs(20), "{elapsed:?}");
    }
}

db_test! {
    async fn each_snapshot_entry_counts_against_the_quota(pool: PgPool) {
        let server = Server::uploads(pool);
        let (alice, _, tokens, game) = server.alice_game().await;
        let content = data(10, 1);
        server.upload_all(&tokens.access, &content).await;
        // Room for the blob and two entries.
        let quota = 10 + 2 * SNAPSHOT_ENTRY_QUOTA_BYTES;
        server.set_quota(alice, Some(quota)).await;

        let first = body(
            Uuid::now_v7(),
            "2024-06-01T10:00:00Z",
            vec![file("a.sav", &content), file("b.sav", &content)],
        );
        let reply = server.commit(&tokens.access, game, first.clone()).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);

        // One more entry goes over the quota, though it needs no new blob.
        let reply = server
            .commit(&tokens.access, game, body(Uuid::now_v7(), "2024-06-02T10:00:00Z", vec![file("a.sav", &content)]))
            .await;
        reply.assert_error(StatusCode::FORBIDDEN, "storage.quota_exceeded");
        assert_eq!(
            reply.json["details"],
            json!({ "quota_bytes": quota, "used_bytes": quota, "reserved_bytes": 0 })
        );
        assert_eq!(server.count("SELECT count(*) FROM save_snapshots").await, 1);
        // An empty snapshot costs nothing, and a retry of a stored commit is answered as before.
        let reply = server.commit(&tokens.access, game, body(Uuid::now_v7(), "2024-06-02T10:00:00Z", vec![])).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        let reply = server.commit(&tokens.access, game, first).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);

        // The open uploads' reservations count too.
        server.set_quota(alice, Some(quota + SNAPSHOT_ENTRY_QUOTA_BYTES)).await;
        let reply = server.create(&tokens.access, &data(1, 2)).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        let reply = server
            .commit(&tokens.access, game, body(Uuid::now_v7(), "2024-06-03T10:00:00Z", vec![file("a.sav", &content)]))
            .await;
        reply.assert_error(StatusCode::FORBIDDEN, "storage.quota_exceeded");
        assert_eq!(reply.json["details"]["reserved_bytes"], 1);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The list

db_test! {
    async fn the_list_pages_newest_first_without_the_trash(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, cookie, tokens, game) = server.alice_game().await;
        let other = server.new_user_game(&tokens.access, "Celeste").await;
        // Keep every auto snapshot: the default auto policy (newer than 30 days) would move these old ones to the
        // trash after each commit.
        sqlx::query("UPDATE user_games SET auto_keep_days = NULL")
            .execute(server.pool())
            .await
            .unwrap();
        let mut ids = Vec::new();
        for at in ["2024-06-01T10:00:00Z", "2024-06-03T10:00:00Z", "2024-06-02T10:00:00Z", "2024-06-02T10:00:00Z", "2024-06-04T10:00:00Z"] {
            ids.push(server.commit_new(&tokens.access, game, at, vec![]).await);
        }
        server.trash(ids[4]).await;
        server.commit_new(&tokens.access, other, "2024-06-05T10:00:00Z", vec![]).await;
        // Newest first; the tie on 06-02 is broken by ID (the later UUIDv7 is larger).
        let expected = [ids[1], ids[3], ids[2], ids[0]];

        for bearer in [false, true] {
            let mut seen = Vec::new();
            let mut uri = format!("{}?limit=3", snapshots_uri(game));
            loop {
                let call = server.get(&uri);
                let call = if bearer { call.bearer(&tokens.access) } else { call.session(&cookie) };
                let reply = call.send().await;
                assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
                for snapshot in reply.json["snapshots"].as_array().unwrap() {
                    assert_eq!(snapshot["user_game_id"], json!(game));
                    assert_eq!(snapshot["deleted_at"], Value::Null);
                    assert!(snapshot["device_name"].is_string());
                    assert_eq!(snapshot["kept"], false);
                    seen.push(snapshot["id"].as_str().unwrap().parse::<Uuid>().unwrap());
                }
                match reply.json["next_before"].as_str() {
                    Some(cursor) => uri = format!("{}?limit=3&before={cursor}", snapshots_uri(game)),
                    None => break,
                }
            }
            assert_eq!(seen, expected);
        }

        // The default limit holds all four; no next page.
        let reply = server.get(&snapshots_uri(game)).session(&cookie).send().await;
        assert_eq!(reply.json["snapshots"].as_array().unwrap().len(), 4);
        assert_eq!(reply.json["next_before"], Value::Null);
        // A page that is exactly full has no next page either.
        let reply = server.get(&format!("{}?limit=4", snapshots_uri(game))).session(&cookie).send().await;
        assert_eq!(reply.json["next_before"], Value::Null);

        for (query, field, code) in [
            ("limit=0", "limit", "validation.out_of_range"),
            ("limit=201", "limit", "validation.out_of_range"),
            ("before=!!!", "before", "validation.invalid_body"),
            ("limit=x", "query", "validation.invalid_body"),
            ("after=x", "query", "validation.invalid_body"),
        ] {
            let reply = server.get(&format!("{}?{query}", snapshots_uri(game))).session(&cookie).send().await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
            assert_eq!(reply.json["details"], json!({ field: code }), "{query}");
        }
        let reply = server.get(&format!("{}?limit=200", snapshots_uri(game))).session(&cookie).send().await;
        assert_eq!(reply.status, StatusCode::OK);
    }
}

db_test! {
    async fn the_reads_need_can_download_and_the_callers_own_snapshots(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, cookie, tokens, game) = server.alice_game().await;
        let snapshot = server.commit_new(&tokens.access, game, "2024-06-01T10:00:00Z", vec![]).await;
        let (_, bob_cookie) = server.logged_in("bob@example.com", "bob").await;
        let bob = server.pair(&bob_cookie, None).await;

        // Bob, with either credential, finds nothing of Alice's.
        for uri in [snapshots_uri(game), manifest_uri(snapshot)] {
            for reply in [
                server.get(&uri).session(&bob_cookie).send().await,
                server.get(&uri).bearer(&bob.access).send().await,
            ] {
                reply.assert_error(StatusCode::NOT_FOUND, "not_found");
            }
        }
        // No credential.
        for uri in [snapshots_uri(game), manifest_uri(snapshot)] {
            server.get(&uri).send().await.assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
        }

        // A device without `can_download`; the cookie needs no device permission.
        server.set_device_flag(tokens.device, "can_download", false).await;
        for uri in [snapshots_uri(game), manifest_uri(snapshot)] {
            let reply = server.get(&uri).bearer(&tokens.access).send().await;
            reply.assert_error(StatusCode::FORBIDDEN, "devices.download_not_allowed");
            let reply = server.get(&uri).session(&cookie).send().await;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        }
        // From the next request on, the flag holds again.
        server.set_device_flag(tokens.device, "can_download", true).await;
        let reply = server.get(&manifest_uri(snapshot)).bearer(&tokens.access).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);

        // A deleted user game hides its list and its snapshots.
        sqlx::query("UPDATE user_games SET deleted_at = now() WHERE id = $1")
            .bind(game)
            .execute(server.pool())
            .await
            .unwrap();
        for uri in [snapshots_uri(game), manifest_uri(snapshot)] {
            server.get(&uri).session(&cookie).send().await.assert_error(StatusCode::NOT_FOUND, "not_found");
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The manifest

db_test! {
    async fn the_manifest_has_every_file_by_path_and_not_a_trashed_snapshot(pool: PgPool) {
        let server = Server::uploads(pool);
        let (_, cookie, tokens, game) = server.alice_game().await;
        let (one, two) = (data(5, 1), data(7, 2));
        let blob_one = server.upload_all(&tokens.access, &one).await;
        let blob_two = server.upload_all(&tokens.access, &two).await;
        let mut late = file("b/z.sav", &two);
        late["mtime"] = json!("2024-05-02T09:30:00.123Z");
        let reply = server
            .commit(
                &tokens.access,
                game,
                body(Uuid::now_v7(), "2024-06-01T10:00:00Z", vec![file("b/a.sav", &one), late, file("B.sav", &one), file("a.sav", &two)]),
            )
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        let snapshot = id_of(&reply);

        for manifest in [
            server.get(&manifest_uri(snapshot)).session(&cookie).send().await,
            server.get(&manifest_uri(snapshot)).bearer(&tokens.access).send().await,
        ] {
            assert_eq!(manifest.status, StatusCode::OK, "{}", manifest.json);
            assert_eq!(manifest.json["snapshot"], reply.json);
            // Byte order: upper case before lower case.
            assert_eq!(
                manifest.json["files"],
                json!([
                    { "path": "B.sav", "sha256": sha(&one), "size": 5, "mtime": MTIME, "blob_id": blob_one },
                    { "path": "a.sav", "sha256": sha(&two), "size": 7, "mtime": MTIME, "blob_id": blob_two },
                    { "path": "b/a.sav", "sha256": sha(&one), "size": 5, "mtime": MTIME, "blob_id": blob_one },
                    { "path": "b/z.sav", "sha256": sha(&two), "size": 7, "mtime": "2024-05-02T09:30:00.123Z", "blob_id": blob_two },
                ])
            );
        }

        // An action suffix and a malformed ID are not a manifest.
        for target in [format!("{snapshot}:undelete"), format!("{snapshot}:purge"), "nope".to_owned()] {
            server.get(&manifest_uri(target)).session(&cookie).send().await.assert_error(StatusCode::NOT_FOUND, "not_found");
        }

        // In the trash: not for this route.
        server.trash(snapshot).await;
        for reply in [
            server.get(&manifest_uri(snapshot)).session(&cookie).send().await,
            server.get(&manifest_uri(snapshot)).bearer(&tokens.access).send().await,
        ] {
            reply.assert_error(StatusCode::NOT_FOUND, "not_found");
        }
    }
}
