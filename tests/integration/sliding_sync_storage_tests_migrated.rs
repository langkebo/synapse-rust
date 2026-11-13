#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::sync::atomic::{AtomicU64, Ordering};
use synapse_common::current_timestamp_millis;
use synapse_storage::sliding_sync::{
    decode_room_token_sync_cursor, encode_room_token_sync_cursor, RoomTokenSyncCursor, SlidingSyncFilters,
    SlidingSyncListQuery, SlidingSyncStorage,
};
static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

fn unique_id() -> u64 {
    TEST_COUNTER.fetch_add(1, Ordering::SeqCst)
}

#[tokio::test]
async fn test_create_or_update_token_creates_new() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());

    let token = storage.create_or_update_token("@alice:localhost", "DEVICE1", None, 0).await.unwrap();

    assert_eq!(token.user_id, "@alice:localhost");
    assert_eq!(token.device_id, "DEVICE1");
    assert!(token.conn_id.is_none());
    assert!(!token.token.is_empty());
    assert!(token.pos > 0);
    assert!(token.created_ts > 0);
    assert!(token.expires_at.is_some());
}

#[tokio::test]
async fn test_create_or_update_token_with_conn_id() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());

    let token = storage.create_or_update_token("@bob:localhost", "DEVICE2", Some("conn1"), 0).await.unwrap();

    assert_eq!(token.conn_id, Some("conn1".to_string()));
}

#[tokio::test]
async fn test_create_or_update_token_inserts_a_new_row_per_round() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@upsert_user_{suffix}:localhost");

    let token1 = storage.create_or_update_token(&user_id, "DEV1", None, 0).await.unwrap();

    let token2 = storage.create_or_update_token(&user_id, "DEV1", None, 0).await.unwrap();

    // B9：每轮签发一个新的 pos 并新插一行，保留最近若干行以便旧 pos 续传。
    assert_ne!(token1.id, token2.id, "每轮应插入新行，而不是覆盖旧行");
    assert_ne!(token1.token, token2.token);
    assert!(token2.pos > token1.pos);

    // `get_token` 必须返回最新一轮（pos 最大）的那行。
    let latest = storage.get_token(&user_id, "DEV1", None).await.unwrap().expect("token row");
    assert_eq!(latest.token, token2.token);
    assert_eq!(latest.pos, token2.pos);
}

#[tokio::test]
async fn test_get_token_returns_created() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@get_token_{suffix}:localhost");

    storage.create_or_update_token(&user_id, "DEV1", Some("c1"), 0).await.unwrap();

    let fetched = storage.get_token(&user_id, "DEV1", Some("c1")).await.unwrap();

    assert!(fetched.is_some());
    let t = fetched.unwrap();
    assert_eq!(t.user_id, user_id);
    assert_eq!(t.device_id, "DEV1");
    assert_eq!(t.conn_id, Some("c1".to_string()));
}

#[tokio::test]
async fn test_get_token_returns_none_for_missing() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());

    let fetched = storage.get_token("@nonexistent:localhost", "DEV1", None).await.unwrap();

    assert!(fetched.is_none());
}

#[tokio::test]
async fn test_get_token_null_conn_id_distinction() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@null_conn_{suffix}:localhost");

    storage.create_or_update_token(&user_id, "DEV1", None, 0).await.unwrap();

    storage.create_or_update_token(&user_id, "DEV1", Some("conn_x"), 0).await.unwrap();

    let null_token = storage.get_token(&user_id, "DEV1", None).await.unwrap().unwrap();
    assert!(null_token.conn_id.is_none());

    let conn_token = storage.get_token(&user_id, "DEV1", Some("conn_x")).await.unwrap().unwrap();
    assert_eq!(conn_token.conn_id, Some("conn_x".to_string()));
}

// ── B9: 已消费 pos 的续传窗口 ─────────────────────────────────────
//
// 上游 Synapse 的 `SlidingSyncConnection` 用有界 token 列表保留最近若干个位点，
// 客户端重放上一轮（或乱序重试更早一轮）请求时仍可续传。本实现由
// `sliding_sync_tokens` 每轮插入一行、每连接保留最近 20 行，窗口外的位点才回
// `M_UNKNOWN_POS` 让客户端 resetup。

#[tokio::test]
async fn test_resume_pos_returns_the_pos_own_watermark() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@valid_pos_{suffix}:localhost");

    let first = storage.create_or_update_token(&user_id, "DEV1", None, 10).await.unwrap();
    let second = storage.create_or_update_token(&user_id, "DEV1", None, 20).await.unwrap();

    let resumed_old =
        storage.resolve_pos(&user_id, "DEV1", None, &first.pos.to_string()).await.unwrap().map(|t| t.event_stream_pos);
    assert_eq!(resumed_old, Some(10), "已消费的旧 pos 必须可续传，并返回它自己的水位线");

    let resumed_current =
        storage.resolve_pos(&user_id, "DEV1", None, &second.pos.to_string()).await.unwrap().map(|t| t.event_stream_pos);
    assert_eq!(resumed_current, Some(20), "当前 pos 必须返回最新水位线");
}

