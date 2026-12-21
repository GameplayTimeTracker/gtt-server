//! The error type for HTTP handlers, and its mapping to a status code and the stable JSON error shape
//! `{ code, message, details? }`.
//!
//! The UI branches on `code` and never parses `message`. The codes are the [`ErrorCode`] enum, which the web UI gets
//! as a string union in its generated bindings. `details` is set by `validation.failed` (an object that maps a field
//! name to a code such as `validation.password_too_short`) and by the save storage errors that carry numbers
//! ([`ErrorDetails`], [ADR 0060]).
//!
//! [ADR 0060]: ../../../docs/decisions/0060-save-storage-routes-limits-timeouts-and-error-codes.md
//!
//! An [`ApiError::Internal`] hides its cause from the client: the response says "internal server error", and the cause
//! goes to the log.

use std::collections::BTreeMap;

use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use protocol::{
    InvalidManifestDetails, MissingBlobsDetails, OffsetMismatchDetails, QuotaExceededDetails,
    UPLOAD_OFFSET_HEADER, UploadNotOpenDetails, UploadStatus,
};
use serde::Serialize;
use specta::Type;
use thiserror::Error;

/// Every error code of the API. Serialized as the dotted string in `#[serde(rename)]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub enum ErrorCode {
    #[serde(rename = "not_found")]
    NotFound,
    #[serde(rename = "auth.unauthenticated")]
    Unauthenticated,
    #[serde(rename = "auth.token_expired")]
    TokenExpired,
    #[serde(rename = "auth.invalid_credentials")]
    InvalidCredentials,
    #[serde(rename = "auth.password_change_required")]
    PasswordChangeRequired,
    #[serde(rename = "auth.forbidden")]
    Forbidden,
    #[serde(rename = "auth.busy")]
    Busy,
    #[serde(rename = "rate_limited")]
    RateLimited,
    #[serde(rename = "csrf.rejected")]
    CsrfRejected,
    #[serde(rename = "request.too_large")]
    TooLarge,
    #[serde(rename = "request.timeout")]
    Timeout,
    #[serde(rename = "request.range_not_satisfiable")]
    RangeNotSatisfiable,
    #[serde(rename = "validation.failed")]
    ValidationFailed,
    #[serde(rename = "setup.invalid_token")]
    SetupInvalidToken,
    #[serde(rename = "setup.already_done")]
    SetupAlreadyDone,
    #[serde(rename = "invite.invalid")]
    InviteInvalid,
    #[serde(rename = "registration.closed")]
    RegistrationClosed,
    #[serde(rename = "users.email_taken")]
    EmailTaken,
    #[serde(rename = "users.username_taken")]
    UsernameTaken,
    #[serde(rename = "users.last_admin")]
    LastAdmin,
    #[serde(rename = "users.cannot_disable_self")]
    CannotDisableSelf,
    #[serde(rename = "users.deletion_pending")]
    DeletionPending,
    #[serde(rename = "users.deletion_not_pending")]
    DeletionNotPending,
    #[serde(rename = "users.purge_due")]
    PurgeDue,
    #[serde(rename = "oauth.invalid_grant")]
    InvalidGrant,
    #[serde(rename = "oauth.invalid_client")]
    InvalidClient,
    #[serde(rename = "oauth.unsupported_grant_type")]
    UnsupportedGrantType,
    #[serde(rename = "devices.revoked")]
    DeviceRevoked,
    #[serde(rename = "games.sgdb_unknown")]
    GamesSgdbUnknown,
    #[serde(rename = "games.offset_out_of_range")]
    GamesOffsetOutOfRange,
    #[serde(rename = "games.not_mapped")]
    GamesNotMapped,
    #[serde(rename = "catalog.same_game")]
    CatalogSameGame,
    #[serde(rename = "catalog.already_merged")]
    CatalogAlreadyMerged,
    #[serde(rename = "sgdb.disabled")]
    SgdbDisabled,
    #[serde(rename = "sgdb.busy")]
    SgdbBusy,
    #[serde(rename = "sgdb.upstream_failed")]
    SgdbUpstreamFailed,
    #[serde(rename = "devices.upload_not_allowed")]
    DevicesUploadNotAllowed,
    #[serde(rename = "devices.download_not_allowed")]
    DevicesDownloadNotAllowed,
    #[serde(rename = "uploads.offset_mismatch")]
    UploadsOffsetMismatch,
    #[serde(rename = "uploads.size_exceeded")]
    UploadsSizeExceeded,
    #[serde(rename = "uploads.hash_mismatch")]
    UploadsHashMismatch,
    #[serde(rename = "uploads.not_open")]
    UploadsNotOpen,
    #[serde(rename = "uploads.too_many_open")]
    UploadsTooManyOpen,
    #[serde(rename = "uploads.blob_too_large")]
    UploadsBlobTooLarge,
    #[serde(rename = "uploads.busy")]
    UploadsBusy,
    #[serde(rename = "uploads.content_type")]
    UploadsContentType,
    #[serde(rename = "uploads.tus_version")]
    UploadsTusVersion,
    #[serde(rename = "storage.quota_exceeded")]
    StorageQuotaExceeded,
    #[serde(rename = "storage.disk_full")]
    StorageDiskFull,
    #[serde(rename = "snapshots.missing_blobs")]
    SnapshotsMissingBlobs,
    #[serde(rename = "snapshots.invalid_manifest")]
    SnapshotsInvalidManifest,
    #[serde(rename = "snapshots.not_in_trash")]
    SnapshotsNotInTrash,
    #[serde(rename = "snapshots.busy")]
    SnapshotsBusy,
    #[serde(rename = "admin.unlock_required")]
    AdminUnlockRequired,
    #[serde(rename = "admin.confirmation_mismatch")]
    AdminConfirmationMismatch,
    #[serde(rename = "presence.busy")]
    PresenceBusy,
    #[serde(rename = "presence.too_many")]
    PresenceTooMany,
    #[serde(rename = "pictures.unsupported_type")]
    PicturesUnsupportedType,
    #[serde(rename = "pictures.invalid")]
    PicturesInvalid,
    #[serde(rename = "pictures.busy")]
    PicturesBusy,
    #[serde(rename = "internal")]
    Internal,
}

