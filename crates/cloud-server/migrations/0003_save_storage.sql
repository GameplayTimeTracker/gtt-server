-- S1: save storage. Blobs, save snapshots and their entries, resumable uploads, the admin save unlocks, the foreign key
-- `users.profile_picture_blob_id`, and the default quota of the existing users (ADR 0036, 0059, 0060, 0061, 0062,
-- 0063, 0064; docs/data/cloud-schema.md).
--
-- One migration per milestone, so every S1 table is here, also the ones that later S1 tasks fill. No seed data. The
-- tables are the ones that docs/data/cloud-schema.md planned for M7, plus `save_snapshots.kept` (ADR 0062) and
-- `upload_sessions.hash_state` (ADR 0061).
--
-- IDs are UUIDv7, made in Rust. Every time is timestamptz.
--
-- ON DELETE rules: the DBML's. A reference without a rule is NO ACTION. The one exception: the entries of a snapshot go
-- with it (CASCADE on `save_snapshot_entries.snapshot_id`), so the trash purge deletes a snapshot in one statement
-- (ADR 0062). A blob that an entry, an upload or a profile picture references cannot be deleted: blob GC checks
-- those references, and the foreign keys are the last guard.
--
-- Postgres does not index foreign keys on its own; each foreign key column has an index, or is the first column of
-- one. The CHECK constraints repeat the server's own input rules where a bad row would be a bug: enums, lower-case hex
-- hashes, sizes not below 0, path lengths (in bytes, `octet_length`) and the earliest snapshot time.

-- Content-addressed file contents, per user (ADR 0006, 0061). The file is `<data>/blobs/<k0k1>/<storage_key>`.
CREATE TABLE blobs (
    id                 uuid        PRIMARY KEY,
    user_id            uuid        NOT NULL REFERENCES users (id),
    -- Lower-case hex, as the wire types send it.
    sha256             char(64)    NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    size               bigint      NOT NULL CHECK (size >= 0),
    -- Random, made by the server: the file name on disk. No path ever comes from the client.
    storage_key        uuid        NOT NULL,
    -- Set when the blob is stored, when it loses its last reference, and when a client is told it exists; NULL while
    -- something references it. GC deletes a blob only 24 h after this time (ADR 0062).
    unreferenced_since timestamptz,
    created_at         timestamptz NOT NULL,
    CONSTRAINT blobs_storage_key_key UNIQUE (storage_key),
    -- One blob per hash and user; also the index of `user_id`.
    CONSTRAINT blobs_user_id_sha256_key UNIQUE (user_id, sha256)
);
-- The GC candidates.
CREATE INDEX blobs_unreferenced_since_idx ON blobs (unreferenced_since) WHERE unreferenced_since IS NOT NULL;

-- The foreign key that M5 left out (ADR 0036), NO ACTION: a blob that is a profile picture cannot be deleted. Nothing
-- before S1 wrote `profile_picture_blob_id`, so every existing value is NULL and every row passes. GC checks "is not a
-- profile picture" with the partial index, which also serves the foreign key check of a blob delete.
ALTER TABLE users
    ADD CONSTRAINT users_profile_picture_blob_id_fkey FOREIGN KEY (profile_picture_blob_id) REFERENCES blobs (id);
CREATE INDEX users_profile_picture_blob_id_idx ON users (profile_picture_blob_id)
    WHERE profile_picture_blob_id IS NOT NULL;

-- One saved state of a game's save folder (ADR 0062). `deleted_at` set: in the trash.
CREATE TABLE save_snapshots (
    id                 uuid        PRIMARY KEY,
    user_id            uuid        NOT NULL REFERENCES users (id),
    user_game_id       uuid        NOT NULL REFERENCES user_games (id),
    -- NULL: made on the server, not by a desktop. S1 makes no such snapshot.
    device_id          uuid        REFERENCES devices (id),
    -- The desktop's idempotency key, unique per device.
    client_snapshot_id uuid,
    trigger            varchar     NOT NULL CHECK (trigger IN ('auto', 'manual', 'pre_restore', 'cloud_restore')),
    file_count         integer     NOT NULL CHECK (file_count >= 0),
    total_size         bigint      NOT NULL CHECK (total_size >= 0),
    -- The desktop's time; retention decides on it. The server's check (created_at_too_old), repeated here.
    client_created_at  timestamptz NOT NULL CHECK (client_created_at >= '2000-01-01T00:00:00Z'),
    -- Set by undelete: retention never expires a kept snapshot (ADR 0062).
    kept               boolean     NOT NULL DEFAULT false,
    deleted_at         timestamptz,
    created_at         timestamptz NOT NULL,
    -- A desktop's snapshot always has its idempotency key; without one, a retried commit would store it twice.
    CONSTRAINT save_snapshots_device_has_client_snapshot_id CHECK (device_id IS NULL OR client_snapshot_id IS NOT NULL),
    -- Also the index of `device_id`.
    CONSTRAINT save_snapshots_device_id_client_snapshot_id_key UNIQUE (device_id, client_snapshot_id)
);
-- A game's snapshots, newest first, and retention. Also the index of `user_game_id`.
CREATE INDEX save_snapshots_user_game_id_client_created_at_idx ON save_snapshots (user_game_id, client_created_at);
-- The storage overview and the ownership checks.
CREATE INDEX save_snapshots_user_id_idx ON save_snapshots (user_id);
-- The trash purge.
CREATE INDEX save_snapshots_deleted_at_idx ON save_snapshots (deleted_at) WHERE deleted_at IS NOT NULL;

