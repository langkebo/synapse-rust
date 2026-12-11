//! matrixRTC 存储层 DB 测试：共享夹具在本模块，按被测能力拆子模块。

use super::*;
use serde_json::json;
use std::sync::Arc;

/// Shared `public` is deliberately replaced by a per-test schema here:
/// `cleanup_expired_memberships()` deactivates **every** expired active
/// `matrixrtc_memberships` row in the schema, so sibling fixtures could be swept by
/// this test's call.
///
/// Eliminating the shared state removes the race instead of serialising around it
/// (AGENTS.md rule 7). The guard is returned with the pool so the schema outlives
/// the whole test — dropping it early spawns a background `DROP SCHEMA`.
async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<Pool<Postgres>>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();
    (isolated, pool)
}

/// Clean up test data in all three matrixRTC tables for a given room_id suffix.
async fn cleanup_matrixrtc_data(pool: &Pool<Postgres>, suffix: &str) {
    let _ = sqlx::query("DELETE FROM matrixrtc_encryption_keys WHERE room_id LIKE $1")
        .bind(format!("%{suffix}"))
        .execute(pool)
        .await;
    let _ = sqlx::query("DELETE FROM matrixrtc_memberships WHERE room_id LIKE $1")
        .bind(format!("%{suffix}"))
        .execute(pool)
        .await;
    let _ = sqlx::query("DELETE FROM matrixrtc_sessions WHERE room_id LIKE $1")
        .bind(format!("%{suffix}"))
        .execute(pool)
        .await;
}

mod encryption;
mod memberships;
mod sessions;
