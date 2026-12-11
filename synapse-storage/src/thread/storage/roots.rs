//! 线程根（thread_roots）的创建与读取。
//!
//! 2026-12-11（CQ-04）：从 `thread/storage.rs` 拆出，行为不变。

use super::*;
use synapse_common::current_timestamp_millis;

impl ThreadStorage {
    /// See [`create_thread_root`].
    pub async fn create_thread_root(&self, params: CreateThreadRootParams) -> Result<ThreadRoot, sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query_as!(
            ThreadRoot,
            r#"
            INSERT INTO thread_roots (
                room_id, root_event_id, sender, thread_id, participants, created_ts
            )
            VALUES ($1, $2, $3, $4, jsonb_build_array($3::TEXT), $5)
            RETURNING id, room_id, root_event_id, sender, thread_id, reply_count,
                      last_reply_event_id, last_reply_sender, last_reply_ts,
                      participants, is_fetched AS "is_fetched!", created_ts, updated_ts
            "#,
            &params.room_id,
            &params.root_event_id,
            &params.sender,
            params.thread_id.as_deref(),
            now
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// See [`get_thread_root`].
    pub async fn get_thread_root(&self, room_id: &str, thread_id: &str) -> Result<Option<ThreadRoot>, sqlx::Error> {
        sqlx::query_as!(
            ThreadRoot,
            r#"
            SELECT id, room_id, root_event_id, sender, thread_id, reply_count,
                   last_reply_event_id, last_reply_sender, last_reply_ts,
                   participants, is_fetched AS "is_fetched!", created_ts, updated_ts
            FROM thread_roots
            WHERE room_id = $1 AND thread_id = $2
            "#,
            room_id,
            thread_id
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`get_thread_root_by_event`].
    pub async fn get_thread_root_by_event(
        &self,
        room_id: &str,
        root_event_id: &str,
    ) -> Result<Option<ThreadRoot>, sqlx::Error> {
        sqlx::query_as!(
            ThreadRoot,
            r#"
            SELECT id, room_id, root_event_id, sender, thread_id, reply_count,
                   last_reply_event_id, last_reply_sender, last_reply_ts,
                   participants, is_fetched AS "is_fetched!", created_ts, updated_ts
            FROM thread_roots
            WHERE room_id = $1 AND root_event_id = $2
            "#,
            room_id,
            root_event_id
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`list_thread_roots`].
    pub async fn list_thread_roots(&self, params: ThreadListParams) -> Result<Vec<ThreadRoot>, sqlx::Error> {
        let limit = i64::from(params.limit.unwrap_or(50));

        if let Some(from) = params.from {
            sqlx::query_as!(
                ThreadRoot,
                r#"
                SELECT id, room_id, root_event_id, sender, thread_id, reply_count,
                       last_reply_event_id, last_reply_sender, last_reply_ts,
                       participants, is_fetched AS "is_fetched!", created_ts, updated_ts
                FROM thread_roots
                WHERE room_id = $1
                  AND thread_id > $2
                  -- include=participated：$3 非空时只保留该用户发过根事件或回复的话题。
                  -- `participants` 由 create_thread_root / create_thread_reply 维护，
                  -- 同时包含根发送者与全部回复者，所以一个包含判定就够。
                  AND ($3::TEXT IS NULL OR participants @> to_jsonb($3::TEXT))
                ORDER BY thread_id ASC
                LIMIT $4
                "#,
                &params.room_id,
                from,
                params.participated_by,
                limit
            )
            .fetch_all(&*self.pool)
            .await
        } else {
            // Use thread_id ASC ordering to keep pagination stable: the cursor
            // path above filters by `thread_id > $2`, so the no-cursor branch
            // must use the same ordering for the cursor to be meaningful.
            sqlx::query_as!(
                ThreadRoot,
                r#"
                SELECT id, room_id, root_event_id, sender, thread_id, reply_count,
                       last_reply_event_id, last_reply_sender, last_reply_ts,
                       participants, is_fetched AS "is_fetched!", created_ts, updated_ts
                FROM thread_roots
                WHERE room_id = $1
                  AND ($2::TEXT IS NULL OR participants @> to_jsonb($2::TEXT))
                ORDER BY thread_id ASC
                LIMIT $3
                "#,
                &params.room_id,
                params.participated_by,
                limit
            )
            .fetch_all(&*self.pool)
            .await
        }
    }

    /// See [`list_all_thread_roots`].
    pub async fn list_all_thread_roots(
        &self,
        limit: Option<i32>,
        from: Option<String>,
    ) -> Result<Vec<ThreadRoot>, sqlx::Error> {
        let limit = i64::from(limit.unwrap_or(50));

        if let Some(from) = from {
            sqlx::query_as!(
                ThreadRoot,
                r#"
                SELECT id, room_id, root_event_id, sender, thread_id, reply_count,
                       last_reply_event_id, last_reply_sender, last_reply_ts,
                       participants, is_fetched AS "is_fetched!", created_ts, updated_ts
                FROM thread_roots
                WHERE thread_id > $1
                ORDER BY thread_id ASC
                LIMIT $2
                "#,
                from,
                limit
            )
            .fetch_all(&*self.pool)
            .await
        } else {
            // Match the cursor path's `ORDER BY thread_id ASC` so the cursor
            // returned by the first page can be reused on subsequent pages.
            sqlx::query_as!(
                ThreadRoot,
                r#"
                SELECT id, room_id, root_event_id, sender, thread_id, reply_count,
                       last_reply_event_id, last_reply_sender, last_reply_ts,
                       participants, is_fetched AS "is_fetched!", created_ts, updated_ts
                FROM thread_roots
                ORDER BY thread_id ASC
                LIMIT $1
                "#,
                limit
            )
            .fetch_all(&*self.pool)
            .await
        }
    }
}
