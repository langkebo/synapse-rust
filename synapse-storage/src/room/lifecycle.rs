//! 房间删除与停用路径。
//!
//! 2026-12-11（CQ-04）：从 `room/mod.rs` 拆出，行为不变。

use super::*;

impl RoomStorage {
    /// Delete a room and all its events.
    ///
    /// STO-03: events are deleted in batches of 1000, each batch in its own short
    /// transaction, so a large room never holds one long transaction and the
    /// operation is resumable (the `rooms` row is removed last). 2-R1: receipts
    /// and notifications are batch-deleted first because they have no room FK;
    /// the remaining small auxiliary tables cascade from the final `rooms` delete.
    ///
    /// Returns the total number of events deleted (for logging / metrics).
    pub async fn delete_room(&self, room_id: &str) -> Result<u64, sqlx::Error> {
        tracing::info!(room_id = %room_id, "Deleting room with batched event cleanup");

        let batch_size: i64 = 1000;
        let mut total_events_deleted: u64 = 0;

        // Step 1: batch-delete events, committing after each batch.
        loop {
            let mut tx = self.pool.begin().await?;
            let result = sqlx::query!(
                r"
                DELETE FROM events
                WHERE event_id IN (
                    SELECT event_id FROM events
                    WHERE room_id = $1
                    LIMIT $2
                )
                ",
                room_id,
                batch_size
            )
            .execute(&mut *tx)
            .await?;
            let rows = result.rows_affected();
            tx.commit().await?;

            if rows == 0 {
                break;
            }
            total_events_deleted += rows;

            tracing::debug!(
                room_id = %room_id,
                batch_deleted = rows,
                total_deleted = total_events_deleted,
                "Deleted batch of events"
            );

            // Safety valve: avoid infinite loops if the predicate changes
            // mid-loop (extremely defensive — shouldn't happen).
            if total_events_deleted > 100_000_000 {
                tracing::error!(
                    room_id = %room_id,
                    total_deleted = total_events_deleted,
                    "Safety valve: aborting after 100M events deleted"
                );
                return Err(sqlx::Error::Protocol(format!(
                    "delete_room aborted after 100M events deleted (room_id={room_id})"
                )));
            }
        }

        // IMP-01（MSC2228）：整房事件已删完，把本房的自毁调度行一次性标记为 vanished。
        // 不这样做，这些行会留在到期索引里等 sweeper 逐条探测才发现事件不存在（#20493）。
        let mut conn = self.pool.acquire().await?;
        crate::event::self_destruct::mark_vanished_for_room(
            &mut conn,
            &[room_id.to_string()],
            synapse_common::current_timestamp_millis(),
        )
        .await?;
        drop(conn);

        self.delete_room_auxiliary_rows(room_id).await?;
        // Step 2: delete the room row; CASCADE FKs clean up the remaining small auxiliary tables.
        let mut tx = self.pool.begin().await?;
        let room_result = sqlx::query!(r"DELETE FROM rooms WHERE room_id = $1", room_id).execute(&mut *tx).await?;

        if room_result.rows_affected() == 0 {
            tx.rollback().await?;
            tracing::warn!(
                room_id = %room_id,
                total_events_deleted,
                "Room not found during delete (rolled back batch)"
            );
            return Ok(total_events_deleted);
        }

        tx.commit().await?;

        tracing::info!(
            room_id = %room_id,
            total_events_deleted,
            "Room deleted with batched event cleanup"
        );

        Ok(total_events_deleted)
    }

    /// See [`shutdown_room`].
    pub async fn shutdown_room(&self, room_id: &str) -> Result<(), sqlx::Error> {
        tracing::info!(room_id = %room_id, "Shutting down room");
        // Mark room as inactive or delete it. For simplicity, we delete it from directory
        // and mark its name to indicate it's shutdown.
        sqlx::query!(
            "UPDATE rooms SET is_public = false, name = COALESCE(name, '') || ' (SHUTDOWN)' WHERE room_id = $1",
            room_id
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }
}
