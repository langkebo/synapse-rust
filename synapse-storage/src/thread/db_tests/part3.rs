use super::*;

#[tokio::test]
async fn test_get_thread_participants() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_gp_{suffix}:localhost");
    let thread_id = format!("thread-gp-{suffix}");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    // Create root with sender A
    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@senderA:localhost".to_string(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create root");

    // Create reply from sender B
    storage
        .create_thread_reply(CreateThreadReplyParams {
            room_id: room_id.clone(),
            thread_id: thread_id.clone(),
            event_id: format!("$reply_{suffix}:localhost"),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@senderB:localhost".to_string(),
            in_reply_to_event_id: None,
            content: serde_json::json!({"body": "reply"}),
            origin_server_ts: current_timestamp_millis(),
        })
        .await
        .expect("should create reply");

    let participants = storage.get_thread_participants(&room_id, &thread_id).await.expect("should get participants");
    assert!(participants.contains(&"@senderA:localhost".to_string()), "should include root sender");
    assert!(participants.contains(&"@senderB:localhost".to_string()), "should include reply sender");

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 18. test_mute_thread (creates a new muted subscription)
#[tokio::test]
async fn test_mute_thread() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_mt_{suffix}:localhost");
    let thread_id = format!("thread-mt-{suffix}");
    let user_id = format!("@user_mt_{suffix}:localhost");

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

    let muted = storage.mute_thread(&room_id, &thread_id, &user_id).await.expect("should mute thread");
    assert!(muted.is_muted, "subscription should be muted");
    assert_eq!(muted.notification_level, "none");

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 19. test_mute_thread_updates_existing_subscription
#[tokio::test]
async fn test_mute_thread_updates_existing_subscription() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_mt2_{suffix}:localhost");
    let thread_id = format!("thread-mt2-{suffix}");
    let user_id = format!("@user_mt2_{suffix}:localhost");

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

    // Subscribe first (not muted)
    let sub = storage.subscribe_to_thread(&room_id, &thread_id, &user_id, "all").await.expect("should subscribe");
    assert!(!sub.is_muted);

    // Now mute — should update the existing subscription
    let muted = storage.mute_thread(&room_id, &thread_id, &user_id).await.expect("should mute");
    assert!(muted.is_muted, "subscription should now be muted");

    // Verify via get_thread_subscription
    let fetched = storage.get_thread_subscription(&room_id, &thread_id, &user_id).await.unwrap().unwrap();
    assert!(fetched.is_muted, "fetched subscription should be muted");

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 20. test_increment_unread_count (from 0 to 1)
#[tokio::test]
async fn test_increment_unread_count() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_iu_{suffix}:localhost");
    let thread_id = format!("thread-iu-{suffix}");
    let user_id = format!("@user_iu_{suffix}:localhost");

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    // No receipt initially
    let before = storage.get_read_receipt(&room_id, &thread_id, &user_id).await.unwrap();
    assert!(before.is_none());

    // Increment once
    storage.increment_unread_count(&room_id, &thread_id, &user_id).await.expect("should increment");

    let after = storage.get_read_receipt(&room_id, &thread_id, &user_id).await.unwrap().unwrap();
    assert_eq!(after.unread_count, 1, "unread count should be 1 after first increment");

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 21. test_increment_unread_count_accumulates
#[tokio::test]
async fn test_increment_unread_count_accumulates() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_iu2_{suffix}:localhost");
    let thread_id = format!("thread-iu2-{suffix}");
    let user_id = format!("@user_iu2_{suffix}:localhost");

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    // Increment 3 times
    for _ in 0..3 {
        storage.increment_unread_count(&room_id, &thread_id, &user_id).await.expect("should increment");
    }

    let after = storage.get_read_receipt(&room_id, &thread_id, &user_id).await.unwrap().unwrap();
    assert_eq!(after.unread_count, 3, "unread count should accumulate to 3");

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 22. test_create_thread_relation
#[tokio::test]
async fn test_create_thread_relation() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_tr_{suffix}:localhost");
    let thread_id = format!("thread-tr-{suffix}");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    let event_id = format!("$evt_{suffix}:localhost");
    let relates_to = format!("$root_{suffix}:localhost");

    let relation = storage
        .create_thread_relation(&room_id, &event_id, &relates_to, "m.thread", Some(&thread_id), false)
        .await
        .expect("should create relation");

    assert!(relation.id > 0);
    assert_eq!(relation.room_id, room_id);
    assert_eq!(relation.event_id, event_id);
    assert_eq!(relation.relates_to_event_id, relates_to);
    assert_eq!(relation.relation_type, "m.thread");
    assert_eq!(relation.thread_id, Some(thread_id.clone()));
    assert!(!relation.is_falling_back);

    // Cleanup the relation (cleanup_thread_data doesn't delete relations by thread_id when thread_id is None in the row)
    let _ = sqlx::query("DELETE FROM thread_relations WHERE room_id = $1 AND event_id = $2")
        .bind(&room_id)
        .bind(&event_id)
        .execute(&*pool)
        .await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 23. test_create_thread_relation_with_fallback
