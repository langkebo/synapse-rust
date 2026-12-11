//! 线程回复（thread_replies）的创建、分页读取与派生关系写入。
//!
//! 2026-12-11（CQ-04）：从 `thread/storage.rs` 拆出，行为不变。

use super::*;
use synapse_common::current_timestamp_millis;

impl ThreadStorage {
    /// See [`create_thread_reply`].
    pub async fn create_thread_reply(&self, params: CreateThreadReplyParams) -> Result<ThreadReply, sqlx::Error> {
        let now = current_timestamp_millis();
        let mut tx = self.pool.begin().await?;

        let reply = sqlx::query_as!(
            ThreadReply,
            r#"
            INSERT INTO thread_replies (room_id, thread_id, event_id, root_event_id, sender, in_reply_to_event_id, content, origin_server_ts, created_ts)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
            RETURNING id, room_id, thread_id, event_id, root_event_id, sender, in_reply_to_event_id, content, origin_server_ts, is_edited, is_redacted, redaction_reason, created_ts
            "#,
            &params.room_id,
            &params.thread_id,
            &params.event_id,
            &params.root_event_id,
            &params.sender,
            params.in_reply_to_event_id.as_deref(),
            &params.content,
            params.origin_server_ts,
            now
        )
        .fetch_one(&mut *tx)
        .await?;

        let root_updated = sqlx::query!(
            r#"
            UPDATE thread_roots
            SET reply_count = reply_count + 1,
                last_reply_event_id = $3,
                last_reply_sender = $4,
                last_reply_ts = $5,
                participants = (
                    SELECT COALESCE(jsonb_agg(participant ORDER BY participant), '[]'::jsonb)
                    FROM (
                        SELECT DISTINCT participant
                        FROM (
                            SELECT jsonb_array_elements_text(COALESCE(thread_roots.participants, '[]'::jsonb)) AS participant
                            UNION
                            SELECT $4::TEXT AS participant
                        ) AS merged_participants
                    ) AS deduped_participants
                ),
                updated_ts = $6
            WHERE room_id = $1 AND thread_id = $2
            "#,
            &params.room_id,
            &params.thread_id,
            &params.event_id,
            &params.sender,
            params.origin_server_ts,
            now
        )
        .execute(&mut *tx)
        .await?;

        // STO-15: 根不存在时 UPDATE 是 no-op ⇒ 悬空线程；返回错误，`Transaction` drop 时自动回滚。
        if root_updated.rows_affected() == 0 {
            return Err(sqlx::Error::RowNotFound);
        }

        tx.commit().await?;
        Ok(reply)
    }

    /// See [`get_thread_replies`].
    ///
    /// STO-07: 游标与排序键必须一致。旧实现用 `event_id > $cursor` 过滤、却按
    /// `origin_server_ts ASC` 排序 —— 两者没有单调关系，翻页会漏掉/重复回复。
    /// 现在直接复用 [`Self::get_thread_replies_page`] 的 `(origin_server_ts, event_id)`
    /// 复合键集，游标锚点缺失时返回空页（不再返回字典序靠后的无关回复）。
    pub async fn get_thread_replies(
        &self,
        room_id: &str,
        thread_id: &str,
        limit: Option<i32>,
        from: Option<String>,
    ) -> Result<Vec<ThreadReply>, sqlx::Error> {
        Ok(self.get_thread_replies_page(room_id, thread_id, "f", limit, from.as_deref()).await?.unwrap_or_default())
    }

    /// 线程内回复的分页查询：排序方向与游标都下推到 SQL。
    ///
    /// 与 [`get_thread_replies`] 的区别：
    /// - `direction = "b"` 时按 `(origin_server_ts, event_id)` 降序返回，无需把整条线程拉回内存排序；
    /// - 游标是复合的 `(origin_server_ts, event_id)`，同一毫秒的多条回复不会被跳过；
    /// - 客户端可见的 `from` 仍是 `event_id`：先查锚点的 `origin_server_ts`，再据此翻页。
    ///
    /// `from` 指向的回复不存在时返回 `Ok(None)`，由调用方翻译成 400 `M_INVALID_PARAM`；
    /// 不能静默回落到第一页（客户端会陷入无限翻页）。
    pub async fn get_thread_replies_page(
        &self,
        room_id: &str,
        thread_id: &str,
        direction: &str,
        limit: Option<i32>,
        from: Option<&str>,
    ) -> Result<Option<Vec<ThreadReply>>, sqlx::Error> {
        let limit = i64::from(limit.unwrap_or(50));

        let anchor_ts = match from {
            Some(event_id) => {
                let ts = sqlx::query_scalar!(
                    "SELECT origin_server_ts FROM thread_replies \
                     WHERE room_id = $1 AND thread_id = $2 AND event_id = $3",
                    room_id,
                    thread_id,
                    event_id
                )
                .fetch_optional(&*self.pool)
                .await?;

                match ts {
                    Some(ts) => Some(ts),
                    None => return Ok(None),
                }
            }
            None => None,
        };

        let replies = if direction == "b" {
            sqlx::query_as!(
                ThreadReply,
                r#"
                SELECT id, room_id, thread_id, event_id, root_event_id, sender,
                       in_reply_to_event_id, content, origin_server_ts, is_edited, is_redacted,
                       redaction_reason, created_ts
                FROM thread_replies
                WHERE room_id = $1 AND thread_id = $2
                  AND ($3::BIGINT IS NULL OR (origin_server_ts, event_id) < ($3::BIGINT, $4::TEXT))
                ORDER BY origin_server_ts DESC, event_id DESC
                LIMIT $5
                "#,
                room_id,
                thread_id,
                anchor_ts,
                from,
                limit
            )
            .fetch_all(&*self.pool)
            .await?
        } else {
            sqlx::query_as!(
                ThreadReply,
                r#"
                SELECT id, room_id, thread_id, event_id, root_event_id, sender,
                       in_reply_to_event_id, content, origin_server_ts, is_edited, is_redacted,
                       redaction_reason, created_ts
                FROM thread_replies
                WHERE room_id = $1 AND thread_id = $2
                  AND ($3::BIGINT IS NULL OR (origin_server_ts, event_id) > ($3::BIGINT, $4::TEXT))
                ORDER BY origin_server_ts ASC, event_id ASC
                LIMIT $5
                "#,
                room_id,
                thread_id,
                anchor_ts,
                from,
                limit
            )
            .fetch_all(&*self.pool)
            .await?
        };

        Ok(Some(replies))
    }

    /// See [`get_reply_count`].
    pub async fn get_reply_count(&self, room_id: &str, thread_id: &str) -> Result<i32, sqlx::Error> {
        let count = sqlx::query_scalar!(
            r#"
            SELECT COUNT(*) AS "count!" FROM thread_replies
            WHERE room_id = $1 AND thread_id = $2
            "#,
            room_id,
            thread_id
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(count as i32)
    }

    /// See [`get_thread_participants`].
    pub async fn get_thread_participants(&self, room_id: &str, thread_id: &str) -> Result<Vec<String>, sqlx::Error> {
        let result = sqlx::query_scalar!(
            r#"
            SELECT DISTINCT sender AS "sender!" FROM (
                SELECT sender FROM thread_roots WHERE room_id = $1 AND thread_id = $2
                UNION
                SELECT sender FROM thread_replies WHERE room_id = $1 AND thread_id = $2
            ) AS participants
            "#,
            room_id,
            thread_id
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(result)
    }
}