#[tokio::test]
async fn test_resume_pos_unknown_is_none() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@invalid_pos_{suffix}:localhost");

    storage.create_or_update_token(&user_id, "DEV1", None, 0).await.unwrap();

    // 从未签发过的位点 ⇒ None（调用方回 M_UNKNOWN_POS，客户端 resetup）
    let resumed = storage.resolve_pos(&user_id, "DEV1", None, "999999").await.unwrap();
    assert!(resumed.is_none());
}

#[tokio::test]
async fn test_resume_pos_missing_user_is_none() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());

    let resumed = storage.resolve_pos("@missing:localhost", "DEV1", None, "1").await.unwrap();

    assert!(resumed.is_none());
}

#[tokio::test]
async fn test_resume_pos_expired_token_is_none() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@expired_pos_{suffix}:localhost");

    let token = storage.create_or_update_token(&user_id, "DEV1", None, 0).await.unwrap();
    sqlx::query("UPDATE sliding_sync_tokens SET expires_at = $1 WHERE id = $2")
        .bind(current_timestamp_millis() - 1_000)
        .bind(token.id)
        .execute(pool.as_ref())
        .await
        .unwrap();

    // B9 验收：过期 token 仍要回 M_UNKNOWN_POS（这里表现为 None），不能被续传窗口救活。
    let resumed = storage.resolve_pos(&user_id, "DEV1", None, &token.pos.to_string()).await.unwrap();
    assert!(resumed.is_none(), "过期 token 不得续传");
}

#[tokio::test]
async fn test_save_list_creates_new() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@save_list_{suffix}:localhost");

    let sort = vec!["by_recency".to_string()];
    let list = storage.save_list(&user_id, "DEV1", None, "main", &sort, None, None, &[(0u32, 20u32)]).await.unwrap();

    assert_eq!(list.user_id, user_id);
    assert_eq!(list.device_id, "DEV1");
    assert_eq!(list.list_key, "main");
    assert!(list.created_ts > 0);
    assert_eq!(list.updated_ts, list.created_ts);
}

#[tokio::test]
async fn test_save_list_upserts_existing() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@upsert_list_{suffix}:localhost");

    let sort1 = vec!["by_recency".to_string()];
    storage.save_list(&user_id, "DEV1", None, "main", &sort1, None, None, &[(0, 10)]).await.unwrap();

    let sort2 = vec!["by_name".to_string()];
    let updated = storage.save_list(&user_id, "DEV1", None, "main", &sort2, None, None, &[(0, 20)]).await.unwrap();

    assert_eq!(updated.list_key, "main");
    assert!(updated.updated_ts >= updated.created_ts);
}

#[tokio::test]
async fn test_save_list_with_filters() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@filter_list_{suffix}:localhost");

    let filters = SlidingSyncFilters { is_dm: Some(true), is_encrypted: Some(false), ..Default::default() };
    let sort = vec!["by_recency".to_string()];

    let list =
        storage.save_list(&user_id, "DEV1", None, "dm_list", &sort, Some(&filters), None, &[(0, 50)]).await.unwrap();

    assert_eq!(list.list_key, "dm_list");
    assert!(list.filters.is_some());
}

#[tokio::test]
async fn test_get_lists_returns_all_for_user_device() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@get_lists_{suffix}:localhost");

    let sort = vec!["by_recency".to_string()];
    storage.save_list(&user_id, "DEV1", None, "main", &sort, None, None, &[(0, 10)]).await.unwrap();
    storage.save_list(&user_id, "DEV1", None, "dm", &sort, None, None, &[(0, 5)]).await.unwrap();

    let lists = storage.get_lists(&user_id, "DEV1", None).await.unwrap();

    assert_eq!(lists.len(), 2);
}

#[tokio::test]
async fn test_get_lists_empty() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());

    let lists = storage.get_lists("@nolists:localhost", "DEV1", None).await.unwrap();

    assert!(lists.is_empty());
}

#[tokio::test]
async fn test_delete_list() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@del_list_{suffix}:localhost");

    let sort = vec!["by_recency".to_string()];
    storage.save_list(&user_id, "DEV1", None, "main", &sort, None, None, &[(0, 10)]).await.unwrap();
    storage.save_list(&user_id, "DEV1", None, "dm", &sort, None, None, &[(0, 5)]).await.unwrap();

    storage.delete_list(&user_id, "DEV1", None, "main").await.unwrap();

    let lists = storage.get_lists(&user_id, "DEV1", None).await.unwrap();
    assert_eq!(lists.len(), 1);
    assert_eq!(lists[0].list_key, "dm");
}

