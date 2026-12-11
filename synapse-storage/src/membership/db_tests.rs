//! membership 存储层 DB 测试：共享夹具在本模块，用例按能力域拆子模块。

use super::*;
use std::sync::Arc;

/// 每个测试一个从迁移 baseline 克隆出来的独立 schema（返回 guard 与 pool）。
///
/// 2026-09-21：原先用共享 `public` 池。共享池的问题：测试结果取决于环境里 `public` 的
/// 状态（本地 `public` 落后于迁移 baseline 时会直接 42P01），且并行测试互相影响。
/// 按铁律 7 消除状态共享：per-test schema 由模板克隆，表一定存在、行数从 0 开始。
async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<sqlx::PgPool>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated test pool");
    let pool = isolated.pool();
    (isolated, pool)
}

async fn ensure_test_room(pool: &sqlx::PgPool, room_id: &str) {
    sqlx::query(
        "INSERT INTO rooms (room_id, room_version, is_public, creator, created_ts) \
             VALUES ($1, '1', false, '@test:localhost', (EXTRACT(EPOCH FROM NOW()) * 1000)::BIGINT) \
             ON CONFLICT (room_id) DO NOTHING",
    )
    .bind(room_id)
    .execute(pool)
    .await
    .expect("failed to create test room");
}

async fn ensure_test_user(pool: &sqlx::PgPool, user_id: &str) {
    let now = current_timestamp_millis();
    let username = user_id.strip_prefix('@').and_then(|u| u.split(':').next()).unwrap_or("testuser");
    sqlx::query(
        "INSERT INTO users (user_id, username, created_ts) VALUES ($1, $2, $3) \
             ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(user_id)
    .bind(username)
    .bind(now)
    .execute(pool)
    .await
    .expect("failed to create test user");
}

/// Insert a membership row with explicit timestamps so LEFT_ROOM windows
/// can be exercised deterministically.
async fn insert_membership_row(
    pool: &sqlx::PgPool,
    room_id: &str,
    user_id: &str,
    membership: &str,
    joined_ts: Option<i64>,
    updated_ts: i64,
) {
    sqlx::query(
        "INSERT INTO room_memberships (room_id, user_id, membership, joined_ts, updated_ts) \
             VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(room_id)
    .bind(user_id)
    .bind(membership)
    .bind(joined_ts)
    .bind(updated_ts)
    .execute(pool)
    .await
    .expect("failed to insert membership row");
}

async fn cleanup_membership_data(pool: &sqlx::PgPool, suffix: &str) {
    let pattern = format!("%{suffix}%");
    sqlx::query("DELETE FROM room_memberships WHERE user_id LIKE $1")
        .bind(&pattern)
        .execute(pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
    sqlx::query("DELETE FROM room_memberships WHERE room_id LIKE $1")
        .bind(&pattern)
        .execute(pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
    sqlx::query("DELETE FROM rooms WHERE room_id LIKE $1")
        .bind(&pattern)
        .execute(pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
    sqlx::query("DELETE FROM users WHERE user_id LIKE $1")
        .bind(&pattern)
        .execute(pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}

mod basic_ops;
mod readers;
mod room_queries;
