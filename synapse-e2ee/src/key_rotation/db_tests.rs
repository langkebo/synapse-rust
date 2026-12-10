//! `key_rotation_pending` 的读取过滤与定期回收（P2-2）。
//!
//! 真 baseline schema（`IsolatedTestPool`），不 mock：这两条路径此前完全没有测试，
//! 而它们决定「客户端是否被永久要求轮换同一批房间」。

use super::service::KeyRotationStorage;
use sqlx::PgPool;
use std::sync::Arc;
use synapse_common::current_timestamp_millis;
use synapse_common::test_isolation::IsolatedTestPool;

const BASELINE_SQL: &str = include_str!("../../../migrations/00000000_unified_schema_v12.sql");

async fn test_pool() -> (IsolatedTestPool, PgPool) {
    let isolated = IsolatedTestPool::new(BASELINE_SQL).await.expect("isolated baseline test pool");
    let pool = (*isolated.pool()).clone();
    (isolated, pool)
}

/// 插入一条 `key_rotation_pending`（该表无外键，直接写即可）。
async fn insert_pending(pool: &PgPool, room_id: &str, user_id: &str, created_ts: i64) {
    sqlx::query(
        "INSERT INTO key_rotation_pending (room_id, reason, triggered_by_user_id, created_ts) \
         VALUES ($1, 'member_left', $2, $3)",
    )
    .bind(room_id)
    .bind(user_id)
    .bind(created_ts)
    .execute(pool)
    .await
    .expect("insert key_rotation_pending");
}

/// 建一个房间、一个用户与一条 join 成员关系。
async fn seed_room_and_member(pool: &PgPool, room_id: &str, user_id: &str) {
    let now = current_timestamp_millis();
    sqlx::query("INSERT INTO users (user_id, username, created_ts) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
        .bind(user_id)
        .bind(user_id.trim_start_matches('@').split(':').next().unwrap_or("user"))
        .bind(now)
        .execute(pool)
        .await
        .expect("insert user");
    sqlx::query("INSERT INTO rooms (room_id, created_ts) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(room_id)
        .bind(now)
        .execute(pool)
        .await
        .expect("insert room");
    sqlx::query(
        "INSERT INTO room_memberships (room_id, user_id, membership) VALUES ($1, $2, 'join') \
         ON CONFLICT DO NOTHING",
    )
    .bind(room_id)
    .bind(user_id)
    .execute(pool)
    .await
    .expect("insert membership");
}

/// 过期的提示不再下发、已被轮换的房间不再下发；回收只删过期行。
#[tokio::test]
async fn test_rooms_needing_key_rotation_filters_expired_and_rotated() {
    let (_isolated, pool) = test_pool().await;
    let storage = KeyRotationStorage::new(Arc::new(pool.clone()));
    let now = current_timestamp_millis();
    let user = "@alice:example.com";
    let eight_days_ago = now - 8 * 24 * 3600 * 1000;

    for room in ["!fresh:example.com", "!stale:example.com", "!rotated:example.com"] {
        seed_room_and_member(&pool, room, user).await;
    }
    insert_pending(&pool, "!fresh:example.com", user, now).await;
    insert_pending(&pool, "!stale:example.com", user, eight_days_ago).await;
    insert_pending(&pool, "!rotated:example.com", user, now).await;
    sqlx::query(
        "INSERT INTO key_rotation_state (user_id, room_id, is_rotated, rotated_at) \
         VALUES ($1, '!rotated:example.com', TRUE, $2)",
    )
    .bind(user)
    .bind(now)
    .execute(&pool)
    .await
    .expect("insert key_rotation_state");

    let rooms = storage.get_rooms_needing_key_rotation(user).await.expect("rooms_needing_key_rotation");
    assert_eq!(rooms, vec!["!fresh:example.com".to_string()], "过期与已完成轮换的房间都不该再下发");

    let deleted = storage.prune_expired_pending().await.expect("prune_expired_pending");
    assert_eq!(deleted, 1, "只该删掉过期的那一条");
    let left: Vec<String> = sqlx::query_scalar("SELECT room_id FROM key_rotation_pending ORDER BY room_id")
        .fetch_all(&pool)
        .await
        .expect("count remaining");
    assert_eq!(left.len(), 2, "新鲜行必须保留");
    assert!(!left.contains(&"!stale:example.com".to_string()));
}
