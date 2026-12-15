use super::*;
use sqlx::{Pool, Postgres};
use std::sync::Arc;
use synapse_common::current_timestamp_millis;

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

pub(super) async fn ensure_test_room(pool: &Pool<Postgres>, room_id: &str) {
    let now = current_timestamp_millis();
    sqlx::query(
            r#"INSERT INTO rooms (room_id, creator, join_rules, room_version, is_public, history_visibility, created_ts, last_activity_ts)
               VALUES ($1, '@test:example.com', 'invite', '10', false, 'joined', $2, $2)
               ON CONFLICT (room_id) DO NOTHING"#,
        )
        .bind(room_id)
        .bind(now)
        .execute(pool)
        .await
        .expect("failed to create test room");
}

pub(super) async fn ensure_test_user(pool: &Pool<Postgres>, user_id: &str) {
    let now = current_timestamp_millis();
    let username = user_id.strip_prefix('@').and_then(|u| u.split(':').next()).unwrap_or("testuser");
    sqlx::query(
        r#"INSERT INTO users (user_id, username, created_ts)
               VALUES ($1, $2, $3)
               ON CONFLICT (user_id) DO NOTHING"#,
    )
    .bind(user_id)
    .bind(username)
    .bind(now)
    .execute(pool)
    .await
    .expect("failed to create test user");
}

pub(super) fn test_server_name() -> String {
    "example.com".to_string()
}

/// Helper: insert a remote-origin event from `sender` at `ts`.
async fn insert_remote_event(
    pool: &Pool<Postgres>,
    event_id: &str,
    room_id: &str,
    sender: &str,
    ts: i64,
    origin: &str,
) {
    sqlx::query(
        r#"INSERT INTO events (event_id, room_id, sender, user_id, event_type, content, state_key, origin_server_ts, is_redacted, origin)
           VALUES ($1, $2, $3, $3, 'm.room.message', $4, NULL, $5, false, $6)"#,
    )
    .bind(event_id)
    .bind(room_id)
    .bind(sender)
    .bind(serde_json::json!({"body": "msg"}))
    .bind(ts)
    .bind(origin)
    .execute(pool)
    .await
    .expect("insert event should succeed");
}

/// 直接插入一行 `events`（绕过 `create_event` 的 DAG/签名校验），
/// 便于构造"同一 (user, room, txn) 去重竞争"的 winner/loser 两个事件行。
// reason: `insert_soft_fail_event_row` 是测试夹具：逐列构造数据行/对齐 trait 方法签名，打包只会增加无谓间接
#[allow(clippy::too_many_arguments)]
async fn insert_soft_fail_event_row(
    pool: &Pool<Postgres>,
    room_id: &str,
    event_id: &str,
    sender: &str,
    content: serde_json::Value,
    origin_server_ts: i64,
    stream_ordering: i64,
    soft_failed: bool,
) {
    sqlx::query(
        r"
        INSERT INTO events (event_id, room_id, sender, user_id, event_type, content,
                            origin_server_ts, stream_ordering, is_redacted, soft_failed)
        VALUES ($1, $2, $3, $3, 'm.room.message', $4, $5, $6, false, $7)
        ",
    )
    .bind(event_id)
    .bind(room_id)
    .bind(sender)
    .bind(content)
    .bind(origin_server_ts)
    .bind(stream_ordering)
    .bind(soft_failed)
    .execute(pool)
    .await
    .expect("insert soft-fail fixture event row");
}

/// 插入一条最小 `events` 行（未列出的列走 schema 默认值）。
// reason: `seed_event_row` 是测试夹具：逐列构造数据行/对齐 trait 方法签名，打包只会增加无谓间接
#[allow(clippy::too_many_arguments)]
async fn seed_event_row(
    pool: &Pool<Postgres>,
    room_id: &str,
    event_id: &str,
    event_type: &str,
    ts: i64,
    state_key: Option<&str>,
    is_redacted: bool,
    status: Option<&str>,
    stream_ordering: Option<i64>,
) {
    sqlx::query(
        r"
        INSERT INTO events (event_id, room_id, sender, user_id, event_type, content, state_key,
                           origin_server_ts, is_redacted, status, stream_ordering)
        VALUES ($1, $2, '@sender:example.com', '@sender:example.com', $3, '{}'::jsonb, $4, $5, $6, $7, $8)
        ",
    )
    .bind(event_id)
    .bind(room_id)
    .bind(event_type)
    .bind(state_key)
    .bind(ts)
    .bind(is_redacted)
    .bind(status)
    .bind(stream_ordering)
    .execute(pool)
    .await
    .expect("seed events row");
}

/// Helper: seed a `join` membership so `user_id` counts as *being in* the room.
///
/// `get_unread_counts` now requires this (see `unread.rs`): the rule upstream gets
/// for free from push actions has to be spelled out here.
async fn join_room(pool: &Pool<Postgres>, room_id: &str, user_id: &str) {
    sqlx::query(
        r#"INSERT INTO room_memberships (room_id, user_id, membership, joined_ts, sender)
           VALUES ($1, $2, 'join', $3, $2)"#,
    )
    .bind(room_id)
    .bind(user_id)
    .bind(synapse_common::current_timestamp_millis())
    .execute(pool)
    .await
    .expect("seed join membership should succeed");
}

mod part1;
mod part2;
mod part3;
mod part4;
mod part5;
mod part6;
mod part7;
mod part8;
