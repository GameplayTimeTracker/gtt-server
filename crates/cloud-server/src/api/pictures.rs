//! The profile picture routes ([ADR 0082] § Routes, [ADR 0083]). All are in the bearer group: the cookie or a bearer
//! token. A device needs `can_upload` to change anything (`403 devices.upload_not_allowed`); reading needs nothing.
//!
//! - `GET /api/v1/me/pictures` ([`list`]): [`ProfilePictures`].
//! - `POST /api/v1/me/pictures?x=&y=&size=` ([`upload`]): the image as the raw body (up to 10 MiB) with its
//!   `Content-Type`; `201` with [`ProfilePictures`], the new picture current.
//! - `PUT /api/v1/me/pictures/current` ([`pick`]): body [`PictureSelect`]; a picture of the history becomes current.
//! - `DELETE /api/v1/me/pictures/current` ([`remove`]): no current picture.
//! - `DELETE /api/v1/me/pictures/{id}` ([`delete`]): deletes a picture of the history; the current one is removed too.
//! - `GET /api/v1/pictures/{picture_id}/{size}` ([`image`]): one size as `image/webp`.
//!
//! The four writes count against the per-user picture limit (30 an hour, burst 10, per replica): `429 rate_limited`.
//! The limit is checked right after the credential, so a refused write costs nothing; every write counts, whatever its
//! outcome. No write leaves an audit row: the picture is the user's own data ([ADR 0083]).
//!
//! An upload is checked in this order, the cheap checks first: the crop query (`422` with
//! `crop: validation.invalid_body`), the `Content-Type` (`415`), the body (`413`, `408`), the magic number and the
//! header's size ([`pictures::check_input`]: `415`, `422`), then a conversion slot (`503 pictures.busy`) and the
//! conversion in a worker process ([`pictures::worker`]: `422`, also when it is killed at its deadline). The files go into place before the transaction; a failed transaction deletes them, and the
//! folders of the pictures it evicted are deleted after the commit ([`crate::pictures::store`]).
//!
//! The image route serves a picture to its owner, and to a cookie session while it is the current picture of an active
//! user. Every other case is `404`, as are a malformed picture ID and a size that is not `64`, `128`, `256` or `512`:
//! an ID tells nothing to a caller that may not see it. A picture whose row is there but whose file is not (a delete
//! that commits while the file is read) is `404` too.
//!
//! [ADR 0082]: ../../../../docs/decisions/0082-c3-wire-types-their-release-and-the-s3-routes.md
//! [ADR 0083]: ../../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md

use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use protocol::{PictureCrop, PictureCropQuery, PictureSelect, PictureSize, ProfilePictures};
use uuid::Uuid;

use crate::{
    AppState,
    api::{ApiJson, body_read_error},
    auth::{AuthAny, AuthAnyWith, CanUpload},
    downloads::DOWNLOAD_CSP,
    error::{ApiError, FieldError},
    hardening::{Cacheable, PICTURE_UPLOAD_LIMIT},
    pictures::{self, SourceType, rows},
};

/// The `Cache-Control` of a picture ([ADR 0083]): the bytes behind a picture ID never change.
///
/// [ADR 0083]: ../../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md
pub const PICTURE_CACHE_CONTROL: &str = "private, max-age=31536000, immutable";

/// A path ID; a malformed one is `404`.
fn parse_id(id: &str) -> Result<Uuid, ApiError> {
    Uuid::try_parse(id).map_err(|_| ApiError::NotFound)
}

/// The crop of the upload's query: all three of `x`, `y` and `size`, or none. Anything else (some of them, a `size`
/// of 0, a value that is not a number, an unknown parameter) is `422` with `crop: validation.invalid_body`.
fn crop(uri: &Uri) -> Result<Option<PictureCrop>, ApiError> {
    let invalid = || ApiError::field("crop", FieldError::InvalidBody);
    let Query(query) = Query::<PictureCropQuery>::try_from_uri(uri).map_err(|_| invalid())?;
    query.crop().map_err(|_| invalid())
}

/// `GET /api/v1/me/pictures` (either).
pub async fn list(
    State(state): State<AppState>,
    caller: AuthAny,
) -> Result<Json<ProfilePictures>, ApiError> {
    let mut conn = state.db().acquire().await?;
    Ok(Json(rows::load(&mut conn, caller.user().id).await?))
}

