//! The SGDB image cache on the data volume ([ADR 0084]): the rows of `sgdb_images`, their files, the LRU eviction and
//! the orphan sweep of the image files. The proxy ([`crate::sgdb_proxy`]) fetches and serves the images.
//!
//! - **Files.** `<data>/sgdb-images/<k0k1>/<storage_key>`, where the storage key is a random UUID that the server made
//!   (a file name never comes from SGDB) and `<k0k1>` its first two hex digits, as in the blob store. A file is written
//!   to `<data>/tmp/sgdb/<storage_key>` first, synced, and renamed into place. Files have mode `0600`, folders `0700`.
//!   [`ImageFiles::open`] creates the folders at the start and checks with a probe file that a rename from
//!   `tmp/sgdb/` into `sgdb-images/` works.
//! - **Rows** are shared by every replica, like the blob store: one row per SGDB asset ID. A row whose `fetched_at` is
//!   older than [`crate::sgdb_proxy::CACHE_TTL`] is a miss. A hit sets `last_used_at` when it is more than
//!   [`TOUCH_AFTER`] old.
//! - **Eviction** ([`evict`]): when the total of `size_bytes` is over the cap (`GTT_SGDB_CACHE_MAX_BYTES`), the least
//!   recently used rows are deleted until the total is at most 90 % of the cap, under the transaction-level advisory
//!   lock [`jobs::SGDB_IMAGE_EVICTION`]; their files are deleted after the commit. It runs after each insert that puts
//!   the total over the cap, and hourly ([`spawn_eviction`]).
//! - **Orphan sweep** ([`sweep_orphans`]): image files without a row and temp files, older than 24 hours, are deleted.
//!   It runs with the daily orphan sweep of the blob store ([`crate::gc::spawn_orphan_sweep`]).
//!
//! [ADR 0084]: ../../../docs/decisions/0084-sgdb-asset-and-image-routes-the-image-cache-and-the-admin-status.md

use std::{
    collections::HashSet,
    fs::{self, DirBuilder},
    io,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use bytes::Bytes;
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    jobs,
    storage::{self, OpenError, StoredFile},
};

/// The folder of the image files, under the data folder.
pub const IMAGES_DIR: &str = "sgdb-images";
/// The folder of the temp files, under the data folder's `tmp/`.
pub const TEMP_DIR: &str = "sgdb";
/// A hit sets `last_used_at` only when it is older than this: one write an hour per image, not one per view.
pub const TOUCH_AFTER: Duration = Duration::from_secs(60 * 60);
/// The largest image the cache keeps: the download cap of the `sgdb` client.
pub const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;

/// The image files on the data volume. Cheap to clone through [`ImageCache`].
#[derive(Debug)]
pub struct ImageFiles {
    images: PathBuf,
    temps: PathBuf,
}

impl ImageFiles {
    /// The files under `data_dir`, without touching the disk. [`ImageFiles::open`] is the startup check; a write
    /// also makes a missing folder.
    pub fn at(data_dir: &Path) -> Self {
        Self {
            images: data_dir.join(IMAGES_DIR),
            temps: data_dir.join("tmp").join(TEMP_DIR),
        }
    }

    /// The startup check: creates `sgdb-images/` and `tmp/sgdb/` with mode `0700` (and sets the mode of existing
    /// ones), deletes the probe files that an earlier crash left, writes a probe file in `tmp/sgdb/`, renames it into
    /// `sgdb-images/` and deletes it. The data folder itself was checked by [`storage::LocalBlobStore::open`].
    pub async fn open(data_dir: &Path) -> Result<Self, OpenError> {
        let files = Self::at(data_dir);
        tokio::task::spawn_blocking(move || files.open_blocking().map(|()| files))
            .await
            .map_err(|error| OpenError {
                step: "check",
                path: PathBuf::new(),
                source: io::Error::other(error),
            })?
    }