impl ErrorCode {
    /// The code as the client sees it.
    pub fn as_str(self) -> &'static str {
        use protocol::codes;
        match self {
            Self::NotFound => codes::NOT_FOUND,
            Self::Unauthenticated => codes::AUTH_UNAUTHENTICATED,
            Self::TokenExpired => codes::AUTH_TOKEN_EXPIRED,
            Self::InvalidCredentials => codes::AUTH_INVALID_CREDENTIALS,
            Self::PasswordChangeRequired => codes::AUTH_PASSWORD_CHANGE_REQUIRED,
            Self::Forbidden => codes::AUTH_FORBIDDEN,
            Self::Busy => codes::AUTH_BUSY,
            Self::RateLimited => codes::RATE_LIMITED,
            Self::CsrfRejected => codes::CSRF_REJECTED,
            Self::TooLarge => codes::REQUEST_TOO_LARGE,
            Self::Timeout => codes::REQUEST_TIMEOUT,
            Self::RangeNotSatisfiable => codes::REQUEST_RANGE_NOT_SATISFIABLE,
            Self::ValidationFailed => codes::VALIDATION_FAILED,
            Self::SetupInvalidToken => codes::SETUP_INVALID_TOKEN,
            Self::SetupAlreadyDone => codes::SETUP_ALREADY_DONE,
            Self::InviteInvalid => codes::INVITE_INVALID,
            Self::RegistrationClosed => codes::REGISTRATION_CLOSED,
            Self::EmailTaken => codes::USERS_EMAIL_TAKEN,
            Self::UsernameTaken => codes::USERS_USERNAME_TAKEN,
            Self::LastAdmin => codes::USERS_LAST_ADMIN,
            Self::CannotDisableSelf => codes::USERS_CANNOT_DISABLE_SELF,
            Self::DeletionPending => codes::USERS_DELETION_PENDING,
            Self::DeletionNotPending => codes::USERS_DELETION_NOT_PENDING,
            Self::PurgeDue => codes::USERS_PURGE_DUE,
            Self::InvalidGrant => codes::OAUTH_INVALID_GRANT,
            Self::InvalidClient => codes::OAUTH_INVALID_CLIENT,
            Self::UnsupportedGrantType => codes::OAUTH_UNSUPPORTED_GRANT_TYPE,
            Self::DeviceRevoked => codes::DEVICES_REVOKED,
            Self::GamesSgdbUnknown => codes::GAMES_SGDB_UNKNOWN,
            Self::GamesOffsetOutOfRange => codes::GAMES_OFFSET_OUT_OF_RANGE,
            Self::GamesNotMapped => codes::GAMES_NOT_MAPPED,
            Self::CatalogSameGame => codes::CATALOG_SAME_GAME,
            Self::CatalogAlreadyMerged => codes::CATALOG_ALREADY_MERGED,
            Self::SgdbDisabled => codes::SGDB_DISABLED,
            Self::SgdbBusy => codes::SGDB_BUSY,
            Self::SgdbUpstreamFailed => codes::SGDB_UPSTREAM_FAILED,
            Self::DevicesUploadNotAllowed => codes::DEVICES_UPLOAD_NOT_ALLOWED,
            Self::DevicesDownloadNotAllowed => codes::DEVICES_DOWNLOAD_NOT_ALLOWED,
            Self::UploadsOffsetMismatch => codes::UPLOADS_OFFSET_MISMATCH,
            Self::UploadsSizeExceeded => codes::UPLOADS_SIZE_EXCEEDED,
            Self::UploadsHashMismatch => codes::UPLOADS_HASH_MISMATCH,
            Self::UploadsNotOpen => codes::UPLOADS_NOT_OPEN,
            Self::UploadsTooManyOpen => codes::UPLOADS_TOO_MANY_OPEN,
            Self::UploadsBlobTooLarge => codes::UPLOADS_BLOB_TOO_LARGE,
            Self::UploadsBusy => codes::UPLOADS_BUSY,
            Self::UploadsContentType => codes::UPLOADS_CONTENT_TYPE,
            Self::UploadsTusVersion => codes::UPLOADS_TUS_VERSION,
            Self::StorageQuotaExceeded => codes::STORAGE_QUOTA_EXCEEDED,
            Self::StorageDiskFull => codes::STORAGE_DISK_FULL,
            Self::SnapshotsMissingBlobs => codes::SNAPSHOTS_MISSING_BLOBS,
            Self::SnapshotsInvalidManifest => codes::SNAPSHOTS_INVALID_MANIFEST,
            Self::SnapshotsNotInTrash => codes::SNAPSHOTS_NOT_IN_TRASH,
            Self::SnapshotsBusy => codes::SNAPSHOTS_BUSY,
            Self::AdminUnlockRequired => codes::ADMIN_UNLOCK_REQUIRED,
            Self::AdminConfirmationMismatch => codes::ADMIN_CONFIRMATION_MISMATCH,
            Self::PresenceBusy => codes::PRESENCE_BUSY,
            Self::PresenceTooMany => codes::PRESENCE_TOO_MANY,
            Self::PicturesUnsupportedType => codes::PICTURES_UNSUPPORTED_TYPE,
            Self::PicturesInvalid => codes::PICTURES_INVALID,
            Self::PicturesBusy => codes::PICTURES_BUSY,
            Self::Internal => codes::INTERNAL,
        }
    }
}

/// The code of one invalid field, in the `details` of `validation.failed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Type)]
pub enum FieldError {
    /// The field is missing or empty.
    #[serde(rename = "validation.required")]
    Required,
    #[serde(rename = "validation.email_invalid")]
    EmailInvalid,
    #[serde(rename = "validation.username_too_short")]
    UsernameTooShort,
    #[serde(rename = "validation.username_too_long")]
    UsernameTooLong,
    /// A character that is not a letter, a digit, `_`, `-` or `.`, or punctuation at the start or the end.
    #[serde(rename = "validation.username_invalid")]
    UsernameInvalid,
    #[serde(rename = "validation.display_name_too_long")]
    DisplayNameTooLong,
    #[serde(rename = "validation.display_name_invalid")]
    DisplayNameInvalid,
    #[serde(rename = "validation.password_too_short")]
    PasswordTooShort,
    #[serde(rename = "validation.password_too_long")]
    PasswordTooLong,
    /// `current_password` of a password change does not match.
    #[serde(rename = "validation.current_password_wrong")]
    CurrentPasswordWrong,
    /// `new_password` of a password change is the current password.
    #[serde(rename = "validation.password_unchanged")]
    PasswordUnchanged,
    /// The request body is not JSON of the expected shape.
    #[serde(rename = "validation.invalid_body")]
    InvalidBody,
    /// A role name that does not exist.
    #[serde(rename = "validation.role_unknown")]
    RoleUnknown,
    /// A number outside its allowed range, for example an invite lifetime.
    #[serde(rename = "validation.out_of_range")]
    OutOfRange,
    /// A `tz` that is not an IANA zone of the bundled database ([ADR 0048]).
    ///
    /// [ADR 0048]: ../../../docs/decisions/0048-the-m6-web-ui-games-sessions-stats-devices-consent.md
    #[serde(rename = "validation.time_zone_unknown")]
    TimeZoneUnknown,
    /// A hash that is not 64 lower-case hex digits ([ADR 0060]).
    ///
    /// [ADR 0060]: ../../../docs/decisions/0060-save-storage-routes-limits-timeouts-and-error-codes.md
    #[serde(rename = "validation.sha256_invalid")]
    Sha256Invalid,
}