/// `POST /api/v1/me/pictures?x=&y=&size=` (either; a device needs `can_upload`). See the module docs.
pub async fn upload(
    State(state): State<AppState>,
    caller: AuthAnyWith<CanUpload>,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Result<(StatusCode, Json<ProfilePictures>), ApiError> {
    let user_id = caller.user().id;
    state.limits().check_picture_write(user_id)?;
    let crop = crop(&uri)?;
    let source =
        SourceType::from_content_type(&headers).ok_or(ApiError::PicturesUnsupportedType)?;
    let bytes = axum::body::to_bytes(body, PICTURE_UPLOAD_LIMIT)
        .await
        .map_err(|error| body_read_error(&error))?;
    pictures::check_input(source, &bytes)?;
    let converted = state.picture_slots().convert(source, bytes, crop).await?;

    let picture_id = Uuid::now_v7();
    let store = state.pictures();
    store
        .write(user_id, picture_id, converted.files)
        .await
        .map_err(ApiError::internal)?;
    let saved = save_upload(&state, user_id, picture_id, source).await;
    let (evicted, answer) = match saved {
        Ok(saved) => saved,
        Err(error) => {
            if let Err(delete_error) = store.delete_picture(user_id, picture_id).await {
                tracing::warn!(
                    picture = %picture_id,
                    error = %delete_error,
                    "cannot delete the files of a picture whose rows failed; the orphan sweep will"
                );
            }
            return Err(error);
        }
    };
    delete_folders(&state, user_id, &evicted).await;
    Ok((StatusCode::CREATED, Json(answer)))
}

/// The upload's transaction: the rows ([`rows::insert_current`]) and the answer. Returns the evicted pictures.
async fn save_upload(
    state: &AppState,
    user_id: Uuid,
    picture_id: Uuid,
    source: SourceType,
) -> Result<(Vec<Uuid>, ProfilePictures), ApiError> {
    let mut tx = state.db().begin().await?;
    let current = rows::lock_user(&mut tx, user_id)
        .await?
        .ok_or(ApiError::NotFound)?;
    let evicted = rows::insert_current(&mut tx, user_id, current, picture_id, source).await?;
    let answer = rows::load(&mut tx, user_id).await?;
    tx.commit().await?;
    Ok((evicted, answer))
}

/// Deletes the folders of pictures whose rows are gone. A failure is logged and left to the orphan sweep.
async fn delete_folders(state: &AppState, user_id: Uuid, picture_ids: &[Uuid]) {
    for &picture_id in picture_ids {
        if let Err(error) = state.pictures().delete_picture(user_id, picture_id).await {
            tracing::warn!(
                picture = %picture_id,
                error = %error,
                "cannot delete the files of a deleted picture; the orphan sweep will"
            );
        }
    }
}

/// `PUT /api/v1/me/pictures/current {picture_id}` (either; a device needs `can_upload`). `404` for a picture that is
/// not the caller's.
pub async fn pick(
    State(state): State<AppState>,
    caller: AuthAnyWith<CanUpload>,
    ApiJson(body): ApiJson<PictureSelect>,
) -> Result<Json<ProfilePictures>, ApiError> {
    let user_id = caller.user().id;
    state.limits().check_picture_write(user_id)?;
    let mut tx = state.db().begin().await?;
    let current = rows::lock_user(&mut tx, user_id)
        .await?
        .ok_or(ApiError::NotFound)?;
    if !rows::pick(&mut tx, user_id, current, body.picture_id).await? {
        return Err(ApiError::NotFound);
    }
    let answer = rows::load(&mut tx, user_id).await?;
    tx.commit().await?;
    Ok(Json(answer))
}

/// `DELETE /api/v1/me/pictures/current` (either; a device needs `can_upload`): the removal.
pub async fn remove(
    State(state): State<AppState>,
    caller: AuthAnyWith<CanUpload>,
) -> Result<Json<ProfilePictures>, ApiError> {
    let user_id = caller.user().id;
    state.limits().check_picture_write(user_id)?;
    let mut tx = state.db().begin().await?;
    let current = rows::lock_user(&mut tx, user_id)
        .await?
        .ok_or(ApiError::NotFound)?;
    rows::remove_current(&mut tx, user_id, current).await?;
    let answer = rows::load(&mut tx, user_id).await?;
    tx.commit().await?;
    Ok(Json(answer))
}

/// `DELETE /api/v1/me/pictures/{id}` (either; a device needs `can_upload`). `404` for a picture that is not the
/// caller's.
pub async fn delete(
    State(state): State<AppState>,
    caller: AuthAnyWith<CanUpload>,
    Path(id): Path<String>,
) -> Result<Json<ProfilePictures>, ApiError> {
    let user_id = caller.user().id;
    state.limits().check_picture_write(user_id)?;
    let picture_id = parse_id(&id)?;
    let mut tx = state.db().begin().await?;
    let current = rows::lock_user(&mut tx, user_id)
        .await?
        .ok_or(ApiError::NotFound)?;
    if !rows::delete(&mut tx, user_id, current, picture_id).await? {
        return Err(ApiError::NotFound);
    }
    let answer = rows::load(&mut tx, user_id).await?;
    tx.commit().await?;
    delete_folders(&state, user_id, &[picture_id]).await;
    Ok(Json(answer))
}

/// `GET /api/v1/pictures/{picture_id}/{size}` (either; a bearer token reads only its own user's pictures). See the
/// module docs.
pub async fn image(
    State(state): State<AppState>,
    caller: AuthAny,
    Path((picture_id, size)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let picture_id = parse_id(&picture_id)?;
    let size = PictureSize::parse(&size).ok_or(ApiError::NotFound)?;
    let mut conn = state.db().acquire().await?;
    let (owner, shown_to_others) = rows::visibility(&mut conn, picture_id)
        .await?
        .ok_or(ApiError::NotFound)?;
    drop(conn);
    let allowed =
        owner == caller.user().id || (matches!(caller, AuthAny::Session(_)) && shown_to_others);
    if !allowed {
        return Err(ApiError::NotFound);
    }
    let bytes = match state.pictures().read(owner, picture_id, size).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            tracing::info!(picture = %picture_id, "a picture row without its file");
            return Err(ApiError::NotFound);
        }
        Err(error) => return Err(ApiError::internal(error)),
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/webp"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(DOWNLOAD_CSP),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(PICTURE_CACHE_CONTROL),
    );
    let mut response = (headers, bytes).into_response();
    // Only this answer keeps its `Cache-Control`; every error is `no-store` ([`Cacheable`]).
    response.extensions_mut().insert(Cacheable);
    Ok(response)
}