#[tokio::test]
async fn test_upsert_room_creates_new() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@upsert_room_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    let room = storage
        .upsert_room(
            &user_id,
            "DEV1",
            &room_id,
            None,
            Some("main"),
            1000,
            2,
            5,
            true,
            false,
            false,
            false,
            Some("Test Room"),
            Some("mxc://avatar"),
            1700000000000,
        )
        .await
        .unwrap();

    assert_eq!(room.user_id, user_id);
    assert_eq!(room.room_id, room_id);
    assert_eq!(room.bump_stamp, Some(1000));
    assert_eq!(room.highlight_count, 2);
    assert_eq!(room.notification_count, 5);
    assert!(room.is_dm);
    assert!(!room.is_encrypted);
    assert_eq!(room.name, Some("Test Room".to_string()));
    assert_eq!(room.avatar, Some("mxc://avatar".to_string()));
}

#[tokio::test]
async fn test_upsert_room_updates_existing() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@update_room_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    storage
        .upsert_room(
            &user_id,
            "DEV1",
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
            Some("Old Name"),
            None,
            1700000000000,
        )
        .await
        .unwrap();

    let updated = storage
        .upsert_room(
            &user_id,
            "DEV1",
            &room_id,
            None,
            Some("main"),
            2000,
            3,
            7,
            true,
            true,
            false,
            false,
            Some("New Name"),
            Some("mxc://new"),
            1700000001000,
        )
        .await
        .unwrap();

    assert_eq!(updated.bump_stamp, Some(2000));
    assert_eq!(updated.highlight_count, 3);
    assert_eq!(updated.notification_count, 7);
    assert!(updated.is_dm);
    assert!(updated.is_encrypted);
    assert_eq!(updated.name, Some("New Name".to_string()));
}

#[tokio::test]
async fn test_upsert_room_bump_stamp_uses_greatest() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@bump_greatest_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    storage
        .upsert_room(
            &user_id,
            "DEV1",
            &room_id,
            None,
            Some("main"),
            5000,
            0,
            0,
            false,
            false,
            false,
            false,
            None,
            None,
            1700000000000,
        )
        .await
        .unwrap();

    let updated = storage
        .upsert_room(
            &user_id,
            "DEV1",
            &room_id,
            None,
            Some("main"),
            3000,
            0,
            0,
            false,
            false,
            false,
            false,
            None,
            None,
            1700000001000,
        )
        .await
        .unwrap();

    assert_eq!(updated.bump_stamp, Some(5000));
}

#[tokio::test]
async fn test_upsert_room_null_name_keeps_existing() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@keep_name_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    storage
        .upsert_room(
            &user_id,
            "DEV1",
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
            Some("Original Name"),
            Some("mxc://orig"),
            1700000000000,
        )
        .await
        .unwrap();

    let updated = storage
        .upsert_room(
            &user_id,
            "DEV1",
            &room_id,
            None,
            Some("main"),
            2000,
            1,
            1,
            false,
            false,
            false,
            false,
            None,
            None,
            1700000001000,
        )
        .await
        .unwrap();

    assert_eq!(updated.name, Some("Original Name".to_string()));
    assert_eq!(updated.avatar, Some("mxc://orig".to_string()));
}

#[tokio::test]
async fn test_get_room_returns_existing() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@get_room_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    storage
        .upsert_room(
            &user_id,
            "DEV1",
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
            1700000000000,
        )
        .await
        .unwrap();

    let fetched = storage.get_room(&user_id, "DEV1", &room_id, None).await.unwrap();

    assert!(fetched.is_some());
    assert_eq!(fetched.unwrap().name, Some("My Room".to_string()));
}

#[tokio::test]
async fn test_get_room_returns_none_for_missing() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());

    let fetched = storage.get_room("@nobody:localhost", "DEV1", "!nonexistent:localhost", None).await.unwrap();

    assert!(fetched.is_none());
}

#[tokio::test]
async fn test_delete_room() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@del_room_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    storage
        .upsert_room(
            &user_id,
            "DEV1",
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
            1700000000000,
        )
        .await
        .unwrap();

    storage.delete_room(&user_id, "DEV1", &room_id, None).await.unwrap();

    let fetched = storage.get_room(&user_id, "DEV1", &room_id, None).await.unwrap();
    assert!(fetched.is_none());
}

#[tokio::test]
async fn test_update_notification_counts() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@notif_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    storage
        .upsert_room(
            &user_id,
            "DEV1",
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
            1700000000000,
        )
        .await
        .unwrap();

    storage.update_notification_counts(&user_id, "DEV1", &room_id, None, 5, 12).await.unwrap();

    let room = storage.get_room(&user_id, "DEV1", &room_id, None).await.unwrap().unwrap();

    assert_eq!(room.highlight_count, 5);
    assert_eq!(room.notification_count, 12);
}