-- The files of a snapshot. Never edited; they go with their snapshot.
CREATE TABLE save_snapshot_entries (
    snapshot_id uuid        NOT NULL REFERENCES save_snapshots (id) ON DELETE CASCADE,
    -- Relative, `/`-separated, checked by the shared path rules of `protocol` (ADR 0059): 1 to 1 024 bytes.
    path        varchar     NOT NULL CHECK (octet_length(path) BETWEEN 1 AND 1024),
    blob_id     uuid        NOT NULL REFERENCES blobs (id),
    mtime       timestamptz NOT NULL,
    PRIMARY KEY (snapshot_id, path)
);
-- GC's "no entry references it" and the foreign key check of a blob delete.
CREATE INDEX save_snapshot_entries_blob_id_idx ON save_snapshot_entries (blob_id);

-- Resumable uploads (ADR 0061). Only `open` ones count against the quota.
CREATE TABLE upload_sessions (
    id              uuid        PRIMARY KEY,
    user_id         uuid        NOT NULL REFERENCES users (id),
    -- NULL for web uploads (the profile picture).
    device_id       uuid        REFERENCES devices (id),
    expected_size   bigint      NOT NULL CHECK (expected_size >= 0),
    expected_sha256 char(64)    NOT NULL CHECK (expected_sha256 ~ '^[0-9a-f]{64}$'),
    received_size   bigint      NOT NULL DEFAULT 0,
    -- The serialized SHA-256 state after `received_size` bytes, so any replica can take the next chunk.
    hash_state      bytea       NOT NULL,
    status          varchar     NOT NULL CHECK (status IN ('open', 'completed', 'failed', 'expired')),
    -- Set on completion: the new blob, or the one that another upload of the same hash stored first.
    blob_id         uuid        REFERENCES blobs (id),
    -- 24 h after creation, whatever the progress.
    expires_at      timestamptz NOT NULL,
    created_at      timestamptz NOT NULL,
    -- uploads.size_exceeded, repeated here.
    CONSTRAINT upload_sessions_received_size_range CHECK (received_size BETWEEN 0 AND expected_size),
    CONSTRAINT upload_sessions_completed_has_blob CHECK (status <> 'completed' OR blob_id IS NOT NULL)
);
-- The open uploads of a user (the limit of 8, the quota). Also the index of `user_id`.
CREATE INDEX upload_sessions_user_id_status_idx ON upload_sessions (user_id, status);
-- A repeated create finds the open upload of the same hash (and size). Not unique: the server answers the one with
-- the same size, and the lookup is under the user lock anyway.
CREATE INDEX upload_sessions_user_id_expected_sha256_idx ON upload_sessions (user_id, expected_sha256)
    WHERE status = 'open';
-- The expiry job.
CREATE INDEX upload_sessions_expires_at_idx ON upload_sessions (expires_at) WHERE status = 'open';
CREATE INDEX upload_sessions_device_id_idx ON upload_sessions (device_id);
CREATE INDEX upload_sessions_blob_id_idx ON upload_sessions (blob_id);

-- An admin's 15-minute access to one user game's saves (ADR 0064). One admin, one user game.
CREATE TABLE admin_save_unlocks (
    id            uuid        PRIMARY KEY,
    admin_user_id uuid        NOT NULL REFERENCES users (id),
    user_game_id  uuid        NOT NULL REFERENCES user_games (id),
    expires_at    timestamptz NOT NULL,
    created_at    timestamptz NOT NULL
);
-- The live-unlock check of every admin save route. Also the index of `admin_user_id`.
CREATE INDEX admin_save_unlocks_admin_user_id_user_game_id_idx ON admin_save_unlocks (admin_user_id, user_game_id);
CREATE INDEX admin_save_unlocks_user_game_id_idx ON admin_save_unlocks (user_game_id);
-- The cleanup job.
CREATE INDEX admin_save_unlocks_expires_at_idx ON admin_save_unlocks (expires_at);

-- The quotas of the existing users (ADR 0061). Before S1 no one could set a quota, so no NULL (unlimited) was a choice;
-- left alone, every existing account could fill the data volume. 10 GiB is the default of GTT_DEFAULT_QUOTA_BYTES,
-- which a migration cannot read: an operator with another default changes the quotas on the admin pages. An explicit
-- quota stays.
UPDATE users SET storage_quota_bytes = 10737418240 WHERE storage_quota_bytes IS NULL;
