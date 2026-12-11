//! 线程订阅与静音的读写。
//!
//! 2026-12-11（CQ-04）：从 `thread/storage.rs` 拆出，行为不变。

use super::*;
use synapse_common::current_timestamp_millis;

impl ThreadStorage {
    /// See [`subscribe_to_thread`].
    pub async fn subscribe_to_thread(
        &self,
        room_id: &str,
        thread_id: &str,
        user_id: &str,
        notification_level: &str,
    ) -> Result<ThreadSubscription, sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query_as!(
            ThreadSubscription,
            r#"
            INSERT INTO thread_subscriptions (
                room_id, thread_id, user_id, notification_level, subscribed_ts, updated_ts
            )
            VALUES ($1, $2, $3, $4, $5, $5)
            ON CONFLICT (room_id, thread_id, user_id) DO UPDATE SET
                notification_level = EXCLUDED.notification_level,
                is_muted = FALSE,
                updated_ts = EXCLUDED.updated_ts
            RETURNING id, room_id, thread_id, user_id, notification_level AS "notification_level!",
                      is_muted AS "is_muted!", is_pinned AS "is_pinned!", subscribed_ts, updated_ts
            "#,
            room_id,
            thread_id,
            user_id,
            notification_level,
            now
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// Remove **every** thread subscription belonging to `user_id`, returning the count.
    ///
    /// Used by account deactivation: [`Self::unsubscribe_from_thread`] keys on
    /// `(room_id, thread_id, user_id)`, which the deactivation call site does not
    /// have. One statement removes the user's subscriptions across all threads.
    pub async fn delete_all_subscriptions_for_user(&self, user_id: &str) -> Result<u64, sqlx::Error> {
        let result = sqlx::query!(
            r#"
            DELETE FROM thread_subscriptions
            WHERE user_id = $1
            "#,
            user_id
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected())
    }

    /// 注销清理：删除该用户在**所有房间、所有线程**上的已读回执。
    ///
    /// 与 [`Self::delete_all_subscriptions_for_user`] 分开：`thread_read_receipts`
    /// 虽有 `users` 外键且带 `ON DELETE CASCADE`，但注销流程只把 `users` 行置
    /// `deactivated`、从不删行，因此 CASCADE 永不触发。
    pub async fn delete_all_read_receipts_for_user(&self, user_id: &str) -> Result<u64, sqlx::Error> {
        let result = sqlx::query!(
            r#"
            DELETE FROM thread_read_receipts
            WHERE user_id = $1
            "#,
            user_id
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected())
    }

    /// See [`unsubscribe_from_thread`].
    pub async fn unsubscribe_from_thread(
        &self,
        room_id: &str,
        thread_id: &str,
        user_id: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r#"
            DELETE FROM thread_subscriptions
            WHERE room_id = $1 AND thread_id = $2 AND user_id = $3
            "#,
            room_id,
            thread_id,
            user_id
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`mute_thread`].
    pub async fn mute_thread(
        &self,
        room_id: &str,
        thread_id: &str,
        user_id: &str,
    ) -> Result<ThreadSubscription, sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query_as!(
            ThreadSubscription,
            r#"
            INSERT INTO thread_subscriptions (
                room_id, thread_id, user_id, notification_level, is_muted, subscribed_ts, updated_ts
            )
            VALUES ($1, $2, $3, 'none', TRUE, $4, $4)
            ON CONFLICT (room_id, thread_id, user_id) DO UPDATE SET
                is_muted = TRUE,
                updated_ts = EXCLUDED.updated_ts
            RETURNING id, room_id, thread_id, user_id, notification_level AS "notification_level!",
                      is_muted AS "is_muted!", is_pinned AS "is_pinned!", subscribed_ts, updated_ts
            "#,
            room_id,
            thread_id,
            user_id,
            now
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// See [`get_thread_subscription`].
    pub async fn get_thread_subscription(
        &self,
        room_id: &str,
        thread_id: &str,
        user_id: &str,
    ) -> Result<Option<ThreadSubscription>, sqlx::Error> {
        sqlx::query_as!(
            ThreadSubscription,
            r#"
            SELECT id, room_id, thread_id, user_id, notification_level AS "notification_level!",
                   is_muted AS "is_muted!", is_pinned AS "is_pinned!", subscribed_ts, updated_ts
            FROM thread_subscriptions
            WHERE room_id = $1 AND thread_id = $2 AND user_id = $3
            "#,
            room_id,
            thread_id,
            user_id
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`get_user_thread_subscriptions`].
    pub async fn get_user_thread_subscriptions(
        &self,
        user_id: &str,
        limit: Option<i32>,
        from: Option<String>,
    ) -> Result<Vec<ThreadSubscription>, sqlx::Error> {
        let limit = i64::from(limit.unwrap_or(50));
        // `from` is interpreted as a `thread_id` keyset cursor (consistent
        // with `list_threads` / `get_thread_replies`). Pagination uses
        // `thread_id` lexicographic ordering so the cursor is self-consistent
        // even when multiple subscriptions share the same `updated_ts`.
        // NOTE: this differs from the previous `ORDER BY updated_ts DESC` —
        // callers that need newest-first should sort the returned Vec in
        // memory (the in-memory list is bounded by `limit`).
        if let Some(from) = from {
            sqlx::query_as!(
                ThreadSubscription,
                r#"
                SELECT id, room_id, thread_id, user_id, notification_level AS "notification_level!",
                       is_muted AS "is_muted!", is_pinned AS "is_pinned!", subscribed_ts, updated_ts
                FROM thread_subscriptions
                WHERE user_id = $1 AND thread_id > $2
                ORDER BY thread_id ASC
                LIMIT $3
                "#,
                user_id,
                from,
                limit
            )
            .fetch_all(&*self.pool)
            .await
        } else {
            sqlx::query_as!(
                ThreadSubscription,
                r#"
                SELECT id, room_id, thread_id, user_id, notification_level AS "notification_level!",
                       is_muted AS "is_muted!", is_pinned AS "is_pinned!", subscribed_ts, updated_ts
                FROM thread_subscriptions
                WHERE user_id = $1
                ORDER BY thread_id ASC
                LIMIT $2
                "#,
                user_id,
                limit
            )
            .fetch_all(&*self.pool)
            .await
        }
    }
}
