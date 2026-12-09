use sqlx::{Pool, Postgres};
use std::sync::Arc;
use synapse_common::current_timestamp_millis;

use super::*;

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

async fn ensure_test_user(pool: &Pool<Postgres>, user_id: &str) {
    let now = current_timestamp_millis();
    let username = user_id.strip_prefix('@').and_then(|u| u.split(':').next()).unwrap_or("testuser");
    sqlx::query(
        r#"INSERT INTO users (user_id, username, created_ts) VALUES ($1, $2, $3) ON CONFLICT (user_id) DO NOTHING"#,
    )
    .bind(user_id)
    .bind(username)
    .bind(now)
    .execute(pool)
    .await
    .expect("failed to create test user");
}

pub(super) async fn ensure_test_room(pool: &Pool<Postgres>, room_id: &str) {
    sqlx::query(
            r#"INSERT INTO rooms (room_id, room_version, is_public, creator, created_ts) VALUES ($1, '10', false, $2, $3) ON CONFLICT (room_id) DO NOTHING"#,
        )
        .bind(room_id)
        .bind("@test:localhost")
        .bind(current_timestamp_millis())
        .execute(pool)
        .await
        .expect("failed to create test room");
}

pub(super) async fn cleanup_thread_data(pool: &Pool<Postgres>, room_id: &str, thread_id: &str) {
    sqlx::query("DELETE FROM thread_read_receipts WHERE room_id = $1 AND thread_id = $2")
        .bind(room_id)
        .bind(thread_id)
        .execute(pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
    sqlx::query("DELETE FROM thread_subscriptions WHERE room_id = $1 AND thread_id = $2")
        .bind(room_id)
        .bind(thread_id)
        .execute(pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
    sqlx::query("DELETE FROM thread_relations WHERE room_id = $1 AND thread_id = $2")
        .bind(room_id)
        .bind(thread_id)
        .execute(pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
    sqlx::query("DELETE FROM thread_replies WHERE room_id = $1 AND thread_id = $2")
        .bind(room_id)
        .bind(thread_id)
        .execute(pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
    sqlx::query("DELETE FROM thread_roots WHERE room_id = $1 AND thread_id = $2")
        .bind(room_id)
        .bind(thread_id)
        .execute(pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}

// 1. test_create_thread_root

// === Helper: insert a minimal event row for search_threads tests ===
async fn insert_test_event(
    pool: &Pool<Postgres>,
    event_id: &str,
    room_id: &str,
    sender: &str,
    body: &str,
    origin_server_ts: i64,
) {
    sqlx::query(
        r#"INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts)
               VALUES ($1, $2, $3, 'm.room.message', $4, $5)
               ON CONFLICT (event_id) DO UPDATE SET content = EXCLUDED.content"#,
    )
    .bind(event_id)
    .bind(room_id)
    .bind(sender)
    .bind(serde_json::json!({"body": body}))
    .bind(origin_server_ts)
    .execute(pool)
    .await
    .expect("failed to insert test event");
}

// 17. test_get_thread_participants

mod part1;
mod part2;
mod part3;
mod part4;
mod part5;
