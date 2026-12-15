use super::models::*;
use sqlx::{Pool, Postgres};
use std::sync::Arc;
use synapse_common::current_timestamp_millis;

/// STO-30: 房间事件分批删除的单批行数。取值权衡：太小导致轮次过多（每批一次往返），
/// 太大则单事务持锁时间与 WAL 峰值回升。1 万行在千兆级行宽下约数 MB WAL。
const DELETE_ROOM_EVENTS_BATCH: i64 = 10_000;

impl EventStorage {
    /// See [`new`].
    pub fn new(pool: &Arc<Pool<Postgres>>, server_name: String) -> Self {
        Self { pool: pool.clone(), server_name }
    }

    /// See [`get_event`].
    pub async fn get_event(&self, event_id: &str) -> Result<Option<RoomEvent>, sqlx::Error> {
        // R4：`COALESCE(depth, 0)` / `COALESCE(not_before, 0)` / `COALESCE(origin, 'self')` 都是
        // "无关系来源的表达式" ⇒ 宏推可空，而 `RoomEvent` 三个字段非 `Option` ⇒ 断言非空
        // （`COALESCE` 自身即保证）。`sender` 是 NOT NULL 列，别名成 `user_id` 仍保持非空。
        let event = sqlx::query_as!(
            RoomEvent,
            r#"
            SELECT event_id, room_id, sender as user_id, event_type, content, state_key,
                   COALESCE(depth, 0) AS "depth!", origin_server_ts,
                   -- STO-28: `processed_ts` 原先被固定映射为 `origin_server_ts`，`processed_at`
                   -- 这列从来没被读过——所有读侧看到的"处理时间"其实等于发送时间。
                   -- 改读真实列，未写入时（NULL）仍兜底为 `origin_server_ts`。
                   COALESCE(processed_at, origin_server_ts) AS "processed_ts!",
                   COALESCE(not_before, 0) AS "not_before!", status,
                   COALESCE(origin, 'self') AS "origin!", stream_ordering, redacts, unsigned
            FROM events WHERE event_id = $1
            "#,
            event_id,
        )
        .fetch_optional(&*self.pool)
        .await?;
        Ok(event)
    }

