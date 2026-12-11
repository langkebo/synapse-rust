use super::*;

// ——— Permission CRUD —————————————————————————————————————————————

#[tokio::test]
async fn set_and_get_widget_permission() {
    let (_isolated, pool) = test_pool().await;
    let storage = WidgetStorage::new(pool.clone());
    let suffix = uuid::Uuid::new_v4();
    let widget_id = format!("perm_{suffix}");
    let user_id = format!("@permuser_{suffix}:test.com");
    let other_user = format!("@other_{suffix}:test.com");

    ensure_test_user(&pool, &user_id).await;
    ensure_test_user(&pool, &other_user).await;
    let room_id = ensure_widget_room(&pool, &suffix.to_string()).await;
    cleanup_widget(&pool, &widget_id).await;

    storage
        .create_widget(CreateWidgetParams {
            widget_id: widget_id.clone(),
            room_id: room_id.clone(),
            user_id: user_id.clone(),
            widget_type: "m.custom".to_string(),
            url: "https://example.com".to_string(),
            name: "Perm Widget".to_string(),
            data: serde_json::json!({}),
        })
        .await
        .unwrap();

    // Set permission
    let perm = storage
        .set_widget_permission(&widget_id, &user_id, serde_json::json!(["read", "send"]))
        .await
        .expect("set_widget_permission should succeed");
    assert_eq!(perm.widget_id, widget_id);
    assert_eq!(perm.user_id, user_id);
    assert_eq!(perm.permissions, serde_json::json!(["read", "send"]));

    // Upsert — update same user's permissions
    let perm2 = storage
        .set_widget_permission(&widget_id, &user_id, serde_json::json!(["admin"]))
        .await
        .expect("upsert should succeed");
    assert_eq!(perm2.permissions, serde_json::json!(["admin"]));
    assert_eq!(perm2.id, perm.id); // same row, updated in place

    // Get all permissions for widget
    let all_perms = storage.get_widget_permissions(&widget_id).await.expect("get_widget_permissions should succeed");
    assert_eq!(all_perms.len(), 1);

    // Get specific user permission
    let user_perm = storage
        .get_user_widget_permission(&widget_id, &user_id)
        .await
        .expect("get_user_widget_permission should succeed")
        .expect("user permission should exist");
    assert_eq!(user_perm.permissions, serde_json::json!(["admin"]));

    // Get non-existent user permission
    let none_perm = storage.get_user_widget_permission(&widget_id, &other_user).await.expect("query should succeed");
    assert!(none_perm.is_none(), "no permission for other user");

    cleanup_widget(&pool, &widget_id).await;
}

#[tokio::test]
async fn delete_widget_permission_hard_deletes() {
    let (_isolated, pool) = test_pool().await;
    let storage = WidgetStorage::new(pool.clone());
    let suffix = uuid::Uuid::new_v4();
    let widget_id = format!("delperm_{suffix}");
    let user_id = format!("@delpermuser_{suffix}:test.com");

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
            name: "DP".to_string(),
            data: serde_json::json!({}),
        })
        .await
        .unwrap();

    storage.set_widget_permission(&widget_id, &user_id, serde_json::json!(["read"])).await.unwrap();

    let deleted = storage.delete_widget_permission(&widget_id, &user_id).await.expect("delete should succeed");
    assert!(deleted, "first delete should return true");

    let deleted_again =
        storage.delete_widget_permission(&widget_id, &user_id).await.expect("second delete should succeed");
    assert!(!deleted_again, "second delete should return false");

    let perm = storage.get_user_widget_permission(&widget_id, &user_id).await.unwrap();
    assert!(perm.is_none());

    cleanup_widget(&pool, &widget_id).await;
}
