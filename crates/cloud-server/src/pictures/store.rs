//! The files of profile pictures on the data volume ([ADR 0083] § Files and rows): outside the blob store and the
//! quota.
//!
//! - `<data>/avatars/<user_id>/<picture_id>/{512,256,128,64}.webp`, folders `0700`, files `0600`. Every path is built
//!   from a [`Uuid`] that the server made, and a [`PictureSize`], never from client input.
//! - [`PictureStore::write`] writes the four files into `<data>/tmp/avatars/<picture_id>/`, `fsync`s them and the
//!   folder, and renames the folder into `avatars/<user_id>/`. A crash before the rename leaves the temp folder, one
//!   after it a folder without a row: the orphan sweep ([`crate::gc::sweep_picture_orphans`]) deletes both after 24
//!   hours.
//! - `avatars/` and `tmp/avatars/` are made at start, with the rename check, by [`crate::LocalBlobStore::open`]. A
//!   user's folder is made by the first upload.
//! - Blocking file I/O runs on Tokio's blocking pool.
//!
//! [ADR 0083]: ../../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md

use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use protocol::PictureSize;
use uuid::Uuid;

use crate::storage::StoredFile;

const FILE_MODE: u32 = 0o600;
const DIR_MODE: u32 = 0o700;

/// `<data>/avatars`.
pub fn avatars_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("avatars")
}

/// `<data>/tmp/avatars`.
pub fn temp_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("tmp").join("avatars")
}

/// The file name of a size: `512.webp`.
fn file_name(size: PictureSize) -> String {
    format!("{}.webp", size.as_str())
}

/// One user's folder, as the orphan sweep sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserFolder {
    pub user_id: Uuid,
    /// The folder's own modification time: the last time a picture folder came or went.
    pub modified: SystemTime,
    /// The picture folders in it, by picture ID.
    pub pictures: Vec<StoredFile>,
}

/// The folders of the picture store, as the orphan sweep sees them ([`PictureStore::list`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    pub users: Vec<UserFolder>,
    /// The folders under `tmp/avatars/`, by picture ID.
    pub temps: Vec<StoredFile>,
}

/// The picture files on a local (or local-like, shared) file system. Cheap to clone.
#[derive(Debug, Clone)]
pub struct PictureStore {
    root: Arc<Root>,
}

#[derive(Debug)]
struct Root {
    avatars: PathBuf,
    temp: PathBuf,
}

/// `fsync` of a folder, so a rename or a new entry in it survives a crash.
fn sync_dir(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

/// Deletes a folder and everything in it; `false` when there was none.
fn remove_dir_if_present(path: &Path) -> io::Result<bool> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// The folders of `dir` whose name is a UUID in its hyphenated form, with their modification times. Anything else is
/// left out: the store never made it, so the sweep must not touch it.
fn list_folders(dir: &Path) -> io::Result<Vec<StoredFile>> {
    let mut folders = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let Some(id) = entry.file_name().to_str().and_then(|name| {
            Uuid::try_parse(name)
                .ok()
                .filter(|id| id.to_string() == name)
        }) else {
            continue;
        };
        // `symlink_metadata`: a link is never followed, and is no folder of the store.
        let metadata = match fs::symlink_metadata(entry.path()) {
            Ok(metadata) => metadata,
            // Deleted since `read_dir` saw it.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if metadata.is_dir() {
            folders.push(StoredFile {
                id,
                modified: metadata.modified()?,
            });
        }
    }
    Ok(folders)
}

