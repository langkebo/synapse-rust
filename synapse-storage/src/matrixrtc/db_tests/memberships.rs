use super::*;

// --- Membership tests ---

#[tokio::test]
async fn test_create_membership_returns_valid_record() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_matrixrtc_data(&pool, &suffix).await;

    let storage = MatrixRTCStorage::new(pool.clone());
    let room_id = format!("!room_{suffix}:example.com");
    let session_id = format!("session_{suffix}");
    let user_id = format!("@user_{suffix}:example.com");
    let device_id = format!("device_{suffix}");

    // Must create session first (FK constraint)
    storage
        .create_session(CreateSessionParams {
            room_id: room_id.clone(),
            session_id: session_id.clone(),
            application: "m.call".to_string(),
            call_id: None,
            creator: user_id.clone(),
            config: json!({}),
        })
        .await
        .unwrap();

    let params = CreateMembershipParams {
        room_id: room_id.clone(),
        session_id: session_id.clone(),
        user_id: user_id.clone(),
        device_id: device_id.clone(),
        membership_id: format!("membership_{suffix}"),
        application: "m.call".to_string(),
        call_id: Some(format!("call_{suffix}")),
        foci_active: Some("focus1".to_string()),
        foci_preferred: Some(json!({"type": "focus", "priority": 1})),
        application_data: Some(json!({"audio": true})),
    };

    let membership = storage.create_membership(params).await.expect("create_membership should succeed");

    assert!(membership.id > 0);
    assert_eq!(membership.room_id, room_id);
    assert_eq!(membership.session_id, session_id);
    assert_eq!(membership.user_id, user_id);
    assert_eq!(membership.device_id, device_id);
    assert_eq!(membership.membership_id, format!("membership_{suffix}"));
    assert_eq!(membership.application, "m.call");
    assert_eq!(membership.call_id, Some(format!("call_{suffix}")));
    assert_eq!(membership.foci_active, Some("focus1".to_string()));
    assert_eq!(membership.foci_preferred, Some(json!({"type": "focus", "priority": 1})));
    assert_eq!(membership.application_data, Some(json!({"audio": true})));
    assert!(membership.is_active);
    assert!(membership.created_ts > 0);
    assert_eq!(membership.updated_ts, membership.created_ts);
    // expires_at should be set to created_ts + 1 hour (in ms)
    assert!(membership.expires_at.is_some());
    let expires_at = membership.expires_at.unwrap();
    assert!(expires_at > membership.created_ts);
    assert!(expires_at <= membership.created_ts + 3600 * 1000 + 1000); // allow 1s clock drift

    cleanup_matrixrtc_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_create_membership_upsert_updates_existing() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_matrixrtc_data(&pool, &suffix).await;

    let storage = MatrixRTCStorage::new(pool.clone());
    let room_id = format!("!room_{suffix}:example.com");
    let session_id = format!("session_{suffix}");
    let user_id = format!("@user_{suffix}:example.com");
    let device_id = format!("device_{suffix}");

    // Create session
    storage
        .create_session(CreateSessionParams {
            room_id: room_id.clone(),
            session_id: session_id.clone(),
            application: "m.call".to_string(),
            call_id: None,
            creator: user_id.clone(),
            config: json!({}),
        })
        .await
        .unwrap();

    // First membership
    let membership1 = storage
        .create_membership(CreateMembershipParams {
            room_id: room_id.clone(),
            session_id: session_id.clone(),
            user_id: user_id.clone(),
            device_id: device_id.clone(),
            membership_id: format!("membership1_{suffix}"),
            application: "m.call".to_string(),
            call_id: Some(format!("call1_{suffix}")),
            foci_active: Some("focus1".to_string()),
            foci_preferred: None,
            application_data: None,
        })
        .await
        .expect("first create_membership");
    let id1 = membership1.id;
    let created_ts1 = membership1.created_ts;

    // Second membership with same keys should UPSERT
    let membership2 = storage
        .create_membership(CreateMembershipParams {
            room_id: room_id.clone(),
            session_id: session_id.clone(),
            user_id: user_id.clone(),
            device_id: device_id.clone(),
            membership_id: format!("membership2_{suffix}"),
            application: "m.call".to_string(),
            call_id: Some(format!("call2_{suffix}")),
            foci_active: Some("focus2".to_string()),
            foci_preferred: Some(json!({"priority": 2})),
            application_data: Some(json!({"video": true})),
        })
        .await
        .expect("upsert create_membership");

    assert_eq!(membership2.id, id1, "upsert should update the same row");
    assert_eq!(membership2.membership_id, format!("membership2_{suffix}"));
    assert_eq!(membership2.foci_active, Some("focus2".to_string()));
    assert_eq!(membership2.foci_preferred, Some(json!({"priority": 2})));
    assert_eq!(membership2.application_data, Some(json!({"video": true})));
    assert!(membership2.is_active);
    assert!(membership2.updated_ts >= created_ts1);

    cleanup_matrixrtc_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_get_memberships_for_session() {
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
            config: json!({}),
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
            membership_id: format!("m1_{suffix}"),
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
            membership_id: format!("m2_{suffix}"),
            application: "m.call".to_string(),
            call_id: None,
            foci_active: None,
            foci_preferred: None,
            application_data: None,
        })
        .await
        .unwrap();

    let memberships = storage
        .get_memberships_for_session(&room_id, &session_id)
        .await
        .expect("get_memberships_for_session should succeed");

    assert_eq!(memberships.len(), 2);
    // ORDER BY created_ts ASC, so alice should come first
    assert_eq!(memberships[0].user_id, format!("@alice_{suffix}:example.com"));
    assert_eq!(memberships[1].user_id, format!("@bob_{suffix}:example.com"));
    assert!(memberships.iter().all(|m| m.is_active));

    cleanup_matrixrtc_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_get_user_membership_found() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_matrixrtc_data(&pool, &suffix).await;

    let storage = MatrixRTCStorage::new(pool.clone());
    let room_id = format!("!room_{suffix}:example.com");
    let session_id = format!("session_{suffix}");
    let user_id = format!("@user_{suffix}:example.com");
    let device_id = format!("device_{suffix}");

    // Create session and membership
    storage
        .create_session(CreateSessionParams {
            room_id: room_id.clone(),
            session_id: session_id.clone(),
            application: "m.call".to_string(),
            call_id: None,
            creator: user_id.clone(),
            config: json!({}),
        })
        .await
        .unwrap();

    storage
        .create_membership(CreateMembershipParams {
            room_id: room_id.clone(),
            session_id: session_id.clone(),
            user_id: user_id.clone(),
            device_id: device_id.clone(),
            membership_id: format!("m_{suffix}"),
            application: "m.call".to_string(),
            call_id: None,
            foci_active: None,
            foci_preferred: None,
            application_data: None,
        })
        .await
        .unwrap();

    let found = storage
        .get_user_membership(&room_id, &session_id, &user_id, &device_id)
        .await
        .expect("get_user_membership query should succeed")
        .expect("membership should be found");

    assert_eq!(found.user_id, user_id);
    assert_eq!(found.device_id, device_id);
    assert_eq!(found.membership_id, format!("m_{suffix}"));

    cleanup_matrixrtc_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_get_user_membership_not_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = MatrixRTCStorage::new(pool.clone());

    let result = storage
        .get_user_membership("!nonexistent:example.com", "no_session", "@fake:example.com", "fake_device")
        .await
        .expect("get_user_membership query should succeed");

    assert!(result.is_none(), "nonexistent membership should return None");
}

