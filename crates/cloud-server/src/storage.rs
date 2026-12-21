//! The blob store ([ADR 0061], [cloud.md § Blob storage]): the files behind blobs and uploads.
//!
//! [`BlobStore`] is what the upload, download and job code use; [`LocalBlobStore`] implements it on the data volume
//! (`GTT_DATA_DIR`). An S3-compatible backend could implement it later without changing the API.
//!
//! - Blob files are `<data>/blobs/<k0k1>/<storage_key>`, where `<k0k1>` is the first two hex digits of the storage
//!   key; temp files are `<data>/tmp/uploads/<upload_id>`. Every path is built from a [`Uuid`] that the server made,
//!   never from client input.
//! - Files are created with mode `0600`, folders with `0700`.
//! - Blocking file I/O runs on Tokio's blocking pool (`spawn_blocking`, or `tokio::fs`, which does the same).
//!
//! The trait is object safe (`Arc<dyn BlobStore>` in [`crate::AppState`]): the methods return boxed futures. A generic
//! parameter would have to spread to `AppState` and to every handler and test helper that names it; one allocation
//! per file operation is nothing next to the disk I/O behind it.
//!
//! [ADR 0061]: ../../../docs/decisions/0061-uploads-the-blob-store-and-quotas.md
//! [cloud.md § Blob storage]: ../../../docs/architecture/cloud.md#blob-storage

use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    future::Future,
    io,
    os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::SystemTime,
};

use bytes::Bytes;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt};
use uuid::Uuid;

/// A boxed, sendable future: what the [`BlobStore`] methods return.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The bytes of a blob read, from the start of the range to its end.
pub type BlobReader = Pin<Box<dyn AsyncRead + Send>>;

/// An open blob read ([`BlobStore::open_blob`]).
pub struct BlobRead {
    /// The length of the whole file, whatever the range.
    pub len: u64,
    /// The bytes of the range.
    pub reader: BlobReader,
}

impl std::fmt::Debug for BlobRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlobRead")
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

/// A blob or temp file, as the orphan sweep sees it ([ADR 0062]).
///
/// [ADR 0062]: ../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoredFile {
    /// The storage key of a blob, or the upload ID of a temp file.
    pub id: Uuid,
    pub modified: SystemTime,
}

/// The size of the data volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VolumeSpace {
    /// Bytes that the server may still write (what an unprivileged process gets).
    pub free_bytes: u64,
    pub total_bytes: u64,
}

/// The files of blobs and uploads. See the module docs.
///
/// Errors are [`io::Error`]s: a missing file is [`io::ErrorKind::NotFound`].
pub trait BlobStore: Send + Sync + 'static {
    /// Creates the empty temp file of an upload. One that exists already is an error
    /// ([`io::ErrorKind::AlreadyExists`]).
    fn create_temp(&self, upload_id: Uuid) -> BoxFuture<'_, io::Result<()>>;

    /// Writes `bytes` at `offset` in the temp file of an upload, then cuts the file to `offset + bytes.len()`. A crash
    /// between the write and the database commit leaves extra bytes that the next write overwrites or cuts off
    /// ([ADR 0061]). No `fsync`: [`BlobStore::promote`] makes the file durable. The temp file must exist, except for a
    /// write at offset 0, which makes a missing one ([ADR 0066] § L1: a create whose commit failed ambiguously may have
    /// a row without a file).
    ///
    /// [ADR 0061]: ../../../docs/decisions/0061-uploads-the-blob-store-and-quotas.md
    /// [ADR 0066]: ../../../docs/decisions/0066-s1-security-review-decisions.md
    fn write_temp(
        &self,
        upload_id: Uuid,
        offset: u64,
        bytes: Bytes,
    ) -> BoxFuture<'_, io::Result<()>>;

    /// The length of the temp file of an upload.
    fn temp_len(&self, upload_id: Uuid) -> BoxFuture<'_, io::Result<u64>>;

    /// The whole temp file of an upload. For tests: production code never reads a temp file back.
    fn read_temp(&self, upload_id: Uuid) -> BoxFuture<'_, io::Result<Vec<u8>>>;

    /// Makes the temp file of an upload the blob file of `storage_key`: `fsync` of the file, an atomic rename, and
    /// `fsync` of the folders. `storage_key` must be new: a rename replaces a file that is there.
    fn promote(&self, upload_id: Uuid, storage_key: Uuid) -> BoxFuture<'_, io::Result<()>>;

    /// Opens a blob to read `len` bytes from `start` (`None`: to the end of the file). `start` past the end of the
    /// file is [`io::ErrorKind::InvalidInput`]; a `len` past it reads to the end.
    fn open_blob(
        &self,
        storage_key: Uuid,
        start: u64,
        len: Option<u64>,
    ) -> BoxFuture<'_, io::Result<BlobRead>>;

    /// Deletes a blob file. `false` when there was none.
    fn delete_blob(&self, storage_key: Uuid) -> BoxFuture<'_, io::Result<bool>>;

    /// Deletes the temp file of an upload. `false` when there was none.
    fn delete_temp(&self, upload_id: Uuid) -> BoxFuture<'_, io::Result<bool>>;

    /// Every blob file, with its modification time. Files whose name is not a storage key in its own shard folder
    /// are left out: the store never made them, so the sweep must not touch them.
    fn list_blobs(&self) -> BoxFuture<'_, io::Result<Vec<StoredFile>>>;

    /// Every temp file, with its modification time. Names that are not an upload ID are left out.
    fn list_temps(&self) -> BoxFuture<'_, io::Result<Vec<StoredFile>>>;

    /// The free and total bytes of the volume.
    fn space(&self) -> BoxFuture<'_, io::Result<VolumeSpace>>;
}