    fn open_blocking(&self) -> Result<(), OpenError> {
        let fail = |step: &'static str, path: &Path| {
            let path = path.to_owned();
            move |source| OpenError { step, path, source }
        };
        for dir in [&self.images, &self.temps] {
            make_dir(dir).map_err(fail("create", dir))?;
            fs::set_permissions(dir, fs::Permissions::from_mode(storage::DIR_MODE))
                .map_err(fail("set the mode of", dir))?;
        }
        for dir in [&self.images, &self.temps] {
            storage::remove_probes(dir).map_err(fail("clean up", dir))?;
        }
        let name = format!("{}{}", storage::PROBE_PREFIX, Uuid::new_v4());
        let probe = self.temps.join(&name);
        let moved = self.images.join(&name);
        let mut file = storage::new_file(&probe).map_err(fail("write", &probe))?;
        io::Write::write_all(&mut file, b"gtt")
            .and_then(|()| file.sync_all())
            .map_err(fail("write", &probe))?;
        drop(file);
        if let Err(error) = fs::rename(&probe, &moved) {
            let _ = fs::remove_file(&probe);
            return Err(OpenError {
                step: "rename a file into",
                path: self.images.clone(),
                source: error,
            });
        }
        fs::remove_file(&moved).map_err(fail("delete", &moved))
    }

    /// The path of an image file.
    pub fn path(&self, storage_key: Uuid) -> PathBuf {
        self.images
            .join(storage::shard(storage_key))
            .join(storage_key.to_string())
    }

    fn temp_path(&self, id: Uuid) -> PathBuf {
        self.temps.join(id.to_string())
    }

    /// Writes `bytes` as a new image file: to `tmp/sgdb/` first, `fsync`, rename, `fsync` of the folders. Returns
    /// the new storage key.
    pub async fn write(self: &Arc<Self>, bytes: Bytes) -> io::Result<Uuid> {
        let files = self.clone();
        blocking(move || {
            let key = Uuid::new_v4();
            make_dir(&files.temps)?;
            let temp = files.temp_path(key);
            let written = (|| {
                let mut file = storage::new_file(&temp)?;
                io::Write::write_all(&mut file, &bytes)?;
                file.sync_all()?;
                drop(file);
                make_dir(&files.images)?;
                let to = files.path(key);
                let shard_dir = to.parent().expect("an image path has a shard folder");
                match DirBuilder::new().mode(storage::DIR_MODE).create(shard_dir) {
                    Ok(()) => storage::sync_dir(&files.images)?,
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error),
                }
                fs::rename(&temp, &to)?;
                storage::sync_dir(shard_dir)?;
                storage::sync_dir(&files.temps)
            })();
            if let Err(error) = written {
                let _ = storage::remove_if_present(&temp);
                return Err(error);
            }
            Ok(key)
        })
        .await
    }

    /// The bytes of an image file, if its length is `expected`. A file of another length is
    /// [`io::ErrorKind::InvalidData`].
    pub async fn read(self: &Arc<Self>, storage_key: Uuid, expected: u64) -> io::Result<Bytes> {
        let path = self.path(storage_key);
        blocking(move || {
            let file = fs::File::open(&path)?;
            let len = file.metadata()?.len();
            if len != expected || len > MAX_IMAGE_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("the file has {len} bytes, its row says {expected}"),
                ));
            }
            let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
            io::Read::read_to_end(&mut io::Read::take(file, len), &mut bytes)?;
            if bytes.len() as u64 != expected {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the file changed while it was read",
                ));
            }
            Ok(Bytes::from(bytes))
        })
        .await
    }

    /// Deletes an image file. `false` when there was none.
    pub async fn delete(self: &Arc<Self>, storage_key: Uuid) -> io::Result<bool> {
        let path = self.path(storage_key);
        blocking(move || storage::remove_if_present(&path)).await
    }

    /// Deletes these image files after their rows went; a failure is logged and left to the orphan sweep.
    pub async fn delete_all(self: &Arc<Self>, storage_keys: &[Uuid]) -> u64 {
        let mut deleted = 0;
        for &key in storage_keys {
            match self.delete(key).await {
                Ok(true) => deleted += 1,
                Ok(false) => {}
                Err(error) => tracing::warn!(
                    storage_key = %key,
                    error = format!("{error:#}"),
                    "cannot delete an SGDB image file"
                ),
            }
        }
        deleted
    }

    /// Every image file in a shard folder whose name is its storage key, with its modification time. A missing
    /// folder has none.
    pub async fn list(self: &Arc<Self>) -> io::Result<Vec<StoredFile>> {
        let files = self.clone();
        blocking(move || {
            let entries = match fs::read_dir(&files.images) {
                Ok(entries) => entries,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
                Err(error) => return Err(error),
            };
            let mut found = Vec::new();
            for entry in entries {
                let entry = entry?;
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                let is_shard =
                    name.len() == 2 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
                if !is_shard || !entry.file_type()?.is_dir() {
                    continue;
                }
                found.extend(storage::list_files(&entry.path(), |key| {
                    storage::shard(key) == name
                })?);
            }
            Ok(found)
        })
        .await
    }

    /// Every temp file whose name is a UUID. A missing folder has none.
    pub async fn list_temps(self: &Arc<Self>) -> io::Result<Vec<StoredFile>> {
        let files = self.clone();
        blocking(move || match storage::list_files(&files.temps, |_| true) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            other => other,
        })
        .await
    }

    /// Deletes a temp file. `false` when there was none.
    pub async fn delete_temp(self: &Arc<Self>, id: Uuid) -> io::Result<bool> {
        let path = self.temp_path(id);
        blocking(move || storage::remove_if_present(&path)).await
    }
}

