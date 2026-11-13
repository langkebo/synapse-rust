use std::sync::Arc;
use synapse_common::current_timestamp_millis;

use sqlx::{Pool, Postgres};

use super::*;

/// Shared `public` is deliberately replaced by a per-test schema here:
/// `cleanup_expired_tokens()` deletes every expired `sliding_sync_tokens` row in the
/// schema, including a sibling fixture's manually-expired token.
///
/// Eliminating the shared state removes the race instead of serialising around it
/// (AGENTS.md rule 7). The guard is returned with the pool so the schema outlives
/// the whole test — dropping it early spawns a background `DROP SCHEMA`.
async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<Pool<Postgres>>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();
    (isolated, pool)
}

fn unique_id(prefix: &str) -> String {
    format!("{prefix}_{}:localhost", uuid::Uuid::new_v4().simple())
}

#[tokio::test]
async fn test_create_or_update_token_insert_then_update() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");

    let token = storage
        .create_or_update_token(&user_id, &device_id, None, 0)
        .await
        .expect("create_or_update_token should insert");
    assert_eq!(token.user_id, user_id);
    assert_eq!(token.device_id, device_id);
    assert!(token.conn_id.is_none());
    let first_pos = token.pos;

    // Calling again with the same (user, device, conn) should update the existing row
    let updated = storage
        .create_or_update_token(&user_id, &device_id, None, 0)
        .await
        .expect("create_or_update_token should update");
    assert!(updated.pos > first_pos, "pos should advance on update, got {} -> {}", first_pos, updated.pos);

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_create_or_update_token_with_conn_id() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let conn_id = unique_id("conn");

    let token = storage
        .create_or_update_token(&user_id, &device_id, Some(&conn_id), 0)
        .await
        .expect("create_or_update_token with conn_id should succeed");
    assert_eq!(token.conn_id.as_deref(), Some(conn_id.as_str()));

    storage.delete_connection_data(&user_id, &device_id, Some(&conn_id)).await.expect("cleanup");
}

#[tokio::test]
async fn test_get_token_returns_none_when_absent() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@missing");
    let device_id = unique_id("DEV");

    let result = storage.get_token(&user_id, &device_id, None).await.expect("get_token should succeed");
    assert!(result.is_none());
}