/// `{ field: code }` of a `validation.failed` error. Ordered, so the JSON is stable.
pub type FieldErrors = BTreeMap<&'static str, FieldError>;

#[derive(Debug, Error)]
pub enum ApiError {
    /// No API route or resource matches the request.
    #[error("not found")]
    NotFound,
    /// No valid session or bearer token.
    #[error("not logged in")]
    Unauthenticated,
    /// The bearer access token has expired: the desktop refreshes and retries ([ADR 0043]).
    ///
    /// [ADR 0043]: ../../../docs/decisions/0043-desktop-pairing-oauth-devices-token-rotation-revocation.md
    #[error("the access token has expired")]
    TokenExpired,
    /// Wrong email or password, an unknown email or a disabled account. One error for all of them.
    #[error("wrong email or password")]
    InvalidCredentials,
    #[error("the password must be changed first")]
    PasswordChangeRequired,
    #[error("not allowed")]
    Forbidden,
    /// Every password hashing slot is in use ([ADR 0037]). `Retry-After: 1`.
    ///
    /// [ADR 0037]: ../../../docs/decisions/0037-accounts-passwords-bootstrap-registration-invites.md
    #[error("the server is busy, try again in a second")]
    Busy,
    /// A rate limit ([ADR 0039]). `Retry-After` in seconds.
    ///
    /// [ADR 0039]: ../../../docs/decisions/0039-http-hardening-headers-limits-proxies-rate-limits.md
    #[error("too many requests")]
    RateLimited { retry_after_secs: u64 },
    #[error("the request failed the CSRF check")]
    CsrfRejected,
    #[error("the request body is too large")]
    TooLarge,
    /// The request body stalled for 10 s, or the request took over 30 s ([ADR 0042]).
    ///
    /// [ADR 0042]: ../../../docs/decisions/0042-m5-security-review-decisions.md
    #[error("the request took too long")]
    Timeout,
    /// A `Range` that does not fit the blob ([ADR 0063]). `416`, with `Content-Range: bytes */<size>`.
    ///
    /// [ADR 0063]: ../../../docs/decisions/0063-downloads-the-streamed-zip-range-and-headers.md
    #[error("the range does not fit the file")]
    RangeNotSatisfiable { size: u64 },
    #[error("some fields are not valid")]
    Validation(FieldErrors),
    #[error("the setup token is not valid")]
    SetupInvalidToken,
    #[error("the server is already set up")]
    SetupAlreadyDone,
    #[error("the invite is not valid")]
    InviteInvalid,
    #[error("registration is closed")]
    RegistrationClosed,
    #[error("the email is already in use")]
    EmailTaken,
    #[error("the username is already in use")]
    UsernameTaken,
    #[error("the last active admin must stay an active admin")]
    LastAdmin,
    #[error("you cannot disable your own account")]
    CannotDisableSelf,
    /// An enable of a user whose deletion is pending: cancel the deletion instead ([ADR 0077]).
    ///
    /// [ADR 0077]: ../../../docs/decisions/0077-disabling-and-deleting-users-as-built.md
    #[error("the user's deletion is pending")]
    DeletionPending,
    /// A cancel of a deletion that is not pending.
    #[error("the user's deletion is not pending")]
    DeletionNotPending,
    /// A cancel of a deletion whose purge is due: the purge may have deleted the user's files already ([ADR 0077]).
    ///
    /// [ADR 0077]: ../../../docs/decisions/0077-disabling-and-deleting-users-as-built.md
    #[error("the user's purge is due; the deletion cannot be cancelled")]
    PurgeDue,
    /// `/oauth/token`: a code that is unknown, used, expired or fails PKCE. `400 oauth.invalid_grant`.
    #[error("the authorization code is not valid")]
    InvalidCode,
    /// `/oauth/token`: a refresh token that does not work. `401 oauth.invalid_grant`.
    #[error("the refresh token is not valid")]
    InvalidRefreshToken,
    /// `/oauth/token`: a `client_id` other than `gtt-desktop`.
    #[error("unknown client")]
    InvalidClient,
    /// `/oauth/token`: a `grant_type` other than `authorization_code` or `refresh_token`.
    #[error("unsupported grant type")]
    UnsupportedGrantType,
    /// A change to a revoked device.
    #[error("the device is revoked")]
    DeviceRevoked,
    /// `:map` to an SGDB ID that SGDB does not know, or one out of range ([ADR 0045]). `422`.
    ///
    /// [ADR 0045]: ../../../docs/decisions/0045-game-identity-and-mapping.md
    #[error("SteamGridDB does not know this game")]
    GamesSgdbUnknown,
    /// `:map` with an imported offset outside 0 to 360 000 000 s. `422`.
    #[error("the imported playtime is out of range")]
    GamesOffsetOutOfRange,
    /// The SGDB proxy is off: the server has no `GTT_SGDB_API_KEY` ([ADR 0046]).
    ///
    /// [ADR 0046]: ../../../docs/decisions/0046-sgdb-proxy-search-and-game-lookup-in-m6.md
    #[error("the SteamGridDB proxy is off")]
    SgdbDisabled,
    /// The global upstream limit would make the request wait over 5 s. `Retry-After` in seconds.
    #[error("SteamGridDB is busy, try again later")]
    SgdbBusy { retry_after_secs: u64 },
    /// SGDB did not answer, or answered with an error.
    #[error("SteamGridDB did not answer")]
    SgdbUpstreamFailed,
    /// A save storage route that needs `can_upload`, called by a device without it ([ADR 0060]). `403`.
    ///
    /// [ADR 0060]: ../../../docs/decisions/0060-save-storage-routes-limits-timeouts-and-error-codes.md
    #[error("this device may not upload saves")]
    DevicesUploadNotAllowed,
    /// A snapshot read that needs `can_download`, called by a device without it ([ADR 0060]). `403`.
    ///
    /// [ADR 0060]: ../../../docs/decisions/0060-save-storage-routes-limits-timeouts-and-error-codes.md
    #[error("this device may not download saves")]
    DevicesDownloadNotAllowed,
    /// A `PATCH` whose `Upload-Offset` is not the upload's offset. `409`, the offset in `details` and in the
    /// `Upload-Offset` header ([ADR 0061]).
    ///
    /// [ADR 0061]: ../../../docs/decisions/0061-uploads-the-blob-store-and-quotas.md
    #[error("the upload is at another offset")]
    UploadsOffsetMismatch { offset: u64 },
    /// The chunk would go past the declared size. `413`.
    #[error("the chunk goes past the size of the upload")]
    UploadsSizeExceeded,
    /// The bytes do not hash to the declared SHA-256; the upload is `failed`. `422`.
    #[error("the uploaded bytes do not match the SHA-256")]
    UploadsHashMismatch,
    /// The upload is not `open`. `409`, its status in `details`.
    #[error("the upload is not open")]
    UploadsNotOpen { status: UploadStatus },
    /// The user has [`protocol::MAX_OPEN_UPLOADS`] open uploads. `409`.
    #[error("too many open uploads")]
    UploadsTooManyOpen,
    /// The declared size is over `GTT_MAX_BLOB_BYTES`. `422`.
    #[error("the file is too large")]
    UploadsBlobTooLarge,
    /// No chunk slot within 5 s ([ADR 0061]). `503`, `Retry-After: 1`.
    #[error("the server is busy, try again in a second")]
    UploadsBusy,
    /// A `PATCH` without `Content-Type: application/offset+octet-stream`. `415`.
    #[error("a chunk must be sent as application/offset+octet-stream")]
    UploadsContentType,
    /// A `Tus-Resumable` header other than `1.0.0`. `412`.
    #[error("only tus 1.0.0 is supported")]
    UploadsTusVersion,
    /// The upload would go over the user's quota. `403`, the numbers in `details`.
    #[error("the storage quota is exceeded")]
    StorageQuotaExceeded(QuotaExceededDetails),
    /// The data volume has less than `GTT_MIN_FREE_BYTES` free. `503`, `Retry-After: 600`.
    #[error("the server's storage is full")]
    StorageDiskFull,
    /// A snapshot commit that names hashes the user has no blob for ([ADR 0062]). `422`, every missing hash once in
    /// `details`.
    ///
    /// [ADR 0062]: ../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md
    #[error("some files of the snapshot are not uploaded")]
    SnapshotsMissingBlobs(MissingBlobsDetails),
    /// A snapshot manifest that breaks a rule ([ADR 0062]). `422`, the reason and the index in `details`.
    #[error("the snapshot manifest is not valid")]
    SnapshotsInvalidManifest(InvalidManifestDetails),
    /// `:undelete` or `:purge` of a snapshot that is not in the trash ([ADR 0060]). `409`.
    ///
    /// [ADR 0060]: ../../../docs/decisions/0060-save-storage-routes-limits-timeouts-and-error-codes.md
    #[error("the snapshot is not in the trash")]
    SnapshotsNotInTrash,
    /// No commit slot within 5 s ([ADR 0066]). `503`, `Retry-After: 1`.
    ///
    /// [ADR 0066]: ../../../docs/decisions/0066-s1-security-review-decisions.md
    #[error("the server is busy, try again in a second")]
    SnapshotsBusy,
    /// An admin save route without a live unlock of the user game ([ADR 0064]). `403`.
    ///
    /// [ADR 0064]: ../../../docs/decisions/0064-admin-storage-quotas-and-save-access.md
    #[error("open the saves of this game with the confirmation string first")]
    AdminUnlockRequired,
    /// An unlock whose confirmation string is not `<username>/<game display name>` ([ADR 0064]). `422`.
    ///
    /// [ADR 0064]: ../../../docs/decisions/0064-admin-storage-quotas-and-save-access.md
    #[error("the confirmation string does not match")]
    AdminConfirmationMismatch,
    /// A presence write for a game that this device has not mapped, or whose user game is deleted ([ADR 0072]).
    /// `409`; the desktop resolves the game again.
    ///
    /// [ADR 0072]: ../../../docs/decisions/0072-c2-social-wire-types-their-release-and-the-s2-routes.md
    #[error("this game is not mapped on this device")]
    GamesNotMapped,
    /// A catalog merge of a game into itself ([ADR 0085]). `409`.
    ///
    /// [ADR 0085]: ../../../docs/decisions/0085-the-catalog-merge-and-the-fold.md
    #[error("a game cannot be merged into itself")]
    CatalogSameGame,
    /// A catalog merge whose source or target was merged already ([ADR 0085]). `409`.
    ///
    /// [ADR 0085]: ../../../docs/decisions/0085-the-catalog-merge-and-the-fold.md
    #[error("the game or the target was merged already")]
    CatalogAlreadyMerged,
    /// The replica holds its most presence streams ([ADR 0075]). `503`, `Retry-After: 30`.
    ///
    /// [ADR 0075]: ../../../docs/decisions/0075-presence-the-sse-feed-and-the-relay-between-replicas.md
    #[error("the server holds too many live streams, try again later")]
    PresenceBusy,
    /// A new live session of a user who has [`protocol::PRESENCE_MAX_LIVE_PER_USER`] already. `409`.
    #[error("too many games are live")]
    PresenceTooMany,
    /// A picture upload whose `Content-Type` is not JPEG, PNG, WebP or SVG, or whose bytes are not the declared format
    /// ([ADR 0082]). `415`.
    ///
    /// [ADR 0082]: ../../../docs/decisions/0082-c3-wire-types-their-release-and-the-s3-routes.md
    #[error("this image format is not supported: use JPEG, PNG, WebP or SVG")]
    PicturesUnsupportedType,
    /// A picture that does not decode, is too large in pixels, breaks an SVG limit, or took too long to convert
    /// ([ADR 0083]). `422`.
    ///
    /// [ADR 0083]: ../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md
    #[error("the image cannot be used as a profile picture")]
    PicturesInvalid,
    /// No conversion slot within 10 s ([ADR 0082]). `503`, `Retry-After: 5`.
    ///
    /// [ADR 0082]: ../../../docs/decisions/0082-c3-wire-types-their-release-and-the-s3-routes.md
    #[error("the server is busy converting pictures, try again in a few seconds")]
    PicturesBusy,
    /// A bug or an infrastructure failure. The cause is logged, never sent.
    #[error("internal server error")]
    Internal(#[source] anyhow::Error),
}

impl ApiError {
    /// A `validation.failed` error for one field.
    pub fn field(name: &'static str, error: FieldError) -> Self {
        Self::Validation(FieldErrors::from([(name, error)]))
    }

