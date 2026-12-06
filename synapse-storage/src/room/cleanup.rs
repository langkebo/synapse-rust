//! 2-R1: remove room-scoped rows from tables that have no `rooms` foreign key.
//!
//! `event_receipts`, `event_receipts_stream` and `notifications` are append-only
//! tables without a `room_id` FK, so `DELETE FROM rooms` cannot cascade them and
//! hard-deleting a room used to leave orphans behind. Deletion is batched so a
//! large room keeps the same short-transaction, resumable properties as events.

use sqlx::{Pool, Postgres};

use super::RoomStorage;

const BATCH_SIZE: i64 = 1000;

impl RoomStorage {
    /// Batch-delete receipts and notifications for `room_id` before the room row
    /// is removed. Safe to re-run after an interrupted delete.
    pub(super) async fn delete_room_auxiliary_rows(&self, room_id: &str) -> Result<i64, sqlx::Error> {
        let pool: &Pool<Postgres> = &self.pool;
        let mut deleted = 0;

        loop {
            let rows = sqlx::query(
                "DELETE FROM event_receipts WHERE ctid IN \
                 (SELECT ctid FROM event_receipts WHERE room_id = $1 LIMIT $2)",
            )
            .bind(room_id)
            .bind(BATCH_SIZE)
            .execute(pool)
            .await?
            .rows_affected() as i64;
            deleted += rows;
            if rows < BATCH_SIZE {
                break;
            }
        }

        loop {
            let rows = sqlx::query(
                "DELETE FROM event_receipts_stream WHERE ctid IN \
                 (SELECT ctid FROM event_receipts_stream WHERE room_id = $1 LIMIT $2)",
            )
            .bind(room_id)
            .bind(BATCH_SIZE)
            .execute(pool)
            .await?
            .rows_affected() as i64;
            deleted += rows;
            if rows < BATCH_SIZE {
                break;
            }
        }

        loop {
            let rows = sqlx::query(
                "DELETE FROM notifications WHERE ctid IN \
                 (SELECT ctid FROM notifications WHERE room_id = $1 LIMIT $2)",
            )
            .bind(room_id)
            .bind(BATCH_SIZE)
            .execute(pool)
            .await?
            .rows_affected() as i64;
            deleted += rows;
            if rows < BATCH_SIZE {
                break;
            }
        }

        Ok(deleted)
    }
}
