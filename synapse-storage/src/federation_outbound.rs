//! ERR-03：本地事件在签名前失败的持久化补偿队列（`federation_outbound_retries`）。
//!
//! 与 [`crate::federation_queue`] 的分工见迁移文件里的注释：那张表重投的是**已签名
//! 的事务**，本表重投的是**事件**——worker 按 `event_id` 重读事件行与图元数据后重新
//! 签名。所以这里只存定位信息与退避状态，不存 PDU 内容。
//!
//! 认领用**租约**而不是 `DELETE ... RETURNING`：签名/广播失败后行必须留在表里继续
//! 退避，删掉就等于丢一次补偿机会；租约把 `next_retry_ts` 推到未来，天然排他，
//! 多实例并发下同一行只会被一个实例拿到（`FOR UPDATE SKIP LOCKED`）。

use sqlx::PgPool;

/// 一条待重投的本地事件（`federation_outbound_retries` 行）。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct FederationOutboundRetry {
    /// 行 id。
    pub id: i64,
    /// 事件 id（重投时据此重读事件行并重新签名）。
    pub event_id: String,
    /// 事件所属房间。
    pub room_id: String,
    /// 已尝试次数（含本次认领）。
    pub retry_count: i32,
    /// 首次入队时间。
    pub created_ts: i64,
}

/// `federation_outbound_retries` 的读写。
pub struct FederationOutboundRetryStorage {
    pool: PgPool,
}

impl FederationOutboundRetryStorage {
    /// See [`Self`].
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// 入队（或刷新）一条待重投事件。
    ///
    /// `event_id` 唯一：同一事件的多次失败收敛为一行。冲突分支**只**刷新
    /// `next_retry_ts` 与 `last_error`，`retry_count` 保留原值 —— 认领时自增，
    /// 入队时重置会让上限永远达不到（worker 失败后再次入队会把计数清零）。
    pub async fn enqueue(
        &self,
        event_id: &str,
        room_id: &str,
        next_retry_ts: i64,
        last_error: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        let now = synapse_common::current_timestamp_millis();
        sqlx::query!(
            r"
            INSERT INTO federation_outbound_retries (event_id, room_id, retry_count, next_retry_ts, last_error, created_ts)
            VALUES ($1, $2, 0, $3, $4, $5)
            ON CONFLICT ON CONSTRAINT federation_outbound_retries_event_id_key
            DO UPDATE SET next_retry_ts = EXCLUDED.next_retry_ts, last_error = EXCLUDED.last_error
            ",
            event_id,
            room_id,
            next_retry_ts,
            last_error,
            now
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// 认领至多 `limit` 条到期行：把 `next_retry_ts` 推到 `lease_until`，`retry_count + 1`。
    ///
    /// 行留在表里（与 push 队列的"取走即删"不同）：失败时无需写回，租约到期后自动
    /// 再次到期；进程在认领与重投之间退出也只丢这一轮，不会丢事件。
    pub async fn claim_due(
        &self,
        limit: i64,
        now: i64,
        lease_until: i64,
    ) -> Result<Vec<FederationOutboundRetry>, sqlx::Error> {
        let rows = sqlx::query_as!(
            FederationOutboundRetry,
            r"
            UPDATE federation_outbound_retries
            SET retry_count = retry_count + 1, next_retry_ts = $3
            WHERE id IN (
                SELECT id
                FROM federation_outbound_retries
                WHERE next_retry_ts <= $1
                ORDER BY next_retry_ts, id
                LIMIT $2
                FOR UPDATE SKIP LOCKED
            )
            RETURNING id, event_id, room_id, retry_count, created_ts
            ",
            now,
            limit,
            lease_until
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(rows)
    }

    /// 删除一条已完成（或已放弃）的补偿项。
    pub async fn remove(&self, id: i64) -> Result<(), sqlx::Error> {
        sqlx::query!(r"DELETE FROM federation_outbound_retries WHERE id = $1", id).execute(&self.pool).await?;

        Ok(())
    }
}

#[cfg(test)]
mod db_tests {
    use super::*;
    use std::sync::Arc;

    async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<PgPool>) {
        let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated test pool");
        let pool = isolated.pool();
        (isolated, pool)
    }

    fn unique_event_id() -> String {
        format!("$outbound_{}:test.com", uuid::Uuid::new_v4())
    }

    #[tokio::test]
    async fn enqueue_is_idempotent_per_event_and_preserves_retry_count() {
        let (_guard, pool) = test_pool().await;
        let storage = FederationOutboundRetryStorage::new((*pool).clone());
        let event_id = unique_event_id();
        let now = synapse_common::current_timestamp_millis();

        storage.enqueue(&event_id, "!room:test.com", now, Some("first")).await.expect("enqueue");
        // 第二次失败：同一事件只刷新退避时间与错误，不新增行、不重置计数。
        storage.enqueue(&event_id, "!room:test.com", now + 30_000, Some("second")).await.expect("re-enqueue");

        // 用非宏版本：`#[cfg(test)]` 里的 SQL 不进 `.sqlx` 缓存（prepare 不编译
        // 测试目标），用宏会以"缓存缺失"的形式编译失败。
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM federation_outbound_retries WHERE event_id = $1")
            .bind(&event_id)
            .fetch_one(&*pool)
            .await
            .expect("count rows");
        assert_eq!(count, 1, "同一事件必须收敛为一行");

        let claimed = storage.claim_due(10, now + 60_000, now + 90_000).await.expect("claim");
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].retry_count, 1, "认领后计数自增");

        storage.remove(claimed[0].id).await.expect("remove");
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM federation_outbound_retries WHERE event_id = $1")
            .bind(&event_id)
            .fetch_one(&*pool)
            .await
            .expect("count rows");
        assert_eq!(left, 0);
    }

    #[tokio::test]
    async fn claim_respects_lease_and_skips_future_rows() {
        let (_guard, pool) = test_pool().await;
        let storage = FederationOutboundRetryStorage::new((*pool).clone());
        let now = synapse_common::current_timestamp_millis();

        let due = unique_event_id();
        let future = unique_event_id();
        storage.enqueue(&due, "!room:test.com", now - 1_000, Some("due")).await.expect("enqueue due");
        storage.enqueue(&future, "!room:test.com", now + 3_600_000, Some("future")).await.expect("enqueue future");

        let first = storage.claim_due(10, now, now + 30_000).await.expect("claim");
        assert_eq!(first.len(), 1, "只认领到期行");
        assert_eq!(first[0].event_id, due);

        // 租约未到期：同一行不会被第二个实例重复认领。
        let second = storage.claim_due(10, now + 1_000, now + 31_000).await.expect("claim again");
        assert!(second.is_empty(), "租约内必须不可重复认领");

        // 租约到期后可以再次认领，且计数继续增长（用于上限判定）。
        let third = storage.claim_due(10, now + 30_001, now + 60_000).await.expect("claim after lease");
        assert_eq!(third.len(), 1);
        assert_eq!(third[0].retry_count, 2);
    }
}
