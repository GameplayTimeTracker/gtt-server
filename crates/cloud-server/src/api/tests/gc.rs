//! Blob GC, its races with the snapshot commit and the purge, the orphan sweep and the unlock cleanup ([ADR 0062]
//! § Blob GC).
//!
//! The step-by-step race tests drive the commit at the level of [`insert_snapshot`], the function that the commit
//! handler runs in its transaction, and GC with its own steps ([`gc::lock_candidates`], [`gc::delete_unreferenced`]),
//! each on its own pooled connection, so the two really run at the same time in Postgres.
//!
//! [ADR 0062]: ../../../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md

use std::time::{Duration, SystemTime};

use axum::http::StatusCode;
use protocol::{Sha256, Snapshot, SnapshotFile, SnapshotTrigger, WireTime};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    Server,
    snapshots::{body, file, id_of},
    uploads::{data, sha},
};
use crate::{
    ApiError, BlobStore,
    api::snapshots::{NewSnapshot, insert_snapshot},
    gc::{self, BATCH, GRACE, GcReport, SweepReport},
    testing::db_test,
};

const HOUR: Duration = Duration::from_secs(60 * 60);

fn manifest_file(path: &str, content: &[u8]) -> SnapshotFile {
    SnapshotFile {
        path: path.to_owned(),
        sha256: Sha256::parse(&sha(content)).unwrap(),
        size: content.len() as u64,
        mtime: WireTime::now(),
    }
}

/// Waits until a backend of this test's database waits for a lock: the other side of a race has blocked.
async fn wait_for_lock_waiter(pool: &PgPool) {
    for _ in 0..500 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no backend waits for a lock");
}

/// What a race test needs: the user, the device, the user game.
struct Setup {
    server: Server,
    user: Uuid,
    device: Uuid,
    game: Uuid,
    access: String,
}

impl Setup {
    async fn new(pool: PgPool) -> Self {
        let server = Server::uploads(pool);
        let (user, _, tokens, game) = server.alice_game().await;
        Self {
            server,
            user,
            device: tokens.device,
            game,
            access: tokens.access,
        }
    }

    fn pool(&self) -> &PgPool {
        self.server.pool()
    }

    fn store(&self) -> &dyn BlobStore {
        self.server.state.blobs().as_ref()
    }

    /// Uploads `content`; returns the blob ID.
    async fn blob(&self, content: &[u8]) -> Uuid {
        self.server.upload_all(&self.access, content).await
    }

    async fn mark(&self, blob: Uuid, ago: &str) {
        sqlx::query("UPDATE blobs SET unreferenced_since = now() - $2::interval WHERE id = $1")
            .bind(blob)
            .bind(ago)
            .execute(self.pool())
            .await
            .unwrap();
    }

    async fn storage_key(&self, blob: Uuid) -> Uuid {
        self.server.blob_row(blob).await.storage_key
    }

    async fn row_exists(&self, blob: Uuid) -> bool {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM blobs WHERE id = $1)")
            .bind(blob)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    async fn file_exists(&self, storage_key: Uuid) -> bool {
        self.store()
            .list_blobs()
            .await
            .unwrap()
            .iter()
            .any(|file| file.id == storage_key)
    }

    async fn snapshot_exists(&self, id: Uuid) -> bool {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM save_snapshots WHERE id = $1)")
            .bind(id)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    fn new_snapshot<'a>(&self, files: &'a [SnapshotFile]) -> NewSnapshot<'a> {
        NewSnapshot {
            user_id: self.user,
            user_game_id: self.game,
            device_id: self.device,
            client_snapshot_id: Uuid::now_v7(),
            trigger: SnapshotTrigger::Manual,
            created_at: WireTime::now(),
            files,
        }
    }

    /// Commits a snapshot of these files at once, through the route; returns its ID.
    async fn commit(&self, files: Vec<serde_json::Value>) -> Uuid {
        let mut request = body(Uuid::now_v7(), &WireTime::now().to_string(), files);
        request["trigger"] = json!("manual");
        let reply = self.server.commit(&self.access, self.game, request).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        id_of(&reply)
    }
}