/// Creates a folder and its parents with mode `0700`; one that exists is fine.
fn make_dir(dir: &Path) -> io::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(storage::DIR_MODE)
        .create(dir)
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(io::Error::other)?
}

/// The image cache: its files and its cap. Cheap to clone.
#[derive(Debug, Clone)]
pub struct ImageCache {
    pub files: Arc<ImageFiles>,
    /// `GTT_SGDB_CACHE_MAX_BYTES`.
    pub cap_bytes: u64,
}

impl ImageCache {
    pub fn new(data_dir: &Path, cap_bytes: u64) -> Self {
        Self {
            files: Arc::new(ImageFiles::at(data_dir)),
            cap_bytes,
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Eviction
// ---------------------------------------------------------------------------------------------------------------------

/// What one [`evict`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EvictReport {
    /// Rows deleted.
    pub rows: u64,
    /// Their bytes.
    pub bytes: u64,
}

/// The total that eviction shrinks the cache to: 90 % of the cap.
pub fn eviction_target(cap_bytes: u64) -> u64 {
    // The cap is at most 2^53 - 1: no overflow.
    cap_bytes.saturating_mul(9) / 10
}

/// The total of `size_bytes` of every row.
pub async fn total_bytes(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let total: i64 =
        sqlx::query_scalar("SELECT coalesce(sum(size_bytes), 0)::bigint FROM sgdb_images")
            .fetch_one(pool)
            .await?;
    Ok(u64::try_from(total).unwrap_or(0))
}

/// When the total of `size_bytes` is over `cap_bytes`: deletes the least recently used rows until the total is at most
/// [`eviction_target`], under the transaction-level advisory lock of [`jobs::SGDB_IMAGE_EVICTION`] (so two replicas
/// do not evict at once), and deletes their files after the commit. See the module docs.
///
/// # Errors
///
/// A database error; then nothing was deleted.
pub async fn evict(pool: &PgPool, cache: &ImageCache) -> Result<EvictReport, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(jobs::SGDB_IMAGE_EVICTION.lock_key)
        .execute(&mut *tx)
        .await?;
    let total: i64 =
        sqlx::query_scalar("SELECT coalesce(sum(size_bytes), 0)::bigint FROM sgdb_images")
            .fetch_one(&mut *tx)
            .await?;
    let total = u64::try_from(total).unwrap_or(0);
    if total <= cache.cap_bytes {
        tx.commit().await?;
        return Ok(EvictReport::default());
    }
    let need = total - eviction_target(cache.cap_bytes);
    // The rows, least recently used first, up to and including the one that frees `need` bytes.
    let deleted: Vec<(Uuid, i64)> = sqlx::query_as(
        "WITH ordered AS (
             SELECT asset_id, sum(size_bytes) OVER (ORDER BY last_used_at, asset_id) - size_bytes AS before
             FROM sgdb_images
         )
         DELETE FROM sgdb_images i USING ordered o
         WHERE i.asset_id = o.asset_id AND o.before < $1
         RETURNING i.storage_key, i.size_bytes",
    )
    .bind(i64::try_from(need).unwrap_or(i64::MAX))
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let keys: Vec<Uuid> = deleted.iter().map(|(key, _)| *key).collect();
    cache.files.delete_all(&keys).await;
    Ok(EvictReport {
        rows: deleted.len() as u64,
        bytes: deleted
            .iter()
            .map(|(_, size)| u64::try_from(*size).unwrap_or(0))
            .sum(),
    })
}

