//! Retention ([ADR 0062] § Retention): moves the snapshots that a game's two policies expire to the trash.
//!
//! Not written yet: [`run_for_game`] is the hook that the snapshot commit already calls after its own transaction, and
//! it does nothing so far. The next S1 task fills it (with [`protocol::snapshots_to_expire`]), and adds the run after a
//! policy change and the daily job.
//!
//! [ADR 0062]: ../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md

use sqlx::PgPool;
use uuid::Uuid;

/// Runs retention for one user game in its own transaction; returns how many snapshots it moved to the trash.
///
/// A stub so far: it moves nothing and answers 0.
///
/// # Errors
///
/// A database error. The commit logs it and still answers `201` ([ADR 0062] § The commit).
///
/// [ADR 0062]: ../../../docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md
pub async fn run_for_game(pool: &PgPool, user_game_id: Uuid) -> Result<u32, sqlx::Error> {
    // TODO(S1 retention): load the game's policies and live snapshots, `snapshots_to_expire`, set `deleted_at`.
    let _ = (pool, user_game_id);
    Ok(0)
}