impl PictureStore {
    /// The store on the data folder `data_dir`. No I/O: the folders are made and checked at start
    /// ([`crate::LocalBlobStore::open`]).
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: Arc::new(Root {
                avatars: avatars_dir(data_dir),
                temp: temp_dir(data_dir),
            }),
        }
    }

    fn user_dir(&self, user_id: Uuid) -> PathBuf {
        self.root.avatars.join(user_id.to_string())
    }

    /// `avatars/<user_id>/<picture_id>`.
    pub fn picture_dir(&self, user_id: Uuid, picture_id: Uuid) -> PathBuf {
        self.user_dir(user_id).join(picture_id.to_string())
    }

    /// `tmp/avatars/<picture_id>`.
    pub fn temp_picture_dir(&self, picture_id: Uuid) -> PathBuf {
        self.root.temp.join(picture_id.to_string())
    }

    /// Runs `work` on the blocking pool with a clone of the store.
    async fn blocking<T, F>(&self, work: F) -> io::Result<T>
    where
        T: Send + 'static,
        F: FnOnce(Self) -> io::Result<T> + Send + 'static,
    {
        let store = self.clone();
        tokio::task::spawn_blocking(move || work(store))
            .await
            .map_err(io::Error::other)?
    }

    /// Writes the files of a new picture and moves its folder into place. See the module docs. A picture ID that has
    /// a temp folder already is an error ([`io::ErrorKind::AlreadyExists`]). On an error the temp folder is deleted.
    pub async fn write(
        &self,
        user_id: Uuid,
        picture_id: Uuid,
        files: Vec<(PictureSize, Vec<u8>)>,
    ) -> io::Result<()> {
        self.blocking(move |store| {
            let temp = store.temp_picture_dir(picture_id);
            DirBuilder::new().mode(DIR_MODE).create(&temp)?;
            let result = store.fill_and_move(&temp, user_id, picture_id, &files);
            if result.is_err() {
                let _ = fs::remove_dir_all(&temp);
            }
            result
        })
        .await
    }

    fn fill_and_move(
        &self,
        temp: &Path,
        user_id: Uuid,
        picture_id: Uuid,
        files: &[(PictureSize, Vec<u8>)],
    ) -> io::Result<()> {
        for (size, bytes) in files {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(FILE_MODE)
                .open(temp.join(file_name(*size)))?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        sync_dir(temp)?;
        let user_dir = self.user_dir(user_id);
        let target = self.picture_dir(user_id, picture_id);
        // Twice at most: the sweep may delete an empty user folder between its creation and the rename.
        for attempt in 0..2 {
            match DirBuilder::new().mode(DIR_MODE).create(&user_dir) {
                // A new user folder must survive a crash too.
                Ok(()) => sync_dir(&self.root.avatars)?,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            match fs::rename(temp, &target) {
                Ok(()) => break,
                Err(error) if error.kind() == io::ErrorKind::NotFound && attempt == 0 => {}
                Err(error) => return Err(error),
            }
        }
        sync_dir(&user_dir)?;
        sync_dir(&self.root.temp)
    }

    /// The file of one size of a picture.
    pub async fn read(
        &self,
        user_id: Uuid,
        picture_id: Uuid,
        size: PictureSize,
    ) -> io::Result<Vec<u8>> {
        let path = self.picture_dir(user_id, picture_id).join(file_name(size));
        tokio::fs::read(path).await
    }

    /// Deletes a picture's folder. `false` when there was none.
    pub async fn delete_picture(&self, user_id: Uuid, picture_id: Uuid) -> io::Result<bool> {
        self.blocking(move |store| remove_dir_if_present(&store.picture_dir(user_id, picture_id)))
            .await
    }

    /// Deletes a user's whole folder (the purge). `false` when there was none.
    pub async fn delete_user(&self, user_id: Uuid) -> io::Result<bool> {
        self.blocking(move |store| remove_dir_if_present(&store.user_dir(user_id)))
            .await
    }

    /// Deletes a temp folder. `false` when there was none.
    pub async fn delete_temp(&self, picture_id: Uuid) -> io::Result<bool> {
        self.blocking(move |store| remove_dir_if_present(&store.temp_picture_dir(picture_id)))
            .await
    }

    /// Deletes a user's folder when it is empty. `false` when it is not empty or not there.
    pub async fn delete_user_if_empty(&self, user_id: Uuid) -> io::Result<bool> {
        self.blocking(move |store| match fs::remove_dir(store.user_dir(user_id)) {
            Ok(()) => Ok(true),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                ) =>
            {
                Ok(false)
            }
            Err(error) => Err(error),
        })
        .await
    }

    /// Every user folder with its picture folders, and every temp folder. Names that are not a UUID are left out.
    pub async fn list(&self) -> io::Result<Listing> {
        self.blocking(|store| {
            let mut users = Vec::new();
            for user in list_folders(&store.root.avatars)? {
                let pictures = match list_folders(&store.user_dir(user.id)) {
                    Ok(pictures) => pictures,
                    // Deleted since the listing saw it.
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error),
                };
                users.push(UserFolder {
                    user_id: user.id,
                    modified: user.modified,
                    pictures,
                });
            }
            Ok(Listing {
                users,
                temps: list_folders(&store.root.temp)?,
            })
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::LocalBlobStore;

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn files() -> Vec<(PictureSize, Vec<u8>)> {
        PictureSize::ALL
            .into_iter()
            .map(|size| (size, size.as_str().as_bytes().to_vec()))
            .collect()
    }

    #[tokio::test]
    async fn write_moves_the_four_files_into_place_with_their_modes() {
        let blobs = LocalBlobStore::temp();
        let store = PictureStore::new(blobs.data_dir());
        let (user, picture) = (Uuid::now_v7(), Uuid::now_v7());
        store.write(user, picture, files()).await.unwrap();
        let dir = store.picture_dir(user, picture);
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(dir.parent().unwrap()), 0o700);
        for size in PictureSize::ALL {
            let path = dir.join(format!("{}.webp", size.as_str()));
            assert_eq!(mode(&path), 0o600);
            assert_eq!(
                store.read(user, picture, size).await.unwrap(),
                size.as_str().as_bytes()
            );
        }
        assert_eq!(fs::read_dir(&store.root.temp).unwrap().count(), 0);

        // A second picture of the same user goes next to it.
        let second = Uuid::now_v7();
        store.write(user, second, files()).await.unwrap();
        let listing = store.list().await.unwrap();
        assert_eq!(listing.users.len(), 1);
        let mut ids: Vec<Uuid> = listing.users[0].pictures.iter().map(|p| p.id).collect();
        ids.sort();
        assert_eq!(ids, [picture, second]);
        assert!(listing.temps.is_empty());

        assert!(store.delete_picture(user, picture).await.unwrap());
        assert!(!store.delete_picture(user, picture).await.unwrap());
        assert!(!store.delete_user_if_empty(user).await.unwrap());
        assert!(store.delete_user(user).await.unwrap());
        assert!(!store.delete_user(user).await.unwrap());
        assert!(!store.delete_user_if_empty(user).await.unwrap());
        assert_eq!(
            store
                .read(user, second, PictureSize::Px64)
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
    }

    #[tokio::test]
    async fn a_failed_write_leaves_no_temp_folder() {
        let blobs = LocalBlobStore::temp();
        let store = PictureStore::new(blobs.data_dir());
        let (user, picture) = (Uuid::now_v7(), Uuid::now_v7());
        // The same size twice: the second file exists already.
        let mut twice = files();
        twice.push(twice[0].clone());
        let error = store.write(user, picture, twice).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_dir(&store.root.temp).unwrap().count(), 0);
        assert!(!store.picture_dir(user, picture).exists());
    }

    #[tokio::test]
    async fn the_listing_leaves_out_names_that_are_not_ids() {
        let blobs = LocalBlobStore::temp();
        let store = PictureStore::new(blobs.data_dir());
        let user = Uuid::now_v7();
        fs::create_dir(store.root.avatars.join("not-an-id")).unwrap();
        fs::create_dir(store.root.avatars.join(user.simple().to_string())).unwrap();
        fs::write(store.root.avatars.join(Uuid::now_v7().to_string()), b"file").unwrap();
        fs::create_dir(store.root.temp.join("x")).unwrap();
        let temp = Uuid::now_v7();
        fs::create_dir(store.temp_picture_dir(temp)).unwrap();
        let listing = store.list().await.unwrap();
        assert!(listing.users.is_empty());
        assert_eq!(
            listing.temps.iter().map(|t| t.id).collect::<Vec<_>>(),
            [temp]
        );
    }
}