/// Starts the hourly eviction ([`jobs::SGDB_IMAGE_EVICTION`]). [`evict`] takes the job's lock itself, as a
/// transaction-level lock, so this job does not run under [`jobs::run_once`]: its session lock on the same key would
/// make [`evict`] wait for its own job.
pub fn spawn_eviction(pool: PgPool, cache: ImageCache) -> tokio::task::JoinHandle<()> {
    let job = jobs::SGDB_IMAGE_EVICTION;
    tokio::spawn(async move {
        let start = tokio::time::Instant::now() + job.first_delay;
        let mut interval = tokio::time::interval_at(start, job.interval);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            match evict(&pool, &cache).await {
                Ok(report) if report.rows > 0 => tracing::info!(
                    rows = report.rows,
                    bytes = report.bytes,
                    "evicted SGDB images"
                ),
                Ok(_) => {}
                Err(error) => tracing::warn!(
                    job = job.name,
                    error = format!("{error:#}"),
                    "a job run failed"
                ),
            }
        }
    })
}

// ---------------------------------------------------------------------------------------------------------------------
// The orphan sweep
// ---------------------------------------------------------------------------------------------------------------------

/// What one [`sweep_orphans`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// Image files without a row, deleted.
    pub images: u64,
    /// Temp files, deleted.
    pub temps: u64,
}

/// Deletes the image files that have no `sgdb_images` row and the temp files of `tmp/sgdb/`, when they were modified
/// more than `min_age` ago (24 hours in production, [`crate::gc::GRACE`]). A write renames its file into place before
/// it inserts the row, so a young file without a row is left alone.
///
/// # Errors
///
/// A database error or a failed folder listing. A file that cannot be deleted is logged and counted out.
pub async fn sweep_orphans(
    pool: &PgPool,
    files: &Arc<ImageFiles>,
    min_age: Duration,
) -> anyhow::Result<SweepReport> {
    let cutoff = SystemTime::now()
        .checked_sub(min_age)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut report = SweepReport::default();

    let old: Vec<Uuid> = files
        .list()
        .await?
        .into_iter()
        .filter(|file| file.modified < cutoff)
        .map(|file| file.id)
        .collect();
    let mut with_row = HashSet::new();
    for chunk in old.chunks(100) {
        let rows: Vec<Uuid> =
            sqlx::query_scalar("SELECT storage_key FROM sgdb_images WHERE storage_key = ANY($1)")
                .bind(chunk)
                .fetch_all(pool)
                .await?;
        with_row.extend(rows);
    }
    for key in old.into_iter().filter(|key| !with_row.contains(key)) {
        match files.delete(key).await {
            Ok(true) => report.images += 1,
            Ok(false) => {}
            Err(error) => tracing::warn!(
                storage_key = %key,
                error = format!("{error:#}"),
                "cannot delete an orphan SGDB image file"
            ),
        }
    }

    for temp in files.list_temps().await? {
        if temp.modified >= cutoff {
            continue;
        }
        match files.delete_temp(temp.id).await {
            Ok(true) => report.temps += 1,
            Ok(false) => {}
            Err(error) => tracing::warn!(
                id = %temp.id,
                error = format!("{error:#}"),
                "cannot delete an orphan SGDB temp file"
            ),
        }
    }
    Ok(report)
}