/// Why [`LocalBlobStore::open`] failed. The message names the path and the step, for the startup error.
#[derive(Debug, Error)]
#[error("GTT_DATA_DIR: cannot {step} {}: {source}", path.display())]
pub struct OpenError {
    pub(crate) step: &'static str,
    pub(crate) path: PathBuf,
    pub(crate) source: io::Error,
}

/// A [`BlobStore`] on a local (or local-like, shared) file system. Cheap to clone.
#[derive(Debug, Clone)]
pub struct LocalBlobStore {
    root: Arc<Root>,
}

#[derive(Debug)]
struct Root {
    data_dir: PathBuf,
    blobs: PathBuf,
    uploads: PathBuf,
    /// The temp folder of a test store, deleted with the last clone.
    #[cfg(test)]
    _temp: Option<tempfile::TempDir>,
}

/// The name prefix of the startup probe file.
pub(crate) const PROBE_PREFIX: &str = ".probe-";

pub(crate) const FILE_MODE: u32 = 0o600;
pub(crate) const DIR_MODE: u32 = 0o700;

impl LocalBlobStore {
    /// The startup check ([ADR 0061]): `data_dir` must be an existing folder. Creates `blobs/` and `tmp/uploads/`
    /// under it when missing and sets their mode to `0700` also when they exist ([ADR 0066]), deletes the probe files that an earlier crash left, writes a probe file in
    /// `tmp/uploads/`, renames it into `blobs/` and deletes it. So a data volume that is not writable, or whose two
    /// folders are not on one file system, stops the server at start.
    ///
    /// The profile pictures' folders get the same check ([ADR 0083], [`crate::pictures::store`]): `avatars/` and
    /// `tmp/avatars/` are made the same way, and a probe folder is made in `tmp/avatars/` and renamed into
    /// `avatars/`, as an upload renames each new picture's folder.
    ///
    /// [ADR 0061]: ../../../docs/decisions/0061-uploads-the-blob-store-and-quotas.md
    /// [ADR 0066]: ../../../docs/decisions/0066-s1-security-review-decisions.md
    /// [ADR 0083]: ../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md
    pub async fn open(data_dir: impl Into<PathBuf>) -> Result<Self, OpenError> {
        let data_dir = data_dir.into();
        tokio::task::spawn_blocking(move || Self::open_blocking(data_dir))
            .await
            .map_err(|error| OpenError {
                step: "check",
                path: PathBuf::new(),
                source: io::Error::other(error),
            })?
    }