#[tokio::test]
async fn test_bump_room_increases_stamp() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@bump_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    storage
        .upsert_room(
            &user_id,
            "DEV1",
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
            1700000000000,
        )
        .await
        .unwrap();

    storage.bump_room(&user_id, "DEV1", &room_id, None, 3000).await.unwrap();

    let room = storage.get_room(&user_id, "DEV1", &room_id, None).await.unwrap().unwrap();
    assert_eq!(room.bump_stamp, Some(3000));

    storage.bump_room(&user_id, "DEV1", &room_id, None, 2000).await.unwrap();

    let room = storage.get_room(&user_id, "DEV1", &room_id, None).await.unwrap().unwrap();
    assert_eq!(room.bump_stamp, Some(3000));
}

#[tokio::test]
async fn test_get_rooms_for_list_ordered_by_bump_stamp() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@rooms_list_{suffix}:localhost");

    storage
        .upsert_room(
            &user_id,
            "DEV1",
            &format!("!low_{suffix}:localhost"),
            None,
            Some("main"),
            100,
            0,
            0,
            false,
            false,
            false,
            false,
            Some("Low"),
            None,
            1700000000000,
        )
        .await
        .unwrap();
    storage
        .upsert_room(
            &user_id,
            "DEV1",
            &format!("!high_{suffix}:localhost"),
            None,
            Some("main"),
            500,
            0,
            0,
            false,
            false,
            false,
            false,
            Some("High"),
            None,
            1700000000000,
        )
        .await
        .unwrap();
    storage
        .upsert_room(
            &user_id,
            "DEV1",
            &format!("!mid_{suffix}:localhost"),
            None,
            Some("main"),
            300,
            0,
            0,
            false,
            false,
            false,
            false,
            Some("Mid"),
            None,
            1700000000000,
        )
        .await
        .unwrap();

    let query = SlidingSyncListQuery {
        user_id: &user_id,
        device_id: "DEV1",
        conn_id: None,
        list_key: "main",
        start: 0,
        end: 10,
        filters: None,
    };

    let rooms = storage.get_rooms_for_list(query).await.unwrap();

    assert_eq!(rooms.len(), 3);
    assert_eq!(rooms[0].name, Some("High".to_string()));
    assert_eq!(rooms[1].name, Some("Mid".to_string()));
    assert_eq!(rooms[2].name, Some("Low".to_string()));
}

#[tokio::test]
async fn test_get_rooms_for_list_with_filters() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@filter_rooms_{suffix}:localhost");

    storage
        .upsert_room(
            &user_id,
            "DEV1",
            &format!("!dm_{suffix}:localhost"),
            None,
            Some("main"),
            100,
            0,
            0,
            true,
            false,
            false,
            false,
            Some("DM Room"),
            None,
            1700000000000,
        )
        .await
        .unwrap();
    storage
        .upsert_room(
            &user_id,
            "DEV1",
            &format!("!group_{suffix}:localhost"),
            None,
            Some("main"),
            200,
            0,
            0,
            false,
            false,
            false,
            false,
            Some("Group Room"),
            None,
            1700000000000,
        )
        .await
        .unwrap();

    let filters = SlidingSyncFilters { is_dm: Some(true), ..Default::default() };
    let query = SlidingSyncListQuery {
        user_id: &user_id,
        device_id: "DEV1",
        conn_id: None,
        list_key: "main",
        start: 0,
        end: 10,
        filters: Some(&filters),
    };

    let rooms = storage.get_rooms_for_list(query).await.unwrap();
    assert_eq!(rooms.len(), 1);
    assert_eq!(rooms[0].name, Some("DM Room".to_string()));
}

#[tokio::test]
async fn test_get_rooms_for_list_pagination() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@paginate_{suffix}:localhost");

    for i in 0..5 {
        storage
            .upsert_room(
                &user_id,
                "DEV1",
                &format!("!room{i}_{suffix}:localhost"),
                None,
                Some("main"),
                (i * 100) as i64,
                0,
                0,
                false,
                false,
                false,
                false,
                None,
                None,
                1700000000000,
            )
            .await
            .unwrap();
    }

    let query = SlidingSyncListQuery {
        user_id: &user_id,
        device_id: "DEV1",
        conn_id: None,
        list_key: "main",
        start: 1,
        end: 3,
        filters: None,
    };

    let rooms = storage.get_rooms_for_list(query).await.unwrap();
    assert_eq!(rooms.len(), 3);
}