// ---------------------------------------------------------------------------------------------------------------------
// The admin's status
// ---------------------------------------------------------------------------------------------------------------------

/// The image cache as the admin's status shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheUse {
    pub files: u64,
    pub bytes: u64,
    pub oldest_used_at: Option<OffsetDateTime>,
}

/// The rows, their bytes and the oldest `last_used_at`.
pub async fn usage(pool: &PgPool) -> Result<CacheUse, sqlx::Error> {
    let (files, bytes, oldest): (i64, i64, Option<OffsetDateTime>) = sqlx::query_as(
        "SELECT count(*), coalesce(sum(size_bytes), 0)::bigint, min(last_used_at) FROM sgdb_images",
    )
    .fetch_one(pool)
    .await?;
    Ok(CacheUse {
        files: u64::try_from(files).unwrap_or(0),
        bytes: u64::try_from(bytes).unwrap_or(0),
        oldest_used_at: oldest,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn the_target_is_ninety_percent_of_the_cap() {
        assert_eq!(eviction_target(1000), 900);
        assert_eq!(eviction_target(16 * 1024 * 1024), 15_099_494);
        assert_eq!(eviction_target(15), 13);
        let max = crate::config::MAX_SAFE_BYTES;
        assert_eq!(eviction_target(max), max * 9 / 10);
    }

    #[tokio::test]
    async fn open_makes_the_folders_and_a_write_lands_in_its_shard() {
        let temp = tempfile::tempdir().unwrap();
        let files = Arc::new(ImageFiles::open(temp.path()).await.unwrap());
        for dir in ["sgdb-images", "tmp/sgdb"] {
            let path = temp.path().join(dir);
            assert_eq!(mode(&path), 0o700, "{dir}");
            assert_eq!(fs::read_dir(&path).unwrap().count(), 0, "{dir}");
        }
        fs::write(temp.path().join("tmp/sgdb/.probe-left"), b"x").unwrap();
        ImageFiles::open(temp.path()).await.unwrap();
        assert_eq!(
            fs::read_dir(temp.path().join("tmp/sgdb")).unwrap().count(),
            0
        );

        let key = files.write(Bytes::from_static(b"image")).await.unwrap();
        let path = files.path(key);
        assert!(path.starts_with(temp.path().join("sgdb-images")));
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        assert_eq!(
            fs::read_dir(temp.path().join("tmp/sgdb")).unwrap().count(),
            0
        );
        assert_eq!(&files.read(key, 5).await.unwrap()[..], b"image");
        assert_eq!(
            files.read(key, 6).await.unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        let listed = files.list().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, key);
        assert!(files.delete(key).await.unwrap());
        assert!(!files.delete(key).await.unwrap());
        assert_eq!(
            files.read(key, 5).await.unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[tokio::test]
    async fn a_store_without_folders_lists_nothing_and_writes_make_them() {
        let temp = tempfile::tempdir().unwrap();
        let files = Arc::new(ImageFiles::at(temp.path()));
        assert!(files.list().await.unwrap().is_empty());
        assert!(files.list_temps().await.unwrap().is_empty());
        let key = files.write(Bytes::from_static(b"x")).await.unwrap();
        assert_eq!(mode(&temp.path().join("sgdb-images")), 0o700);
        assert_eq!(mode(&temp.path().join("tmp/sgdb")), 0o700);
        assert_eq!(files.list().await.unwrap()[0].id, key);
    }
}
