use super::*;

// ——— Widget CRUD ————————————————————————————————————————————————

#[tokio::test]
async fn create_and_get_widget() {
    let (_isolated, pool) = test_pool().await;
    let storage = WidgetStorage::new(pool.clone());
    let suffix = uuid::Uuid::new_v4();
    let widget_id = format!("widget_{suffix}");
    let user_id = format!("@user_{suffix}:test.com");
    let room_id = format!("!room_{suffix}:test.com");

    ensure_test_user(&pool, &user_id).await;
    ensure_test_room(&pool, &room_id).await;
    cleanup_widget(&pool, &widget_id).await;

    let created = storage
        .create_widget(CreateWidgetParams {
            widget_id: widget_id.clone(),
            room_id: room_id.clone(),
            user_id: user_id.clone(),
            widget_type: "customwidget".to_string(),
            url: "https://example.com/widget".to_string(),
            name: "Test Widget".to_string(),
            data: serde_json::json!({"key": "value"}),
        })
        .await
        .expect("create_widget should succeed");

    assert!(created.id > 0);
    assert_eq!(created.widget_id, widget_id);
    assert_eq!(created.room_id, room_id);
    assert_eq!(created.user_id, user_id);
    assert_eq!(created.widget_type, "customwidget");
    assert_eq!(created.url, "https://example.com/widget");
    assert_eq!(created.name, "Test Widget");
    assert_eq!(created.data, serde_json::json!({"key": "value"}));
    assert!(created.created_ts > 0);
    assert!(created.updated_ts.is_some(), "NOT NULL DEFAULT must stamp updated_ts on insert");
    assert!(created.is_active);

    let found =
        storage.get_widget(&widget_id).await.expect("get_widget should succeed").expect("widget should be found");
    assert_eq!(found.id, created.id);
    assert_eq!(found.widget_id, widget_id);

    cleanup_widget(&pool, &widget_id).await;
}

#[tokio::test]
async fn get_widget_not_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = WidgetStorage::new(pool.clone());

    let result = storage.get_widget("nonexistent_widget_12345").await.expect("query should succeed");
    assert!(result.is_none(), "non-existent widget should return None");
}

#[tokio::test]
async fn get_room_widgets_filters_by_room() {
    let (_isolated, pool) = test_pool().await;
    let storage = WidgetStorage::new(pool.clone());
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@roomtest_{suffix}:test.com");
    let room_a = format!("!room_a_{suffix}:test.com");
    let room_b = format!("!room_b_{suffix}:test.com");
    let w1 = format!("w1_{suffix}");
    let w2 = format!("w2_{suffix}");
    let w3 = format!("w3_{suffix}");

    ensure_test_user(&pool, &user_id).await;
    ensure_test_room(&pool, &room_a).await;
    ensure_test_room(&pool, &room_b).await;
    for wid in &[&w1, &w2, &w3] {
        cleanup_widget(&pool, wid).await;
    }

    let base_params = |w_id: &str, r_id: &str| CreateWidgetParams {
        widget_id: w_id.to_string(),
        room_id: r_id.to_string(),
        user_id: user_id.clone(),
        widget_type: "m.custom".to_string(),
        url: "https://example.com".to_string(),
        name: "W".to_string(),
        data: serde_json::json!({}),
    };

    storage.create_widget(base_params(&w1, &room_a)).await.unwrap();
    storage.create_widget(base_params(&w2, &room_a)).await.unwrap();
    storage.create_widget(base_params(&w3, &room_b)).await.unwrap();

    let room_a_widgets = storage.get_room_widgets(&room_a).await.expect("get_room_widgets should succeed");
    assert_eq!(room_a_widgets.len(), 2);
    for w in &room_a_widgets {
        assert_eq!(w.room_id, room_a);
    }

    let room_b_widgets = storage.get_room_widgets(&room_b).await.expect("get_room_widgets should succeed");
    assert_eq!(room_b_widgets.len(), 1);

    for wid in &[&w1, &w2, &w3] {
        cleanup_widget(&pool, wid).await;
    }
}