#[tokio::test]
async fn test_count_rooms_for_list() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@count_rooms_{suffix}:localhost");

    for i in 0..3 {
        storage
            .upsert_room(
                &user_id,
                "DEV1",
                &format!("!room{i}_{suffix}:localhost"),
                None,
                Some("main"),
                (i * 100) as i64,
                0,
                0,
                false,
                false,
                false,
                false,
                None,
                None,
                1700000000000,
            )
            .await
            .unwrap();
    }

    let count = storage.count_rooms_for_list(&user_id, "DEV1", None, "main", None).await.unwrap();

    assert_eq!(count, 3);
}

#[tokio::test]
async fn test_count_rooms_for_list_with_filters() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@count_filter_{suffix}:localhost");

    storage
        .upsert_room(
            &user_id,
            "DEV1",
            &format!("!dm_{suffix}:localhost"),
            None,
            Some("main"),
            100,
            0,
            0,
            true,
            true,
            false,
            false,
            None,
            None,
            1700000000000,
        )
        .await
        .unwrap();
    storage
        .upsert_room(
            &user_id,
            "DEV1",
            &format!("!group_{suffix}:localhost"),
            None,
            Some("main"),
            200,
            0,
            0,
            false,
            false,
            false,
            false,
            None,
            None,
            1700000000000,
        )
        .await
        .unwrap();

    let filters = SlidingSyncFilters { is_encrypted: Some(true), ..Default::default() };
    let count = storage.count_rooms_for_list(&user_id, "DEV1", None, "main", Some(&filters)).await.unwrap();

    assert_eq!(count, 1);
}

#[tokio::test]
async fn test_count_rooms_for_list_empty() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());

    let count = storage.count_rooms_for_list("@empty:localhost", "DEV1", None, "main", None).await.unwrap();

    assert_eq!(count, 0);
}

#[tokio::test]
async fn test_cleanup_expired_tokens() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@cleanup_{suffix}:localhost");

    let token = storage.create_or_update_token(&user_id, "DEV1", None, 0).await.unwrap();

    let past_expiry = current_timestamp_millis() - 1000;
    sqlx::query("UPDATE sliding_sync_tokens SET expires_at = $1 WHERE id = $2")
        .bind(past_expiry)
        .bind(token.id)
        .execute(pool.as_ref())
        .await
        .unwrap();

    let deleted = storage.cleanup_expired_tokens().await.unwrap();
    assert_eq!(deleted, 1);

    let fetched = storage.get_token(&user_id, "DEV1", None).await.unwrap();
    assert!(fetched.is_none());
}

#[tokio::test]
async fn test_cleanup_expired_tokens_preserves_valid() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@preserve_{suffix}:localhost");

    storage.create_or_update_token(&user_id, "DEV1", None, 0).await.unwrap();

    let deleted = storage.cleanup_expired_tokens().await.unwrap();
    assert_eq!(deleted, 0);

    let fetched = storage.get_token(&user_id, "DEV1", None).await.unwrap();
    assert!(fetched.is_some());
}

#[tokio::test]
async fn test_list_room_token_sync_basic() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@token_sync_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    storage.create_or_update_token(&user_id, "DEV1", None, 0).await.unwrap();

    storage
        .upsert_room(
            &user_id,
            "DEV1",
            &room_id,
            None,
            Some("main"),
            1000,
            1,
            3,
            false,
            false,
            false,
            false,
            Some("Sync Room"),
            None,
            1700000000000,
        )
        .await
        .unwrap();

    let entries = storage.list_room_token_sync(&room_id, 10, None).await.unwrap();

    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].user_id, user_id);
    assert_eq!(entries[0].device_id, "DEV1");
    assert_eq!(entries[0].name, Some("Sync Room".to_string()));
    assert!(entries[0].pos.is_some());
    assert!(!entries[0].is_expired);
}

#[tokio::test]
async fn test_list_room_token_sync_with_cursor() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let room_id = format!("!cursor_room_{suffix}:localhost");

    storage.create_or_update_token(&format!("@user1_{suffix}:localhost"), "DEV1", None, 0).await.unwrap();
    storage.create_or_update_token(&format!("@user2_{suffix}:localhost"), "DEV1", None, 0).await.unwrap();

    storage
        .upsert_room(
            &format!("@user1_{suffix}:localhost"),
            "DEV1",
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
            1700000000000,
        )
        .await
        .unwrap();
    storage
        .upsert_room(
            &format!("@user2_{suffix}:localhost"),
            "DEV1",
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
            1700000000000,
        )
        .await
        .unwrap();

    let first_page = storage.list_room_token_sync(&room_id, 10, None).await.unwrap();
    assert_eq!(first_page.len(), 2);

    let cursor = RoomTokenSyncCursor {
        room_updated_ts: first_page[0].room_updated_ts,
        user_id: first_page[0].user_id.clone(),
        device_id: first_page[0].device_id.clone(),
        conn_id: first_page[0].conn_id.clone(),
    };

    let second_page = storage.list_room_token_sync(&room_id, 10, Some(&cursor)).await.unwrap();
    assert_eq!(second_page.len(), 1);
    assert_ne!(second_page[0].user_id, first_page[0].user_id);
}

