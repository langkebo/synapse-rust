//! token 清理 / room token sync / account data / receipts 用例。

use super::*;

#[tokio::test]
async fn test_cleanup_expired_tokens_removes_only_expired() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");

    // Create a valid (non-expired) token
    storage.create_or_update_token(&user_id, &device_id, None, 0).await.unwrap();

    // Manually expire one token row
    let past_ts = current_timestamp_millis() - 1000;
    sqlx::query("UPDATE sliding_sync_tokens SET expires_at = $1 WHERE user_id = $2 AND device_id = $3")
        .bind(past_ts)
        .bind(&user_id)
        .bind(&device_id)
        .execute(&*pool)
        .await
        .expect("should expire token");

    let removed = storage.cleanup_expired_tokens().await.expect("cleanup_expired_tokens should succeed");
    // Exact: per-test schema (see `test_pool`) — the only `sliding_sync_tokens` row in it
    // is the one expired above, and no sibling fixture can be swept instead.
    assert_eq!(removed, 1, "should have removed exactly the expired token");

    // The expired token should no longer be retrievable
    let fetched = storage.get_token(&user_id, &device_id, None).await.unwrap();
    assert!(fetched.is_none());
}

#[tokio::test]
async fn test_count_room_token_sync() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let room_id = unique_id("!room");
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");

    let count_before = storage.count_room_token_sync(&room_id).await.expect("count_room_token_sync should succeed");
    assert_eq!(count_before, 0);

    storage
        .upsert_room(
            &user_id,
            &device_id,
            &room_id,
            None,
            Some("main"),
            1000,
            0,
            0,
            false,
            false,
            false,
            false,
            None,
            None,
            1000,
        )
        .await
        .unwrap();

    let count_after = storage.count_room_token_sync(&room_id).await.unwrap();
    assert_eq!(count_after, 1);

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_list_room_token_sync_without_cursor() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let room_id = unique_id("!room");
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");

    storage
        .upsert_room(
            &user_id,
            &device_id,
            &room_id,
            None,
            Some("main"),
            1000,
            1,
            2,
            false,
            false,
            false,
            false,
            Some("Room"),
            None,
            1000,
        )
        .await
        .unwrap();

    let entries = storage.list_room_token_sync(&room_id, 10, None).await.expect("list_room_token_sync should succeed");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].user_id, user_id);
    assert_eq!(entries[0].device_id, device_id);
    assert_eq!(entries[0].name.as_deref(), Some("Room"));
    assert!(!entries[0].is_expired);

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_list_room_token_sync_limit_truncates() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let room_id = unique_id("!room");

    // Insert 3 entries for the same room
    for i in 0..3 {
        let user_id = unique_id(&format!("@user{i}"));
        let device_id = unique_id("DEV");
        storage
            .upsert_room(
                &user_id,
                &device_id,
                &room_id,
                None,
                Some("main"),
                1000 - i as i64,
                0,
                0,
                false,
                false,
                false,
                false,
                None,
                None,
                1000,
            )
            .await
            .unwrap();
    }

    let entries = storage.list_room_token_sync(&room_id, 2, None).await.unwrap();
    assert_eq!(entries.len(), 2, "limit should truncate to 2");

    // Cleanup all inserted rows for this room
    sqlx::query("DELETE FROM sliding_sync_rooms WHERE room_id = $1").bind(&room_id).execute(&*pool).await.unwrap();
}

#[tokio::test]
async fn test_get_global_account_data_empty() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");

    let data = storage.get_global_account_data(&user_id).await.expect("get_global_account_data should succeed");
    assert!(data.as_object().is_none_or(|m| m.is_empty()));
}

#[tokio::test]
async fn test_get_global_account_data_with_rows() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let now = current_timestamp_millis();

    sqlx::query(
        r#"
        INSERT INTO account_data (user_id, data_type, content, created_ts, updated_ts)
        VALUES ($1, $2, $3, $4, $4)
        ON CONFLICT (user_id, data_type) DO UPDATE SET content = EXCLUDED.content, updated_ts = EXCLUDED.updated_ts
        "#,
    )
    .bind(&user_id)
    .bind("m.direct")
    .bind(serde_json::json!({"@bob:example.com": ["!room:example.com"]}))
    .bind(now)
    .execute(&*pool)
    .await
    .expect("should insert account_data");

    let data = storage.get_global_account_data(&user_id).await.expect("get_global_account_data should succeed");
    let obj = data.as_object().expect("should be object");
    assert!(obj.contains_key("m.direct"));

    sqlx::query("DELETE FROM account_data WHERE user_id = $1").bind(&user_id).execute(&*pool).await.unwrap();
}

#[tokio::test]
async fn test_get_room_account_data_empty_input() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());

    let data = storage.get_room_account_data("@nobody:x", &[]).await.expect("get_room_account_data empty");
    assert_eq!(data, serde_json::json!({}));
}