#[tokio::test]
async fn get_user_widgets_filters_by_user() {
    let (_isolated, pool) = test_pool().await;
    let storage = WidgetStorage::new(pool.clone());
    let suffix = uuid::Uuid::new_v4();
    let user_a = format!("@usera_{suffix}:test.com");
    let user_b = format!("@userb_{suffix}:test.com");
    let w1 = format!("uw1_{suffix}");
    let w2 = format!("uw2_{suffix}");
    let w3 = format!("uw3_{suffix}");

    ensure_test_user(&pool, &user_a).await;
    ensure_test_user(&pool, &user_b).await;
    let room_id = ensure_widget_room(&pool, &suffix.to_string()).await;
    for wid in &[&w1, &w2, &w3] {
        cleanup_widget(&pool, wid).await;
    }

    let base_params = |w_id: &str, u_id: &str| CreateWidgetParams {
        widget_id: w_id.to_string(),
        room_id: room_id.clone(),
        user_id: u_id.to_string(),
        widget_type: "m.custom".to_string(),
        url: "https://example.com".to_string(),
        name: "W".to_string(),
        data: serde_json::json!({}),
    };

    storage.create_widget(base_params(&w1, &user_a)).await.unwrap();
    storage.create_widget(base_params(&w2, &user_a)).await.unwrap();
    storage.create_widget(base_params(&w3, &user_b)).await.unwrap();

    let user_a_widgets = storage.get_user_widgets(&user_a).await.expect("get_user_widgets should succeed");
    assert_eq!(user_a_widgets.len(), 2);
    for w in &user_a_widgets {
        assert_eq!(w.user_id, user_a);
    }

    for wid in &[&w1, &w2, &w3] {
        cleanup_widget(&pool, wid).await;
    }
}

#[tokio::test]
async fn update_widget_changes_fields() {
    let (_isolated, pool) = test_pool().await;
    let storage = WidgetStorage::new(pool.clone());
    let suffix = uuid::Uuid::new_v4();
    let widget_id = format!("upd_{suffix}");
    let user_id = format!("@updater_{suffix}:test.com");

    ensure_test_user(&pool, &user_id).await;
    let room_id = ensure_widget_room(&pool, &suffix.to_string()).await;
    cleanup_widget(&pool, &widget_id).await;

    storage
        .create_widget(CreateWidgetParams {
            widget_id: widget_id.clone(),
            room_id: room_id.clone(),
            user_id: user_id.clone(),
            widget_type: "m.custom".to_string(),
            url: "https://old.example.com".to_string(),
            name: "Old Name".to_string(),
            data: serde_json::json!({"old": true}),
        })
        .await
        .unwrap();

    let new_data = serde_json::json!({"new": true, "count": 42});
    let updated = storage
        .update_widget(&widget_id, Some("https://new.example.com"), Some("New Name"), Some(&new_data))
        .await
        .expect("update should succeed")
        .expect("widget should exist");

    assert_eq!(updated.url, "https://new.example.com");
    assert_eq!(updated.name, "New Name");
    assert_eq!(updated.data, new_data);
    assert_eq!(updated.widget_type, "m.custom"); // unchanged
    assert!(updated.updated_ts.is_some());

    // Verify partial update: only URL
    let updated2 = storage
        .update_widget(&widget_id, Some("https://partial.example.com"), None, None)
        .await
        .expect("partial update should succeed")
        .expect("widget should exist");
    assert_eq!(updated2.url, "https://partial.example.com");
    assert_eq!(updated2.name, "New Name"); // unchanged by partial

    cleanup_widget(&pool, &widget_id).await;
}

#[tokio::test]
async fn update_widget_not_found_returns_none() {
    let (_isolated, pool) = test_pool().await;
    let storage = WidgetStorage::new(pool.clone());

    let result = storage
        .update_widget("nonexistent_widget", Some("https://x.com"), None, None)
        .await
        .expect("query should succeed");
    assert!(result.is_none(), "update on non-existent widget should return None");
}

#[tokio::test]
async fn delete_widget_soft_deactivates() {
    let (_isolated, pool) = test_pool().await;
    let storage = WidgetStorage::new(pool.clone());
    let suffix = uuid::Uuid::new_v4();
    let widget_id = format!("del_{suffix}");
    let user_id = format!("@deleter_{suffix}:test.com");

    ensure_test_user(&pool, &user_id).await;
    let room_id = ensure_widget_room(&pool, &suffix.to_string()).await;
    cleanup_widget(&pool, &widget_id).await;

    storage
        .create_widget(CreateWidgetParams {
            widget_id: widget_id.clone(),
            room_id: room_id.clone(),
            user_id: user_id.clone(),
            widget_type: "m.custom".to_string(),
            url: "https://example.com".to_string(),
            name: "To Delete".to_string(),
            data: serde_json::json!({}),
        })
        .await
        .unwrap();

    let deleted = storage.delete_widget(&widget_id).await.expect("delete should succeed");
    assert!(deleted, "delete should return true for existing widget");

    let found = storage.get_widget(&widget_id).await.expect("get should succeed");
    assert!(found.is_none(), "soft-deleted widget should not appear in get");

    // Deleting again should return false
    let deleted_again = storage.delete_widget(&widget_id).await.unwrap();
    assert!(!deleted_again, "second delete should return false");

    cleanup_widget(&pool, &widget_id).await;
}

#[tokio::test]
async fn delete_widget_not_found_returns_false() {
    let (_isolated, pool) = test_pool().await;
    let storage = WidgetStorage::new(pool.clone());

    let result = storage.delete_widget("nonexistent_widget").await.expect("query should succeed");
    assert!(!result, "delete non-existent should return false");
}