#[tokio::test]
async fn test_count_room_token_sync() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let room_id = format!("!count_sync_{suffix}:localhost");

    storage
        .upsert_room(
            &format!("@user1_{suffix}:localhost"),
            "DEV1",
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
            1700000000000,
        )
        .await
        .unwrap();
    storage
        .upsert_room(
            &format!("@user2_{suffix}:localhost"),
            "DEV1",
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
            1700000000000,
        )
        .await
        .unwrap();

    let count = storage.count_room_token_sync(&room_id).await.unwrap();
    assert_eq!(count, 2);
}

#[tokio::test]
async fn test_list_room_token_sync_empty() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());

    let entries = storage.list_room_token_sync("!nonexistent:localhost", 10, None).await.unwrap();

    assert!(entries.is_empty());
}

#[tokio::test]
async fn test_cursor_round_trip_with_conn_id() {
    let cursor = RoomTokenSyncCursor {
        room_updated_ts: 1_700_000_000_000,
        user_id: "@alice:example.com".to_string(),
        device_id: "DEVICE".to_string(),
        conn_id: Some("main|conn".to_string()),
    };

    let encoded = encode_room_token_sync_cursor(&cursor);
    let decoded = decode_room_token_sync_cursor(Some(&encoded));
    assert_eq!(decoded, Some(cursor));
}

#[tokio::test]
async fn test_cursor_round_trip_without_conn_id() {
    let cursor = RoomTokenSyncCursor {
        room_updated_ts: 1_700_000_000_000,
        user_id: "@bob:example.com".to_string(),
        device_id: "PHONE".to_string(),
        conn_id: None,
    };

    let encoded = encode_room_token_sync_cursor(&cursor);
    let decoded = decode_room_token_sync_cursor(Some(&encoded));
    assert_eq!(decoded, Some(cursor));
}

#[tokio::test]
async fn test_cursor_decode_invalid_input() {
    assert_eq!(decode_room_token_sync_cursor(None), None);
    assert_eq!(decode_room_token_sync_cursor(Some("")), None);
    assert_eq!(decode_room_token_sync_cursor(Some("bad")), None);
    assert_eq!(decode_room_token_sync_cursor(Some("123|||")), None);
    assert_eq!(decode_room_token_sync_cursor(Some("1|a|b|0|c|extra")), None);
}

#[tokio::test]
async fn test_conn_id_isolation_between_tokens() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@conn_iso_{suffix}:localhost");

    let token_none = storage.create_or_update_token(&user_id, "DEV1", None, 0).await.unwrap();
    let token_conn = storage.create_or_update_token(&user_id, "DEV1", Some("conn1"), 0).await.unwrap();

    assert_ne!(token_none.id, token_conn.id);
    assert!(token_none.conn_id.is_none());
    assert_eq!(token_conn.conn_id, Some("conn1".to_string()));
}

#[tokio::test]
async fn test_conn_id_isolation_between_rooms() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@room_conn_iso_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    storage
        .upsert_room(
            &user_id,
            "DEV1",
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
            Some("No Conn"),
            None,
            1700000000000,
        )
        .await
        .unwrap();
    storage
        .upsert_room(
            &user_id,
            "DEV1",
            &room_id,
            Some("conn1"),
            Some("main"),
            1000,
            3,
            4,
            false,
            false,
            false,
            false,
            Some("With Conn"),
            None,
            1700000000000,
        )
        .await
        .unwrap();

    let room_none = storage.get_room(&user_id, "DEV1", &room_id, None).await.unwrap().unwrap();
    let room_conn = storage.get_room(&user_id, "DEV1", &room_id, Some("conn1")).await.unwrap().unwrap();

    assert_ne!(room_none.id, room_conn.id);
    assert_eq!(room_none.name, Some("No Conn".to_string()));
    assert_eq!(room_conn.name, Some("With Conn".to_string()));
    assert_eq!(room_none.highlight_count, 1);
    assert_eq!(room_conn.highlight_count, 3);
}

#[tokio::test]
async fn test_delete_room_different_conn_id_no_cross_delete() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@cross_del_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    storage
        .upsert_room(
            &user_id,
            "DEV1",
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
            1700000000000,
        )
        .await
        .unwrap();
    storage
        .upsert_room(
            &user_id,
            "DEV1",
            &room_id,
            Some("conn1"),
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
            1700000000000,
        )
        .await
        .unwrap();

    storage.delete_room(&user_id, "DEV1", &room_id, None).await.unwrap();

    let room_none = storage.get_room(&user_id, "DEV1", &room_id, None).await.unwrap();
    assert!(room_none.is_none());

    let room_conn = storage.get_room(&user_id, "DEV1", &room_id, Some("conn1")).await.unwrap();
    assert!(room_conn.is_some());
}

