use super::*;

// ——— Session CRUD ————————————————————————————————————————————————

#[tokio::test]
async fn create_and_get_session() {
    let (_isolated, pool) = test_pool().await;
    let storage = WidgetStorage::new(pool.clone());
    let suffix = uuid::Uuid::new_v4();
    let widget_id = format!("sessw_{suffix}");
    let session_id = format!("session_{suffix}");
    let user_id = format!("@sessuser_{suffix}:test.com");

    ensure_test_user(&pool, &user_id).await;
    let room_id = ensure_widget_room(&pool, &suffix.to_string()).await;
    cleanup_widget(&pool, &widget_id).await;
    cleanup_session(&pool, &session_id).await;

    storage
        .create_widget(CreateWidgetParams {
            widget_id: widget_id.clone(),
            room_id: room_id.clone(),
            user_id: user_id.clone(),
            widget_type: "m.custom".to_string(),
            url: "https://example.com".to_string(),
            name: "Session Widget".to_string(),
            data: serde_json::json!({}),
        })
        .await
        .unwrap();

    let expires_in = Some(3_600_000i64); // 1 hour
    let session = storage
        .create_session(&session_id, &widget_id, &user_id, Some("DEVICE1"), expires_in)
        .await
        .expect("create_session should succeed");

    assert!(session.id > 0);
    assert_eq!(session.session_id, session_id);
    assert_eq!(session.widget_id, widget_id);
    assert_eq!(session.user_id, user_id);
    assert_eq!(session.device_id.as_deref(), Some("DEVICE1"));
    assert!(session.is_active);
    assert!(session.created_ts > 0);
    assert!(session.expires_at.is_some());

    let found =
        storage.get_session(&session_id).await.expect("get_session should succeed").expect("session should be found");
    assert_eq!(found.id, session.id);

    cleanup_widget(&pool, &widget_id).await;
}

#[tokio::test]
async fn update_session_activity_and_terminate() {
    let (_isolated, pool) = test_pool().await;
    let storage = WidgetStorage::new(pool.clone());
    let suffix = uuid::Uuid::new_v4();
    let widget_id = format!("actsessw_{suffix}");
    let session_id = format!("actsession_{suffix}");
    let user_id = format!("@actuser_{suffix}:test.com");

    ensure_test_user(&pool, &user_id).await;
    let room_id = ensure_widget_room(&pool, &suffix.to_string()).await;
    cleanup_widget(&pool, &widget_id).await;
    cleanup_session(&pool, &session_id).await;

    storage
        .create_widget(CreateWidgetParams {
            widget_id: widget_id.clone(),
            room_id: room_id.clone(),
            user_id: user_id.clone(),
            widget_type: "m.custom".to_string(),
            url: "https://example.com".to_string(),
            name: "Act Widget".to_string(),
            data: serde_json::json!({}),
        })
        .await
        .unwrap();

    storage.create_session(&session_id, &widget_id, &user_id, None, None).await.unwrap();

    let original = storage.get_session(&session_id).await.unwrap().unwrap();
    let original_activity = original.last_active_ts;

    // Update activity
    let updated = storage.update_session_activity(&session_id).await.expect("update_session_activity should succeed");
    assert!(updated);

    let after_update = storage.get_session(&session_id).await.unwrap().unwrap();
    assert!(after_update.last_active_ts >= original_activity, "last_active_ts should be updated");

    // Terminate session
    let terminated = storage.terminate_session(&session_id).await.expect("terminate_session should succeed");
    assert!(terminated);

    let after_term = storage.get_session(&session_id).await.unwrap();
    assert!(after_term.is_none(), "terminated session should not appear in get");

    // Terminating again returns false
    let term_again = storage.terminate_session(&session_id).await.unwrap();
    assert!(!term_again);

    cleanup_widget(&pool, &widget_id).await;
}

#[tokio::test]
async fn get_widget_sessions_lists_active() {
    let (_isolated, pool) = test_pool().await;
    let storage = WidgetStorage::new(pool.clone());
    let suffix = uuid::Uuid::new_v4();
    let widget_id = format!("listw_{suffix}");
    let user_id = format!("@listuser_{suffix}:test.com");
    let s1 = format!("lists1_{suffix}");
    let s2 = format!("lists2_{suffix}");

    ensure_test_user(&pool, &user_id).await;
    let room_id = ensure_widget_room(&pool, &suffix.to_string()).await;
    cleanup_widget(&pool, &widget_id).await;
    cleanup_session(&pool, &s1).await;
    cleanup_session(&pool, &s2).await;

    storage
        .create_widget(CreateWidgetParams {
            widget_id: widget_id.clone(),
            room_id: room_id.clone(),
            user_id: user_id.clone(),
            widget_type: "m.custom".to_string(),
            url: "https://example.com".to_string(),
            name: "List Widget".to_string(),
            data: serde_json::json!({}),
        })
        .await
        .unwrap();

    // s1: active, future expiry; s2: active, no expiry
    storage.create_session(&s1, &widget_id, &user_id, None, Some(3_600_000)).await.unwrap();
    storage.create_session(&s2, &widget_id, &user_id, None, None).await.unwrap();

    let sessions = storage.get_widget_sessions(&widget_id).await.expect("get_widget_sessions should succeed");
    assert_eq!(sessions.len(), 2);
    assert!(sessions.iter().all(|s| s.is_active));
    assert!(sessions.iter().all(|s| s.widget_id == widget_id));

    cleanup_widget(&pool, &widget_id).await;
}