#[tokio::test]
async fn test_get_room_account_data_with_rows() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let room_id = unique_id("!room");
    let now = chrono::Utc::now().timestamp();

    sqlx::query(
        r#"
        INSERT INTO room_account_data (user_id, room_id, data_type, data, created_ts, updated_ts)
        VALUES ($1, $2, $3, $4, $5, $5)
        ON CONFLICT (user_id, room_id, data_type) DO UPDATE SET data = EXCLUDED.data, updated_ts = EXCLUDED.updated_ts
        "#,
    )
    .bind(&user_id)
    .bind(&room_id)
    .bind("m.fully_read")
    .bind(serde_json::json!({"event_id": "$event:example.com"}))
    .bind(now)
    .execute(&*pool)
    .await
    .expect("should insert room_account_data");

    let data = storage
        .get_room_account_data(&user_id, std::slice::from_ref(&room_id))
        .await
        .expect("get_room_account_data should succeed");
    let obj = data.as_object().expect("should be object");
    assert!(obj.contains_key(&room_id), "should contain the room_id key");

    sqlx::query("DELETE FROM room_account_data WHERE user_id = $1").bind(&user_id).execute(&*pool).await.unwrap();
}

#[tokio::test]
async fn test_get_receipts_for_rooms_empty_input() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());

    let data = storage.get_receipts_for_rooms(&[]).await.expect("get_receipts_for_rooms empty");
    assert_eq!(data, serde_json::json!({}));
}

#[tokio::test]
async fn test_get_receipts_for_rooms_with_rows() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let room_id = unique_id("!room");
    let user_id = unique_id("@user");
    let event_id = unique_id("$event");
    let now = current_timestamp_millis();

    // 2-R1：`event_receipts` 有指向 rooms/users 的外键，先补父行再裸插。
    sqlx::query(
        "INSERT INTO users (user_id, username, created_ts) VALUES ($1, $2, $3) ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(&user_id)
    .bind(user_id.trim_start_matches('@').split(':').next().unwrap_or("sync_user"))
    .bind(now)
    .execute(&*pool)
    .await
    .expect("should insert user");
    sqlx::query("INSERT INTO rooms (room_id, created_ts) VALUES ($1, $2) ON CONFLICT (room_id) DO NOTHING")
        .bind(&room_id)
        .bind(now)
        .execute(&*pool)
        .await
        .expect("should insert room");

    sqlx::query(
        r#"
        INSERT INTO event_receipts (event_id, room_id, user_id, receipt_type, ts, data, created_ts, updated_ts)
        VALUES ($1, $2, $3, $4, $5, $6, $5, $5)
        ON CONFLICT (event_id, room_id, user_id, receipt_type) DO UPDATE SET ts = EXCLUDED.ts, data = EXCLUDED.data, updated_ts = EXCLUDED.updated_ts
        "#,
    )
    .bind(&event_id)
    .bind(&room_id)
    .bind(&user_id)
    .bind("m.read")
    .bind(now)
    .bind(serde_json::json!({}))
    .execute(&*pool)
    .await
    .expect("should insert event_receipt");

    let data = storage
        .get_receipts_for_rooms(std::slice::from_ref(&room_id))
        .await
        .expect("get_receipts_for_rooms should succeed");
    let obj = data.as_object().expect("should be object");
    assert!(obj.contains_key(&room_id), "should contain the room_id key");
    // V-02/K-38：标准 MSC4186 形状，SDK 可直接当 m.receipt 事件消费
    let room_entry = obj.get(&room_id).expect("room entry");
    assert_eq!(room_entry.get("type").and_then(|v| v.as_str()), Some("m.receipt"));
    let receipt_ts = room_entry.pointer(&format!("/content/{event_id}/m.read/{user_id}/ts")).and_then(|v| v.as_i64());
    assert_eq!(receipt_ts, Some(now));

    sqlx::query("DELETE FROM event_receipts WHERE room_id = $1").bind(&room_id).execute(&*pool).await.unwrap();
}

#[tokio::test]
async fn test_delete_connection_data_removes_all() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");

    // Seed token, list, and room
    storage.create_or_update_token(&user_id, &device_id, None, 0).await.unwrap();
    let sort = vec!["by_recency".to_string()];
    let ranges = vec![(0u32, 10u32)];
    storage.save_list(&user_id, &device_id, None, "main", &sort, None, None, &ranges).await.unwrap();
    storage
        .upsert_room(
            &user_id,
            &device_id,
            &unique_id("!room"),
            None,
            Some("main"),
            1000,
            0,
            0,
            false,
            false,
            false,
            false,
            None,
            None,
            1000,
        )
        .await
        .unwrap();

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("delete_connection_data should succeed");

    // All three should be gone
    assert!(storage.get_token(&user_id, &device_id, None).await.unwrap().is_none());
    assert!(storage.get_lists(&user_id, &device_id, None).await.unwrap().is_empty());
}
