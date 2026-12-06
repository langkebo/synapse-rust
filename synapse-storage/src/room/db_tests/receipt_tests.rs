//! 回执存储的数据库用例。
//!
//! 2-R1 给 `event_receipts` / `event_receipts_stream` 增加了指向 `rooms` / `users`
//! 的外键，裸插会以 23503 失败；因此这些用例先补父行，再调用 `add_receipt`。
//! 单独成文件是为了让父模块 `db_tests.rs` 保持在体积棘轮上限内。

use crate::room::RoomStorage;
use serde_json::json;
use sqlx::PgPool;

use super::{ensure_test_room, test_pool};

/// 补 `users` 父行：`ON CONFLICT DO NOTHING`，可重复调用。
async fn ensure_test_user(pool: &PgPool, user_id: &str) {
    let now = chrono::Utc::now().timestamp_millis();
    sqlx::query(
        "INSERT INTO users (user_id, username, created_ts) VALUES ($1, $2, $3) ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(user_id)
    .bind(user_id.trim_start_matches('@').split(':').next().unwrap_or("rcpt_user"))
    .bind(now)
    .execute(pool)
    .await
    .expect("failed to create test user");
}

#[tokio::test]
async fn test_add_receipt_and_get_receipts() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomStorage::new(&pool);
    let room_id = format!("!rcpt_{}:example.com", uuid::Uuid::new_v4());
    let user_id = format!("@rcpt_user_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$rcpt_evt_{}:example.com", uuid::Uuid::new_v4());

    ensure_test_user(&pool, &user_id).await;
    ensure_test_room(&pool, &room_id, &user_id).await;

    storage
        .add_receipt(&user_id, "server", &room_id, &event_id, "m.read", &json!({"ts": 123}))
        .await
        .expect("add_receipt should succeed");

    let receipts = storage.get_receipts(&room_id, "m.read", &event_id).await.expect("get_receipts should succeed");
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].user_id, user_id);
    assert_eq!(receipts[0].event_id, event_id);
    assert_eq!(receipts[0].receipt_type, "m.read");

    sqlx::query("DELETE FROM event_receipts WHERE user_id = $1").bind(&user_id).execute(&*pool).await.unwrap();
}

#[tokio::test]
async fn test_add_receipt_replaces_previous_for_same_type() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomStorage::new(&pool);
    let room_id = format!("!rcpt2_{}:example.com", uuid::Uuid::new_v4());
    let user_id = format!("@rcpt2_user_{}:example.com", uuid::Uuid::new_v4());
    let event1 = format!("$evt1_{}:example.com", uuid::Uuid::new_v4());
    let event2 = format!("$evt2_{}:example.com", uuid::Uuid::new_v4());

    ensure_test_user(&pool, &user_id).await;
    ensure_test_room(&pool, &room_id, &user_id).await;

    // Add first receipt
    storage.add_receipt(&user_id, "server", &room_id, &event1, "m.read", &json!({})).await.unwrap();
    // Add second receipt for the same user+type but different event:
    // add_receipt deletes prior receipts of the same type for other events
    storage.add_receipt(&user_id, "server", &room_id, &event2, "m.read", &json!({})).await.unwrap();

    // The first event should no longer have a receipt
    let receipts1 = storage.get_receipts(&room_id, "m.read", &event1).await.unwrap();
    assert!(receipts1.is_empty(), "old event receipt should be removed");

    // The new event should have the receipt
    let receipts2 = storage.get_receipts(&room_id, "m.read", &event2).await.unwrap();
    assert_eq!(receipts2.len(), 1);

    sqlx::query("DELETE FROM event_receipts WHERE user_id = $1").bind(&user_id).execute(&*pool).await.unwrap();
}
