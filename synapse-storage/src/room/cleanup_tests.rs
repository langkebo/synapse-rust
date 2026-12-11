//! 2-R1：硬删除房间时必须同步清理回执与通知。
//!
//! `event_receipts` / `event_receipts_stream` / `notifications` 没有指向
//! `rooms` 的外键，`DELETE FROM rooms` 不会级联；本文件锁定删除路径的清理语义。
//! 与 `db_tests.rs` 分文件是为避开文件行数棘轮。

use super::*;
use serde_json::json;
use synapse_common::current_timestamp_millis;

async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<Pool<Postgres>>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated test pool");
    let pool = isolated.pool();
    (isolated, pool)
}

async fn insert_user(pool: &Pool<Postgres>, user_id: &str) {
    sqlx::query("INSERT INTO users (user_id, username, created_ts) VALUES ($1, $2, $3)")
        .bind(user_id)
        .bind(user_id.trim_start_matches('@').split(':').next().unwrap_or("cleanup_user"))
        .bind(current_timestamp_millis())
        .execute(pool)
        .await
        .expect("insert user");
}

async fn insert_room(pool: &Pool<Postgres>, room_id: &str, creator: &str) {
    sqlx::query(
        "INSERT INTO rooms (room_id, room_version, is_public, creator, created_ts) VALUES ($1, '10', false, $2, $3)",
    )
    .bind(room_id)
    .bind(creator)
    .bind(current_timestamp_millis())
    .execute(pool)
    .await
    .expect("insert room");
}

async fn insert_notification(pool: &Pool<Postgres>, room_id: &str, user_id: &str) {
    let now = current_timestamp_millis();
    sqlx::query(
        "INSERT INTO notifications (user_id, event_id, room_id, ts, notification_type, is_read, created_ts) \
         VALUES ($1, $2, $3, $4, 'message', FALSE, $4)",
    )
    .bind(user_id)
    .bind(format!("$notif_{}", uuid::Uuid::new_v4()))
    .bind(room_id)
    .bind(now)
    .execute(pool)
    .await
    .expect("insert notification");
}

async fn count_for_room(pool: &Pool<Postgres>, table: &str, room_id: &str) -> i64 {
    let sql = format!("SELECT COUNT(*) FROM {table} WHERE room_id = $1");
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(room_id).fetch_one(pool).await.expect("count rows")
}

#[tokio::test]
async fn delete_room_purges_receipts_and_notifications() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!cleanup_{suffix}:example.com");
    let user_id = format!("@cleanup_{suffix}:example.com");

    insert_user(&pool, &user_id).await;
    insert_room(&pool, &room_id, &user_id).await;
    storage
        .add_receipt(&user_id, "server", &room_id, "$cleanup_event:example.com", "m.read", &json!({}))
        .await
        .expect("add receipt");
    insert_notification(&pool, &room_id, &user_id).await;

    storage.delete_room(&room_id).await.expect("delete room");

    assert_eq!(count_for_room(&pool, "event_receipts", &room_id).await, 0);
    assert_eq!(count_for_room(&pool, "event_receipts_stream", &room_id).await, 0);
    assert_eq!(count_for_room(&pool, "notifications", &room_id).await, 0);
}

#[tokio::test]
async fn delete_room_keeps_other_rooms_receipts_and_notifications() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let doomed = format!("!cleanup_doomed_{suffix}:example.com");
    let kept = format!("!cleanup_kept_{suffix}:example.com");
    let user_id = format!("@cleanup_both_{suffix}:example.com");

    insert_user(&pool, &user_id).await;
    insert_room(&pool, &doomed, &user_id).await;
    insert_room(&pool, &kept, &user_id).await;
    for room_id in [&doomed, &kept] {
        storage
            .add_receipt(&user_id, "server", room_id, "$cleanup_event:example.com", "m.read", &json!({}))
            .await
            .expect("add receipt");
        insert_notification(&pool, room_id, &user_id).await;
    }

    storage.delete_room(&doomed).await.expect("delete room");

    assert_eq!(count_for_room(&pool, "event_receipts", &kept).await, 1);
    assert_eq!(count_for_room(&pool, "event_receipts_stream", &kept).await, 1);
    assert_eq!(count_for_room(&pool, "notifications", &kept).await, 1);
}
