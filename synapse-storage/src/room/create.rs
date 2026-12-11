//! `rooms` 表的创建路径（含事务内变体）。
//!
//! 2026-12-11（CQ-04）：从 `room/mod.rs` 拆出，行为不变。

use super::*;
use sqlx::Postgres;
use synapse_common::current_timestamp_millis;

impl RoomStorage {
    /// 往 `rooms` 表落一条房间记录。
    ///
    /// # 契约（改动前先读）
    ///
    /// - **冲突必须上抛**：`room_id` 已被占用时返回一个**可判别**的错误（C88 起是
    ///   [`sqlx::Error::RowNotFound`]，来自 `ON CONFLICT (room_id) DO NOTHING` 的 0 行受影响），
    ///   绝不静默当成功。把它翻译成 409 `M_ROOM_IN_USE` 是服务层的职责，见
    ///   `synapse-services/src/room/lifecycle/create_events.rs` 的 `is_room_id_already_taken`。
    /// - **刻意不返回房间快照**：签名是 `Result<(), _>` 而非 `Result<Room, _>`。存储层只负责
    ///   "落库"；顺手构造一个 `Room` 返回，只能靠臆造字段（`member_count` / `created_ts` /
    ///   `is_federatable` …）拼出与真实行不一致的假数据，调用方读到的是幻觉。需要快照请读回
    ///   （[`Self::get_room`]）。
    ///
    /// 回归用例见 `db_tests::test_create_room_duplicate_room_id_is_a_distinguishable_conflict`。
    pub async fn create_room(
        &self,
        room_id: &str,
        creator: &str,
        join_rule: &str,
        version: &str,
        is_public: bool,
    ) -> Result<(), sqlx::Error> {
        Self::create_room_with_executor(&*self.pool, room_id, creator, join_rule, version, is_public).await
    }

    /// See [`create_room`] —— 契约完全相同（冲突上抛；不返回快照）。
    pub async fn create_room_in_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, Postgres>,
        room_id: &str,
        creator: &str,
        join_rule: &str,
        version: &str,
        is_public: bool,
    ) -> Result<(), sqlx::Error> {
        Self::create_room_with_executor(&mut **tx, room_id, creator, join_rule, version, is_public).await
    }

    /// 插入 `rooms` 行；**派生 id 已被占用时返回 [`sqlx::Error::RowNotFound`]**。
    ///
    /// ⚠️ C88：`ON CONFLICT (room_id) DO NOTHING` + `rows_affected()` 检查是**有意**的 ——
    /// v12 的 room_id 由 create 事件的 reference hash 决定（MSC4291），同一毫秒 + 同一内容的
    /// 并发 createRoom 会派生出同一个 id。此时**不能**当成功返回：调用方随后还要在同一事务里
    /// 写 `m.room.create` 事件与成员关系，而它们引用的房间行属于另一次创建（事件 id 也会撞主键）。
    /// 因此这里返回一个可判别的错误，由 `create_room_in_db` 转成显式 409（`M_ROOM_IN_USE`）。
    ///
    /// `#[tracing::instrument]` 而不是手写 `span.enter()`：`Entered` 守卫不是 `Send`，
    /// 跨 `.await` 持有会让整个 future 失去 `Send`（调用方多在 `tokio::spawn` 里）。
    #[tracing::instrument(
        skip_all,
        fields(room_id = %room_id, creator = %creator, join_rule = %join_rule, is_public = is_public)
    )]
    async fn create_room_with_executor<'a, E>(
        executor: E,
        room_id: &str,
        creator: &str,
        join_rule: &str,
        version: &str,
        is_public: bool,
    ) -> Result<(), sqlx::Error>
    where
        E: sqlx::Executor<'a, Database = Postgres>,
    {
        let started = std::time::Instant::now();
        let now = current_timestamp_millis();
        let inserted = sqlx::query!(
            r"
            INSERT INTO rooms (room_id, creator, join_rules, room_version, is_public, history_visibility, created_ts, last_activity_ts)
            VALUES ($1, $2, $3, $4, $5, 'joined', $6, $6)
            ON CONFLICT (room_id) DO NOTHING
            ",
            room_id,
            creator,
            join_rule,
            version,
            is_public,
            now
        )
        .execute(executor)
        .await?;

        if inserted.rows_affected() == 0 {
            // 这里**故意不**静默成功：0 行 = 该 room_id 已存在（并发/重试造成的派生 id 撞车）。
            tracing::warn!(
                room_id = %room_id,
                creator = %creator,
                elapsed_ms = %started.elapsed().as_millis(),
                "rooms INSERT 未插入任何行：派生的 room_id 已被占用"
            );
            return Err(sqlx::Error::RowNotFound);
        }

        // P2 埋点：房间创建（含事务内路径）的耗时，供 P50/P95/P99 观测（C88）。
        tracing::debug!(
            room_id = %room_id,
            creator = %creator,
            join_rule = %join_rule,
            is_public = is_public,
            elapsed_ms = %started.elapsed().as_millis(),
            "Room row created"
        );

        // 只承诺"落库"。这里曾顺手构造一份 `Room` 快照返回，但它的字段（`member_count: 1`、
        // `created_ts: now`、`is_federatable: true` …）全是臆造值，与真实行不一致；
        // 需要快照的调用方请用 `get_room` 读回。
        Ok(())
    }
}
