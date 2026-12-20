-- S2: the social core. The deletion columns of `users`, private-mode periods, live sessions (presence) and the daily
-- rollup of play per user game (ADR 0055, 0056, 0073, 0074; docs/data/cloud-schema.md).
--
-- One migration per milestone, so every M8 table is here, also the ones that later S2 tasks fill. No seed data. One
-- data change: a user who is private when the migration runs gets a private-mode period from now (below). The rollup
-- starts empty, and a server that already holds sessions runs `cloud-server rebuild-totals` once after the upgrade
-- (ADR 0074).
--
-- IDs are UUIDv7, made in Rust. Every time is timestamptz; the rollup's `day` is a UTC date.
--
-- ON DELETE rules: every new foreign key is NO ACTION. No user row is ever deleted; the purge of a deleted user
-- deletes the user's rows itself (ADR 0056, 0077).
--
-- Postgres does not index foreign keys on its own; each foreign key column has an index, or is the first column of
-- one. The CHECK constraints repeat the server's own rules where a bad row would be a bug.

-- A deleted user is an anonymous tombstone (ADR 0056): the row stays, with its ID, for the audit log's foreign key.
-- The purge clears the login columns, so they become nullable, and they are NULL exactly when `deleted_at` is set: a
-- tombstone holds no made-up email or username that could clash with a real one. The unique index on the email and
-- the one on the username take any number of NULLs. `default_visibility` has had its CHECK (public | private) since
-- 0001.
ALTER TABLE users
    -- A pending deletion: the user is disabled, and the purge runs GTT_TRASH_RETENTION_DAYS later.
    ADD COLUMN deletion_requested_at timestamptz,
    -- Set by the purge.
    ADD COLUMN deleted_at            timestamptz,
    ALTER COLUMN email DROP NOT NULL,
    ALTER COLUMN username DROP NOT NULL,
    ALTER COLUMN password_hash DROP NOT NULL,
    ADD CONSTRAINT users_tombstone_has_no_login CHECK (
        (deleted_at IS NULL AND email IS NOT NULL AND username IS NOT NULL AND password_hash IS NOT NULL)
        OR (deleted_at IS NOT NULL AND email IS NULL AND username IS NULL AND password_hash IS NULL)
    );

-- Every span in which the user is private, whatever the reason: a private session or a private default visibility
-- (ADR 0073). `[started_at, ended_at)`; `ended_at` is NULL while the end is not known, or the end of a timed private
-- session, which may be in the future. A synced session is public only when no period overlaps it.
CREATE TABLE private_mode_periods (
    user_id    uuid        NOT NULL REFERENCES users (id),
    started_at timestamptz NOT NULL,
    ended_at   timestamptz,
    -- Also the index of `user_id`.
    PRIMARY KEY (user_id, started_at),
    CONSTRAINT private_mode_periods_ended_after_start CHECK (ended_at > started_at)
);

-- The private state from before this migration, as a period from now: the server reads a user's privacy from the
-- periods (the effective visibility of new sessions and live sessions), and no period existed before S2. A private
-- default, or a private session without an end, gives a period without an end; a timed private session one that ends
-- with it. On whole milliseconds, like every period that `crate::privacy` writes. Sessions stored before keep their
-- visibility.
INSERT INTO private_mode_periods (user_id, started_at, ended_at)
SELECT id,
       date_trunc('milliseconds', now()),
       CASE WHEN default_visibility = 'private' OR private_mode_until = 'infinity' THEN NULL
            ELSE private_mode_until END
FROM users
WHERE default_visibility = 'private' OR private_mode_until > now();

