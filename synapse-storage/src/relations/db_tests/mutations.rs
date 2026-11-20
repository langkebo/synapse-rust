use super::*;

// --- redact_relation ---

#[tokio::test]
async fn test_redact_relation_sets_flags_and_clears_content() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let params = make_params(&suffix);
    let created = storage.create_relation(params).await.expect("create_relation should succeed");

    assert!(!created.is_redacted);
    assert!(created.content != json!({}));

    storage
        .redact_relation(&format!("!room_{suffix}:example.com"), &format!("$event_{suffix}:localhost"))
        .await
        .expect("redact_relation should succeed");

    // Verify by querying directly (bypassing is_redacted filter)
    let row: (bool, serde_json::Value) =
        sqlx::query_as("SELECT is_redacted, content FROM event_relations WHERE room_id = $1 AND event_id = $2")
            .bind(format!("!room_{suffix}:example.com"))
            .bind(format!("$event_{suffix}:localhost"))
            .fetch_one(&*pool)
            .await
            .expect("direct query should succeed");

    assert!(row.0, "is_redacted should be TRUE");
    assert_eq!(row.1, json!({}), "content should be empty object");

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

// --- delete_relation ---

#[tokio::test]
async fn test_delete_relation_removes_and_returns_true() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let params = make_params(&suffix);
    let _ = storage.create_relation(params).await.expect("create_relation should succeed");

    let deleted = storage
        .delete_relation(
            &format!("!room_{suffix}:example.com"),
            &format!("$event_{suffix}:localhost"),
            &format!("@user_{suffix}:example.com"),
        )
        .await
        .expect("delete_relation should succeed");

    assert!(deleted, "delete should return true when a row is removed");

    // Verify it's gone
    let row: Option<(i64,)> = sqlx::query_as("SELECT id FROM event_relations WHERE room_id = $1 AND event_id = $2")
        .bind(format!("!room_{suffix}:example.com"))
        .bind(format!("$event_{suffix}:localhost"))
        .fetch_optional(&*pool)
        .await
        .expect("direct query should succeed");

    assert!(row.is_none(), "row should be deleted");

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

#[tokio::test]
async fn test_delete_relation_returns_false_for_nonexistent() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);

    let deleted = storage
        .delete_relation(&format!("!room_{suffix}:example.com"), "$nonexistent", &format!("@user_{suffix}:example.com"))
        .await
        .expect("delete_relation should succeed");

    assert!(!deleted, "delete should return false when no rows match");

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

#[tokio::test]
async fn test_delete_relation_returns_false_for_wrong_sender() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let params = make_params(&suffix);
    let _ = storage.create_relation(params).await.expect("create_relation should succeed");

    // Try to delete with a different sender
    let deleted = storage
        .delete_relation(
            &format!("!room_{suffix}:example.com"),
            &format!("$event_{suffix}:localhost"),
            &format!("@other_{suffix}:example.com"),
        )
        .await
        .expect("delete_relation should succeed");

    assert!(!deleted, "delete should return false when sender does not match");

    // Row should still exist
    let row: Option<(i64,)> = sqlx::query_as("SELECT id FROM event_relations WHERE room_id = $1 AND event_id = $2")
        .bind(format!("!room_{suffix}:example.com"))
        .bind(format!("$event_{suffix}:localhost"))
        .fetch_optional(&*pool)
        .await
        .expect("direct query should succeed");

    assert!(row.is_some(), "row should still exist");

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

// --- relation_exists ---

#[tokio::test]
async fn test_relation_exists_returns_true_for_existing() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let params = make_params(&suffix);
    let _ = storage.create_relation(params).await.expect("create_relation should succeed");

    let exists = storage
        .relation_exists(
            &format!("!room_{suffix}:example.com"),
            &format!("$related_{suffix}:localhost"),
            "m.annotation",
            &format!("@user_{suffix}:example.com"),
        )
        .await
        .expect("relation_exists should succeed");

    assert!(exists);

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

#[tokio::test]
async fn test_relation_exists_returns_false_for_nonexistent() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);

    let exists = storage
        .relation_exists(
            &format!("!room_{suffix}:example.com"),
            "$nonexistent",
            "m.annotation",
            &format!("@user_{suffix}:example.com"),
        )
        .await
        .expect("relation_exists should succeed");

    assert!(!exists);

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

#[tokio::test]
async fn test_relation_exists_returns_false_after_redaction() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let params = make_params(&suffix);
    let _ = storage.create_relation(params).await.expect("create_relation should succeed");

    // Redact it
    storage
        .redact_relation(&format!("!room_{suffix}:example.com"), &format!("$event_{suffix}:localhost"))
        .await
        .expect("redact_relation should succeed");

    // relation_exists should return false because it filters is_redacted = FALSE
    let exists = storage
        .relation_exists(
            &format!("!room_{suffix}:example.com"),
            &format!("$related_{suffix}:localhost"),
            "m.annotation",
            &format!("@user_{suffix}:example.com"),
        )
        .await
        .expect("relation_exists should succeed");

    assert!(!exists, "relation_exists should return false for redacted relations");

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}
