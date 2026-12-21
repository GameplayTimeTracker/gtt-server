//! The rows of profile pictures ([ADR 0083] § Files and rows): `profile_pictures`, and `users.profile_picture_id`
//! with `users.profile_picture_updated_at`.
//!
//! Every change runs in the caller's transaction and first locks the user row `FOR NO KEY UPDATE` ([`lock_user`]), so
//! two changes of one user run one after the other, and the history count and the time are read under the lock.
//!
//! - The time of a change ([`NEXT_TIME`]) is the database's `clock_timestamp()` in whole milliseconds, and at least
//!   1 ms after the value before, so every change gets a later time than the one before (last write wins across
//!   devices, [ADR 0081]).
//! - A pick of the current picture and a removal without a current picture change nothing and keep the time.
//! - Deleting the current picture from the history is also a removal.
//! - The history is ordered by `created_at` and then by ID (UUIDv7): newest first in [`load`], oldest first for the
//!   eviction.
//!
//! [ADR 0081]: ../../../../docs/decisions/0081-s3-owner-decisions-the-fold-sgdb-images-profile-pictures-avatars-and-the-audit-log-view.md
//! [ADR 0083]: ../../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md

use protocol::{PICTURE_HISTORY_MAX, ProfilePicture, ProfilePictures, WireTime};
use sqlx::PgConnection;
use time::OffsetDateTime;
use uuid::Uuid;

use super::SourceType;

/// The SQL of the time of a change, on the `users` row being updated. See the module docs. `greatest` skips a
/// `NULL`, so the first change takes the clock as it is.
macro_rules! next_time {
    () => {
        "greatest(date_trunc('milliseconds', clock_timestamp()),
                  profile_picture_updated_at + interval '1 millisecond')"
    };
}

/// See [`next_time!`].
pub const NEXT_TIME: &str = next_time!();

fn wire_time(time: OffsetDateTime) -> Result<WireTime, sqlx::Error> {
    WireTime::try_from(time).map_err(|error| sqlx::Error::Decode(error.to_string().into()))
}

