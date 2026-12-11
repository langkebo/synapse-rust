use super::*;

// --- Encryption key tests ---

#[tokio::test]
async fn test_store_and_get_encryption_keys() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_matrixrtc_data(&pool, &suffix).await;

    let storage = MatrixRTCStorage::new(pool.clone());
    let room_id = format!("!room_{suffix}:example.com");
    let session_id = format!("session_{suffix}");

    // Create session (for consistency, though not required by FK for encryption keys)
    storage
        .create_session(CreateSessionParams {
            room_id: room_id.clone(),
            session_id: session_id.clone(),
            application: "m.call".to_string(),
            call_id: None,
            creator: format!("@creator_{suffix}:example.com"),
            config: json!({}),
        })
        .await
        .unwrap();

    // Store two encryption keys
    let key1 = storage
        .store_encryption_key(
            &room_id,
            &session_id,
            0,
            "base64key0",
            &format!("@sender_{suffix}:example.com"),
            &format!("device_{suffix}"),
        )
        .await
        .expect("store_encryption_key should succeed");

    assert!(key1.id > 0);
    assert_eq!(key1.room_id, room_id);
    assert_eq!(key1.session_id, session_id);
    assert_eq!(key1.key_index, 0);
    assert_eq!(key1.key, "base64key0");
    assert_eq!(key1.sender_user_id, format!("@sender_{suffix}:example.com"));
    assert_eq!(key1.sender_device_id, format!("device_{suffix}"));
    assert!(key1.created_ts > 0);
    assert!(key1.expires_at.is_some());
    let expires_at = key1.expires_at.unwrap();
    assert!(expires_at > key1.created_ts);
    assert!(expires_at <= key1.created_ts + 24 * 3600 * 1000 + 1000); // 24hrs + 1s drift

    // Store a second key with different index
    storage
        .store_encryption_key(
            &room_id,
            &session_id,
            1,
            "base64key1",
            &format!("@sender_{suffix}:example.com"),
            &format!("device_{suffix}"),
        )
        .await
        .expect("store second key");

    // Retrieve all keys
    let keys = storage.get_encryption_keys(&room_id, &session_id).await.expect("get_encryption_keys should succeed");

    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0].key_index, 0);
    assert_eq!(keys[0].key, "base64key0");
    assert_eq!(keys[1].key_index, 1);
    assert_eq!(keys[1].key, "base64key1");

    cleanup_matrixrtc_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_store_encryption_key_upsert() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_matrixrtc_data(&pool, &suffix).await;

    let storage = MatrixRTCStorage::new(pool.clone());
    let room_id = format!("!room_{suffix}:example.com");
    let session_id = format!("session_{suffix}");

    // Create session first
    storage
        .create_session(CreateSessionParams {
            room_id: room_id.clone(),
            session_id: session_id.clone(),
            application: "m.call".to_string(),
            call_id: None,
            creator: format!("@creator_{suffix}:example.com"),
            config: json!({}),
        })
        .await
        .unwrap();

    // First store
    let key1 = storage
        .store_encryption_key(
            &room_id,
            &session_id,
            0,
            "old_key",
            &format!("@sender_{suffix}:example.com"),
            &format!("device_{suffix}"),
        )
        .await
        .expect("first store_encryption_key");

    assert_eq!(key1.key, "old_key");

    // Second store with same (room_id, session_id, key_index) — ON CONFLICT DO UPDATE
    let key2 = storage
        .store_encryption_key(
            &room_id,
            &session_id,
            0,
            "new_key",
            &format!("@sender2_{suffix}:example.com"),
            &format!("device2_{suffix}"),
        )
        .await
        .expect("upsert store_encryption_key");

    // Should be same row but updated key
    assert_eq!(key2.id, key1.id, "upsert should update the same row");
    assert_eq!(key2.key, "new_key");
    assert_eq!(key2.sender_user_id, format!("@sender2_{suffix}:example.com"));
    assert_eq!(key2.sender_device_id, format!("device2_{suffix}"));

    cleanup_matrixrtc_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_get_encryption_keys_empty_for_nonexistent() {
    let (_isolated, pool) = test_pool().await;
    let storage = MatrixRTCStorage::new(pool.clone());

    let keys = storage
        .get_encryption_keys("!nonexistent:example.com", "no_session")
        .await
        .expect("get_encryption_keys query should succeed");

    assert!(keys.is_empty());
}

// --- Combined query tests ---

#[tokio::test]
async fn test_get_session_with_memberships() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_matrixrtc_data(&pool, &suffix).await;

    let storage = MatrixRTCStorage::new(pool.clone());
    let room_id = format!("!room_{suffix}:example.com");
    let session_id = format!("session_{suffix}");

    // Create session
    storage
        .create_session(CreateSessionParams {
            room_id: room_id.clone(),
            session_id: session_id.clone(),
            application: "m.call".to_string(),
            call_id: None,
            creator: format!("@creator_{suffix}:example.com"),
            config: json!({"type": "offer"}),
        })
        .await
        .unwrap();

    // Create two memberships
    storage
        .create_membership(CreateMembershipParams {
            room_id: room_id.clone(),
            session_id: session_id.clone(),
            user_id: format!("@alice_{suffix}:example.com"),
            device_id: format!("device_a_{suffix}"),
            membership_id: format!("m_a_{suffix}"),
            application: "m.call".to_string(),
            call_id: None,
            foci_active: None,
            foci_preferred: None,
            application_data: None,
        })
        .await
        .unwrap();

    storage
        .create_membership(CreateMembershipParams {
            room_id: room_id.clone(),
            session_id: session_id.clone(),
            user_id: format!("@bob_{suffix}:example.com"),
            device_id: format!("device_b_{suffix}"),
            membership_id: format!("m_b_{suffix}"),
            application: "m.call".to_string(),
            call_id: None,
            foci_active: None,
            foci_preferred: None,
            application_data: None,
        })
        .await
        .unwrap();

    let result = storage
        .get_session_with_memberships(&room_id, &session_id)
        .await
        .expect("get_session_with_memberships query should succeed")
        .expect("session with memberships should be found");

    assert_eq!(result.session.room_id, room_id);
    assert_eq!(result.session.session_id, session_id);
    assert_eq!(result.session.config, json!({"type": "offer"}));
    assert_eq!(result.memberships.len(), 2);
    assert_eq!(result.memberships[0].user_id, format!("@alice_{suffix}:example.com"));
    assert_eq!(result.memberships[1].user_id, format!("@bob_{suffix}:example.com"));

    cleanup_matrixrtc_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_get_session_with_memberships_not_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = MatrixRTCStorage::new(pool.clone());

    let result = storage
        .get_session_with_memberships("!nonexistent:example.com", "no_session")
        .await
        .expect("get_session_with_memberships query should succeed");

    assert!(result.is_none(), "nonexistent session should return None");
}
