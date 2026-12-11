//! 线程关系写入、编辑/撤回标记、删除与 freeze/unfreeze。
//!
//! 2026-12-11（CQ-04）：从 `thread/storage.rs` 拆出，行为不变。

use super::*;
use synapse_common::current_timestamp_millis;

impl ThreadStorage {
    /// See [`create_thread_relation`].
    pub async fn create_thread_relation(
        &self,
        room_id: &str,
        event_id: &str,
        relates_to_event_id: &str,
        relation_type: &str,
        thread_id: Option<&str>,
        is_falling_back: bool,
    ) -> Result<ThreadRelation, sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query_as!(
            ThreadRelation,
            r#"
            INSERT INTO thread_relations (
                room_id, event_id, relates_to_event_id, relation_type,
                thread_id, is_falling_back, created_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            RETURNING id, room_id, event_id, relates_to_event_id, relation_type, thread_id, is_falling_back, created_ts
            "#,
            room_id,
            event_id,
            relates_to_event_id,
            relation_type,
            thread_id,
            is_falling_back,
            now
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// See [`mark_reply_edited`].
    pub async fn mark_reply_edited(&self, room_id: &str, event_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r#"
            UPDATE thread_replies
            SET is_edited = TRUE
            WHERE room_id = $1 AND event_id = $2 AND is_edited = FALSE
            "#,
            room_id,
            event_id
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`mark_reply_redacted`].
    pub async fn mark_reply_redacted(
        &self,
        room_id: &str,
        event_id: &str,
        reason: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r#"
            UPDATE thread_replies
            SET is_redacted = TRUE, content = '{}', redaction_reason = $3
            WHERE room_id = $1 AND event_id = $2 AND is_redacted = FALSE
            "#,
            room_id,
            event_id,
            reason
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`delete_thread`].
    pub async fn delete_thread(&self, room_id: &str, thread_id: &str) -> Result<(), sqlx::Error> {
        let mut tx = self.pool.begin().await?;

        sqlx::query!(r"DELETE FROM thread_relations WHERE room_id = $1 AND thread_id = $2", room_id, thread_id)
            .execute(&mut *tx)
            .await?;

        sqlx::query!(r"DELETE FROM thread_replies WHERE room_id = $1 AND thread_id = $2", room_id, thread_id)
            .execute(&mut *tx)
            .await?;

        sqlx::query!(r"DELETE FROM thread_roots WHERE room_id = $1 AND thread_id = $2", room_id, thread_id)
            .execute(&mut *tx)
            .await?;

        sqlx::query!(r"DELETE FROM thread_subscriptions WHERE room_id = $1 AND thread_id = $2", room_id, thread_id)
            .execute(&mut *tx)
            .await?;

        sqlx::query!(r"DELETE FROM thread_read_receipts WHERE room_id = $1 AND thread_id = $2", room_id, thread_id)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(())
    }

    /// See [`freeze_thread`].
    pub async fn freeze_thread(&self, room_id: &str, thread_id: &str) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();
        sqlx::query!(
            r#"
            UPDATE thread_roots
            SET is_fetched = TRUE, updated_ts = $3
            WHERE room_id = $1 AND thread_id = $2
            "#,
            room_id,
            thread_id,
            now
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`unfreeze_thread`].
    pub async fn unfreeze_thread(&self, room_id: &str, thread_id: &str) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();
        sqlx::query!(
            r#"
            UPDATE thread_roots
            SET is_fetched = FALSE, updated_ts = $3
            WHERE room_id = $1 AND thread_id = $2
            "#,
            room_id,
            thread_id,
            now
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }
}