// ---------------------------------------------------------------------------------------------------------------
// GC

db_test! {
    async fn gc_deletes_old_unreferenced_blobs_and_spares_young_referenced_and_pictures(pool: PgPool) {
        let setup = Setup::new(pool).await;
        let old = setup.blob(&data(10, 1)).await;
        let young = setup.blob(&data(10, 2)).await;
        let referenced = setup.blob(&data(10, 3)).await;
        let picture = setup.blob(&data(10, 4)).await;
        setup.commit(vec![file("a.sav", &data(10, 3))]).await;
        sqlx::query("UPDATE users SET profile_picture_blob_id = $2 WHERE id = $1")
            .bind(setup.user)
            .bind(picture)
            .execute(setup.pool())
            .await
            .unwrap();
        for blob in [old, referenced, picture] {
            setup.mark(blob, "25 hours").await;
        }
        let old_key = setup.storage_key(old).await;
        let upload_rows = |blob: Uuid| {
            let pool = setup.pool().clone();
            async move {
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM upload_sessions WHERE blob_id = $1")
                    .bind(blob)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };
        assert_eq!(upload_rows(old).await, 1, "the completed upload row");

        let report = gc::collect_garbage(setup.pool(), setup.store(), GRACE).await.unwrap();
        assert_eq!(report, GcReport { deleted: 1, cleared: 2 });
        assert!(!setup.row_exists(old).await);
        assert!(!setup.file_exists(old_key).await);
        assert_eq!(upload_rows(old).await, 0);
        // Young: within the grace period, untouched.
        assert!(setup.server.blob_row(young).await.unreferenced_since.is_some());
        assert!(setup.file_exists(setup.storage_key(young).await).await);
        // Referenced and the picture: kept, their marks cleared.
        for blob in [referenced, picture] {
            assert_eq!(setup.server.blob_row(blob).await.unreferenced_since, None);
            assert!(setup.file_exists(setup.storage_key(blob).await).await);
        }

        // A shorter grace period (tests only) takes the young one too.
        let young_key = setup.storage_key(young).await;
        let report = gc::collect_garbage(setup.pool(), setup.store(), Duration::ZERO).await.unwrap();
        assert_eq!(report, GcReport { deleted: 1, cleared: 0 });
        assert!(!setup.row_exists(young).await);
        assert!(!setup.file_exists(young_key).await);
    }
}

db_test! {
    async fn gc_works_in_batches_and_a_missing_file_is_fine(pool: PgPool) {
        let setup = Setup::new(pool).await;
        let count = usize::try_from(BATCH).unwrap() + 5;
        // Rows without files: GC deletes them all, across two batches.
        for i in 0..count {
            sqlx::query(
                "INSERT INTO blobs (id, user_id, sha256, size, storage_key, unreferenced_since, created_at)
                 VALUES ($1, $2, $3, 1, $4, now() - interval '2 days', now())",
            )
            .bind(Uuid::now_v7())
            .bind(setup.user)
            .bind(sha(&i.to_le_bytes()))
            .bind(Uuid::new_v4())
            .execute(setup.pool())
            .await
            .unwrap();
        }
        let report = gc::collect_garbage(setup.pool(), setup.store(), GRACE).await.unwrap();
        assert_eq!(report.deleted, count as u64);
        assert_eq!(setup.server.count("SELECT count(*) FROM blobs").await, 0);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// GC and the commit

db_test! {
    async fn gc_that_locks_first_makes_the_commit_answer_missing_blobs(pool: PgPool) {
        let setup = Setup::new(pool).await;
        let content = data(40, 7);
        let blob = setup.blob(&content).await;
        setup.mark(blob, "25 hours").await;
        let key = setup.storage_key(blob).await;

        // GC locks the candidate.
        let mut gc_tx = setup.pool().begin().await.unwrap();
        let candidates = gc::lock_candidates(&mut gc_tx, GRACE, BATCH).await.unwrap();
        assert_eq!(candidates.iter().map(|c| c.id).collect::<Vec<_>>(), [blob]);

        // The commit starts on another connection and waits for GC's lock.
        let files = vec![manifest_file("a.sav", &content)];
        let new = setup.new_snapshot(&[]);
        let (user, game, device, key_id) = (new.user_id, new.user_game_id, new.device_id, new.client_snapshot_id);
        let pool = setup.pool().clone();
        let commit = tokio::spawn(async move {
            let mut tx = pool.begin().await.unwrap();
            let new = NewSnapshot {
                user_id: user,
                user_game_id: game,
                device_id: device,
                client_snapshot_id: key_id,
                trigger: SnapshotTrigger::Manual,
                created_at: WireTime::now(),
                files: &files,
            };
            let result = insert_snapshot(&mut tx, &new).await;
            if matches!(result, Ok(Some(_))) {
                tx.commit().await.unwrap();
            }
            result.map(|snapshot| snapshot.map(|s: Snapshot| s.id))
        });
        wait_for_lock_waiter(setup.pool()).await;
        assert!(!commit.is_finished(), "the commit waits for GC");

        // GC finishes: the row goes, then the file.
        let outcome = gc::delete_unreferenced(&mut gc_tx, &candidates).await.unwrap();
        assert_eq!(outcome.deleted, [key]);
        gc_tx.commit().await.unwrap();
        gc::delete_files(setup.store(), &outcome.deleted).await;

        match commit.await.unwrap() {
            Err(ApiError::SnapshotsMissingBlobs(details)) => {
                assert_eq!(details.missing, [Sha256::parse(&sha(&content)).unwrap()]);
            }
            other => panic!("expected missing_blobs, got {other:?}"),
        }
        assert!(!setup.row_exists(blob).await);
        assert!(!setup.file_exists(key).await);
        assert_eq!(setup.server.count("SELECT count(*) FROM save_snapshots").await, 0);
    }
}

db_test! {
    async fn a_commit_that_locks_first_makes_gc_skip_the_blob(pool: PgPool) {
        let setup = Setup::new(pool).await;
        let content = data(40, 8);
        let blob = setup.blob(&content).await;
        setup.mark(blob, "25 hours").await;
        let key = setup.storage_key(blob).await;

        // The commit locks the blob and inserts, not committed yet.
        let files = [manifest_file("a.sav", &content)];
        let mut commit_tx = setup.pool().begin().await.unwrap();
        let snapshot = insert_snapshot(&mut commit_tx, &setup.new_snapshot(&files))
            .await
            .unwrap()
            .expect("a new snapshot");

        // GC skips the locked row and does not wait for it.
        let report = tokio::time::timeout(
            Duration::from_secs(10),
            gc::collect_garbage(setup.pool(), setup.store(), GRACE),
        )
        .await
        .expect("GC does not wait for the commit")
        .unwrap();
        assert_eq!(report, GcReport::default());

        commit_tx.commit().await.unwrap();
        assert!(setup.snapshot_exists(snapshot.id).await);
        assert_eq!(setup.server.blob_row(blob).await.unreferenced_since, None);
        assert!(setup.file_exists(key).await);
        // And it stays.
        assert_eq!(gc::collect_garbage(setup.pool(), setup.store(), GRACE).await.unwrap(), GcReport::default());
        assert!(setup.row_exists(blob).await);
    }
}

db_test! {
    async fn a_commit_and_gc_racing_freely_never_leave_an_entry_without_a_file(pool: PgPool) {
        let setup = Setup::new(pool).await;
        let (mut committed, mut missing) = (0, 0);
        for i in 0..30_u8 {
            let content = data(50 + usize::from(i), i);
            let blob = setup.blob(&content).await;
            setup.mark(blob, "25 hours").await;
            let key = setup.storage_key(blob).await;
            let mut request = body(Uuid::now_v7(), &WireTime::now().to_string(), vec![file("a.sav", &content)]);
            request["trigger"] = json!("manual");
            // The commit does more work before its lock (auth, checks) than GC, so GC starts after a delay that
            // varies from 0 to about 6 ms: both orders happen.
            let delay = Duration::from_micros(u64::from(i % 10) * 700);
            let commit = setup.server.commit(&setup.access, setup.game, request);
            let collect = async {
                tokio::time::sleep(delay).await;
                gc::collect_garbage(setup.pool(), setup.store(), GRACE).await.unwrap()
            };
            let (reply, _) = tokio::join!(commit, collect);
            match reply.status {
                StatusCode::CREATED => {
                    committed += 1;
                    let id = id_of(&reply);
                    assert!(setup.snapshot_exists(id).await);
                    assert!(setup.row_exists(blob).await, "iteration {i}: the snapshot's blob row");
                    assert!(setup.file_exists(key).await, "iteration {i}: the snapshot's file");
                    assert_eq!(setup.server.blob_row(blob).await.unreferenced_since, None);
                }
                StatusCode::UNPROCESSABLE_ENTITY => {
                    missing += 1;
                    assert_eq!(reply.json["code"], "snapshots.missing_blobs", "{}", reply.json);
                    assert!(!setup.row_exists(blob).await, "iteration {i}: the blob row is gone");
                    assert!(!setup.file_exists(key).await, "iteration {i}: the file is gone");
                }
                status => panic!("iteration {i}: {status} {}", reply.json),
            }
        }
        // Every entry has its blob row and its file.
        let keys: Vec<Uuid> = sqlx::query_scalar(
            "SELECT DISTINCT b.storage_key FROM save_snapshot_entries e JOIN blobs b ON b.id = e.blob_id",
        )
        .fetch_all(setup.pool())
        .await
        .unwrap();
        assert_eq!(keys.len(), committed);
        for key in keys {
            assert!(setup.file_exists(key).await);
        }
        assert_eq!(committed + missing, 30);
    }
}

db_test! {
    async fn a_purge_that_marks_a_blob_a_commit_just_referenced_is_cleared_by_gc(pool: PgPool) {
        let setup = Setup::new(pool).await;
        let content = data(30, 5);
        let blob = setup.blob(&content).await;
        let first = setup.commit(vec![file("a.sav", &content)]).await;
        sqlx::query("UPDATE save_snapshots SET deleted_at = now() WHERE id = $1")
            .bind(first)
            .execute(setup.pool())
            .await
            .unwrap();

        // A commit that references the blob holds its lock, not committed yet.
        let files = [manifest_file("a.sav", &content)];
        let mut commit_tx = setup.pool().begin().await.unwrap();
        let second = insert_snapshot(&mut commit_tx, &setup.new_snapshot(&files))
            .await
            .unwrap()
            .unwrap();

        // The purge of the first snapshot waits for the blob row, with a statement that cannot see the second entry.
        let pool = setup.pool().clone();
        let purge = tokio::spawn(async move {
            let mut tx = pool.begin().await.unwrap();
            gc::purge_snapshots(&mut tx, &[first]).await.unwrap();
            tx.commit().await.unwrap();
        });
        wait_for_lock_waiter(setup.pool()).await;
        commit_tx.commit().await.unwrap();
        purge.await.unwrap();
        assert!(
            setup.server.blob_row(blob).await.unreferenced_since.is_some(),
            "the purge marked a referenced blob"
        );

        // GC checks again after its lock and clears the mark instead of deleting.
        setup.mark(blob, "25 hours").await;
        let report = gc::collect_garbage(setup.pool(), setup.store(), GRACE).await.unwrap();
        assert_eq!(report, GcReport { deleted: 0, cleared: 1 });
        assert_eq!(setup.server.blob_row(blob).await.unreferenced_since, None);
        assert!(setup.file_exists(setup.storage_key(blob).await).await);
        assert!(setup.snapshot_exists(second.id).await);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The orphan sweep

fn set_mtime(path: &std::path::Path, ago: Duration) {
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - ago).unwrap();
}

db_test! {
    async fn the_orphan_sweep_deletes_old_files_without_rows(pool: PgPool) {
        let setup = Setup::new(pool).await;
        let store = setup.store();
        let data_dir = setup.server.state.config().data_dir.clone();
        let blob_path = |key: Uuid| data_dir.join("blobs").join(&key.simple().to_string()[..2]).join(key.to_string());
        let temp_path = |id: Uuid| data_dir.join("tmp").join("uploads").join(id.to_string());

        // Blob files without rows: one old, one young.
        let (old_orphan, young_orphan) = (Uuid::new_v4(), Uuid::new_v4());
        for key in [old_orphan, young_orphan] {
            let temp = Uuid::now_v7();
            store.create_temp(temp).await.unwrap();
            store.promote(temp, key).await.unwrap();
        }
        set_mtime(&blob_path(old_orphan), 25 * HOUR);
        // An old file with a row.
        let blob = setup.blob(&data(10, 1)).await;
        let with_row = setup.storage_key(blob).await;
        set_mtime(&blob_path(with_row), 48 * HOUR);

        // The temp file of an open upload, old.
        let content = data(100, 2);
        let reply = setup
            .server
            .post("/api/v1/uploads", json!({ "sha256": sha(&content), "size": content.len() }))
            .bearer(&setup.access)
            .send()
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        let open: Uuid = reply.json["upload_id"].as_str().unwrap().parse().unwrap();
        set_mtime(&temp_path(open), 25 * HOUR);
        // Temp files without an open upload: one old, one young.
        let (old_temp, young_temp) = (Uuid::now_v7(), Uuid::now_v7());
        store.create_temp(old_temp).await.unwrap();
        store.create_temp(young_temp).await.unwrap();
        set_mtime(&temp_path(old_temp), 25 * HOUR);

        let report = gc::sweep_orphans(setup.pool(), store, GRACE).await.unwrap();
        assert_eq!(report, SweepReport { blobs: 1, temps: 1 });
        let mut blobs: Vec<Uuid> = store.list_blobs().await.unwrap().into_iter().map(|f| f.id).collect();
        blobs.sort();
        let mut expected = vec![young_orphan, with_row];
        expected.sort();
        assert_eq!(blobs, expected);
        let mut temps: Vec<Uuid> = store.list_temps().await.unwrap().into_iter().map(|f| f.id).collect();
        temps.sort();
        let mut expected = vec![open, young_temp];
        expected.sort();
        assert_eq!(temps, expected);

        // A shorter minimum age (tests only) takes the young orphans too, never the files that have rows.
        let report = gc::sweep_orphans(setup.pool(), store, Duration::ZERO).await.unwrap();
        assert_eq!(report, SweepReport { blobs: 1, temps: 1 });
        assert!(setup.file_exists(with_row).await);
        assert_eq!(store.list_temps().await.unwrap().into_iter().map(|f| f.id).collect::<Vec<_>>(), [open]);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Admin unlocks

db_test! {
    async fn expired_unlocks_go_a_day_after_their_expiry(pool: PgPool) {
        let setup = Setup::new(pool).await;
        let mut ids = Vec::new();
        for expired in ["2 days", "23 hours", "-10 minutes"] {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO admin_save_unlocks (id, admin_user_id, user_game_id, expires_at, created_at)
                 VALUES ($1, $2, $3, now() - $4::interval, now() - interval '3 days')",
            )
            .bind(id)
            .bind(setup.user)
            .bind(setup.game)
            .bind(expired)
            .execute(setup.pool())
            .await
            .unwrap();
            ids.push(id);
        }
        assert_eq!(gc::delete_expired_unlocks(setup.pool()).await.unwrap(), 1);
        let left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM admin_save_unlocks ORDER BY id")
            .fetch_all(setup.pool())
            .await
            .unwrap();
        assert_eq!(left, ids[1..]);
    }
}