#[tokio::test]
async fn test_invited_room_filter() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@invite_filter_{suffix}:localhost");

    storage
        .upsert_room(
            &user_id,
            "DEV1",
            &format!("!invited_{suffix}:localhost"),
            None,
            Some("main"),
            100,
            0,
            0,
            false,
            false,
            false,
            true,
            Some("Invited"),
            None,
            1700000000000,
        )
        .await
        .unwrap();
    storage
        .upsert_room(
            &user_id,
            "DEV1",
            &format!("!joined_{suffix}:localhost"),
            None,
            Some("main"),
            200,
            0,
            0,
            false,
            false,
            false,
            false,
            Some("Joined"),
            None,
            1700000000000,
        )
        .await
        .unwrap();

    let filters = SlidingSyncFilters { is_invite: Some(true), ..Default::default() };
    let query = SlidingSyncListQuery {
        user_id: &user_id,
        device_id: "DEV1",
        conn_id: None,
        list_key: "main",
        start: 0,
        end: 10,
        filters: Some(&filters),
    };

    let rooms = storage.get_rooms_for_list(query).await.unwrap();
    assert_eq!(rooms.len(), 1);
    assert_eq!(rooms[0].name, Some("Invited".to_string()));
}

#[tokio::test]
async fn test_room_name_like_filter() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@name_like_{suffix}:localhost");

    storage
        .upsert_room(
            &user_id,
            "DEV1",
            &format!("!proj_{suffix}:localhost"),
            None,
            Some("main"),
            100,
            0,
            0,
            false,
            false,
            false,
            false,
            Some("Project Alpha"),
            None,
            1700000000000,
        )
        .await
        .unwrap();
    storage
        .upsert_room(
            &user_id,
            "DEV1",
            &format!("!random_{suffix}:localhost"),
            None,
            Some("main"),
            200,
            0,
            0,
            false,
            false,
            false,
            false,
            Some("Random Chat"),
            None,
            1700000000000,
        )
        .await
        .unwrap();

    let filters = SlidingSyncFilters { room_name_like: Some("project".to_string()), ..Default::default() };
    let query = SlidingSyncListQuery {
        user_id: &user_id,
        device_id: "DEV1",
        conn_id: None,
        list_key: "main",
        start: 0,
        end: 10,
        filters: Some(&filters),
    };

    let rooms = storage.get_rooms_for_list(query).await.unwrap();
    assert_eq!(rooms.len(), 1);
    assert_eq!(rooms[0].name, Some("Project Alpha".to_string()));
}

/// B7：把房间的 `m.room.create` 事件写进 `events`。滑动同步物化房间时直接从该
/// 事件投影 `sliding_sync_rooms.room_type`（`m.space`、自定义类型…），`None`
/// 表示普通房间（`content.type` 缺失）。`events` 对 `rooms` 有外键，先补房间行。
async fn seed_room_create_event(pool: &sqlx::PgPool, room_id: &str, room_type: Option<&str>) {
    crate::ensure_test_room(pool, room_id).await;
    let content = match room_type {
        Some(room_type) => serde_json::json!({ "type": room_type }),
        None => serde_json::json!({}),
    };
    sqlx::query(
        "INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts, state_key)
         VALUES ($1, $2, '@creator:localhost', 'm.room.create', $3, 1700000000000, '')",
    )
    // event_id 必须满足基线的 `ck_events_event_id_format`：
    // `^\$[a-zA-Z0-9._=+$/-]+:[a-zA-Z0-9.-]+$`。room_id 含 `!` 与 `:`，
    // 直接拼进去会被约束拒绝，用测试计数器生成合法且唯一的 id。
    .bind(format!("$create-{}:localhost", unique_id()))
    .bind(room_id)
    .bind(content)
    .execute(pool)
    .await
    .unwrap();
}

