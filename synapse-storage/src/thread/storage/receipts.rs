//! 线程已读回执与未读计数的读写。
//!
//! 2026-12-11（CQ-04）：从 `thread/storage.rs` 拆出，行为不变。

use super::*;
use synapse_common::current_timestamp_millis;

impl ThreadStorage {
    /// See [`update_read_receipt`].
    pub async fn update_read_receipt(
        &self,
        room_id: &str,
        thread_id: &str,
        user_id: &str,
        event_id: &str,
        origin_server_ts: i64,
    ) -> Result<ThreadReadReceipt, sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query_as!(
            ThreadReadReceipt,
            r#"
            INSERT INTO thread_read_receipts (
                room_id, thread_id, user_id, last_read_event_id, last_read_ts, updated_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (room_id, thread_id, user_id) DO UPDATE SET
                last_read_event_id = EXCLUDED.last_read_event_id,
                last_read_ts = EXCLUDED.last_read_ts,
                unread_count = 0,
                updated_ts = EXCLUDED.updated_ts
            RETURNING id, room_id, thread_id, user_id, last_read_event_id, last_read_ts, unread_count, updated_ts
            "#,
            room_id,
            thread_id,
            user_id,
            event_id,
            origin_server_ts,
            now
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// See [`get_read_receipt`].
    pub async fn get_read_receipt(
        &self,
        room_id: &str,
        thread_id: &str,
        user_id: &str,
    ) -> Result<Option<ThreadReadReceipt>, sqlx::Error> {
        sqlx::query_as!(
            ThreadReadReceipt,
            r#"
            SELECT id, room_id, thread_id, user_id, last_read_event_id, last_read_ts, unread_count, updated_ts
            FROM thread_read_receipts
            WHERE room_id = $1 AND thread_id = $2 AND user_id = $3
            "#,
            room_id,
            thread_id,
            user_id
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`increment_unread_count`].
    pub async fn increment_unread_count(
        &self,
        room_id: &str,
        thread_id: &str,
        user_id: &str,
    ) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query!(
            r#"
            INSERT INTO thread_read_receipts (
                room_id, thread_id, user_id, last_read_ts, unread_count, updated_ts
            )
            VALUES ($1, $2, $3, 0, 1, $4)
            ON CONFLICT (room_id, thread_id, user_id) DO UPDATE SET
                unread_count = thread_read_receipts.unread_count + 1,
                updated_ts = EXCLUDED.updated_ts
            "#,
            room_id,
            thread_id,
            user_id,
            now
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }
}
