//! 线程汇总、统计与未读线程列表。
//!
//! 2026-12-11（CQ-04）：从 `thread/storage.rs` 拆出，行为不变。

use super::*;

impl ThreadStorage {
    /// See [`get_threads_with_unread`].
    pub async fn get_threads_with_unread(
        &self,
        user_id: &str,
        room_id: Option<&str>,
    ) -> Result<Vec<ThreadReadReceipt>, sqlx::Error> {
        if let Some(room_id) = room_id {
            sqlx::query_as!(
                ThreadReadReceipt,
                r#"
                SELECT id, room_id, thread_id, user_id, last_read_event_id, last_read_ts, unread_count, updated_ts
                FROM thread_read_receipts
                WHERE user_id = $1 AND room_id = $2 AND unread_count > 0
                ORDER BY updated_ts DESC
                "#,
                user_id,
                room_id
            )
            .fetch_all(&*self.pool)
            .await
        } else {
            sqlx::query_as!(
                ThreadReadReceipt,
                r#"
                SELECT id, room_id, thread_id, user_id, last_read_event_id, last_read_ts, unread_count, updated_ts
                FROM thread_read_receipts
                WHERE user_id = $1 AND unread_count > 0
                ORDER BY updated_ts DESC
                "#,
                user_id
            )
            .fetch_all(&*self.pool)
            .await
        }
    }

