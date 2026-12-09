use super::*;

#[tokio::test]
async fn test_get_threads_with_unread_with_room_id() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_twu_{suffix}:localhost");
    let thread_id = format!("thread-twu-{suffix}");
    let user_id = format!("@user_twu_{suffix}:localhost");

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    // No unread threads initially
    let unread = storage.get_threads_with_unread(&user_id, Some(&room_id)).await.expect("should query");
    assert!(
        unread.iter().all(|u| u.room_id != room_id || u.thread_id != thread_id),
        "should not contain our thread yet"
    );

    // Increment unread
    storage.increment_unread_count(&room_id, &thread_id, &user_id).await.expect("should increment");

    // Now should appear
    let unread = storage.get_threads_with_unread(&user_id, Some(&room_id)).await.expect("should query");
    assert!(unread.iter().any(|u| u.room_id == room_id && u.thread_id == thread_id), "should contain our thread");

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 27. test_get_threads_with_unread_without_room_id
#[tokio::test]
async fn test_get_threads_with_unread_without_room_id() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_twu2_{suffix}:localhost");
    let thread_id = format!("thread-twu2-{suffix}");
    let user_id = format!("@user_twu2_{suffix}:localhost");

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    // Increment unread
    storage.increment_unread_count(&room_id, &thread_id, &user_id).await.expect("should increment");

    // Query across all rooms
    let unread = storage.get_threads_with_unread(&user_id, None).await.expect("should query");
    assert!(unread.iter().any(|u| u.room_id == room_id && u.thread_id == thread_id), "should contain our thread");

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 28. test_get_thread_summary
#[tokio::test]
async fn test_get_thread_summary() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_ts_{suffix}:localhost");
    let thread_id = format!("thread-ts-{suffix}");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@root_sender:localhost".to_string(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create root");

    // Add a reply
    storage
        .create_thread_reply(CreateThreadReplyParams {
            room_id: room_id.clone(),
            thread_id: thread_id.clone(),
            event_id: format!("$reply_{suffix}:localhost"),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@reply_sender:localhost".to_string(),
            in_reply_to_event_id: None,
            content: serde_json::json!({"body": "a reply"}),
            origin_server_ts: current_timestamp_millis(),
        })
        .await
        .expect("should create reply");

    let summary = storage.get_thread_summary(&room_id, &thread_id).await.expect("should get summary");
    assert!(summary.is_some(), "summary should exist for existing thread");
    let s = summary.unwrap();
    assert_eq!(s.room_id, room_id);
    assert_eq!(s.thread_id, thread_id);
    assert_eq!(s.root_sender, "@root_sender:localhost");
    assert_eq!(s.reply_count, 1, "should have 1 reply");
    assert!(s.latest_event_id.is_some(), "should have a latest reply event_id");

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 29. test_get_thread_summary_not_found
#[tokio::test]
async fn test_get_thread_summary_not_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);

    let summary =
        storage.get_thread_summary("!nonexistent:localhost", "nonexistent-thread").await.expect("query should succeed");
    assert!(summary.is_none(), "nonexistent thread should return None");
}

// 30. test_get_thread_statistics
#[tokio::test]
async fn test_get_thread_statistics() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_tstat_{suffix}:localhost");
    let thread_id = format!("thread-tstat-{suffix}");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    let ts = current_timestamp_millis();
    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@root_sender:localhost".to_string(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create root");

    // Add 2 replies
    for i in 0..2 {
        storage
            .create_thread_reply(CreateThreadReplyParams {
                room_id: room_id.clone(),
                thread_id: thread_id.clone(),
                event_id: format!("$reply_{i}_{suffix}:localhost"),
                root_event_id: format!("$root_{suffix}:localhost"),
                sender: format!("@replyer{i}:localhost"),
                in_reply_to_event_id: None,
                content: serde_json::json!({"body": "reply"}),
                origin_server_ts: ts + i,
            })
            .await
            .expect("should create reply");
    }

    let stats = storage.get_thread_statistics(&room_id, &thread_id).await.expect("should get statistics");
    assert!(stats.is_some(), "statistics should exist for existing thread");
    let s = stats.unwrap();
    assert_eq!(s.room_id, room_id);
    assert_eq!(s.total_replies, 2, "should have 2 replies");
    assert!(s.total_participants >= 2, "should have at least 2 participants (root + at least 1 replyer)");
    assert!(s.last_reply_ts.is_some(), "should have a last_reply_ts");

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 31. test_get_thread_statistics_not_found
#[tokio::test]
async fn test_get_thread_statistics_not_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);

    let stats = storage
        .get_thread_statistics("!nonexistent:localhost", "nonexistent-thread")
        .await
        .expect("query should succeed");
    assert!(stats.is_none(), "nonexistent thread should return None");
}

// 32. test_search_threads_finds_match
#[tokio::test]
async fn test_search_threads_finds_match() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_st_{suffix}:localhost");
    let thread_id = format!("thread-st-{suffix}");
    let root_event_id = format!("$root_st_{suffix}:localhost");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    // Insert an event with searchable body content
    let ts = current_timestamp_millis();
    insert_test_event(&pool, &root_event_id, &room_id, "@sender:localhost", "UniqueSearchableKeyword content", ts)
        .await;

    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: root_event_id.clone(),
            sender: "@sender:localhost".to_string(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create root");

    // Search for the unique keyword
    let results = storage
        .search_threads(ThreadSearchParams {
            room_id: room_id.clone(),
            query: "UniqueSearchableKeyword".to_string(),
            limit: Some(10),
            cursor: None,
        })
        .await
        .expect("search should succeed");
    assert!(results.iter().any(|s| s.thread_id == thread_id), "should find our thread by keyword");

    // Cleanup the event
    let _ = sqlx::query("DELETE FROM events WHERE event_id = $1").bind(&root_event_id).execute(&*pool).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 33. test_search_threads_no_match
#[tokio::test]
async fn test_search_threads_no_match() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_stnm_{suffix}:localhost");
    let thread_id = format!("thread-stnm-{suffix}");
    let root_event_id = format!("$root_stnm_{suffix}:localhost");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    let ts = current_timestamp_millis();
    insert_test_event(&pool, &root_event_id, &room_id, "@sender:localhost", "some body text", ts).await;

    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: root_event_id.clone(),
            sender: "@sender:localhost".to_string(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create root");

    // Search for a keyword that doesn't match
    let results = storage
        .search_threads(ThreadSearchParams {
            room_id: room_id.clone(),
            query: "ZZZNoMatchAtAllZZZ".to_string(),
            limit: Some(10),
            cursor: None,
        })
        .await
        .expect("search should succeed");
    assert!(results.iter().all(|s| s.thread_id != thread_id), "should not find our thread with non-matching query");

    let _ = sqlx::query("DELETE FROM events WHERE event_id = $1").bind(&root_event_id).execute(&*pool).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 34. test_freeze_thread
