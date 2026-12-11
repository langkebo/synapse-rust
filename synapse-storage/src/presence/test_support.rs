//! presence/typing 的 DB 测试夹具。
//!
//! 2026-12-11（CQ-04）：从 `presence/mod.rs` 的 `db_tests` 内联模块提出，供拆分后的
//! 三个测试模块共用；夹具语义（每测试独立 schema、失败即 panic）保持不变。

use sqlx::{Pool, Postgres};
use std::sync::Arc;
use synapse_cache::{CacheConfig, CacheManager};

/// SELECT for a single user's presence row.
///
/// C17: the production read paths now inline this SQL into `sqlx::query!`
/// (macros accept only literals); this constant survives because the DB tests
/// below still build it at runtime.
pub(super) const PRESENCE_SELECT_BY_USER: &str =
    "SELECT presence, status_msg, last_active_ts FROM presence WHERE user_id = $1";

/// Shared `public` is deliberately replaced by a per-test schema here:
/// the presence/typing helpers delete rows by user suffix and several tests assert
/// on counts over the whole schema, which sibling fixtures changed.
///
/// Eliminating the shared state removes the race instead of serialising around it
/// (AGENTS.md rule 7). The guard is returned with the pool so the schema outlives
/// the whole test — dropping it early spawns a background `DROP SCHEMA`.
pub(super) async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<Pool<Postgres>>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();
    (isolated, pool)
}

/// A fresh in-process cache for one test.
pub(super) fn test_cache() -> Arc<CacheManager> {
    Arc::new(CacheManager::new(&CacheConfig::default()))
}

/// Insert the `users` row a presence row's foreign key needs.
pub(super) async fn ensure_test_user(pool: &sqlx::PgPool, user_id: &str) {
    let username = user_id.strip_prefix('@').and_then(|u| u.split(':').next()).unwrap_or("testuser");
    sqlx::query(
        "INSERT INTO users (user_id, username, created_ts) VALUES ($1, $2, EXTRACT(EPOCH FROM NOW()) * 1000) ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(user_id)
    .bind(username)
    .execute(pool)
    .await
    .expect("failed to create test user");
}

/// Delete presence / subscription / typing rows whose id contains `suffix`.
pub(super) async fn cleanup_presence_data(pool: &sqlx::PgPool, suffix: &str) {
    let _ = sqlx::query("DELETE FROM presence WHERE user_id LIKE $1").bind(format!("%{suffix}%")).execute(pool).await;
    let _ = sqlx::query("DELETE FROM presence_subscriptions WHERE subscriber_id LIKE $1 OR target_id LIKE $1")
        .bind(format!("%{suffix}%"))
        .execute(pool)
        .await;
    let _ = sqlx::query("DELETE FROM typing WHERE user_id LIKE $1").bind(format!("%{suffix}%")).execute(pool).await;
}