/// B7 / MSC3575: `room_types` 必须只返回 `m.room.create` 的 `type` 命中列表的
/// 房间。此前该字段被忽略，spaces 列表（`room_types: ["m.space"]`）返回的全是
/// 普通会话。普通会话（无 `type` 或无 create 事件）必须被排除。
#[tokio::test]
async fn test_b7_room_types_filter_returns_only_matching_type() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@room_types_{suffix}:localhost");

    let space_id = format!("!space_{suffix}:localhost");
    let typed_chat_id = format!("!chat_typed_{suffix}:localhost");
    let untyped_chat_id = format!("!chat_untyped_{suffix}:localhost");

    seed_room_create_event(&pool, &space_id, Some("m.space")).await;
    // 有 create 事件但没有 `type`：普通房间
    seed_room_create_event(&pool, &typed_chat_id, None).await;
    // `untyped_chat_id` 连 create 事件都没有：同样按「无类型」处理

    for (room_id, bump_stamp) in [(&space_id, 100_i64), (&typed_chat_id, 200), (&untyped_chat_id, 300)] {
        storage
            .upsert_room(
                &user_id,
                "DEV1",
                room_id,
                None,
                Some("main"),
                bump_stamp,
                0,
                0,
                false,
                false,
                false,
                false,
                None,
                None,
                1700000000000,
            )
            .await
            .unwrap();
    }

    let filters = SlidingSyncFilters { room_types: Some(vec!["m.space".to_string()]), ..Default::default() };
    let query = SlidingSyncListQuery {
        user_id: &user_id,
        device_id: "DEV1",
        conn_id: None,
        list_key: "main",
        start: 0,
        end: 10,
        filters: Some(&filters),
    };

    let rooms = storage.get_rooms_for_list(query).await.unwrap();
    assert_eq!(
        rooms.len(),
        1,
        "room_types 只应命中 space，实际: {:?}",
        rooms.iter().map(|r| &r.room_id).collect::<Vec<_>>()
    );
    assert_eq!(rooms[0].room_id, space_id);

    // P0-2：count 与 range 必须使用同一谓词
    let count = storage.count_rooms_for_list(&user_id, "DEV1", None, "main", Some(&filters)).await.unwrap();
    assert_eq!(count, 1);
}

/// B7 / MSC3575: `not_room_types` 排除指定类型，普通会话必须保留。这里同时覆盖
/// 「create 事件无 `type`」与「完全没有 create 事件」两种普通会话形态。
#[tokio::test]
async fn test_b7_not_room_types_filter_excludes_matching_type() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@not_room_types_{suffix}:localhost");

    let space_id = format!("!space_{suffix}:localhost");
    let typed_chat_id = format!("!chat_typed_{suffix}:localhost");
    let untyped_chat_id = format!("!chat_untyped_{suffix}:localhost");

    seed_room_create_event(&pool, &space_id, Some("m.space")).await;
    seed_room_create_event(&pool, &typed_chat_id, None).await;

    for (room_id, bump_stamp) in [(&space_id, 100_i64), (&typed_chat_id, 200), (&untyped_chat_id, 300)] {
        storage
            .upsert_room(
                &user_id,
                "DEV1",
                room_id,
                None,
                Some("main"),
                bump_stamp,
                0,
                0,
                false,
                false,
                false,
                false,
                None,
                None,
                1700000000000,
            )
            .await
            .unwrap();
    }

    let filters = SlidingSyncFilters { not_room_types: Some(vec!["m.space".to_string()]), ..Default::default() };
    let query = SlidingSyncListQuery {
        user_id: &user_id,
        device_id: "DEV1",
        conn_id: None,
        list_key: "main",
        start: 0,
        end: 10,
        filters: Some(&filters),
    };

    let rooms = storage.get_rooms_for_list(query).await.unwrap();
    let returned: Vec<&str> = rooms.iter().map(|r| r.room_id.as_str()).collect();
    assert_eq!(rooms.len(), 2, "not_room_types 只应排除 space，实际: {returned:?}");
    assert!(!returned.contains(&space_id.as_str()), "space 必须被排除");
    assert!(returned.contains(&typed_chat_id.as_str()), "无 type 的普通会话必须保留");
    assert!(returned.contains(&untyped_chat_id.as_str()), "无 create 事件的普通会话必须保留");

    let count = storage.count_rooms_for_list(&user_id, "DEV1", None, "main", Some(&filters)).await.unwrap();
    assert_eq!(count, 2);
}

#[tokio::test]
async fn test_tombstoned_room_filter() {
    let pool = crate::require_test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = unique_id();
    let user_id = format!("@tomb_filter_{suffix}:localhost");

    storage
        .upsert_room(
            &user_id,
            "DEV1",
            &format!("!tomb_{suffix}:localhost"),
            None,
            Some("main"),
            100,
            0,
            0,
            false,
            false,
            true,
            false,
            Some("Tombstoned"),
            None,
            1700000000000,
        )
        .await
        .unwrap();
    storage
        .upsert_room(
            &user_id,
            "DEV1",
            &format!("!alive_{suffix}:localhost"),
            None,
            Some("main"),
            200,
            0,
            0,
            false,
            false,
            false,
            false,
            Some("Alive"),
            None,
            1700000000000,
        )
        .await
        .unwrap();

    let filters = SlidingSyncFilters { is_tombstoned: Some(false), ..Default::default() };
    let query = SlidingSyncListQuery {
        user_id: &user_id,
        device_id: "DEV1",
        conn_id: None,
        list_key: "main",
        start: 0,
        end: 10,
        filters: Some(&filters),
    };

    let rooms = storage.get_rooms_for_list(query).await.unwrap();
    assert_eq!(rooms.len(), 1);
    assert_eq!(rooms[0].name, Some("Alive".to_string()));
}