#[tokio::test]
async fn test_get_token_returns_inserted_token() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");

    storage.create_or_update_token(&user_id, &device_id, None, 0).await.unwrap();
    let fetched = storage.get_token(&user_id, &device_id, None).await.expect("get_token should succeed");
    assert!(fetched.is_some());
    assert_eq!(fetched.unwrap().user_id, user_id);

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_resume_pos_returns_the_pos_own_watermark() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");

    let first = storage.create_or_update_token(&user_id, &device_id, None, 10).await.unwrap();
    let second = storage.create_or_update_token(&user_id, &device_id, None, 20).await.unwrap();

    let resume = |pos: String| {
        let storage = storage.clone();
        let user_id = user_id.clone();
        let device_id = device_id.clone();
        async move { storage.resolve_pos(&user_id, &device_id, None, &pos).await.map(|t| t.map(|t| t.event_stream_pos)) }
    };

    // B9: 已消费的 first.pos 仍可续传，且返回的是**它自己的**水位线（不是最新的）
    assert_eq!(resume(first.pos.to_string()).await.expect("resume consumed"), Some(10));
    assert_eq!(resume(second.pos.to_string()).await.expect("resume current"), Some(20));

    // 未知位点 / 非数字 / 不存在的连接都是 Ok(None)
    assert_eq!(resume("999999999".to_string()).await.expect("unknown pos"), None);
    assert_eq!(resume("not-a-pos".to_string()).await.expect("garbage pos"), None);
    assert!(storage.resolve_pos("@nobody:x", "NOPE", None, "1").await.expect("nonexistent").is_none());

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_resume_pos_window_prunes_evicted_positions() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");

    let mut issued = Vec::new();
    for i in 0..24 {
        issued.push(storage.create_or_update_token(&user_id, &device_id, None, i).await.unwrap());
    }

    // 窗口 20：最近 20 个位点可续传
    for token in &issued[4..] {
        let resumed = storage
            .resolve_pos(&user_id, &device_id, None, &token.pos.to_string())
            .await
            .expect("resume in window")
            .map(|t| t.event_stream_pos);
        assert_eq!(resumed, Some(token.event_stream_pos), "窗口内位点必须可续传且水位线正确");
    }

    // 更早的四个已被淘汰
    for token in &issued[..4] {
        let resumed =
            storage.resolve_pos(&user_id, &device_id, None, &token.pos.to_string()).await.expect("resume evicted");
        assert!(resumed.is_none(), "窗口外位点必须淘汰，由客户端 resetup");
    }

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_save_list_insert_and_update() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let list_key = "main";

    let sort = vec!["by_recency".to_string()];
    let ranges = vec![(0u32, 10u32)];

    let list = storage
        .save_list(&user_id, &device_id, None, list_key, &sort, None, None, &ranges)
        .await
        .expect("save_list should insert");
    assert_eq!(list.list_key, list_key);

    // Update with new sort/ranges
    let new_sort = vec!["by_name".to_string()];
    let new_ranges = vec![(0u32, 20u32)];
    let updated = storage
        .save_list(&user_id, &device_id, None, list_key, &new_sort, None, None, &new_ranges)
        .await
        .expect("save_list should update");
    assert_eq!(updated.id, list.id, "upsert should keep the same id");

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_get_lists_returns_saved_lists() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");

    let sort = vec!["by_recency".to_string()];
    let ranges = vec![(0u32, 10u32)];
    storage.save_list(&user_id, &device_id, None, "main", &sort, None, None, &ranges).await.unwrap();
    storage.save_list(&user_id, &device_id, None, "archive", &sort, None, None, &ranges).await.unwrap();

    let lists = storage.get_lists(&user_id, &device_id, None).await.expect("get_lists should succeed");
    assert_eq!(lists.len(), 2);

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_get_lists_empty() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");

    let lists = storage.get_lists(&user_id, &device_id, None).await.expect("get_lists should succeed");
    assert!(lists.is_empty());
}

#[tokio::test]
async fn test_delete_list_removes_single_list() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");

    let sort = vec!["by_recency".to_string()];
    let ranges = vec![(0u32, 10u32)];
    storage.save_list(&user_id, &device_id, None, "main", &sort, None, None, &ranges).await.unwrap();
    storage.save_list(&user_id, &device_id, None, "archive", &sort, None, None, &ranges).await.unwrap();

    storage.delete_list(&user_id, &device_id, None, "main").await.expect("delete_list should succeed");

    let lists = storage.get_lists(&user_id, &device_id, None).await.unwrap();
    assert_eq!(lists.len(), 1);
    assert_eq!(lists[0].list_key, "archive");

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_upsert_room_insert_and_update() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let room_id = unique_id("!room");

    let room = storage
        .upsert_room(
            &user_id,
            &device_id,
            &room_id,
            None,
            Some("main"),
            1000,
            1,
            5,
            false,
            false,
            false,
            false,
            Some("First"),
            None,
            1000,
        )
        .await
        .expect("upsert_room should insert");
    assert_eq!(room.room_id, room_id);
    assert_eq!(room.bump_stamp, Some(1000));
    assert_eq!(room.highlight_count, 1);

    // Update with higher bump stamp; bump_stamp uses GREATEST so it should not decrease
    let updated = storage
        .upsert_room(
            &user_id,
            &device_id,
            &room_id,
            None,
            Some("main"),
            500,
            2,
            8,
            true,
            true,
            false,
            false,
            Some("Second"),
            Some("avatar"),
            2000,
        )
        .await
        .expect("upsert_room should update");
    assert_eq!(updated.id, room.id, "upsert should keep the same id");
    assert_eq!(updated.bump_stamp, Some(1000), "bump_stamp uses GREATEST so should remain 1000");
    assert_eq!(updated.highlight_count, 2);
    assert_eq!(updated.name.as_deref(), Some("Second"));
    assert_eq!(updated.avatar.as_deref(), Some("avatar"));
    assert!(updated.is_dm);
    assert!(updated.is_encrypted);

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_get_room_returns_none_when_absent() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let room_id = unique_id("!room");

    let result = storage.get_room(&user_id, &device_id, &room_id, None).await.expect("get_room should succeed");
    assert!(result.is_none());
}