#[tokio::test]
async fn cleanup_expired_sessions_deactivates_old() {
    let (_isolated, pool) = test_pool().await;
    let storage = WidgetStorage::new(pool.clone());
    let suffix = uuid::Uuid::new_v4();
    let widget_id = format!("expw_{suffix}");
    let user_id = format!("@expuser_{suffix}:test.com");
    let expired_sid = format!("expired_{suffix}");
    let valid_sid = format!("valid_{suffix}");

    ensure_test_user(&pool, &user_id).await;
    let room_id = ensure_widget_room(&pool, &suffix.to_string()).await;
    cleanup_widget(&pool, &widget_id).await;
    cleanup_session(&pool, &expired_sid).await;
    cleanup_session(&pool, &valid_sid).await;

    storage
        .create_widget(CreateWidgetParams {
            widget_id: widget_id.clone(),
            room_id: room_id.clone(),
            user_id: user_id.clone(),
            widget_type: "m.custom".to_string(),
            url: "https://example.com".to_string(),
            name: "Expiry Widget".to_string(),
            data: serde_json::json!({}),
        })
        .await
        .unwrap();

    // Create sessions then manually set one to expired in the past
    storage.create_session(&expired_sid, &widget_id, &user_id, None, Some(1)).await.unwrap();
    storage.create_session(&valid_sid, &widget_id, &user_id, None, Some(86_400_000)).await.unwrap();

    // Manually set the expired session's expires_at to the past
    let past = current_timestamp_millis() - 10_000;
    sqlx::query("UPDATE widget_sessions SET expires_at = $1 WHERE session_id = $2")
        .bind(past)
        .bind(&expired_sid)
        .execute(&*pool)
        .await
        .unwrap();

    let count = storage.cleanup_expired_sessions().await.expect("cleanup_expired_sessions should succeed");
    // Exact: per-test schema (see `test_pool`) — exactly one session was pinned to a
    // past `expires_at` above, and no sibling sweep can touch this schema.
    assert_eq!(count, 1, "should have cleaned up exactly the one expired session");

    let expired = storage.get_session(&expired_sid).await.unwrap();
    assert!(expired.is_none(), "expired session should be deactivated");

    let valid = storage.get_session(&valid_sid).await.unwrap();
    assert!(valid.is_some(), "valid session should still be active");

    cleanup_widget(&pool, &widget_id).await;
}

#[tokio::test]
async fn widget_round_trip_full_lifecycle() {
    let (_isolated, pool) = test_pool().await;
    let storage = WidgetStorage::new(pool.clone());
    let suffix = uuid::Uuid::new_v4();
    let widget_id = format!("rt_{suffix}");
    let user_id = format!("@rttrip_{suffix}:test.com");
    let room_id = format!("!rtroom_{suffix}:test.com");

    ensure_test_user(&pool, &user_id).await;
    ensure_test_room(&pool, &room_id).await;
    cleanup_widget(&pool, &widget_id).await;

    // Create
    let created = storage
        .create_widget(CreateWidgetParams {
            widget_id: widget_id.clone(),
            room_id: room_id.clone(),
            user_id: user_id.clone(),
            widget_type: "m.custom".to_string(),
            url: "https://example.com/start".to_string(),
            name: "Round Trip".to_string(),
            data: serde_json::json!({"step": 1}),
        })
        .await
        .unwrap();
    assert!(created.is_active);

    // Get
    let fetched = storage.get_widget(&widget_id).await.unwrap().unwrap();
    assert_eq!(fetched.name, "Round Trip");

    // Update
    let updated = storage
        .update_widget(
            &widget_id,
            Some("https://example.com/end"),
            Some("Round Trip Done"),
            Some(&serde_json::json!({"step": 2})),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.name, "Round Trip Done");
    assert_eq!(updated.url, "https://example.com/end");

    // Verify update persisted
    let refetched = storage.get_widget(&widget_id).await.unwrap().unwrap();
    assert_eq!(refetched.name, "Round Trip Done");

    // Delete
    let deleted = storage.delete_widget(&widget_id).await.unwrap();
    assert!(deleted);

    // Verify deleted
    let none = storage.get_widget(&widget_id).await.unwrap();
    assert!(none.is_none());

    cleanup_widget(&pool, &widget_id).await;
}