    pub fn internal(error: impl Into<anyhow::Error>) -> Self {
        Self::Internal(error.into())
    }

    pub fn status(&self) -> StatusCode {
        match self {
            Self::NotFound | Self::SgdbDisabled => StatusCode::NOT_FOUND,
            Self::SgdbBusy { .. }
            | Self::UploadsBusy
            | Self::SnapshotsBusy
            | Self::StorageDiskFull
            | Self::PresenceBusy
            | Self::PicturesBusy => StatusCode::SERVICE_UNAVAILABLE,
            Self::SgdbUpstreamFailed => StatusCode::BAD_GATEWAY,
            Self::Unauthenticated
            | Self::TokenExpired
            | Self::InvalidCredentials
            | Self::InvalidRefreshToken
            | Self::InvalidClient => StatusCode::UNAUTHORIZED,
            Self::InvalidCode | Self::UnsupportedGrantType => StatusCode::BAD_REQUEST,
            Self::PasswordChangeRequired
            | Self::Forbidden
            | Self::CsrfRejected
            | Self::SetupInvalidToken
            | Self::InviteInvalid
            | Self::RegistrationClosed
            | Self::DevicesUploadNotAllowed
            | Self::DevicesDownloadNotAllowed
            | Self::StorageQuotaExceeded(_)
            | Self::AdminUnlockRequired => StatusCode::FORBIDDEN,
            Self::Busy | Self::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
            Self::TooLarge | Self::UploadsSizeExceeded => StatusCode::PAYLOAD_TOO_LARGE,
            Self::UploadsContentType | Self::PicturesUnsupportedType => {
                StatusCode::UNSUPPORTED_MEDIA_TYPE
            }
            Self::UploadsTusVersion => StatusCode::PRECONDITION_FAILED,
            Self::Timeout => StatusCode::REQUEST_TIMEOUT,
            Self::RangeNotSatisfiable { .. } => StatusCode::RANGE_NOT_SATISFIABLE,
            Self::Validation(_)
            | Self::GamesSgdbUnknown
            | Self::GamesOffsetOutOfRange
            | Self::UploadsHashMismatch
            | Self::UploadsBlobTooLarge
            | Self::SnapshotsMissingBlobs(_)
            | Self::SnapshotsInvalidManifest(_)
            | Self::AdminConfirmationMismatch
            | Self::PicturesInvalid => StatusCode::UNPROCESSABLE_ENTITY,
            Self::SetupAlreadyDone
            | Self::EmailTaken
            | Self::UsernameTaken
            | Self::LastAdmin
            | Self::CannotDisableSelf
            | Self::DeletionPending
            | Self::DeletionNotPending
            | Self::PurgeDue
            | Self::DeviceRevoked
            | Self::UploadsOffsetMismatch { .. }
            | Self::UploadsNotOpen { .. }
            | Self::UploadsTooManyOpen
            | Self::SnapshotsNotInTrash
            | Self::GamesNotMapped
            | Self::CatalogSameGame
            | Self::CatalogAlreadyMerged
            | Self::PresenceTooMany => StatusCode::CONFLICT,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// The stable, machine-readable code. Clients branch on this value.
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::Unauthenticated => ErrorCode::Unauthenticated,
            Self::TokenExpired => ErrorCode::TokenExpired,
            Self::InvalidCredentials => ErrorCode::InvalidCredentials,
            Self::PasswordChangeRequired => ErrorCode::PasswordChangeRequired,
            Self::Forbidden => ErrorCode::Forbidden,
            Self::Busy => ErrorCode::Busy,
            Self::RateLimited { .. } => ErrorCode::RateLimited,
            Self::CsrfRejected => ErrorCode::CsrfRejected,
            Self::TooLarge => ErrorCode::TooLarge,
            Self::Timeout => ErrorCode::Timeout,
            Self::RangeNotSatisfiable { .. } => ErrorCode::RangeNotSatisfiable,
            Self::Validation(_) => ErrorCode::ValidationFailed,
            Self::SetupInvalidToken => ErrorCode::SetupInvalidToken,
            Self::SetupAlreadyDone => ErrorCode::SetupAlreadyDone,
            Self::InviteInvalid => ErrorCode::InviteInvalid,
            Self::RegistrationClosed => ErrorCode::RegistrationClosed,
            Self::EmailTaken => ErrorCode::EmailTaken,
            Self::UsernameTaken => ErrorCode::UsernameTaken,
            Self::LastAdmin => ErrorCode::LastAdmin,
            Self::CannotDisableSelf => ErrorCode::CannotDisableSelf,
            Self::DeletionPending => ErrorCode::DeletionPending,
            Self::DeletionNotPending => ErrorCode::DeletionNotPending,
            Self::PurgeDue => ErrorCode::PurgeDue,
            Self::InvalidCode | Self::InvalidRefreshToken => ErrorCode::InvalidGrant,
            Self::InvalidClient => ErrorCode::InvalidClient,
            Self::UnsupportedGrantType => ErrorCode::UnsupportedGrantType,
            Self::DeviceRevoked => ErrorCode::DeviceRevoked,
            Self::GamesSgdbUnknown => ErrorCode::GamesSgdbUnknown,
            Self::GamesOffsetOutOfRange => ErrorCode::GamesOffsetOutOfRange,
            Self::SgdbDisabled => ErrorCode::SgdbDisabled,
            Self::SgdbBusy { .. } => ErrorCode::SgdbBusy,
            Self::SgdbUpstreamFailed => ErrorCode::SgdbUpstreamFailed,
            Self::DevicesUploadNotAllowed => ErrorCode::DevicesUploadNotAllowed,
            Self::DevicesDownloadNotAllowed => ErrorCode::DevicesDownloadNotAllowed,
            Self::UploadsOffsetMismatch { .. } => ErrorCode::UploadsOffsetMismatch,
            Self::UploadsSizeExceeded => ErrorCode::UploadsSizeExceeded,
            Self::UploadsHashMismatch => ErrorCode::UploadsHashMismatch,
            Self::UploadsNotOpen { .. } => ErrorCode::UploadsNotOpen,
            Self::UploadsTooManyOpen => ErrorCode::UploadsTooManyOpen,
            Self::UploadsBlobTooLarge => ErrorCode::UploadsBlobTooLarge,
            Self::UploadsBusy => ErrorCode::UploadsBusy,
            Self::UploadsContentType => ErrorCode::UploadsContentType,
            Self::UploadsTusVersion => ErrorCode::UploadsTusVersion,
            Self::StorageQuotaExceeded(_) => ErrorCode::StorageQuotaExceeded,
            Self::StorageDiskFull => ErrorCode::StorageDiskFull,
            Self::SnapshotsMissingBlobs(_) => ErrorCode::SnapshotsMissingBlobs,
            Self::SnapshotsInvalidManifest(_) => ErrorCode::SnapshotsInvalidManifest,
            Self::SnapshotsNotInTrash => ErrorCode::SnapshotsNotInTrash,
            Self::SnapshotsBusy => ErrorCode::SnapshotsBusy,
            Self::AdminUnlockRequired => ErrorCode::AdminUnlockRequired,
            Self::AdminConfirmationMismatch => ErrorCode::AdminConfirmationMismatch,
            Self::GamesNotMapped => ErrorCode::GamesNotMapped,
            Self::CatalogSameGame => ErrorCode::CatalogSameGame,
            Self::CatalogAlreadyMerged => ErrorCode::CatalogAlreadyMerged,
            Self::PresenceBusy => ErrorCode::PresenceBusy,
            Self::PresenceTooMany => ErrorCode::PresenceTooMany,
            Self::PicturesUnsupportedType => ErrorCode::PicturesUnsupportedType,
            Self::PicturesInvalid => ErrorCode::PicturesInvalid,
            Self::PicturesBusy => ErrorCode::PicturesBusy,
            Self::Internal(_) => ErrorCode::Internal,
        }
    }