    /// Purge historical events before the given timestamp.
    ///
    /// **Security (P0)**: Only remote/federated events are deleted. Local
    /// events (those whose `origin` is `'self'`, NULL, empty, or
    /// `'undefined'`) are always preserved to prevent accidental deletion of
    /// locally-originated outbound events. This mirrors the Element Synapse
    /// v1.156 purge history safety fix.
    ///
    /// When `dry_run` is `true`, returns the count of events that *would* be
    /// deleted without actually removing any rows. This enables admin
    /// pre-flight inspection of a purge history operation.
    pub async fn delete_remote_events_before(
        &self,
        room_id: &str,
        timestamp: i64,
        dry_run: bool,
    ) -> Result<u64, sqlx::Error> {
        if dry_run {
            let count = self.count_events_before(room_id, timestamp).await?;
            return Ok(count as u64);
        }
        let result = sqlx::query!(
            r#"
            DELETE FROM events
            WHERE room_id = $1
              AND origin_server_ts < $2
              AND event_type != 'm.room.create'
              AND COALESCE(NULLIF(NULLIF(BTRIM(origin), ''), 'undefined'), 'self') != 'self'
            "#,
            room_id,
            timestamp,
        )
        .execute(&*self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Count historical events before the given timestamp that would be
    /// purged by [`delete_remote_events_before`]. Does not mutate state.
    ///
    /// Applies the same security filter as `delete_remote_events_before`: only
    /// remote/federated events (origin != 'self') are counted, and
    /// `m.room.create` events are always excluded.
    pub async fn count_events_before(&self, room_id: &str, timestamp: i64) -> Result<i64, sqlx::Error> {
        // R4：`COUNT(*)` 无关系来源 ⇒ 推可空；`COALESCE(..., 0)` 保证非空 ⇒ 断言。
        let count: i64 = sqlx::query_scalar!(
            r#"
            SELECT COALESCE(COUNT(*), 0) AS "count!" FROM events
            WHERE room_id = $1
              AND origin_server_ts < $2
              AND event_type != 'm.room.create'
              AND COALESCE(NULLIF(NULLIF(BTRIM(origin), ''), 'undefined'), 'self') != 'self'
            "#,
            room_id,
            timestamp,
        )
        .fetch_one(&*self.pool)
        .await?;
        Ok(count)
    }

    /// See [`get_room_events`].
    pub async fn get_room_events(&self, room_id: &str, limit: i64) -> Result<Vec<RoomEvent>, sqlx::Error> {
        // STO-29: 上限在存储层兜底，避免调用方传入无界 limit 把整房事件读进内存。
        // 与 `relations/read.rs` 的 `.clamp(1, N)` 约定一致；<=0 归一为 1，负值不会变成
        // `LIMIT -1`（PG 会报错）。
        let limit = limit.clamp(1, 1000);
        let events = sqlx::query_as!(
            RoomEvent,
            r#"SELECT event_id, room_id, COALESCE(user_id, sender) AS "user_id!", event_type, content, state_key,
                COALESCE(depth, 0) AS "depth!", COALESCE(origin_server_ts, 0) AS "origin_server_ts!",
                COALESCE(origin_server_ts, 0) AS "processed_ts!", COALESCE(not_before, 0) AS "not_before!",
                status, COALESCE(NULLIF(NULLIF(BTRIM(origin), ''), 'undefined'), 'self') AS "origin!",
                stream_ordering, redacts, unsigned
            FROM events WHERE room_id = $1 AND soft_failed = FALSE
            ORDER BY origin_server_ts DESC, stream_ordering DESC NULLS LAST, event_id DESC
            LIMIT $2"#,
            room_id,
            limit
        )
        .fetch_all(&*self.pool)
        .await?;
        Ok(events)
    }

    /// See [`get_room_events_by_type`].
    ///
    /// PERF-08: the page window is applied in SQL. Fetching `offset + limit` rows
    /// and slicing in the caller made a deep page transfer every skipped row.
    ///
    /// The tiebreakers match [`Self::get_room_events`]: `OFFSET` is only stable
    /// across requests if the ordering is total, otherwise same-millisecond events
    /// can be duplicated or skipped at a page boundary.
    pub async fn get_room_events_by_type(
        &self,
        room_id: &str,
        event_type: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<RoomEvent>, sqlx::Error> {
        let events = sqlx::query_as!(
            RoomEvent,
            r#"SELECT event_id, room_id, COALESCE(user_id, sender) AS "user_id!", event_type, content, state_key,
                COALESCE(depth, 0) AS "depth!", COALESCE(origin_server_ts, 0) AS "origin_server_ts!",
                COALESCE(origin_server_ts, 0) AS "processed_ts!", COALESCE(not_before, 0) AS "not_before!",
                status, COALESCE(NULLIF(NULLIF(BTRIM(origin), ''), 'undefined'), 'self') AS "origin!",
                stream_ordering, redacts, unsigned
            FROM events WHERE room_id = $1 AND event_type = $2
            ORDER BY origin_server_ts DESC, stream_ordering DESC NULLS LAST, event_id DESC
            LIMIT $3 OFFSET $4"#,
            room_id,
            event_type,
            limit,
            offset
        )
        .fetch_all(&*self.pool)
        .await?;
        Ok(events)
    }

    /// See [`get_sender_events`].
    ///
    /// PERF-07: the predicate used to be `COALESCE(user_id, sender) = $1`, which
    /// is not sargable — `COALESCE` forces a per-row expression evaluation and
    /// cannot use `idx_events_sender_time(sender, origin_server_ts DESC)`, so
    /// every call degraded to a full scan + sort. Every write path that fills
    /// `user_id` sets it **equal to `sender`** (`create.rs` binds the same
    /// `params.user_id` for both columns; `room/mod.rs` binds `$3, $3`), and the
    /// rest leave it `NULL` for federated rows. Under that invariant
    /// `COALESCE(user_id, sender)` always equals `sender`, so the plain
    /// `sender = $1` predicate is semantically identical while letting the
    /// planner use the `(sender, origin_server_ts DESC)` index directly.
    pub async fn get_sender_events(&self, user_id: &str, limit: i64) -> Result<Vec<RoomEvent>, sqlx::Error> {
        let events = sqlx::query_as!(
            RoomEvent,
            r#"SELECT event_id, room_id, COALESCE(user_id, sender) AS "user_id!", event_type, content, state_key,
                COALESCE(depth, 0) AS "depth!", COALESCE(origin_server_ts, 0) AS "origin_server_ts!",
                COALESCE(origin_server_ts, 0) AS "processed_ts!", COALESCE(not_before, 0) AS "not_before!",
                status, COALESCE(NULLIF(NULLIF(BTRIM(origin), ''), 'undefined'), 'self') AS "origin!",
                stream_ordering, redacts, unsigned
            FROM events WHERE sender = $1
            ORDER BY origin_server_ts DESC
            LIMIT $2"#,
            user_id,
            limit
        )
        .fetch_all(&*self.pool)
        .await?;
        Ok(events)
    }

    /// See [`get_room_message_count`].
    pub async fn get_room_message_count(&self, room_id: &str) -> Result<i64, sqlx::Error> {
        let count: i64 = sqlx::query_scalar!(
            r#"
            SELECT COALESCE(COUNT(*), 0) AS "count!" FROM events
            WHERE room_id = $1 AND event_type = 'm.room.message'
            "#,
            room_id,
        )
        .fetch_one(&*self.pool)
        .await?;
        Ok(count)
    }

    /// See [`get_total_message_count`].
    ///
    /// B4: this full-table `COUNT(*)` over `events` is only exercised by the
    /// storage db_tests; no production caller exists. Gate it behind
    /// `cfg(test)` so the unbounded scan is not reachable from the server
    /// binary, while the test coverage remains.
    ///
    /// R9: `#[cfg(test)]` fixtures stay dynamic. A static macro here would be
    /// compiled by the authoritative gate (`check_sqlx_cache_fresh.sh
    /// --compile`, which uses `--all-targets`) yet never regenerated by
    /// `cargo sqlx prepare` (it skips test targets), leaving a dangling cache
    /// entry that cannot be reproduced — see PERF-03.
    #[cfg(test)]
    pub async fn get_total_message_count(&self) -> Result<i64, sqlx::Error> {
        let count: i64 = sqlx::query_scalar::<_, i64>(
            r#"
            SELECT COALESCE(COUNT(*), 0) FROM events WHERE event_type = 'm.room.message'
            "#,
        )
        .fetch_one(&*self.pool)
        .await?;
        Ok(count)
    }

    /// Count `m.room.message` events sent in the last 24 hours.
    pub async fn get_daily_message_count(&self) -> Result<i64, sqlx::Error> {
        let cutoff = current_timestamp_millis() - 24 * 60 * 60 * 1000;
        let count: i64 = sqlx::query_scalar!(
            r#"
            SELECT COALESCE(COUNT(*), 0) AS "count!" FROM events
            WHERE event_type = 'm.room.message' AND origin_server_ts >= $1
            "#,
            cutoff,
        )
        .fetch_one(&*self.pool)
        .await?;
        Ok(count)
    }

    /// See [`delete_room_events`].
    ///
    /// STO-30: 原先是一条 `DELETE ... WHERE room_id = $1`——单个大房间会把整表该房的
    /// 行一次性锁住，事务持续到删完，WAL 峰值与锁等待都无上限。改为**分批删除**
    /// （每批 `DELETE_ROOM_EVENTS_BATCH` 行），循环到该房间没有剩余行为止。
    /// 语义不变（仍是"删完这个房间的事件"）。
    ///
    /// `events` 按 `HASH(event_id)` 分区，`ctid` 只在单个分区内唯一；按 `ctid`
    /// 回查父表会误删其他分区中碰巧相同 `ctid` 的行。因此分批谓词按分区键
    /// `event_id` 定位。
    pub async fn delete_room_events(&self, room_id: &str) -> Result<(), sqlx::Error> {
        loop {
            let deleted = sqlx::query!(
                r"
                DELETE FROM events
                WHERE event_id IN (
                    SELECT event_id FROM events WHERE room_id = $1 LIMIT $2
                )
                ",
                room_id,
                DELETE_ROOM_EVENTS_BATCH,
            )
            .execute(&*self.pool)
            .await?
            .rows_affected();

            if deleted == 0 {
                return Ok(());
            }
        }
    }

    // -----------------------------------------------------------------------
    // Power levels
    // -----------------------------------------------------------------------

    /// See [`count_room_events`].
    pub async fn count_room_events(&self, room_id: &str) -> Result<i64, sqlx::Error> {
        let count: i64 = sqlx::query_scalar!(
            r#"
            SELECT COALESCE(COUNT(*), 0) AS "count!" FROM events WHERE room_id = $1
            "#,
            room_id,
        )
        .fetch_one(&*self.pool)
        .await?;
        Ok(count)
    }

    /// See [`get_room_stats`].
    ///
    /// Computes the room-summary counters in a single SQL aggregate so callers
    /// never have to load a room's full event history into memory.
    pub async fn get_room_stats(&self, room_id: &str) -> Result<RoomEventStats, sqlx::Error> {
        // R4：`COUNT(*)` 及各 `FILTER` 分支均为无关系来源的聚合 ⇒ 推可空 ⇒ 断言非空
        // （`COUNT` 自身即保证非空）。
        let stats = sqlx::query_as!(
            RoomEventStats,
            r#"
            SELECT
                COUNT(*) AS "total_events!",
                COUNT(*) FILTER (WHERE state_key IS NOT NULL) AS "total_state_events!",
                COUNT(*) FILTER (WHERE event_type = 'm.room.message') AS "total_messages!",
                COUNT(*) FILTER (
                    WHERE event_type = 'm.room.message'
                      AND content->>'msgtype' IN ('m.image', 'm.video', 'm.file', 'm.audio')
                ) AS "total_media!"
            FROM events WHERE room_id = $1
            "#,
            room_id,
        )
        .fetch_one(&*self.pool)
        .await?;
        Ok(stats)
    }
}
