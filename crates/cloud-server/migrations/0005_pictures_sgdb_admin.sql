-- S3: profile pictures, the SGDB image cache and the audit log view (ADR 0083, 0084, 0086; docs/data/cloud-schema.md).
--
-- One migration per milestone, so every schema change of S3 is here, also the ones that later S3 tasks use. No seed
-- data and no data change: nothing before S3 wrote `users.profile_picture_blob_id` or an upload without a device, so
-- the columns that go are empty and the column that becomes NOT NULL has no NULL.
--
-- IDs are UUIDv7, made in Rust. Every time is timestamptz.
--
-- ON DELETE rules: every new foreign key is NO ACTION. No user row is ever deleted; the purge of a deleted user
-- deletes the user's pictures itself (ADR 0083).
--
-- Postgres does not index foreign keys on its own; each foreign key column has an index, or is the first column of
-- one. The CHECK constraints repeat the server's own rules where a bad row would be a bug.

-- A user's profile pictures, the current one and the history (ADR 0083). The files are
-- `<data>/avatars/<user_id>/<id>/{512,256,128,64}.webp`, outside the blob store and the quota.
CREATE TABLE profile_pictures (
    id          uuid        PRIMARY KEY,
    user_id     uuid        NOT NULL REFERENCES users (id),
    -- The uploaded format, for the log and the admin's view only: every stored size is WebP.
    source_type varchar     NOT NULL CHECK (source_type IN ('jpeg', 'png', 'webp', 'svg')),
    created_at  timestamptz NOT NULL,
    -- The target of the composite foreign key of `users` below.
    CONSTRAINT profile_pictures_id_user_id_key UNIQUE (id, user_id)
);
-- The history, newest first. Also the index of `user_id`.
CREATE INDEX profile_pictures_user_id_created_at_idx ON profile_pictures (user_id, created_at);

-- Pictures leave the blob store (ADR 0081): the blob column goes, with its foreign key and its partial index.
DROP INDEX users_profile_picture_blob_id_idx;
ALTER TABLE users
    DROP CONSTRAINT users_profile_picture_blob_id_fkey,
    DROP COLUMN profile_picture_blob_id;

-- The current picture. The foreign key is composite, so the database itself refuses a current picture of another user
-- (ADR 0083); a NULL `profile_picture_id` is not checked. A user with a current picture has the time of its last
-- change, which the desktop's sync compares; a removal sets that time too, so the reverse does not hold.
ALTER TABLE users
    ADD COLUMN profile_picture_id uuid,
    ADD CONSTRAINT users_profile_picture_id_fkey FOREIGN KEY (profile_picture_id, id)
        REFERENCES profile_pictures (id, user_id),
    ADD CONSTRAINT users_profile_picture_has_updated_at CHECK (
        profile_picture_id IS NULL OR profile_picture_updated_at IS NOT NULL
    );
-- The foreign key check of a picture delete. Partial: most users have no picture.
CREATE INDEX users_profile_picture_id_idx ON users (profile_picture_id, id) WHERE profile_picture_id IS NOT NULL;

-- Every upload comes from a desktop: the web uploads (`device_id` NULL) were for the profile picture, which leaves the
-- blob store (ADR 0081, 0083).
ALTER TABLE upload_sessions
    ALTER COLUMN device_id SET NOT NULL;

-- The SGDB proxy cache also holds a game's asset list, `assets:<sgdb_id>:<kind>` (ADR 0084).
ALTER TABLE sgdb_cache
    DROP CONSTRAINT sgdb_cache_cache_key_check,
    ADD CONSTRAINT sgdb_cache_cache_key_check CHECK (cache_key ~ '^(search|game|assets):');

-- The SGDB image cache (ADR 0084), shared by every replica like the blob store. The file is
-- `<data>/sgdb-images/<k0k1>/<storage_key>`; a file name never comes from SGDB.
CREATE TABLE sgdb_images (
    -- The SGDB asset ID.
    asset_id     bigint      PRIMARY KEY CHECK (asset_id > 0),
    -- protocol::MAX_SGDB_ID is 2^53 - 1.
    sgdb_game_id bigint      NOT NULL CHECK (sgdb_game_id BETWEEN 1 AND 9007199254740991),
    kind         varchar     NOT NULL CHECK (kind IN ('icon', 'hero')),
    -- As found in the bytes.
    format       varchar     NOT NULL CHECK (format IN ('png', 'jpeg', 'webp')),
    size_bytes   bigint      NOT NULL CHECK (size_bytes >= 0),
    storage_key  uuid        NOT NULL,
    -- A row older than the 7-day TTL is a miss.
    fetched_at   timestamptz NOT NULL,
    -- Set on a hit when more than an hour old.
    last_used_at timestamptz NOT NULL,
    CONSTRAINT sgdb_images_storage_key_key UNIQUE (storage_key)
);
-- The LRU eviction.
CREATE INDEX sgdb_images_last_used_at_idx ON sgdb_images (last_used_at);
-- The rows past the TTL.
CREATE INDEX sgdb_images_fetched_at_idx ON sgdb_images (fetched_at);

-- The audit view's action filter, newest first (ADR 0086). `created_at`, `(target_type, target_id)` and
-- `actor_user_id` have their indexes since 0001.
CREATE INDEX audit_log_action_created_at_idx ON audit_log (action, created_at);