    fn retry_after_secs(&self) -> Option<u64> {
        match self {
            Self::Busy | Self::UploadsBusy | Self::SnapshotsBusy => Some(1),
            Self::StorageDiskFull => Some(600),
            Self::PresenceBusy => Some(30),
            Self::PicturesBusy => Some(5),
            Self::RateLimited { retry_after_secs } | Self::SgdbBusy { retry_after_secs } => {
                Some((*retry_after_secs).max(1))
            }
            _ => None,
        }
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(error: sqlx::Error) -> Self {
        Self::Internal(error.into())
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> Self {
        Self::Internal(error)
    }
}

/// The JSON body of every API error: `{ code, message, details? }`.
#[derive(Debug, Serialize, Type)]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: String,
    /// Set by `validation.failed` (`{ field: code }`) and by the save storage errors of [`ErrorDetails`].
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub details: Option<ErrorDetails>,
}

/// The `details` of an error, by code. Untagged: the client knows the shape from `code`.
#[derive(Debug, Serialize, Type)]
#[serde(untagged)]
pub enum ErrorDetails {
    /// `validation.failed`: `{ field: code }`.
    Fields(BTreeMap<String, FieldError>),
    /// `uploads.offset_mismatch`: `{ offset }`.
    OffsetMismatch(OffsetMismatchDetails),
    /// `uploads.not_open`: `{ status }`.
    UploadNotOpen(UploadNotOpenDetails),
    /// `storage.quota_exceeded`: `{ quota_bytes, used_bytes, reserved_bytes }`.
    QuotaExceeded(QuotaExceededDetails),
    /// `snapshots.missing_blobs`: `{ missing }`.
    MissingBlobs(MissingBlobsDetails),
    /// `snapshots.invalid_manifest`: `{ reason, index? }`.
    InvalidManifest(InvalidManifestDetails),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        if let Self::Internal(error) = &self {
            tracing::error!(error = format!("{error:#}"), "internal error");
        }
        let details = match &self {
            Self::Validation(fields) => Some(ErrorDetails::Fields(
                fields
                    .iter()
                    .map(|(&name, &error)| (name.to_owned(), error))
                    .collect(),
            )),
            &Self::UploadsOffsetMismatch { offset } => {
                Some(ErrorDetails::OffsetMismatch(OffsetMismatchDetails {
                    offset,
                }))
            }
            &Self::UploadsNotOpen { status } => {
                Some(ErrorDetails::UploadNotOpen(UploadNotOpenDetails { status }))
            }
            &Self::StorageQuotaExceeded(details) => Some(ErrorDetails::QuotaExceeded(details)),
            Self::SnapshotsMissingBlobs(details) => {
                Some(ErrorDetails::MissingBlobs(details.clone()))
            }
            &Self::SnapshotsInvalidManifest(details) => {
                Some(ErrorDetails::InvalidManifest(details))
            }
            _ => None,
        };
        let body = ErrorBody {
            code: self.code(),
            message: self.to_string(),
            details,
        };
        let mut response = (self.status(), Json(body)).into_response();
        if let Some(secs) = self.retry_after_secs() {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(secs));
        }
        if let Self::UploadsOffsetMismatch { offset } = self {
            response
                .headers_mut()
                .insert(UPLOAD_OFFSET_HEADER, HeaderValue::from(offset));
        }
        if let Self::RangeNotSatisfiable { size } = self
            && let Ok(value) = HeaderValue::try_from(format!("bytes */{size}"))
        {
            response.headers_mut().insert(header::CONTENT_RANGE, value);
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use axum::body::to_bytes;

    use super::*;

    async fn body_of(error: ApiError) -> (StatusCode, Option<String>, serde_json::Value) {
        let response = error.into_response();
        let status = response.status();
        let retry = response
            .headers()
            .get(header::RETRY_AFTER)
            .map(|v| v.to_str().unwrap().to_owned());
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, retry, serde_json::from_slice(&bytes).unwrap())
    }

