//! 线程搜索（keyset 分页）。
//!
//! 2026-12-11（CQ-04）：从 `thread/storage.rs` 拆出，行为不变。

use super::*;

impl ThreadStorage {
    /// See [`search_threads`].
    ///
    /// 按相关性排序的搜索，**keyset 分页**：`params.cursor` 给上一页最后一行的排序键，
    /// 本页取它之后的行。游标谓词必须与 `ORDER BY` 严格对应
    /// （`search_relevance DESC, sort_ts DESC, thread_id ASC`），否则会静默漏行/重复。
    pub async fn search_threads(&self, params: ThreadSearchParams) -> Result<Vec<ThreadSearchRow>, sqlx::Error> {
        let limit = i64::from(params.limit.unwrap_or(20));
        // Escape special characters in the query for ILIKE and plainto_tsquery
        // Double % for literal % in LIKE patterns. _ needs escaping too. Single quotes need escaping.
        let escaped_query = params.query.replace('%', r"%%").replace('_', r"\_").replace('\'', r"''");

        // 游标三件套：由构造方保证"要么同时给、要么同时不给"；SQL 侧用 `$4 IS NULL` 判"无游标"。
        let (cursor_relevance, cursor_sort_ts, cursor_thread_id) = match &params.cursor {
            Some(cursor) => (Some(cursor.search_relevance), Some(cursor.sort_ts), Some(cursor.thread_id.as_str())),
            None => (None, None, None),
        };

        // NOTE(C9): `search_relevance` / `sort_ts` 只是**排序键**、不在 `ThreadSummary` 的对外形状里，
        // 但它们必须一并投影出来 —— `query_as!` 生成的是结构体字面量（按查询列名逐字段构造），
        // 排序键要在返回结构体里有对应字段，上层才能据此生成下一页的 `next_batch`。
        // 排序仍是 `search_relevance DESC, sort_ts DESC`，末位补 `thread_id ASC` 以获得**全序**
        // （有并列时若顺序不确定，keyset 分页会漏行或重复）。
        sqlx::query_as!(
            ThreadSearchRow,
            r#"
            SELECT
                q.id,
                q.room_id,
                q.thread_id AS "thread_id!",
                q.root_event_id,
                q.root_sender,
                q.root_content AS "root_content!",
                q.root_origin_server_ts AS "root_origin_server_ts!",
                q.latest_event_id AS "latest_event_id?",
                q.latest_sender AS "latest_sender?",
                q.latest_content AS "latest_content?",
                q.latest_origin_server_ts AS "latest_origin_server_ts?",
                q.reply_count AS "reply_count!",
                q.participants AS "participants!",
                q.is_frozen AS "is_frozen!",
                q.created_ts,
                q.updated_ts AS "updated_ts!",
                -- 排序键：仅为生成下一页游标而回传，不进对外形状
                q.search_relevance AS "search_relevance!",
                q.sort_ts AS "sort_ts!"
            FROM (
                SELECT
                    tr.id,
                    tr.room_id,
                    COALESCE(tr.thread_id, '') AS thread_id,
                    tr.root_event_id,
                    tr.sender AS root_sender,
                    COALESCE(e.content, '{}'::jsonb) AS root_content,
                    COALESCE(e.origin_server_ts, tr.created_ts) AS root_origin_server_ts,
                    latest_reply.latest_event_id,
                    latest_reply.latest_sender,
                    latest_reply.latest_content,
                    latest_reply.latest_origin_server_ts,
                    COALESCE(reply_stats.reply_count, 0) AS reply_count,
                    COALESCE(participants.participants, jsonb_build_array(tr.sender)) AS participants,
                    tr.is_fetched AS is_frozen,
                    tr.created_ts,
                    GREATEST(
                        COALESCE(tr.updated_ts, tr.created_ts),
                        COALESCE(latest_reply.latest_origin_server_ts, COALESCE(tr.updated_ts, tr.created_ts))
                    ) AS updated_ts,
                    -- Calculate relevance for ordering
                    GREATEST(
                        COALESCE(ts_rank_cd(to_tsvector('english', COALESCE(e.content->>'body', '')), plainto_tsquery('english', $2)), 0.0),
                        COALESCE(similarity(COALESCE(e.content->>'body', ''), $2), 0.0),
                        COALESCE(ts_rank_cd(to_tsvector('english', COALESCE(latest_reply.latest_content->>'body', '')), plainto_tsquery('english', $2)), 0.0),
                        COALESCE(similarity(COALESCE(latest_reply.latest_content->>'body', ''), $2), 0.0)
                    -- ⚠️ 必须显式提升为 double precision：`ts_rank_cd` 与 `similarity` 实测都返回
                    -- `real`（float4），不提类型的话 Rust 侧会映射成 f32，游标精度随之退化。
                    )::double precision AS search_relevance,
                    COALESCE(latest_reply.latest_origin_server_ts, e.origin_server_ts, tr.created_ts) AS sort_ts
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
                        SELECT tr.sender AS sender -- Corrected: direct reference to tr from outer query
                        UNION
                        SELECT DISTINCT rr.sender
                        FROM thread_replies rr
                        WHERE rr.room_id = tr.room_id
                          AND rr.thread_id = tr.thread_id
                    ) AS participant_set
                ) AS participants ON TRUE
                WHERE tr.room_id = $1
                  AND (
                      COALESCE(e.content->>'body', '') ILIKE '%' || $2 || '%'
                      OR COALESCE(latest_reply.latest_content->>'body', '') ILIKE '%' || $2 || '%'
                      OR COALESCE(e.content->>'body', '') % $2
                      OR COALESCE(latest_reply.latest_content->>'body', '') % $2
                  )
            ) AS q
            WHERE $4::double precision IS NULL
               OR q.search_relevance < $4
               OR (q.search_relevance = $4 AND q.sort_ts < $5)
               OR (q.search_relevance = $4 AND q.sort_ts = $5 AND q.thread_id > $6)
            ORDER BY q.search_relevance DESC, q.sort_ts DESC NULLS LAST, q.thread_id ASC
            LIMIT $3
            "#,
            params.room_id.as_str(),
            &escaped_query,
            limit,
            cursor_relevance,
            cursor_sort_ts,
            cursor_thread_id
        )
        .fetch_all(&*self.pool)
        .await
    }
}