#[tokio::test]
async fn test_end_membership() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_matrixrtc_data(&pool, &suffix).await;

    let storage = MatrixRTCStorage::new(pool.clone());
    let room_id = format!("!room_{suffix}:example.com");
    let session_id = format!("session_{suffix}");
    let user_id = format!("@user_{suffix}:example.com");
    let device_id = format!("device_{suffix}");

    // Create session and membership
    storage
        .create_session(CreateSessionParams {
            room_id: room_id.clone(),
            session_id: session_id.clone(),
            application: "m.call".to_string(),
            call_id: None,
            creator: user_id.clone(),
            config: json!({}),
        })
        .await
        .unwrap();

    storage
        .create_membership(CreateMembershipParams {
            room_id: room_id.clone(),
            session_id: session_id.clone(),
            user_id: user_id.clone(),
            device_id: device_id.clone(),
            membership_id: format!("m_{suffix}"),
            application: "m.call".to_string(),
            call_id: None,
            foci_active: None,
            foci_preferred: None,
            application_data: None,
        })
        .await
        .unwrap();

    storage.end_membership(&room_id, &session_id, &user_id, &device_id).await.expect("end_membership should succeed");

    // After ending, should still be found by get_user_membership (no is_active filter),
    // but should be excluded from get_memberships_for_session (filters is_active=true)
    let memberships = storage
        .get_memberships_for_session(&room_id, &session_id)
        .await
        .expect("get_memberships_for_session should succeed");

    assert!(memberships.is_empty(), "ended membership should not appear in get_memberships_for_session");

    cleanup_matrixrtc_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_cleanup_expired_memberships() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_matrixrtc_data(&pool, &suffix).await;

    let storage = MatrixRTCStorage::new(pool.clone());
    let room_id = format!("!room_{suffix}:example.com");
    let session_id = format!("session_{suffix}");
    let user_id = format!("@user_{suffix}:example.com");

    // Create session
    storage
        .create_session(CreateSessionParams {
            room_id: room_id.clone(),
            session_id: session_id.clone(),
            application: "m.call".to_string(),
            call_id: None,
            creator: user_id.clone(),
            config: json!({}),
        })
        .await
        .unwrap();

    // Create a membership normally (expires_at = now + 1hr, which is in future)
    storage
        .create_membership(CreateMembershipParams {
            room_id: room_id.clone(),
            session_id: session_id.clone(),
            user_id: format!("@active_{suffix}:example.com"),
            device_id: format!("device_active_{suffix}"),
            membership_id: format!("m_active_{suffix}"),
            application: "m.call".to_string(),
            call_id: None,
            foci_active: None,
            foci_preferred: None,
            application_data: None,
        })
        .await
        .unwrap();

    // Directly insert a membership with an already-expired expires_at
    let now = current_timestamp_millis();
    let past_expiry = now - 10_000; // 10 seconds in the past
    sqlx::query(
        r#"
        INSERT INTO matrixrtc_memberships
            (room_id, session_id, user_id, device_id, membership_id, application, call_id,
             created_ts, updated_ts, expires_at, foci_active, foci_preferred, application_data, is_active)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, true)
        "#,
    )
    .bind(&room_id)
    .bind(&session_id)
    .bind(format!("@expired_{suffix}:example.com"))
    .bind(format!("device_expired_{suffix}"))
    .bind(format!("m_expired_{suffix}"))
    .bind("m.call")
    .bind::<Option<String>>(None)
    .bind(now)
    .bind(now)
    .bind(past_expiry)
    .bind::<Option<String>>(None)
    .bind::<Option<serde_json::Value>>(None)
    .bind::<Option<serde_json::Value>>(None)
    .execute(&*pool)
    .await
    .expect("direct insert of expired membership should succeed");

    // Call cleanup — the expired membership should be deactivated
    let affected = storage.cleanup_expired_memberships().await.expect("cleanup_expired_memberships should succeed");

    // Exact: per-test schema (see `test_pool`) — the only expired active membership
    // in it is the one inserted above, so no sibling sweep can interfere.
    assert_eq!(affected, 1, "should have cleaned up exactly the 1 expired membership");

    // Only the non-expired membership should remain in get_memberships_for_session
    let remaining = storage
        .get_memberships_for_session(&room_id, &session_id)
        .await
        .expect("get_memberships_for_session should succeed");

    assert_eq!(remaining.len(), 1, "only the non-expired membership should remain");
    assert_eq!(remaining[0].user_id, format!("@active_{suffix}:example.com"));

    cleanup_matrixrtc_data(&pool, &suffix).await;
}