    #[test]
    fn not_found_maps_to_404_and_a_stable_code() {
        assert_eq!(ApiError::NotFound.status(), StatusCode::NOT_FOUND);
        assert_eq!(ApiError::NotFound.code().as_str(), "not_found");
    }

    #[test]
    fn serde_names_match_as_str() {
        for code in [
            ErrorCode::NotFound,
            ErrorCode::Unauthenticated,
            ErrorCode::TokenExpired,
            ErrorCode::InvalidCredentials,
            ErrorCode::PasswordChangeRequired,
            ErrorCode::Forbidden,
            ErrorCode::Busy,
            ErrorCode::RateLimited,
            ErrorCode::CsrfRejected,
            ErrorCode::TooLarge,
            ErrorCode::Timeout,
            ErrorCode::RangeNotSatisfiable,
            ErrorCode::ValidationFailed,
            ErrorCode::SetupInvalidToken,
            ErrorCode::SetupAlreadyDone,
            ErrorCode::InviteInvalid,
            ErrorCode::RegistrationClosed,
            ErrorCode::EmailTaken,
            ErrorCode::UsernameTaken,
            ErrorCode::LastAdmin,
            ErrorCode::CannotDisableSelf,
            ErrorCode::DeletionPending,
            ErrorCode::DeletionNotPending,
            ErrorCode::PurgeDue,
            ErrorCode::InvalidGrant,
            ErrorCode::InvalidClient,
            ErrorCode::UnsupportedGrantType,
            ErrorCode::DeviceRevoked,
            ErrorCode::GamesSgdbUnknown,
            ErrorCode::GamesOffsetOutOfRange,
            ErrorCode::SgdbDisabled,
            ErrorCode::SgdbBusy,
            ErrorCode::SgdbUpstreamFailed,
            ErrorCode::DevicesUploadNotAllowed,
            ErrorCode::DevicesDownloadNotAllowed,
            ErrorCode::UploadsOffsetMismatch,
            ErrorCode::UploadsSizeExceeded,
            ErrorCode::UploadsHashMismatch,
            ErrorCode::UploadsNotOpen,
            ErrorCode::UploadsTooManyOpen,
            ErrorCode::UploadsBlobTooLarge,
            ErrorCode::UploadsBusy,
            ErrorCode::UploadsContentType,
            ErrorCode::UploadsTusVersion,
            ErrorCode::StorageQuotaExceeded,
            ErrorCode::StorageDiskFull,
            ErrorCode::SnapshotsMissingBlobs,
            ErrorCode::SnapshotsInvalidManifest,
            ErrorCode::SnapshotsNotInTrash,
            ErrorCode::SnapshotsBusy,
            ErrorCode::AdminUnlockRequired,
            ErrorCode::AdminConfirmationMismatch,
            ErrorCode::GamesNotMapped,
            ErrorCode::CatalogSameGame,
            ErrorCode::CatalogAlreadyMerged,
            ErrorCode::PresenceBusy,
            ErrorCode::PresenceTooMany,
            ErrorCode::PicturesUnsupportedType,
            ErrorCode::PicturesInvalid,
            ErrorCode::PicturesBusy,
            ErrorCode::Internal,
        ] {
            assert_eq!(
                serde_json::to_value(code).unwrap(),
                serde_json::Value::from(code.as_str())
            );
        }
    }