#[tokio::test]
async fn test_create_thread_relation_with_fallback() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_trfb_{suffix}:localhost");
    let thread_id = format!("thread-trfb-{suffix}");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    let event_id = format!("$evt_fb_{suffix}:localhost");
    let relates_to = format!("$root_fb_{suffix}:localhost");

    let relation = storage
        .create_thread_relation(&room_id, &event_id, &relates_to, "m.thread", Some(&thread_id), true)
        .await
        .expect("should create relation with fallback");

    assert!(relation.is_falling_back, "relation should have is_falling_back=true");

    let _ = sqlx::query("DELETE FROM thread_relations WHERE room_id = $1 AND event_id = $2")
        .bind(&room_id)
        .bind(&event_id)
        .execute(&*pool)
        .await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 24. test_mark_reply_edited
#[tokio::test]
async fn test_mark_reply_edited() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_me_{suffix}:localhost");
    let thread_id = format!("thread-me-{suffix}");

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
        .expect("should create root");

    let event_id = format!("$reply_{suffix}:localhost");
    storage
        .create_thread_reply(CreateThreadReplyParams {
            room_id: room_id.clone(),
            thread_id: thread_id.clone(),
            event_id: event_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@replier:localhost".to_string(),
            in_reply_to_event_id: None,
            content: serde_json::json!({"body": "original"}),
            origin_server_ts: current_timestamp_millis(),
        })
        .await
        .expect("should create reply");

    // Verify not edited initially
    let replies = storage.get_thread_replies(&room_id, &thread_id, Some(10), None).await.unwrap();
    let reply = replies.iter().find(|r| r.event_id == event_id).unwrap();
    assert!(!reply.is_edited);

    // Mark as edited
    storage.mark_reply_edited(&room_id, &event_id).await.expect("should mark edited");

    // Verify edited
    let replies = storage.get_thread_replies(&room_id, &thread_id, Some(10), None).await.unwrap();
    let reply = replies.iter().find(|r| r.event_id == event_id).unwrap();
    assert!(reply.is_edited, "reply should be marked as edited");

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 25. test_mark_reply_redacted
#[tokio::test]
async fn test_mark_reply_redacted() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_mr_{suffix}:localhost");
    let thread_id = format!("thread-mr-{suffix}");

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
        .expect("should create root");

    let event_id = format!("$reply_{suffix}:localhost");
    storage
        .create_thread_reply(CreateThreadReplyParams {
            room_id: room_id.clone(),
            thread_id: thread_id.clone(),
            event_id: event_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@replier:localhost".to_string(),
            in_reply_to_event_id: None,
            content: serde_json::json!({"body": "original content"}),
            origin_server_ts: current_timestamp_millis(),
        })
        .await
        .expect("should create reply");

    // Verify not redacted initially
    let replies = storage.get_thread_replies(&room_id, &thread_id, Some(10), None).await.unwrap();
    let reply = replies.iter().find(|r| r.event_id == event_id).unwrap();
    assert!(!reply.is_redacted);

    // Mark as redacted
    storage.mark_reply_redacted(&room_id, &event_id, Some("duplicate")).await.expect("should mark redacted");

    // Verify redacted and content cleared
    let replies = storage.get_thread_replies(&room_id, &thread_id, Some(10), None).await.unwrap();
    let reply = replies.iter().find(|r| r.event_id == event_id).unwrap();
    assert!(reply.is_redacted, "reply should be marked as redacted");
    assert_eq!(reply.content, serde_json::json!({}), "content should be cleared to empty object");
    assert_eq!(
        reply.redaction_reason.as_deref(),
        Some("duplicate"),
        "client-supplied reason must be persisted, not dropped (audit B-9)"
    );

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 26. test_get_threads_with_unread_with_room_id
