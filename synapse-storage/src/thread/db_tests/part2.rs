use super::*;

#[tokio::test]
async fn test_subscribe_to_thread() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_sub_{suffix}:localhost");
    let thread_id = format!("thread-sub-{suffix}");
    let user_id = format!("@user_sub_{suffix}:localhost");

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: user_id.clone(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create thread root");

    let sub = storage.subscribe_to_thread(&room_id, &thread_id, &user_id, "all").await.expect("should subscribe");

    assert!(sub.id > 0);
    assert_eq!(sub.room_id, room_id);
    assert_eq!(sub.thread_id, thread_id);
    assert_eq!(sub.user_id, user_id);
    assert_eq!(sub.notification_level, "all");
    assert!(!sub.is_muted);

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 11. test_unsubscribe_from_thread
#[tokio::test]
async fn test_unsubscribe_from_thread() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_unsub_{suffix}:localhost");
    let thread_id = format!("thread-unsub-{suffix}");
    let user_id = format!("@user_unsub_{suffix}:localhost");

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: user_id.clone(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create root");

    storage.subscribe_to_thread(&room_id, &thread_id, &user_id, "all").await.expect("should subscribe");

    storage.unsubscribe_from_thread(&room_id, &thread_id, &user_id).await.expect("should unsubscribe");

    let sub = storage.get_thread_subscription(&room_id, &thread_id, &user_id).await.expect("query should succeed");

    assert!(sub.is_none(), "subscription should be removed after unsubscribe");

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 12. test_get_thread_subscription — found / not found
#[tokio::test]
async fn test_get_thread_subscription() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_gsub_{suffix}:localhost");
    let thread_id = format!("thread-gsub-{suffix}");
    let user_id = format!("@user_gsub_{suffix}:localhost");

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    // Not found initially
    let sub = storage.get_thread_subscription(&room_id, &thread_id, &user_id).await.expect("query should succeed");
    assert!(sub.is_none(), "should not exist before subscribe");

    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: user_id.clone(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create root");

    storage.subscribe_to_thread(&room_id, &thread_id, &user_id, "all").await.expect("should subscribe");

    // Found after subscription
    let sub = storage.get_thread_subscription(&room_id, &thread_id, &user_id).await.expect("query should succeed");
    assert!(sub.is_some(), "should exist after subscribe");
    let sub = sub.unwrap();
    assert_eq!(sub.notification_level, "all");
    assert!(!sub.is_muted);

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 13. test_get_user_thread_subscriptions
#[tokio::test]
async fn test_get_user_thread_subscriptions() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_uts_{suffix}:localhost");
    let user_id = format!("@user_uts_{suffix}:localhost");
    let t1 = format!("thread-uts-a-{suffix}");
    let t2 = format!("thread-uts-b-{suffix}");

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;
    cleanup_thread_data(&pool, &room_id, &t1).await;
    cleanup_thread_data(&pool, &room_id, &t2).await;

    for tid in &[&t1, &t2] {
        storage
            .create_thread_root(CreateThreadRootParams {
                room_id: room_id.clone(),
                root_event_id: format!("$ev_{}", tid),
                sender: user_id.clone(),
                thread_id: Some((*tid).clone()),
            })
            .await
            .expect("should create root");
        storage.subscribe_to_thread(&room_id, tid, &user_id, "all").await.expect("should subscribe");
    }

    let subs = storage.get_user_thread_subscriptions(&user_id, Some(10), None).await.expect("should get subscriptions");

    assert!(subs.len() >= 2, "expected at least 2 subscriptions, got {}", subs.len());

    cleanup_thread_data(&pool, &room_id, &t1).await;
    cleanup_thread_data(&pool, &room_id, &t2).await;
}

// 14. test_update_read_receipt
#[tokio::test]
async fn test_update_read_receipt() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_urr_{suffix}:localhost");
    let thread_id = format!("thread-urr-{suffix}");
    let user_id = format!("@user_urr_{suffix}:localhost");

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: user_id.clone(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create thread root");

    let ts = current_timestamp_millis();
    let receipt = storage
        .update_read_receipt(&room_id, &thread_id, &user_id, "$event_last", ts)
        .await
        .expect("should update receipt");

    assert!(receipt.id > 0);
    assert_eq!(receipt.room_id, room_id);
    assert_eq!(receipt.thread_id, thread_id);
    assert_eq!(receipt.user_id, user_id);
    assert_eq!(receipt.last_read_event_id, Some("$event_last".to_string()));
    assert_eq!(receipt.unread_count, 0);

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 15. test_get_read_receipt
#[tokio::test]
async fn test_get_read_receipt() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_grr_{suffix}:localhost");
    let thread_id = format!("thread-grr-{suffix}");
    let user_id = format!("@user_grr_{suffix}:localhost");

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    // Not found initially
    let rr = storage.get_read_receipt(&room_id, &thread_id, &user_id).await.expect("query should succeed");
    assert!(rr.is_none(), "read receipt should not exist initially");

    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: user_id.clone(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create root");

    storage
        .update_read_receipt(&room_id, &thread_id, &user_id, "$event_123", current_timestamp_millis())
        .await
        .expect("should update receipt");

    let rr = storage.get_read_receipt(&room_id, &thread_id, &user_id).await.expect("query should succeed");

    assert!(rr.is_some(), "read receipt should exist after update");

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 16. test_delete_thread
#[tokio::test]
async fn test_delete_thread() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_del_{suffix}:localhost");
    let thread_id = format!("thread-del-{suffix}");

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

    // Create a reply too, to verify cascading delete
    storage
        .create_thread_reply(CreateThreadReplyParams {
            room_id: room_id.clone(),
            thread_id: thread_id.clone(),
            event_id: format!("$reply_{suffix}:localhost"),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@replier:localhost".to_string(),
            in_reply_to_event_id: None,
            content: serde_json::json!({"body": "reply"}),
            origin_server_ts: current_timestamp_millis(),
        })
        .await
        .expect("should create reply");

    // Verify thread and reply exist before delete
    assert!(storage.get_thread_root(&room_id, &thread_id).await.unwrap().is_some());
    assert_eq!(storage.get_reply_count(&room_id, &thread_id).await.unwrap(), 1);

    storage.delete_thread(&room_id, &thread_id).await.expect("should delete");

    // Root should be gone
    let root = storage.get_thread_root(&room_id, &thread_id).await.expect("query should succeed");
    assert!(root.is_none(), "thread root should be deleted");

    // Reply should be gone
    let count = storage.get_reply_count(&room_id, &thread_id).await.expect("query should succeed");
    assert_eq!(count, 0, "replies should be deleted");

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}