    #[test]
    fn the_m6_errors_have_their_documented_status_and_code() {
        for (error, status, code) in [
            (
                ApiError::TokenExpired,
                StatusCode::UNAUTHORIZED,
                "auth.token_expired",
            ),
            (
                ApiError::InvalidCode,
                StatusCode::BAD_REQUEST,
                "oauth.invalid_grant",
            ),
            (
                ApiError::InvalidRefreshToken,
                StatusCode::UNAUTHORIZED,
                "oauth.invalid_grant",
            ),
            (
                ApiError::InvalidClient,
                StatusCode::UNAUTHORIZED,
                "oauth.invalid_client",
            ),
            (
                ApiError::UnsupportedGrantType,
                StatusCode::BAD_REQUEST,
                "oauth.unsupported_grant_type",
            ),
            (
                ApiError::DeviceRevoked,
                StatusCode::CONFLICT,
                "devices.revoked",
            ),
            (
                ApiError::SgdbDisabled,
                StatusCode::NOT_FOUND,
                "sgdb.disabled",
            ),
            (
                ApiError::SgdbBusy {
                    retry_after_secs: 3,
                },
                StatusCode::SERVICE_UNAVAILABLE,
                "sgdb.busy",
            ),
            (
                ApiError::SgdbUpstreamFailed,
                StatusCode::BAD_GATEWAY,
                "sgdb.upstream_failed",
            ),
        ] {
            assert_eq!(
                (error.status(), error.code().as_str()),
                (status, code),
                "{error}"
            );
        }
    }