    fn open_blocking(data_dir: PathBuf) -> Result<Self, OpenError> {
        let fail = |step: &'static str, path: &Path| {
            let path = path.to_owned();
            move |source| OpenError { step, path, source }
        };
        let metadata = fs::metadata(&data_dir).map_err(fail("open", &data_dir))?;
        if !metadata.is_dir() {
            return Err(OpenError {
                step: "use",
                path: data_dir,
                source: io::Error::other("not a folder"),
            });
        }
        let blobs = data_dir.join("blobs");
        let uploads = data_dir.join("tmp").join("uploads");
        let avatars = crate::pictures::store::avatars_dir(&data_dir);
        let avatars_tmp = crate::pictures::store::temp_dir(&data_dir);
        for dir in [&blobs, &uploads, &avatars, &avatars_tmp] {
            DirBuilder::new()
                .recursive(true)
                .mode(DIR_MODE)
                .create(dir)
                .map_err(fail("create", dir))?;
            fs::set_permissions(dir, fs::Permissions::from_mode(DIR_MODE))
                .map_err(fail("set the mode of", dir))?;
        }
        for dir in [&blobs, &uploads, &avatars, &avatars_tmp] {
            remove_probes(dir).map_err(fail("clean up", dir))?;
        }

        let name = format!("{PROBE_PREFIX}{}", Uuid::new_v4());
        let probe = uploads.join(&name);
        let moved = blobs.join(&name);
        let mut file = new_file(&probe).map_err(fail("write", &probe))?;
        io::Write::write_all(&mut file, b"gtt")
            .and_then(|()| file.sync_all())
            .map_err(fail("write", &probe))?;
        drop(file);
        if let Err(error) = fs::rename(&probe, &moved) {
            let _ = fs::remove_file(&probe);
            return Err(OpenError {
                step: "rename a file into",
                path: blobs,
                source: error,
            });
        }
        fs::remove_file(&moved).map_err(fail("delete", &moved))?;

        // The pictures rename a folder, not a file.
        let probe = avatars_tmp.join(&name);
        let moved = avatars.join(&name);
        DirBuilder::new()
            .mode(DIR_MODE)
            .create(&probe)
            .map_err(fail("write", &probe))?;
        if let Err(error) = fs::rename(&probe, &moved) {
            let _ = fs::remove_dir(&probe);
            return Err(OpenError {
                step: "rename a folder into",
                path: avatars,
                source: error,
            });
        }
        fs::remove_dir(&moved).map_err(fail("delete", &moved))?;

        Ok(Self {
            root: Arc::new(Root {
                data_dir,
                blobs,
                uploads,
                #[cfg(test)]
                _temp: None,
            }),
        })
    }

    /// A store in a new temp folder, deleted with the last clone of the store.
    #[cfg(test)]
    pub(crate) fn temp() -> Self {
        let temp = tempfile::tempdir().expect("make a temp folder");
        let store = Self::open_blocking(temp.path().to_owned()).expect("open the test blob store");
        let root = Arc::into_inner(store.root).expect("a new store has one owner");
        Self {
            root: Arc::new(Root {
                _temp: Some(temp),
                ..root
            }),
        }
    }

    /// The data folder.
    pub fn data_dir(&self) -> &Path {
        &self.root.data_dir
    }

    fn blob_path(&self, storage_key: Uuid) -> PathBuf {
        self.root
            .blobs
            .join(shard(storage_key))
            .join(storage_key.to_string())
    }

    fn temp_path(&self, upload_id: Uuid) -> PathBuf {
        self.root.uploads.join(upload_id.to_string())
    }

    /// Runs `work` on the blocking pool with a clone of the store.
    fn blocking<T, F>(&self, work: F) -> BoxFuture<'_, io::Result<T>>
    where
        T: Send + 'static,
        F: FnOnce(Self) -> io::Result<T> + Send + 'static,
    {
        let store = self.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || work(store))
                .await
                .map_err(io::Error::other)?
        })
    }
}

/// The shard folder of a storage key: its first two hex digits.
pub(crate) fn shard(storage_key: Uuid) -> String {
    storage_key.simple().to_string()[..2].to_owned()
}

/// Creates a new file with mode `0600`; one that exists is an error.
pub(crate) fn new_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .open(path)
}

/// `fsync` of a folder, so a rename or a new entry in it survives a crash.
pub(crate) fn sync_dir(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

/// Deletes the startup probe files and folders in `dir`.
pub(crate) fn remove_probes(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(PROBE_PREFIX))
        {
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
    }
    Ok(())
}

