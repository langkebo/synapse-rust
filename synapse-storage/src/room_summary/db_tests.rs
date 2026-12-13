// reason: `db_tests` 模块：夹具与断言失败应当直接 panic，不是生产错误路径
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use serde_json::json;
use sqlx::PgPool;
use std::sync::Arc;

mod heroes;
mod member_counts;
mod members;
mod state_and_queues;
mod summary;

/// 每个测试一个从迁移 baseline 克隆出来的独立 schema（返回 guard 与 pool）。
///
/// 2026-09-21：原先用共享 `public` 池。共享池的问题：测试结果取决于环境里 `public` 的
/// 状态（本地 `public` 落后于迁移 baseline 时会直接 42P01），且并行测试互相影响。
/// 按铁律 7 消除状态共享：per-test schema 由模板克隆，表一定存在、行数从 0 开始。
pub(super) async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<sqlx::PgPool>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated test pool");
    let pool = isolated.pool();
    (isolated, pool)
}

pub(super) async fn ensure_test_user(pool: &PgPool, user_id: &str) {
    let username = user_id.strip_prefix('@').and_then(|u| u.split(':').next()).unwrap_or("testuser");
    sqlx::query(
            "INSERT INTO users (user_id, username, created_ts) VALUES ($1, $2, EXTRACT(EPOCH FROM NOW()) * 1000) ON CONFLICT (user_id) DO NOTHING",
        )
        .bind(user_id)
        .bind(username)
        .execute(pool)
        .await
        .expect("ensure_test_user: insert into users must succeed");
}

pub(super) async fn ensure_test_room(pool: &PgPool, room_id: &str) {
    sqlx::query(
            "INSERT INTO rooms (room_id, room_version, is_public, creator, created_ts) VALUES ($1, '1', false, '@test:localhost', EXTRACT(EPOCH FROM NOW()) * 1000) ON CONFLICT (room_id) DO NOTHING",
        )
        .bind(room_id)
        .execute(pool)
        .await
        .expect("ensure_test_room: insert into rooms must succeed (a silent failure here surfaces much later as a confusing FK violation on room_summary_members)");
}

/// Delete test data from all room-summary tables in FK-safe order.
pub(super) async fn cleanup_summary_data(pool: &PgPool, suffix: &str) {
    let pattern = format!("%{suffix}");
    // state depends on rooms
    let _ = sqlx::query("DELETE FROM room_summary_state WHERE room_id LIKE $1").bind(&pattern).execute(pool).await;
    // members depends on rooms + users
    let _ = sqlx::query("DELETE FROM room_summary_members WHERE room_id LIKE $1").bind(&pattern).execute(pool).await;
    // stats depends on rooms
    let _ = sqlx::query("DELETE FROM room_summary_stats WHERE room_id LIKE $1").bind(&pattern).execute(pool).await;
    // queue depends on rooms
    let _ =
        sqlx::query("DELETE FROM room_summary_update_queue WHERE room_id LIKE $1").bind(&pattern).execute(pool).await;
    // summaries depends on rooms
    let _ = sqlx::query("DELETE FROM room_summaries WHERE room_id LIKE $1").bind(&pattern).execute(pool).await;
    // FK-parents: clean test rooms and users last
    let _ = sqlx::query("DELETE FROM rooms WHERE room_id LIKE $1").bind(&pattern).execute(pool).await;
    let _ = sqlx::query("DELETE FROM users WHERE user_id LIKE $1").bind(&pattern).execute(pool).await;
}

pub(super) fn make_suffix() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
