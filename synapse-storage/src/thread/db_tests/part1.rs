use super::*;

#[tokio::test]
async fn test_create_thread_root() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_cr_{suffix}:localhost");
    let thread_id = format!("thread-cr-{suffix}:localhost");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    let root = storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@sender:localhost".to_string(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create thread root");

    assert!(root.id > 0);
    assert_eq!(root.room_id, room_id);
    assert_eq!(root.thread_id, Some(thread_id.clone()));
    assert_eq!(root.reply_count, Some(0));
    assert!(!root.is_fetched);

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 2. test_get_thread_root_found
#[tokio::test]
async fn test_get_thread_root_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_gt_{suffix}:localhost");
    let thread_id = format!("thread-gt-{suffix}");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@sender:localhost".to_string(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create thread root");

    let found = storage.get_thread_root(&room_id, &thread_id).await.expect("query should succeed");

    assert!(found.is_some());
    let root = found.unwrap();
    assert_eq!(root.room_id, room_id);
    assert_eq!(root.thread_id, Some(thread_id.clone()));

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 3. test_get_thread_root_not_found
#[tokio::test]
async fn test_get_thread_root_not_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);

    let result =
        storage.get_thread_root("!nonexistent:localhost", "nonexistent-thread").await.expect("query should succeed");

    assert!(result.is_none(), "nonexistent thread should return None");
}

// 4. test_get_thread_root_by_event
#[tokio::test]
async fn test_get_thread_root_by_event() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_gte_{suffix}:localhost");
    let thread_id = format!("thread-gte-{suffix}");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@sender:localhost".to_string(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create thread root");

    let found = storage
        .get_thread_root_by_event(&room_id, &format!("$root_{suffix}:localhost"))
        .await
        .expect("query should succeed");

    assert!(found.is_some());
    let root = found.unwrap();
    assert_eq!(root.root_event_id, format!("$root_{suffix}:localhost"));

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 5. test_list_thread_roots
#[tokio::test]
async fn test_list_thread_roots() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_lt_{suffix}:localhost");
    let t1 = format!("thread-lt-a-{suffix}");
    let t2 = format!("thread-lt-b-{suffix}");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &t1).await;
    cleanup_thread_data(&pool, &room_id, &t2).await;

    for tid in &[&t1, &t2] {
        storage
            .create_thread_root(CreateThreadRootParams {
                room_id: room_id.clone(),
                root_event_id: format!("$ev_{}", tid),
                sender: "@sender:localhost".to_string(),
                thread_id: Some((*tid).clone()),
            })
            .await
            .expect("should create thread root");
    }

    let roots = storage
        .list_thread_roots(ThreadListParams {
            room_id: room_id.clone(),
            limit: Some(10),
            from: None,
            participated_by: None,
        })
        .await
        .expect("should list roots");

    assert!(roots.len() >= 2);

    cleanup_thread_data(&pool, &room_id, &t1).await;
    cleanup_thread_data(&pool, &room_id, &t2).await;
}

// 6. test_list_all_thread_roots
#[tokio::test]
async fn test_list_all_thread_roots() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_la_{suffix}:localhost");
    let thread_id = format!("thread-la-{suffix}");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@sender:localhost".to_string(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create thread root");

    let roots = storage.list_all_thread_roots(Some(10), None).await.expect("should list all roots");

    assert!(!roots.is_empty());

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 7. test_create_thread_reply
#[tokio::test]
async fn test_create_thread_reply() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_rp_{suffix}:localhost");
    let thread_id = format!("thread-rp-{suffix}");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@sender:localhost".to_string(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create thread root");

    let ts = current_timestamp_millis();
    let reply = storage
        .create_thread_reply(CreateThreadReplyParams {
            room_id: room_id.clone(),
            thread_id: thread_id.clone(),
            event_id: format!("$reply_{suffix}:localhost"),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@replier:localhost".to_string(),
            in_reply_to_event_id: Some(format!("$root_{suffix}:localhost")),
            content: serde_json::json!({"body": "test reply"}),
            origin_server_ts: ts,
        })
        .await
        .expect("should create reply");

    assert!(reply.id > 0);
    assert_eq!(reply.thread_id, thread_id);
    assert_eq!(reply.sender, "@replier:localhost");
    assert!(!reply.is_edited);
    assert!(!reply.is_redacted);

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 8. test_get_thread_replies
#[tokio::test]
async fn test_get_thread_replies() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_gtr_{suffix}:localhost");
    let thread_id = format!("thread-gtr-{suffix}");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@sender:localhost".to_string(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create thread root");

    let ts1 = current_timestamp_millis();
    let ts2 = ts1 + 1;
    storage
        .create_thread_reply(CreateThreadReplyParams {
            room_id: room_id.clone(),
            thread_id: thread_id.clone(),
            event_id: format!("$r1_{suffix}:localhost"),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@r1:localhost".to_string(),
            in_reply_to_event_id: None,
            content: serde_json::json!({"body": "first reply"}),
            origin_server_ts: ts1,
        })
        .await
        .expect("should create reply1");
    storage
        .create_thread_reply(CreateThreadReplyParams {
            room_id: room_id.clone(),
            thread_id: thread_id.clone(),
            event_id: format!("$r2_{suffix}:localhost"),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@r2:localhost".to_string(),
            in_reply_to_event_id: None,
            content: serde_json::json!({"body": "second reply"}),
            origin_server_ts: ts2,
        })
        .await
        .expect("should create reply2");

    let replies = storage.get_thread_replies(&room_id, &thread_id, Some(10), None).await.expect("should get replies");

    assert!(replies.len() >= 2);

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 9. test_get_reply_count
#[tokio::test]
async fn test_get_reply_count() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_rc_{suffix}:localhost");
    let thread_id = format!("thread-rc-{suffix}");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    // Zero when no thread exists yet
    let count0 = storage.get_reply_count(&room_id, &thread_id).await.expect("should get count");
    assert_eq!(count0, 0);

    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@sender:localhost".to_string(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create root");

    storage
        .create_thread_reply(CreateThreadReplyParams {
            room_id: room_id.clone(),
            thread_id: thread_id.clone(),
            event_id: format!("$r1_{suffix}:localhost"),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@r1:localhost".to_string(),
            in_reply_to_event_id: None,
            content: serde_json::json!({"body": "reply1"}),
            origin_server_ts: current_timestamp_millis(),
        })
        .await
        .expect("should create reply1");

    let count1 = storage.get_reply_count(&room_id, &thread_id).await.expect("should get count");
    assert_eq!(count1, 1);

    storage
        .create_thread_reply(CreateThreadReplyParams {
            room_id: room_id.clone(),
            thread_id: thread_id.clone(),
            event_id: format!("$r2_{suffix}:localhost"),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@r2:localhost".to_string(),
            in_reply_to_event_id: None,
            content: serde_json::json!({"body": "reply2"}),
            origin_server_ts: current_timestamp_millis(),
        })
        .await
        .expect("should create reply2");

    let count2 = storage.get_reply_count(&room_id, &thread_id).await.expect("should get count");
    assert_eq!(count2, 2);

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 10. test_subscribe_to_thread
