use super::models::*;
use sqlx::PgPool;
use std::sync::Arc;
use synapse_common::current_timestamp_millis;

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
    /// Delegates the insert to [`Self::insert_summary_root_if_absent`], which seeds the
    /// counters from whatever child rows are already there. A concurrent creator is
    /// tolerated: the loser's insert conflicts and is a no-op.
    pub async fn ensure_summary(&self, room_id: &str) -> Result<(), sqlx::Error> {
        if self.get_summary(room_id).await?.is_some() {
            return Ok(());
        }

        Self::insert_summary_root_if_absent(&*self.pool, room_id, current_timestamp_millis()).await
    }

    /// Materialise the aggregate root **with counters derived from the child rows
    /// that already exist**, and do nothing if it is already there.
    ///
    /// The initial counters used to be hardcoded `0`. That is only correct when no
    /// child row exists yet, and it is exactly what made the projection drift: a
    /// membership written through [`Self::add_member_in_tx`] before the root existed
    /// was never counted, and the following `invite -> join` transition subtracted 1
    /// from `invited_member_count = 0`, tripping
    /// `ck_room_summaries_member_count_nonneg` and turning every later join into a 500.
    /// Deriving the three counters from `room_summary_members` keeps the invariant
    /// `counters == aggregate of children` at the moment the root appears, including
    /// for rooms whose children were written by an older build.
    ///
    /// `ON CONFLICT DO NOTHING` (而不是 `create_summary` 的 upsert) 是有意的：
    /// 本函数只在根缺失或并发创建时被调用，胜出的那一方写入的计数已经基于同一份子表，
    /// 不需要合并。
    pub(super) async fn insert_summary_root_if_absent<'e, E>(
        executor: E,
        room_id: &str,
        now: i64,
    ) -> Result<(), sqlx::Error>
    where
        E: sqlx::PgExecutor<'e>,
    {
        sqlx::query!(
            r"
            INSERT INTO room_summaries (
                room_id, join_rules, history_visibility, guest_access, is_direct, is_space,
                is_encrypted, member_count, joined_member_count, invited_member_count, hero_users,
                unread_notifications, unread_highlight, updated_ts, created_ts
            )
            SELECT $1, 'invite', 'shared', 'forbidden', FALSE, FALSE,
                   FALSE,
                   count(*)::INT,
                   count(*) FILTER (WHERE membership = 'join')::INT,
                   count(*) FILTER (WHERE membership = 'invite')::INT,
                   '[]'::jsonb, 0, 0, $2, $2
            FROM room_summary_members
            WHERE room_id = $1
            ON CONFLICT (room_id) DO NOTHING
            ",
            room_id,
            now
        )
        .execute(executor)
        .await?;

        Ok(())
    }
}
