//! sliding sync token / list 持久化用例。

use super::*;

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