/// The user's pictures: the current one, the time of the last change, and the history, newest first.
pub async fn load(conn: &mut PgConnection, user_id: Uuid) -> Result<ProfilePictures, sqlx::Error> {
    let (current, updated_at): (Option<Uuid>, Option<OffsetDateTime>) = sqlx::query_as(
        "SELECT profile_picture_id, profile_picture_updated_at FROM users WHERE id = $1",
    )
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await?;
    let rows: Vec<(Uuid, OffsetDateTime)> = sqlx::query_as(
        "SELECT id, created_at FROM profile_pictures WHERE user_id = $1
         ORDER BY created_at DESC, id DESC",
    )
    .bind(user_id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(ProfilePictures {
        current,
        updated_at: updated_at.map(wire_time).transpose()?,
        pictures: rows
            .into_iter()
            .map(|(id, created_at)| {
                Ok(ProfilePicture {
                    id,
                    created_at: wire_time(created_at)?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()?,
    })
}

/// Locks the user row and returns the current picture. `None` for an unknown user or a tombstone.
pub async fn lock_user(
    conn: &mut PgConnection,
    user_id: Uuid,
) -> Result<Option<Option<Uuid>>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT profile_picture_id FROM users WHERE id = $1 AND deleted_at IS NULL FOR NO KEY UPDATE",
    )
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await
}

/// Makes `picture_id` (or none) the current picture, with a new time.
async fn set_current(
    conn: &mut PgConnection,
    user_id: Uuid,
    picture_id: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    sqlx::query(concat!(
        "UPDATE users SET profile_picture_id = $2, profile_picture_updated_at = ",
        next_time!(),
        " WHERE id = $1"
    ))
    .bind(user_id)
    .bind(picture_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The upload's rows, under the user row lock that the caller took ([`lock_user`], with `current`): deletes the oldest
/// pictures that are not current while the user has [`PICTURE_HISTORY_MAX`] or more, inserts `picture_id` and makes it
/// current. Returns the IDs of the deleted pictures, whose folders go after the commit.
pub async fn insert_current(
    conn: &mut PgConnection,
    user_id: Uuid,
    current: Option<Uuid>,
    picture_id: Uuid,
    source: SourceType,
) -> Result<Vec<Uuid>, sqlx::Error> {
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM profile_pictures WHERE user_id = $1")
        .bind(user_id)
        .fetch_one(&mut *conn)
        .await?;
    // Room for the new one: at most `PICTURE_HISTORY_MAX - 1` stay.
    let excess = (count + 1 - i64::from(PICTURE_HISTORY_MAX)).max(0);
    let evicted: Vec<Uuid> = if excess > 0 {
        sqlx::query_scalar(
            "DELETE FROM profile_pictures WHERE id IN (
                 SELECT id FROM profile_pictures
                 WHERE user_id = $1 AND id IS DISTINCT FROM $2
                 ORDER BY created_at, id
                 LIMIT $3)
             RETURNING id",
        )
        .bind(user_id)
        .bind(current)
        .bind(excess)
        .fetch_all(&mut *conn)
        .await?
    } else {
        Vec::new()
    };
    sqlx::query(
        "INSERT INTO profile_pictures (id, user_id, source_type, created_at)
         VALUES ($1, $2, $3, date_trunc('milliseconds', clock_timestamp()))",
    )
    .bind(picture_id)
    .bind(user_id)
    .bind(source.as_str())
    .execute(&mut *conn)
    .await?;
    set_current(conn, user_id, Some(picture_id)).await?;
    Ok(evicted)
}

/// `true` when `picture_id` is a picture of the user.
async fn owns(
    conn: &mut PgConnection,
    user_id: Uuid,
    picture_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM profile_pictures WHERE id = $1 AND user_id = $2)",
    )
    .bind(picture_id)
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await
}

/// The pick, under the user row lock (`current` from [`lock_user`]): `picture_id` becomes current. `false` when it is
/// not a picture of the user. The current picture again changes nothing.
pub async fn pick(
    conn: &mut PgConnection,
    user_id: Uuid,
    current: Option<Uuid>,
    picture_id: Uuid,
) -> Result<bool, sqlx::Error> {
    if !owns(conn, user_id, picture_id).await? {
        return Ok(false);
    }
    if current != Some(picture_id) {
        set_current(conn, user_id, Some(picture_id)).await?;
    }
    Ok(true)
}

/// The removal, under the user row lock: no current picture. Without one, nothing changes.
pub async fn remove_current(
    conn: &mut PgConnection,
    user_id: Uuid,
    current: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    if current.is_some() {
        set_current(conn, user_id, None).await?;
    }
    Ok(())
}

/// Deletes a picture of the history, under the user row lock; the current one is removed first. `false` when it is
/// not a picture of the user.
pub async fn delete(
    conn: &mut PgConnection,
    user_id: Uuid,
    current: Option<Uuid>,
    picture_id: Uuid,
) -> Result<bool, sqlx::Error> {
    if !owns(conn, user_id, picture_id).await? {
        return Ok(false);
    }
    if current == Some(picture_id) {
        set_current(conn, user_id, None).await?;
    }
    sqlx::query("DELETE FROM profile_pictures WHERE id = $1 AND user_id = $2")
        .bind(picture_id)
        .bind(user_id)
        .execute(&mut *conn)
        .await?;
    Ok(true)
}

/// Who may see a picture ([ADR 0083] § Serving): its owner, and whether it is the current picture of an active user
/// (not disabled, no pending deletion, not a tombstone). `None` for an unknown picture.
///
/// [ADR 0083]: ../../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md
pub async fn visibility(
    conn: &mut PgConnection,
    picture_id: Uuid,
) -> Result<Option<(Uuid, bool)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT p.user_id,
                coalesce(u.profile_picture_id = p.id, false)
                AND u.is_active AND u.deleted_at IS NULL AND u.deletion_requested_at IS NULL
         FROM profile_pictures p JOIN users u ON u.id = p.user_id
         WHERE p.id = $1",
    )
    .bind(picture_id)
    .fetch_optional(&mut *conn)
    .await
}