    #[tokio::test]
    async fn validation_errors_carry_field_codes() {
        let mut fields = FieldErrors::new();
        fields.insert("password", FieldError::PasswordTooShort);
        fields.insert("email", FieldError::EmailInvalid);
        let (status, retry, json) = body_of(ApiError::Validation(fields)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(retry, None);
        assert_eq!(json["code"], "validation.failed");
        assert_eq!(
            json["details"],
            serde_json::json!({
                "email": "validation.email_invalid",
                "password": "validation.password_too_short",
            })
        );
    }

    #[tokio::test]
    async fn internal_errors_hide_their_cause() {
        let (status, _, json) = body_of(ApiError::internal(anyhow::anyhow!(
            "db password is hunter2"
        )))
        .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(json["code"], "internal");
        assert_eq!(json["message"], "internal server error");
        assert!(!json.to_string().contains("hunter2"));
        assert!(json.get("details").is_none());
    }

    #[tokio::test]
    async fn busy_and_rate_limited_send_retry_after() {
        let (status, retry, json) = body_of(ApiError::Busy).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(retry.as_deref(), Some("1"));
        assert_eq!(json["code"], "auth.busy");

        let (_, retry, json) = body_of(ApiError::RateLimited {
            retry_after_secs: 30,
        })
        .await;
        assert_eq!(retry.as_deref(), Some("30"));
        assert_eq!(json["code"], "rate_limited");
    }

    #[tokio::test]
    async fn the_deletion_errors_have_their_documented_status_and_code() {
        for (error, code) in [
            (ApiError::DeletionPending, "users.deletion_pending"),
            (ApiError::DeletionNotPending, "users.deletion_not_pending"),
            (ApiError::PurgeDue, "users.purge_due"),
        ] {
            let (status, retry, json) = body_of(error).await;
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(retry, None);
            assert_eq!(json["code"], code);
        }
    }

    #[tokio::test]
    async fn the_presence_errors_have_their_documented_status_code_and_retry_after() {
        let (status, retry, json) = body_of(ApiError::PresenceBusy).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(retry.as_deref(), Some("30"));
        assert_eq!(json["code"], "presence.busy");

        let (status, retry, json) = body_of(ApiError::PresenceTooMany).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(retry, None);
        assert_eq!(json["code"], "presence.too_many");

        let (status, retry, json) = body_of(ApiError::GamesNotMapped).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(retry, None);
        assert_eq!(json["code"], "games.not_mapped");
    }

    #[tokio::test]
    async fn the_catalog_errors_have_their_documented_status_and_code() {
        for (error, code) in [
            (ApiError::CatalogSameGame, "catalog.same_game"),
            (ApiError::CatalogAlreadyMerged, "catalog.already_merged"),
        ] {
            let (status, retry, json) = body_of(error).await;
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(retry, None);
            assert_eq!(json["code"], code);
        }
    }

    #[tokio::test]
    async fn the_picture_errors_have_their_documented_status_code_and_retry_after() {
        for (error, status, retry_after, code) in [
            (
                ApiError::PicturesUnsupportedType,
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                None,
                "pictures.unsupported_type",
            ),
            (
                ApiError::PicturesInvalid,
                StatusCode::UNPROCESSABLE_ENTITY,
                None,
                "pictures.invalid",
            ),
            (
                ApiError::PicturesBusy,
                StatusCode::SERVICE_UNAVAILABLE,
                Some("5"),
                "pictures.busy",
            ),
        ] {
            let (actual_status, retry, json) = body_of(error).await;
            assert_eq!(actual_status, status, "{code}");
            assert_eq!(retry.as_deref(), retry_after, "{code}");
            assert_eq!(json["code"], code);
        }
    }

    #[tokio::test]
    async fn the_save_storage_errors_have_their_documented_status_code_details_and_headers() {
        let upload_offset = |error: ApiError| {
            error
                .into_response()
                .headers()
                .get(UPLOAD_OFFSET_HEADER)
                .map(|v| v.to_str().unwrap().to_owned())
        };
        for (error, status, code) in [
            (
                ApiError::DevicesUploadNotAllowed,
                StatusCode::FORBIDDEN,
                "devices.upload_not_allowed",
            ),
            (
                ApiError::DevicesDownloadNotAllowed,
                StatusCode::FORBIDDEN,
                "devices.download_not_allowed",
            ),
            (
                ApiError::UploadsSizeExceeded,
                StatusCode::PAYLOAD_TOO_LARGE,
                "uploads.size_exceeded",
            ),
            (
                ApiError::UploadsHashMismatch,
                StatusCode::UNPROCESSABLE_ENTITY,
                "uploads.hash_mismatch",
            ),
            (
                ApiError::UploadsTooManyOpen,
                StatusCode::CONFLICT,
                "uploads.too_many_open",
            ),
            (
                ApiError::UploadsBlobTooLarge,
                StatusCode::UNPROCESSABLE_ENTITY,
                "uploads.blob_too_large",
            ),
            (
                ApiError::UploadsContentType,
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "uploads.content_type",
            ),
            (
                ApiError::UploadsTusVersion,
                StatusCode::PRECONDITION_FAILED,
                "uploads.tus_version",
            ),
            (
                ApiError::AdminUnlockRequired,
                StatusCode::FORBIDDEN,
                "admin.unlock_required",
            ),
            (
                ApiError::AdminConfirmationMismatch,
                StatusCode::UNPROCESSABLE_ENTITY,
                "admin.confirmation_mismatch",
            ),
        ] {
            let (got_status, retry, json) = body_of(error).await;
            assert_eq!((got_status, json["code"].as_str().unwrap()), (status, code));
            assert_eq!(retry, None, "{code}");
            assert!(json.get("details").is_none(), "{code}");
        }

        let (status, retry, json) = body_of(ApiError::UploadsBusy).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(retry.as_deref(), Some("1"));
        assert_eq!(json["code"], "uploads.busy");

        let (status, retry, json) = body_of(ApiError::SnapshotsBusy).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(retry.as_deref(), Some("1"));
        assert_eq!(json["code"], "snapshots.busy");

        let (status, retry, json) = body_of(ApiError::StorageDiskFull).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(retry.as_deref(), Some("600"));
        assert_eq!(json["code"], "storage.disk_full");

        let (status, _, json) = body_of(ApiError::UploadsOffsetMismatch { offset: 4096 }).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(json["code"], "uploads.offset_mismatch");
        assert_eq!(json["details"], serde_json::json!({ "offset": 4096 }));
        assert_eq!(
            upload_offset(ApiError::UploadsOffsetMismatch { offset: 4096 }).as_deref(),
            Some("4096")
        );
        assert_eq!(upload_offset(ApiError::UploadsHashMismatch), None);

        let (status, _, json) = body_of(ApiError::UploadsNotOpen {
            status: UploadStatus::Expired,
        })
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(json["details"], serde_json::json!({ "status": "expired" }));

        let (status, _, json) = body_of(ApiError::StorageQuotaExceeded(QuotaExceededDetails {
            quota_bytes: 100,
            used_bytes: 60,
            reserved_bytes: 30,
        }))
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(json["code"], "storage.quota_exceeded");
        assert_eq!(
            json["details"],
            serde_json::json!({ "quota_bytes": 100, "used_bytes": 60, "reserved_bytes": 30 })
        );

        let response = ApiError::RangeNotSatisfiable { size: 1234 }.into_response();
        assert_eq!(
            response.headers().get(header::CONTENT_RANGE).unwrap(),
            "bytes */1234"
        );
        let (status, retry, json) = body_of(ApiError::RangeNotSatisfiable { size: 1234 }).await;
        assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(retry, None);
        assert_eq!(json["code"], "request.range_not_satisfiable");
        assert!(json.get("details").is_none());

        let hash = protocol::Sha256::parse(&"e".repeat(64)).unwrap();
        let (status, _, json) = body_of(ApiError::SnapshotsMissingBlobs(MissingBlobsDetails {
            missing: vec![hash],
        }))
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(json["code"], "snapshots.missing_blobs");
        assert_eq!(
            json["details"],
            serde_json::json!({ "missing": ["e".repeat(64)] })
        );

        let (status, _, json) =
            body_of(ApiError::SnapshotsInvalidManifest(InvalidManifestDetails {
                reason: protocol::ManifestProblem::PathConflict,
                index: Some(2),
            }))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(json["code"], "snapshots.invalid_manifest");
        assert_eq!(
            json["details"],
            serde_json::json!({ "reason": "path_conflict", "index": 2 })
        );
    }
}