-- Running sessions, for presence (ADR 0075). Kept apart from the history in `game_sessions`; a row goes when the
-- desktop ends it or it goes stale.
CREATE TABLE live_sessions (
    -- Made when the row is inserted, kept by every heartbeat: the feed's key for the entry, which does not name the
    -- device (ADR 0074).
    id                uuid        NOT NULL,
    device_id         uuid        NOT NULL REFERENCES devices (id),
    user_game_id      uuid        NOT NULL REFERENCES user_games (id),
    user_id           uuid        NOT NULL REFERENCES users (id),
    started_at        timestamptz NOT NULL,
    last_heartbeat_at timestamptz NOT NULL,
    -- The more restrictive of the desktop's value and the user's setting (ADR 0073).
    visibility        varchar     NOT NULL CHECK (visibility IN ('public', 'private')),
    -- Also the index of `device_id`.
    PRIMARY KEY (device_id, user_game_id),
    CONSTRAINT live_sessions_id_key UNIQUE (id)
);
CREATE INDEX live_sessions_user_id_idx ON live_sessions (user_id);
CREATE INDEX live_sessions_user_game_id_idx ON live_sessions (user_game_id);
-- The stale sweep.
CREATE INDEX live_sessions_last_heartbeat_at_idx ON live_sessions (last_heartbeat_at);

-- The rollup (ADR 0010, 0055, 0074): one row per user game and UTC day on which a session of it overlaps the day.
-- Derived data only, written by one function (`crate::rollup`), in the transaction of every write that changes a
-- day's sessions. Each set of seconds is split by source after the overlaps are merged (tracked, then manual, then
-- imported), each source's milliseconds rounded down. The `public_*` set counts public sessions only and serves
-- everything other users see; the `all_*` columns count every visibility and serve only the user's own totals.
CREATE TABLE user_game_daily_totals (
    user_id                 uuid        NOT NULL REFERENCES users (id),
    user_game_id            uuid        NOT NULL REFERENCES user_games (id),
    -- Copied from `user_games` at each recompute; NULL for an unidentified game.
    game_id                 uuid        REFERENCES games (id),
    day                     date        NOT NULL,
    public_tracked_seconds  bigint      NOT NULL DEFAULT 0 CHECK (public_tracked_seconds BETWEEN 0 AND 86400),
    public_manual_seconds   bigint      NOT NULL DEFAULT 0 CHECK (public_manual_seconds BETWEEN 0 AND 86400),
    -- The dated v2 last session; the offsets without a date are in `imported_offsets`.
    public_imported_seconds bigint      NOT NULL DEFAULT 0 CHECK (public_imported_seconds BETWEEN 0 AND 86400),
    all_tracked_seconds     bigint      NOT NULL DEFAULT 0 CHECK (all_tracked_seconds BETWEEN 0 AND 86400),
    all_manual_seconds      bigint      NOT NULL DEFAULT 0 CHECK (all_manual_seconds BETWEEN 0 AND 86400),
    all_imported_seconds    bigint      NOT NULL DEFAULT 0 CHECK (all_imported_seconds BETWEEN 0 AND 86400),
    -- The sessions that start on this day, every visibility, and the latest end among them: the user's own
    -- `session_count` and `last_played`.
    all_session_count       integer     NOT NULL DEFAULT 0 CHECK (all_session_count >= 0),
    all_last_ended_at       timestamptz,
    PRIMARY KEY (user_game_id, day),
    -- A merged day holds at most 24 hours.
    CONSTRAINT user_game_daily_totals_public_sum CHECK (
        public_tracked_seconds + public_manual_seconds + public_imported_seconds <= 86400
    ),
    CONSTRAINT user_game_daily_totals_all_sum CHECK (
        all_tracked_seconds + all_manual_seconds + all_imported_seconds <= 86400
    ),
    CONSTRAINT user_game_daily_totals_last_ended_with_sessions CHECK (
        (all_session_count = 0) = (all_last_ended_at IS NULL)
    )
);
-- Per-game rankings and the shared stats of a game. Also the index of `game_id`.
CREATE INDEX user_game_daily_totals_game_id_day_idx ON user_game_daily_totals (game_id, day);
-- A user's profile and own totals. Also the index of `user_id`.
CREATE INDEX user_game_daily_totals_user_id_day_idx ON user_game_daily_totals (user_id, day);
-- The weekly overall ranking.
CREATE INDEX user_game_daily_totals_day_idx ON user_game_daily_totals (day);