/// `true` when the file was there.
pub(crate) fn remove_if_present(path: &Path) -> io::Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// The regular files of `dir` whose name is a UUID (in its hyphenated form, as the store writes it), with their
/// modification times. `accept` can refuse an ID.
pub(crate) fn list_files(dir: &Path, accept: impl Fn(Uuid) -> bool) -> io::Result<Vec<StoredFile>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let Some(id) = entry.file_name().to_str().and_then(|name| {
            Uuid::try_parse(name)
                .ok()
                .filter(|id| id.to_string() == name)
        }) else {
            continue;
        };
        if !accept(id) {
            continue;
        }
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            // Deleted since `read_dir` saw it.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if metadata.is_file() {
            files.push(StoredFile {
                id,
                modified: metadata.modified()?,
            });
        }
    }
    Ok(files)
}

impl BlobStore for LocalBlobStore {
    fn create_temp(&self, upload_id: Uuid) -> BoxFuture<'_, io::Result<()>> {
        self.blocking(move |store| new_file(&store.temp_path(upload_id)).map(drop))
    }

    fn write_temp(
        &self,
        upload_id: Uuid,
        offset: u64,
        bytes: Bytes,
    ) -> BoxFuture<'_, io::Result<()>> {
        self.blocking(move |store| {
            let end = offset
                .checked_add(bytes.len() as u64)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "offset overflow"))?;
            let file = OpenOptions::new()
                .write(true)
                .create(offset == 0)
                .mode(FILE_MODE)
                .open(store.temp_path(upload_id))?;
            file.write_all_at(&bytes, offset)?;
            file.set_len(end)
        })
    }

    fn temp_len(&self, upload_id: Uuid) -> BoxFuture<'_, io::Result<u64>> {
        self.blocking(move |store| Ok(fs::metadata(store.temp_path(upload_id))?.len()))
    }

    fn read_temp(&self, upload_id: Uuid) -> BoxFuture<'_, io::Result<Vec<u8>>> {
        self.blocking(move |store| fs::read(store.temp_path(upload_id)))
    }

    fn promote(&self, upload_id: Uuid, storage_key: Uuid) -> BoxFuture<'_, io::Result<()>> {
        self.blocking(move |store| {
            let from = store.temp_path(upload_id);
            let to = store.blob_path(storage_key);
            File::open(&from)?.sync_all()?;
            let shard_dir = to.parent().expect("a blob path has a shard folder");
            match DirBuilder::new().mode(DIR_MODE).create(shard_dir) {
                // A new shard folder must survive a crash too.
                Ok(()) => sync_dir(&store.root.blobs)?,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            fs::rename(&from, &to)?;
            sync_dir(shard_dir)?;
            sync_dir(&store.root.uploads)
        })
    }

    fn open_blob(
        &self,
        storage_key: Uuid,
        start: u64,
        len: Option<u64>,
    ) -> BoxFuture<'_, io::Result<BlobRead>> {
        let path = self.blob_path(storage_key);
        Box::pin(async move {
            let mut file = tokio::fs::File::open(path).await?;
            let file_len = file.metadata().await?.len();
            if start > file_len {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "the range starts past the end of the blob",
                ));
            }
            file.seek(io::SeekFrom::Start(start)).await?;
            let rest = file_len - start;
            let take = len.map_or(rest, |len| len.min(rest));
            Ok(BlobRead {
                len: file_len,
                reader: Box::pin(file.take(take)),
            })
        })
    }

    fn delete_blob(&self, storage_key: Uuid) -> BoxFuture<'_, io::Result<bool>> {
        self.blocking(move |store| remove_if_present(&store.blob_path(storage_key)))
    }

    fn delete_temp(&self, upload_id: Uuid) -> BoxFuture<'_, io::Result<bool>> {
        self.blocking(move |store| remove_if_present(&store.temp_path(upload_id)))
    }

    fn list_blobs(&self) -> BoxFuture<'_, io::Result<Vec<StoredFile>>> {
        self.blocking(|store| {
            let mut files = Vec::new();
            for entry in fs::read_dir(&store.root.blobs)? {
                let entry = entry?;
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                let is_shard =
                    name.len() == 2 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
                if !is_shard || !entry.file_type()?.is_dir() {
                    continue;
                }
                files.extend(list_files(&entry.path(), |key| shard(key) == name)?);
            }
            Ok(files)
        })
    }

    fn list_temps(&self) -> BoxFuture<'_, io::Result<Vec<StoredFile>>> {
        self.blocking(|store| list_files(&store.root.uploads, |_| true))
    }

    fn space(&self) -> BoxFuture<'_, io::Result<VolumeSpace>> {
        self.blocking(|store| {
            let stat = rustix::fs::statvfs(&store.root.data_dir)?;
            let block = stat.f_frsize;
            Ok(VolumeSpace {
                free_bytes: stat.f_bavail.saturating_mul(block),
                total_bytes: stat.f_blocks.saturating_mul(block),
            })
        })
    }
}