    /// See [`get_thread_summary`].
    pub async fn get_thread_summary(
        &self,
        room_id: &str,
        thread_id: &str,
    ) -> Result<Option<ThreadSummary>, sqlx::Error> {
        sqlx::query_as!(
            ThreadSummary,
            r#"
            WITH root AS (
                SELECT
                    tr.id,
                    tr.room_id,
                    COALESCE(tr.thread_id, '') AS thread_id,
                    tr.root_event_id,
                    tr.sender AS root_sender,
                    COALESCE(e.content, '{}'::jsonb) AS root_content,
                    COALESCE(e.origin_server_ts, tr.created_ts) AS root_origin_server_ts,
                    tr.is_fetched AS is_frozen,
                    tr.created_ts,
                    COALESCE(tr.updated_ts, tr.created_ts) AS base_updated_ts
                FROM thread_roots tr
                LEFT JOIN events e
                    ON e.event_id = tr.root_event_id
                   AND e.room_id = tr.room_id
                WHERE tr.room_id = $1 AND tr.thread_id = $2
            ),
            latest_reply AS (
                SELECT
                    r.event_id AS latest_event_id,
                    r.sender AS latest_sender,
                    r.content AS latest_content,
                    r.origin_server_ts AS latest_origin_server_ts
                FROM thread_replies r
                WHERE r.room_id = $1 AND r.thread_id = $2
                ORDER BY r.origin_server_ts DESC, r.id DESC
                LIMIT 1
            ),
            reply_stats AS (
                SELECT COUNT(*)::INTEGER AS reply_count
                FROM thread_replies
                WHERE room_id = $1 AND thread_id = $2
            ),
            participants AS (
                SELECT COALESCE(jsonb_agg(sender ORDER BY sender), '[]'::jsonb) AS participants
                FROM (
                    SELECT root_sender AS sender FROM root
                    UNION
                    SELECT DISTINCT sender
                    FROM thread_replies
                    WHERE room_id = $1 AND thread_id = $2
                ) AS deduped_senders
            )
            SELECT
                root.id AS "id!",
                root.room_id AS "room_id!",
                root.thread_id AS "thread_id!",
                root.root_event_id AS "root_event_id!",
                root.root_sender AS "root_sender!",
                root.root_content AS "root_content!",
                root.root_origin_server_ts AS "root_origin_server_ts!",
                latest_reply.latest_event_id AS "latest_event_id?",
                latest_reply.latest_sender AS "latest_sender?",
                latest_reply.latest_content AS "latest_content?",
                latest_reply.latest_origin_server_ts AS "latest_origin_server_ts?",
                reply_stats.reply_count AS "reply_count!",
                participants.participants AS "participants!",
                root.is_frozen AS "is_frozen!",
                root.created_ts AS "created_ts!",
                GREATEST(
                    root.base_updated_ts,
                    COALESCE(latest_reply.latest_origin_server_ts, root.base_updated_ts)
                ) AS "updated_ts!"
            FROM root
            LEFT JOIN latest_reply ON TRUE
            CROSS JOIN reply_stats
            CROSS JOIN participants
            "#,
            room_id,
            thread_id
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// 批量取同一房间内多个话题的摘要：一条 SQL 覆盖整页，替代"每个 root 调一次
    /// [`get_thread_summary`]"的 N+1 形态（`/threads` 每页最多扫 500 个 root）。
    ///
    /// 摘要的投影与聚合口径与 [`get_thread_summary`] 逐字段一致，只是把按
    /// `(room_id, thread_id)` 的相关子查询改写成 `LEFT JOIN LATERAL`，并把
    /// `tr.thread_id = $2` 换成 `tr.thread_id = ANY($2)`。返回值**不保证顺序**，
    /// 调用方需按 `(room_id, thread_id)` 自行回填。
    ///
    /// `thread_ids` 为空时直接返回空集合：`= ANY('{}')` 虽合法，但省掉一次往返。
    ///
    /// 宏化（2026-12-03，S2）：`= ANY($2)` 可静态校验；旧「本机无 PG」理由已推翻（`sqlx_prepare.sh` 可 describe）；COALESCE/GREATEST 列按 R4 加 `!`。
    pub async fn get_thread_summaries(
        &self,
        room_id: &str,
        thread_ids: &[String],
    ) -> Result<Vec<ThreadSummary>, sqlx::Error> {
        if thread_ids.is_empty() {
            return Ok(Vec::new());
        }

        sqlx::query_as!(
            ThreadSummary,
            r#"
            SELECT
                tr.id AS "id!",
                tr.room_id AS "room_id!",
                COALESCE(tr.thread_id, '') AS "thread_id!",
                tr.root_event_id AS "root_event_id!",
                tr.sender AS "root_sender!",
                COALESCE(e.content, '{}'::jsonb) AS "root_content!",
                COALESCE(e.origin_server_ts, tr.created_ts) AS "root_origin_server_ts!",
                latest_reply.latest_event_id AS "latest_event_id?",
                latest_reply.latest_sender AS "latest_sender?",
                latest_reply.latest_content AS "latest_content?",
                latest_reply.latest_origin_server_ts AS "latest_origin_server_ts?",
                COALESCE(reply_stats.reply_count, 0) AS "reply_count!",
                COALESCE(participants.participants, jsonb_build_array(tr.sender)) AS "participants!",
                tr.is_fetched AS "is_frozen!",
                tr.created_ts AS "created_ts!",
                GREATEST(
                    COALESCE(tr.updated_ts, tr.created_ts),
                    COALESCE(latest_reply.latest_origin_server_ts, COALESCE(tr.updated_ts, tr.created_ts))
                ) AS "updated_ts!"
            FROM thread_roots tr
            LEFT JOIN events e
                ON e.event_id = tr.root_event_id
               AND e.room_id = tr.room_id
            LEFT JOIN LATERAL (
                SELECT
                    rr.event_id AS latest_event_id,
                    rr.sender AS latest_sender,
                    rr.content AS latest_content,
                    rr.origin_server_ts AS latest_origin_server_ts
                FROM thread_replies rr
                WHERE rr.room_id = tr.room_id
                  AND rr.thread_id = tr.thread_id
                ORDER BY rr.origin_server_ts DESC, rr.id DESC
                LIMIT 1
            ) AS latest_reply ON TRUE
            LEFT JOIN LATERAL (
                SELECT COUNT(*)::INTEGER AS reply_count
                FROM thread_replies rr
                WHERE rr.room_id = tr.room_id
                  AND rr.thread_id = tr.thread_id
            ) AS reply_stats ON TRUE
            LEFT JOIN LATERAL (
                SELECT COALESCE(jsonb_agg(sender ORDER BY sender), '[]'::jsonb) AS participants
                FROM (
                    SELECT tr.sender AS sender
                    UNION
                    SELECT DISTINCT rr.sender
                    FROM thread_replies rr
                    WHERE rr.room_id = tr.room_id
                      AND rr.thread_id = tr.thread_id
                ) AS participant_set
            ) AS participants ON TRUE
            WHERE tr.room_id = $1
              AND tr.thread_id = ANY($2)
            "#,
            room_id,
            thread_ids
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`get_thread_statistics`].
    pub async fn get_thread_statistics(
        &self,
        room_id: &str,
        thread_id: &str,
    ) -> Result<Option<ThreadStatistics>, sqlx::Error> {
        sqlx::query_as!(
            ThreadStatistics,
            r#"
            SELECT
                tr.id AS "id!",
                tr.room_id AS "room_id!",
                COALESCE(tr.thread_id, '') AS "thread_id!",
                COALESCE(reply_stats.total_replies, 0) AS "total_replies!",
                COALESCE(participant_stats.total_participants, 1) AS "total_participants!",
                COALESCE(reply_stats.total_edits, 0) AS "total_edits!",
                COALESCE(reply_stats.total_redactions, 0) AS "total_redactions!",
                reply_stats.first_reply_ts AS "first_reply_ts?",
                reply_stats.last_reply_ts AS "last_reply_ts?",
                reply_stats.avg_reply_time_ms AS "avg_reply_time_ms?",
                tr.created_ts AS "created_ts!",
                COALESCE(tr.updated_ts, tr.created_ts) AS "updated_ts!"
            FROM thread_roots tr
            LEFT JOIN events e
                ON e.event_id = tr.root_event_id
               AND e.room_id = tr.room_id
            LEFT JOIN LATERAL (
                SELECT
                    COUNT(*)::INTEGER AS total_replies,
                    COUNT(*) FILTER (WHERE is_edited)::INTEGER AS total_edits,
                    COUNT(*) FILTER (WHERE is_redacted)::INTEGER AS total_redactions,
                    MIN(origin_server_ts) AS first_reply_ts,
                    MAX(origin_server_ts) AS last_reply_ts,
                    AVG(origin_server_ts - COALESCE(e.origin_server_ts, tr.created_ts))::BIGINT AS avg_reply_time_ms
                FROM thread_replies rr
                WHERE rr.room_id = tr.room_id
                  AND rr.thread_id = tr.thread_id
            ) AS reply_stats ON TRUE
            LEFT JOIN LATERAL (
                SELECT COUNT(*)::INTEGER AS total_participants
                FROM (
                    SELECT tr.sender AS sender
                    UNION
                    SELECT DISTINCT rr.sender
                    FROM thread_replies rr
                    WHERE rr.room_id = tr.room_id
                      AND rr.thread_id = tr.thread_id
                ) AS participant_set
            ) AS participant_stats ON TRUE
            WHERE tr.room_id = $1 AND tr.thread_id = $2
            "#,
            room_id,
            thread_id
        )
        .fetch_optional(&*self.pool)
        .await
    }
}
