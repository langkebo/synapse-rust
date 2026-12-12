use super::models::*;
use sqlx::PgPool;
use std::sync::Arc;

mod heroes;
mod members;
mod state;
mod stats_queue;
mod summaries;

/// The `RoomSummaryStorage` struct.
#[derive(Clone)]
pub struct RoomSummaryStorage {
    pool: Arc<PgPool>,
}

impl RoomSummaryStorage {
    /// See [`new`].
    pub fn new(pool: &Arc<PgPool>) -> Self {
        Self { pool: pool.clone() }
    }

    /// Idempotently materialise the aggregate-root `room_summaries` row for `room_id`.
    ///
    /// The child tables (`room_summary_members`, `room_summary_state`) carry their FK
    /// to `rooms` rather than to `room_summaries`, so a child write can land while the
    /// aggregate root is missing. Federated rooms are the reachable case: they are
    /// created through `RoomStorage::create_room`, which has no summary step, so the
    /// first `UPDATE ... RETURNING` against them fails with `RowNotFound` and the room
    /// stays invisible to `get_summaries_for_user` (INNER JOIN on
    /// `room_summary_members`).
    ///
    /// Reuses the existing `create_summary` insert. A concurrent creator is tolerated:
    /// the losing insert surfaces as a unique violation and is treated as success.
    pub async fn ensure_summary(&self, room_id: &str) -> Result<(), sqlx::Error> {
        if self.get_summary(room_id).await?.is_some() {
            return Ok(());
        }

        let request = CreateRoomSummaryRequest {
            room_id: room_id.to_string(),
            room_type: None,
            name: None,
            topic: None,
            avatar_url: None,
            canonical_alias: None,
            join_rule: None,
            history_visibility: None,
            guest_access: None,
            is_direct: None,
            is_space: None,
        };

        match self.create_summary(request).await {
            Ok(_) => Ok(()),
            Err(sqlx::Error::Database(error)) if error.is_unique_violation() => Ok(()),
            Err(error) => Err(error),
        }
    }
}
