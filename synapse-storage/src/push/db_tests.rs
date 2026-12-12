use super::{current_timestamp_millis, NotificationPageQuery, PushRuleWriteError, PushStorage};
use std::sync::Arc;

mod notifications;
mod push_rules;
mod pushers;
mod retries;

/// 每个测试一个从迁移 baseline 克隆出来的独立 schema（返回 guard 与 pool）。
///
/// 2026-09-21：原先用共享 `public` 池。共享池的两个问题：测试结果取决于环境里
/// `public` 的残渣（本地 `public` 落后于迁移 baseline 时会直接 42P01），且并行测试
/// 互相影响。按铁律 7 消除状态共享：per-test schema 由模板克隆，表一定存在、行数从 0 开始。
pub(super) async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<sqlx::PgPool>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated test pool");
    let pool = isolated.pool();
    (isolated, pool)
}

pub(super) fn unique_user_id(prefix: &str) -> String {
    format!("{}_pushtest_{}:test.com", prefix, uuid::Uuid::new_v4())
}

// ── helpers ─────────────────────────────────────────────────────────

pub(super) async fn cleanup_pushers(pool: &sqlx::PgPool, user_id: &str) {
    let _ = sqlx::query("DELETE FROM pushers WHERE user_id = $1").bind(user_id).execute(pool).await;
}

pub(super) async fn cleanup_push_rules(pool: &sqlx::PgPool, user_id: &str) {
    let _ = sqlx::query("DELETE FROM push_rules WHERE user_id = $1").bind(user_id).execute(pool).await;
}

pub(super) async fn cleanup_notifications(pool: &sqlx::PgPool, user_id: &str) {
    let _ = sqlx::query("DELETE FROM notifications WHERE user_id = $1").bind(user_id).execute(pool).await;
}
