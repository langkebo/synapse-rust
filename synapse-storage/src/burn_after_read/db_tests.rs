mod dead_letter_filters;
mod pending;
mod purge;
mod registry;
mod settings;

use super::*;
use sqlx::PgPool;
use std::sync::Arc;

/// 每个测试一个从迁移 baseline 克隆出来的独立 schema（返回 guard 与 pool）。
///
/// 2026-09-21：原先用共享 `public` 池。共享池的两个问题：测试结果取决于环境里
/// `public` 的残渣（本地 `public` 落后于迁移 baseline 时会直接 42P01），且并行测试
/// 互相影响。按铁律 7 消除状态共享：per-test schema 由模板克隆，表一定存在、行数从 0 开始。
async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<sqlx::PgPool>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated test pool");
    let pool = isolated.pool();
    (isolated, pool)
}

async fn cleanup_burn_settings(pool: &PgPool, user_id: &str, room_id: &str) {
    sqlx::query("DELETE FROM burn_after_read_settings WHERE user_id = $1 AND room_id = $2")
        .bind(user_id)
        .bind(room_id)
        .execute(pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}

async fn cleanup_burn_pending(pool: &PgPool, user_id: &str, room_id: &str) {
    sqlx::query("DELETE FROM burn_after_read_pending WHERE user_id = $1 AND room_id = $2")
        .bind(user_id)
        .bind(room_id)
        .execute(pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}

async fn cleanup_burn_log(pool: &PgPool, user_id: &str) {
    sqlx::query("DELETE FROM burn_after_read_log WHERE user_id = $1")
        .bind(user_id)
        .execute(pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}

async fn cleanup_burn_user_defaults(pool: &PgPool, user_id: &str) {
    sqlx::query("DELETE FROM burn_after_read_user_defaults WHERE user_id = $1")
        .bind(user_id)
        .execute(pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}