/// Reads a whole [`BlobRead`], for tests.
#[cfg(test)]
pub(crate) async fn read_all(mut read: BlobRead) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    read.reader.read_to_end(&mut bytes).await?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn id(n: u8) -> Uuid {
        Uuid::from_bytes([n; 16])
    }

    #[tokio::test]
    async fn open_makes_the_folders_with_mode_0700_and_leaves_no_probe() {
        let temp = tempfile::tempdir().unwrap();
        let store = LocalBlobStore::open(temp.path()).await.unwrap();
        assert_eq!(store.data_dir(), temp.path());
        const DIRS: [&str; 4] = ["blobs", "tmp/uploads", "avatars", "tmp/avatars"];
        for dir in DIRS {
            let path = temp.path().join(dir);
            assert!(path.is_dir(), "{dir}");
            assert_eq!(mode(&path), 0o700, "{dir}");
            assert_eq!(fs::read_dir(&path).unwrap().count(), 0, "{dir}");
        }
        // Opening again works, sets the mode again, and removes probes that a crash left.
        fs::set_permissions(
            temp.path().join("avatars"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        fs::write(temp.path().join("blobs/.probe-left"), b"x").unwrap();
        fs::write(temp.path().join("tmp/uploads/.probe-left"), b"x").unwrap();
        fs::create_dir(temp.path().join("avatars/.probe-left")).unwrap();
        fs::create_dir(temp.path().join("tmp/avatars/.probe-left")).unwrap();
        LocalBlobStore::open(temp.path()).await.unwrap();
        for dir in DIRS {
            let path = temp.path().join(dir);
            assert_eq!(mode(&path), 0o700, "{dir}");
            assert_eq!(fs::read_dir(&path).unwrap().count(), 0, "{dir}");
        }
    }

    #[tokio::test]
    async fn open_fails_with_a_clear_error_for_a_missing_folder_or_a_file() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("nope");
        let text = LocalBlobStore::open(&missing)
            .await
            .unwrap_err()
            .to_string();
        assert!(text.starts_with("GTT_DATA_DIR: cannot open"), "{text}");
        assert!(text.contains(&missing.display().to_string()), "{text}");

        let file = temp.path().join("file");
        fs::write(&file, b"").unwrap();
        let text = LocalBlobStore::open(&file).await.unwrap_err().to_string();
        assert!(text.contains("not a folder"), "{text}");
    }

    #[tokio::test]
    async fn open_fails_on_a_read_only_folder() {
        let temp = tempfile::tempdir().unwrap();
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o500)).unwrap();
        if fs::write(temp.path().join("root-check"), b"").is_ok() {
            // Running as root (or with CAP_DAC_OVERRIDE), which writes through any mode: nothing to test.
            fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
            return;
        }
        let result = LocalBlobStore::open(temp.path()).await;
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let text = result.unwrap_err().to_string();
        assert!(text.starts_with("GTT_DATA_DIR: cannot create"), "{text}");
    }

    #[tokio::test]
    async fn open_sets_mode_0700_on_folders_that_exist() {
        let temp = tempfile::tempdir().unwrap();
        let (blobs, uploads) = (temp.path().join("blobs"), temp.path().join("tmp/uploads"));
        fs::create_dir_all(&blobs).unwrap();
        fs::create_dir_all(&uploads).unwrap();
        // Too open, and read-only: both are set to 0700, so the probe works.
        fs::set_permissions(&blobs, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&uploads, fs::Permissions::from_mode(0o500)).unwrap();
        LocalBlobStore::open(temp.path()).await.unwrap();
        assert_eq!(mode(&blobs), 0o700);
        assert_eq!(mode(&uploads), 0o700);
        assert_eq!(
            fs::read_dir(&uploads).unwrap().count(),
            0,
            "the probe is gone"
        );
    }

    #[tokio::test]
    async fn temp_files_take_writes_at_offsets_and_are_cut_to_the_last_write() {
        let store = LocalBlobStore::temp();
        let upload = id(1);
        store.create_temp(upload).await.unwrap();
        let path = store.temp_path(upload);
        assert_eq!(mode(&path), 0o600);
        assert_eq!(store.read_temp(upload).await.unwrap(), b"");
        assert_eq!(
            store.create_temp(upload).await.unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );

        store
            .write_temp(upload, 0, Bytes::from_static(b"hello"))
            .await
            .unwrap();
        store
            .write_temp(upload, 5, Bytes::from_static(b" world"))
            .await
            .unwrap();
        assert_eq!(store.read_temp(upload).await.unwrap(), b"hello world");

        // A retry after a lost commit writes at the old offset again: the extra bytes are cut off.
        store
            .write_temp(upload, 5, Bytes::from_static(b"!"))
            .await
            .unwrap();
        assert_eq!(store.read_temp(upload).await.unwrap(), b"hello!");
        // An empty write cuts the file too.
        store.write_temp(upload, 2, Bytes::new()).await.unwrap();
        assert_eq!(store.read_temp(upload).await.unwrap(), b"he");
        // A write past the end leaves zeros in the gap.
        store
            .write_temp(upload, 4, Bytes::from_static(b"x"))
            .await
            .unwrap();
        assert_eq!(store.read_temp(upload).await.unwrap(), b"he\0\0x");
        assert_eq!(mode(&path), 0o600);

        assert_eq!(store.temp_len(upload).await.unwrap(), 5);

        // No temp file: a write past offset 0 is an error, and nothing is made.
        assert_eq!(
            store
                .write_temp(id(2), 1, Bytes::from_static(b"x"))
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        assert!(!store.temp_path(id(2)).exists());
        assert_eq!(
            store.temp_len(id(2)).await.unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        // A write at offset 0 makes it ([ADR 0066] § L1).
        store
            .write_temp(id(2), 0, Bytes::from_static(b"x"))
            .await
            .unwrap();
        assert_eq!(store.read_temp(id(2)).await.unwrap(), b"x");
        assert_eq!(mode(&store.temp_path(id(2))), 0o600);
    }

    #[tokio::test]
    async fn promote_moves_the_temp_file_into_its_shard_folder() {
        let store = LocalBlobStore::temp();
        let upload = id(1);
        let key = Uuid::parse_str("ab3f0000-0000-4000-8000-000000000001").unwrap();
        store.create_temp(upload).await.unwrap();
        store
            .write_temp(upload, 0, Bytes::from_static(b"save data"))
            .await
            .unwrap();

        store.promote(upload, key).await.unwrap();
        let shard_dir = store.data_dir().join("blobs/ab");
        let blob = shard_dir.join("ab3f0000-0000-4000-8000-000000000001");
        assert_eq!(store.blob_path(key), blob);
        assert_eq!(mode(&shard_dir), 0o700);
        assert_eq!(mode(&blob), 0o600);
        assert_eq!(fs::read(&blob).unwrap(), b"save data");
        // A rename, not a copy: the temp file is gone.
        assert_eq!(
            store.read_temp(upload).await.unwrap_err().kind(),
            io::ErrorKind::NotFound
        );

        // A second blob in the same shard reuses the folder.
        let other = Uuid::parse_str("ab000000-0000-4000-8000-000000000002").unwrap();
        store.create_temp(id(2)).await.unwrap();
        store.promote(id(2), other).await.unwrap();
        assert!(store.blob_path(other).is_file());

        // No temp file: an error, and no blob appears.
        let missing = Uuid::new_v4();
        assert_eq!(
            store.promote(id(3), missing).await.unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(!store.blob_path(missing).exists());
    }

    async fn blob_with(store: &LocalBlobStore, key: Uuid, content: &'static [u8]) {
        let upload = Uuid::new_v4();
        store.create_temp(upload).await.unwrap();
        store
            .write_temp(upload, 0, Bytes::from_static(content))
            .await
            .unwrap();
        store.promote(upload, key).await.unwrap();
    }

    #[tokio::test]
    async fn blobs_are_read_by_range() {
        let store = LocalBlobStore::temp();
        let key = Uuid::new_v4();
        blob_with(&store, key, b"0123456789").await;

        let read = |start, len| {
            let store = store.clone();
            async move {
                let read = store.open_blob(key, start, len).await?;
                let total = read.len;
                Ok::<_, io::Error>((total, read_all(read).await?))
            }
        };
        assert_eq!(read(0, None).await.unwrap(), (10, b"0123456789".to_vec()));
        assert_eq!(read(3, Some(4)).await.unwrap(), (10, b"3456".to_vec()));
        assert_eq!(read(7, None).await.unwrap(), (10, b"789".to_vec()));
        // A length past the end reads to the end; the end itself is an empty read.
        assert_eq!(read(8, Some(100)).await.unwrap(), (10, b"89".to_vec()));
        assert_eq!(read(10, None).await.unwrap(), (10, Vec::new()));
        assert_eq!(read(0, Some(0)).await.unwrap(), (10, Vec::new()));
        assert_eq!(
            read(11, None).await.unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            store
                .open_blob(Uuid::new_v4(), 0, None)
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
    }

    #[tokio::test]
    async fn blobs_and_temp_files_are_deleted() {
        let store = LocalBlobStore::temp();
        let key = Uuid::new_v4();
        blob_with(&store, key, b"x").await;
        assert!(store.delete_blob(key).await.unwrap());
        assert!(!store.blob_path(key).exists());
        assert!(!store.delete_blob(key).await.unwrap());

        store.create_temp(id(1)).await.unwrap();
        assert!(store.delete_temp(id(1)).await.unwrap());
        assert!(!store.delete_temp(id(1)).await.unwrap());
    }

    #[tokio::test]
    async fn the_files_are_listed_with_their_modification_times() {
        let store = LocalBlobStore::temp();
        let before = SystemTime::now() - std::time::Duration::from_secs(5);
        let keys = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
        for key in keys {
            blob_with(&store, key, b"blob").await;
        }
        store.create_temp(id(7)).await.unwrap();
        store.create_temp(id(8)).await.unwrap();

        // Files the store never made are left out: other names, a key in the wrong shard, a folder.
        let blobs = store.data_dir().join("blobs");
        fs::write(blobs.join("stray"), b"").unwrap();
        fs::create_dir(blobs.join("zz")).unwrap();
        fs::write(blobs.join("zz").join(Uuid::new_v4().to_string()), b"").unwrap();
        let wrong = Uuid::parse_str("cd000000-0000-4000-8000-000000000000").unwrap();
        fs::create_dir_all(blobs.join("ab")).unwrap();
        fs::write(blobs.join("ab").join(wrong.to_string()), b"").unwrap();
        let uploads = store.data_dir().join("tmp/uploads");
        fs::write(uploads.join("not-an-id"), b"").unwrap();
        fs::write(uploads.join(id(9).simple().to_string()), b"").unwrap();
        fs::create_dir(uploads.join(id(10).to_string())).unwrap();

        let mut listed = store.list_blobs().await.unwrap();
        listed.sort_by_key(|file| file.id);
        let mut expected = keys.to_vec();
        expected.sort();
        assert_eq!(listed.iter().map(|f| f.id).collect::<Vec<_>>(), expected);
        assert!(listed.iter().all(|f| f.modified >= before));

        let mut temps = store.list_temps().await.unwrap();
        temps.sort_by_key(|file| file.id);
        assert_eq!(
            temps.iter().map(|f| f.id).collect::<Vec<_>>(),
            [id(7), id(8)]
        );
        assert!(temps.iter().all(|f| f.modified >= before));
    }

    #[tokio::test]
    async fn the_volume_has_free_and_total_space() {
        let store = LocalBlobStore::temp();
        let space = store.space().await.unwrap();
        assert!(space.total_bytes > 0);
        assert!(space.free_bytes <= space.total_bytes);
    }

    #[tokio::test]
    async fn the_store_works_as_a_trait_object() {
        let store: Arc<dyn BlobStore> = Arc::new(LocalBlobStore::temp());
        store.create_temp(id(1)).await.unwrap();
        store
            .write_temp(id(1), 0, Bytes::from_static(b"abc"))
            .await
            .unwrap();
        let key = Uuid::new_v4();
        store.promote(id(1), key).await.unwrap();
        let read = store.open_blob(key, 1, None).await.unwrap();
        assert_eq!(read_all(read).await.unwrap(), b"bc");
    }
}