#[tokio::test]
async fn test_get_room_returns_inserted_room() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let room_id = unique_id("!room");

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
            Some("My Room"),
            None,
            1000,
        )
        .await
        .unwrap();

    let fetched = storage.get_room(&user_id, &device_id, &room_id, None).await.unwrap();
    assert!(fetched.is_some());
    assert_eq!(fetched.unwrap().name.as_deref(), Some("My Room"));

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_get_rooms_for_list_pagination() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let list_key = "main";

    // Insert 3 rooms with descending bump stamps
    for i in 0..3 {
        let room_id = unique_id("!room");
        storage
            .upsert_room(
                &user_id,
                &device_id,
                &room_id,
                None,
                Some(list_key),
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

    let query = SlidingSyncListQuery {
        user_id: &user_id,
        device_id: &device_id,
        conn_id: None,
        list_key,
        start: 0,
        end: 1,
        filters: None,
    };
    let rooms = storage.get_rooms_for_list(query).await.expect("get_rooms_for_list should succeed");
    assert_eq!(rooms.len(), 2, "should return start..end inclusive (2 rooms)");

    // With offset
    let query = SlidingSyncListQuery {
        user_id: &user_id,
        device_id: &device_id,
        conn_id: None,
        list_key,
        start: 2,
        end: 2,
        filters: None,
    };
    let rooms = storage.get_rooms_for_list(query).await.expect("get_rooms_for_list with offset should succeed");
    assert_eq!(rooms.len(), 1, "should return only the 3rd room");

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

/// PERF-08: `range` is a positional window, so the ordering has to be total.
/// `bump_stamp` alone is not unique — equal stamps used to leave the order between
/// pages undefined, which can duplicate or drop a room at a page boundary.
#[tokio::test]
async fn test_get_rooms_for_list_ties_break_on_room_id() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let list_key = "main";

    // Inserted largest-to-smallest: without a tiebreaker the returned order falls back
    // to whatever the scan produced, so this pins the break explicitly.
    let room_ids: Vec<String> = (0..3).map(|index| format!("!tie{index}:localhost")).collect();
    for room_id in room_ids.iter().rev() {
        storage
            .upsert_room(
                &user_id,
                &device_id,
                room_id,
                None,
                Some(list_key),
                2000,
                0,
                0,
                false,
                false,
                false,
                false,
                None,
                None,
                2000,
            )
            .await
            .unwrap();
    }

    let mut paged = Vec::new();
    for position in 0..3u32 {
        let rooms = storage
            .get_rooms_for_list(SlidingSyncListQuery {
                user_id: &user_id,
                device_id: &device_id,
                conn_id: None,
                list_key,
                start: position,
                end: position,
                filters: None,
            })
            .await
            .expect("single-position page should succeed");
        assert_eq!(rooms.len(), 1, "each position must resolve to exactly one room");
        paged.push(rooms[0].room_id.clone());
    }

    assert_eq!(paged, room_ids, "equal bump_stamp rows must page in room_id order");

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_count_rooms_for_list() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let list_key = "main";

    let count_before = storage.count_rooms_for_list(&user_id, &device_id, None, list_key, None).await.unwrap();
    assert_eq!(count_before, 0);

    for i in 0..3 {
        let room_id = unique_id("!room");
        storage
            .upsert_room(
                &user_id,
                &device_id,
                &room_id,
                None,
                Some(list_key),
                1000 - i,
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

    let count_after = storage.count_rooms_for_list(&user_id, &device_id, None, list_key, None).await.unwrap();
    assert_eq!(count_after, 3);

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_count_rooms_for_list_with_filters() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let list_key = "main";

    // Two DM rooms, one non-DM
    for (is_dm, bump) in [(true, 1000), (true, 900), (false, 800)] {
        let room_id = unique_id("!room");
        storage
            .upsert_room(
                &user_id,
                &device_id,
                &room_id,
                None,
                Some(list_key),
                bump,
                0,
                0,
                is_dm,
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

    let filters = SlidingSyncFilters { is_dm: Some(true), ..Default::default() };
    let count = storage.count_rooms_for_list(&user_id, &device_id, None, list_key, Some(&filters)).await.unwrap();
    assert_eq!(count, 2);

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_delete_room_removes_room() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let room_id = unique_id("!room");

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
    assert!(storage.get_room(&user_id, &device_id, &room_id, None).await.unwrap().is_some());

    storage.delete_room(&user_id, &device_id, &room_id, None).await.expect("delete_room should succeed");
    assert!(storage.get_room(&user_id, &device_id, &room_id, None).await.unwrap().is_none());
}

#[tokio::test]
async fn test_update_notification_counts() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let room_id = unique_id("!room");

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

    storage
        .update_notification_counts(&user_id, &device_id, &room_id, None, 7, 42)
        .await
        .expect("update_notification_counts should succeed");

    let room = storage.get_room(&user_id, &device_id, &room_id, None).await.unwrap().unwrap();
    assert_eq!(room.highlight_count, 7);
    assert_eq!(room.notification_count, 42);

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_bump_room_does_not_decrease() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let room_id = unique_id("!room");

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

    // Lower bump should not decrease (uses GREATEST)
    storage.bump_room(&user_id, &device_id, &room_id, None, 500).await.expect("bump_room lower");
    let room = storage.get_room(&user_id, &device_id, &room_id, None).await.unwrap().unwrap();
    assert_eq!(room.bump_stamp, Some(1000), "bump_room should not decrease bump_stamp");

    // Higher bump should increase
    storage.bump_room(&user_id, &device_id, &room_id, None, 2000).await.expect("bump_room higher");
    let room = storage.get_room(&user_id, &device_id, &room_id, None).await.unwrap().unwrap();
    assert_eq!(room.bump_stamp, Some(2000), "bump_room should increase bump_stamp");

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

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

#[tokio::test]
async fn test_get_rooms_for_list_with_filters() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let list_key = "main";

    // One encrypted room, one unencrypted
    for (is_encrypted, bump) in [(true, 1000), (false, 900)] {
        let room_id = unique_id("!room");
        storage
            .upsert_room(
                &user_id,
                &device_id,
                &room_id,
                None,
                Some(list_key),
                bump,
                0,
                0,
                false,
                is_encrypted,
                false,
                false,
                None,
                None,
                1000,
            )
            .await
            .unwrap();
    }

    let filters = SlidingSyncFilters { is_encrypted: Some(true), ..Default::default() };
    let query = SlidingSyncListQuery {
        user_id: &user_id,
        device_id: &device_id,
        conn_id: None,
        list_key,
        start: 0,
        end: 9,
        filters: Some(&filters),
    };
    let rooms = storage.get_rooms_for_list(query).await.expect("get_rooms_for_list with filters");
    assert_eq!(rooms.len(), 1);
    assert!(rooms[0].is_encrypted);

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_get_rooms_for_list_with_room_name_like_filter() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let list_key = "main";

    for (name, bump) in [("Project Alpha", 1000), ("Project Beta", 900), ("Other", 800)] {
        let room_id = unique_id("!room");
        storage
            .upsert_room(
                &user_id,
                &device_id,
                &room_id,
                None,
                Some(list_key),
                bump,
                0,
                0,
                false,
                false,
                false,
                false,
                Some(name),
                None,
                1000,
            )
            .await
            .unwrap();
    }

    let filters = SlidingSyncFilters { room_name_like: Some("project".to_string()), ..Default::default() };
    let query = SlidingSyncListQuery {
        user_id: &user_id,
        device_id: &device_id,
        conn_id: None,
        list_key,
        start: 0,
        end: 9,
        filters: Some(&filters),
    };
    let rooms = storage.get_rooms_for_list(query).await.expect("get_rooms_for_list with name filter");
    assert_eq!(rooms.len(), 2, "should match both 'Project' rooms");

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_sliding_sync_room_is_invited_column() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let room_id = unique_id("!room");
    let now = current_timestamp_millis();

    // Insert a room with is_invited = true via upsert (uses the renamed column)
    storage
        .upsert_room(
            &user_id,
            &device_id,
            &room_id,
            None,
            Some("main"),
            now,
            0,
            0,
            false,
            false,
            false,
            true, // invited = true
            Some("Invited Room"),
            None,
            now,
        )
        .await
        .expect("upsert_room with is_invited=true");

    let row = storage
        .get_room(&user_id, &device_id, &room_id, None)
        .await
        .expect("get_room should succeed")
        .expect("room should exist");

    assert!(row.is_invited, "is_invited should be true");

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

// ── A3: bump 语义（bump_event_types 过滤）────────────────────────────────

/// Seed a `rooms` row and a `join` membership so that
/// `materialize_room_from_activity` passes its membership short-circuit and
/// can read room name/avatar metadata.
async fn seed_bump_test_room(pool: &Pool<Postgres>, room_id: &str, user_id: &str) {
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

    // username must be unique (uq_users_username); derive it from the uuid-suffixed user_id.
    let username = user_id.strip_prefix('@').unwrap_or(user_id);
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

    sqlx::query(
        r#"INSERT INTO room_memberships (room_id, user_id, membership)
           VALUES ($1, $2, 'join')
           ON CONFLICT (room_id, user_id) DO NOTHING"#,
    )
    .bind(room_id)
    .bind(user_id)
    .execute(pool)
    .await
    .expect("failed to create test membership");
}

/// Insert a minimal event row (only NOT NULL columns) for the bump tests.
async fn insert_bump_test_event(pool: &Pool<Postgres>, room_id: &str, user_id: &str, event_type: &str, ts: i64) {
    let event_id = format!("$bump_{}:example.com", uuid::Uuid::new_v4().simple());
    sqlx::query(
        r#"INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts)
           VALUES ($1, $2, $3, $4, $5, $6)"#,
    )
    .bind(&event_id)
    .bind(room_id)
    .bind(user_id)
    .bind(event_type)
    .bind(serde_json::json!({}))
    .bind(ts)
    .execute(pool)
    .await
    .expect("failed to insert event");
}

async fn cleanup_bump_test(
    pool: &Pool<Postgres>,
    storage: &SlidingSyncStorage,
    room_id: &str,
    user_id: &str,
    device_id: &str,
) {
    let _ = sqlx::query("DELETE FROM room_memberships WHERE room_id = $1").bind(room_id).execute(pool).await;
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(room_id).execute(pool).await;
    let _ = sqlx::query("DELETE FROM rooms WHERE room_id = $1").bind(room_id).execute(pool).await;
    let _ = sqlx::query("DELETE FROM users WHERE user_id = $1").bind(user_id).execute(pool).await;
    let _ = storage.delete_connection_data(user_id, device_id, None).await;
}

/// A3: 未显式传 `bump_event_types` 时，`m.beacon_info` 应更新房间 bump_stamp，
/// 而无关状态事件（如 `m.room.topic`）即使时间更晚也不 bump。
#[tokio::test]
async fn test_materialize_default_bump_types_include_beacon_info_not_topic() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let room_id = unique_id("!room");

    seed_bump_test_room(&pool, &room_id, &user_id).await;
    // 无关状态事件时间更晚（3000），默认不应 bump。
    insert_bump_test_event(&pool, &room_id, &user_id, "m.room.topic", 3000).await;
    // 默认集合中的 beacon_info 时间较早（2000）。
    insert_bump_test_event(&pool, &room_id, &user_id, "m.beacon_info", 2000).await;

    let room = storage
        .materialize_room_from_activity(&user_id, &device_id, &room_id, None, None)
        .await
        .expect("materialize should succeed")
        .expect("room should materialize");
    assert_eq!(room.bump_stamp, Some(2000), "bump_stamp should come from m.beacon_info, not m.room.topic");

    cleanup_bump_test(&pool, &storage, &room_id, &user_id, &device_id).await;
}

/// A3: 显式传入 `bump_event_types` 时应按传入集合过滤（覆盖默认集合）。
#[tokio::test]
async fn test_materialize_honors_explicit_bump_event_types() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let room_id = unique_id("!room");

    seed_bump_test_room(&pool, &room_id, &user_id).await;
    // 消息事件时间最晚（5000），但显式集合只允许 m.room.topic。
    insert_bump_test_event(&pool, &room_id, &user_id, "m.room.message", 5000).await;
    insert_bump_test_event(&pool, &room_id, &user_id, "m.room.topic", 3000).await;

    let explicit = ["m.room.topic".to_string()];
    let room = storage
        .materialize_room_from_activity(&user_id, &device_id, &room_id, None, Some(&explicit))
        .await
        .expect("materialize should succeed")
        .expect("room should materialize");
    assert_eq!(room.bump_stamp, Some(3000), "explicit bump_event_types should bump on m.room.topic only");

    cleanup_bump_test(&pool, &storage, &room_id, &user_id, &device_id).await;
}

/// D-15.2：`list_room_token_sync` 的**游标分支**此前在 `-p synapse-storage --lib` 口径内没有
/// 覆盖（两条既有用例都传 `from = None`；集成侧 `sliding_sync_storage_tests_migrated.rs` 有
/// 一条，但那在另一个口径里）。这里把覆盖收进 storage crate 自己的 lib 口径。
///
/// 游标是四键 keyset：`(updated_ts DESC, user_id ASC, device_id ASC, conn_id ASC)`，
/// 因此夹具特意让**前两行的 `updated_ts` 相同**，逐页（limit = 1）翻过去时才会依次走到
/// `updated_ts = $3 AND user_id > $4`（并列键分支）与 `updated_ts < $3`（跨时间戳分支）。
/// `upsert_room` 自己写 `updated_ts = now`，无法用它构造并列，故夹具用显式 INSERT。
#[tokio::test]
async fn test_list_room_token_sync_with_cursor_pages_through_both_branches() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_id = format!("!cursor_room_{suffix}:localhost");
    // 名字有序（a < b < c），所以并列时按 user_id ASC 的期望顺序是确定的。
    let user_a = format!("@cursor_a_{suffix}:localhost");
    let user_b = format!("@cursor_b_{suffix}:localhost");
    let user_c = format!("@cursor_c_{suffix}:localhost");

    for (user_id, updated_ts) in [(&user_a, 2_000i64), (&user_b, 2_000), (&user_c, 1_000)] {
        sqlx::query(
            "INSERT INTO sliding_sync_rooms (user_id, device_id, room_id, created_ts, updated_ts) \
             VALUES ($1, 'DEV_CURSOR', $2, $3, $3)",
        )
        .bind(user_id)
        .bind(&room_id)
        .bind(updated_ts)
        .execute(&*pool)
        .await
        .expect("fixture: inserting a sliding_sync_rooms row must succeed");
    }

    let mut seen: Vec<String> = Vec::new();
    let mut cursor: Option<crate::sliding_sync::RoomTokenSyncCursor> = None;
    // 3 行 + 一个"已翻到底"的确认页。
    for page in 0..4 {
        let rows = storage
            .list_room_token_sync(&room_id, 1, cursor.as_ref())
            .await
            .expect("list_room_token_sync must succeed on both cursor branches");
        if page < 3 {
            assert_eq!(rows.len(), 1, "page {page} must return exactly one row");
            let row = &rows[0];
            seen.push(row.user_id.clone());
            cursor = Some(crate::sliding_sync::RoomTokenSyncCursor {
                room_updated_ts: row.room_updated_ts,
                user_id: row.user_id.clone(),
                device_id: row.device_id.clone(),
                conn_id: row.conn_id.clone(),
            });
        } else {
            assert!(rows.is_empty(), "the page after the last row must be empty, got {rows:?}");
        }
    }

    assert_eq!(
        seen,
        vec![user_a.clone(), user_b.clone(), user_c.clone()],
        "四键 keyset 必须按 (updated_ts DESC, user_id ASC, …) 逐行取完，不重不漏"
    );

    sqlx::query("DELETE FROM sliding_sync_rooms WHERE room_id = $1")
        .bind(&room_id)
        .execute(&*pool)
        .await
        .expect("cleanup");
}
