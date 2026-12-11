use super::*;

// --- Session tests ---

#[tokio::test]
async fn test_create_session_returns_valid_record() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_matrixrtc_data(&pool, &suffix).await;

    let storage = MatrixRTCStorage::new(pool.clone());
    let room_id = format!("!room_{suffix}:example.com");
    let session_id = format!("session_{suffix}");

    let params = CreateSessionParams {
        room_id: room_id.clone(),
        session_id: session_id.clone(),
        application: "m.call".to_string(),
        call_id: Some(format!("call_{suffix}")),
        creator: format!("@user_{suffix}:example.com"),
        config: json!({"offer": "sdp", "type": "offer"}),
    };

    let session = storage.create_session(params).await.expect("create_session should succeed");

    assert!(session.id > 0);
    assert_eq!(session.room_id, room_id);
    assert_eq!(session.session_id, session_id);
    assert_eq!(session.application, "m.call");
    assert_eq!(session.call_id, Some(format!("call_{suffix}")));
    assert_eq!(session.creator, format!("@user_{suffix}:example.com"));
    assert!(session.is_active);
    assert!(session.created_ts > 0);
    assert_eq!(session.updated_ts, session.created_ts);

    cleanup_matrixrtc_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_create_session_upsert_updates_existing() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_matrixrtc_data(&pool, &suffix).await;

    let storage = MatrixRTCStorage::new(pool.clone());
    let room_id = format!("!room_{suffix}:example.com");
    let session_id = format!("session_{suffix}");

    // First create
    let params1 = CreateSessionParams {
        room_id: room_id.clone(),
        session_id: session_id.clone(),
        application: "m.call".to_string(),
        call_id: Some(format!("call1_{suffix}")),
        creator: format!("@user_{suffix}:example.com"),
        config: json!({"type": "offer", "sdp": "v1"}),
    };
    let session1 = storage.create_session(params1).await.expect("first create");
    let id1 = session1.id;
    assert_eq!(session1.config, json!({"type": "offer", "sdp": "v1"}));

    // Second create with same room_id + session_id should UPSERT
    let params2 = CreateSessionParams {
        room_id: room_id.clone(),
        session_id: session_id.clone(),
        application: "m.call".to_string(),
        call_id: Some(format!("call2_{suffix}")),
        creator: format!("@user2_{suffix}:example.com"),
        config: json!({"type": "answer", "sdp": "v2"}),
    };
    let session2 = storage.create_session(params2).await.expect("upsert create");

    // Should be same row (same id), but updated config
    assert_eq!(session2.id, id1, "upsert should update the same row");
    assert_eq!(session2.config, json!({"type": "answer", "sdp": "v2"}));
    assert!(session2.is_active);
    assert!(session2.updated_ts >= session2.created_ts);

    cleanup_matrixrtc_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_get_session_found() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_matrixrtc_data(&pool, &suffix).await;

    let storage = MatrixRTCStorage::new(pool.clone());
    let room_id = format!("!room_{suffix}:example.com");
    let session_id = format!("session_{suffix}");

    storage
        .create_session(CreateSessionParams {
            room_id: room_id.clone(),
            session_id: session_id.clone(),
            application: "m.call".to_string(),
            call_id: None,
            creator: format!("@alice_{suffix}:example.com"),
            config: json!({}),
        })
        .await
        .unwrap();

    let found = storage
        .get_session(&room_id, &session_id)
        .await
        .expect("get_session query should succeed")
        .expect("session should be found");

    assert_eq!(found.room_id, room_id);
    assert_eq!(found.session_id, session_id);
    assert!(found.is_active);

    cleanup_matrixrtc_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_get_session_not_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = MatrixRTCStorage::new(pool.clone());

    let result =
        storage.get_session("!nonexistent:example.com", "no_session").await.expect("get_session query should succeed");

    assert!(result.is_none(), "nonexistent session should return None");
}

#[tokio::test]
async fn test_get_active_sessions_for_room() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_matrixrtc_data(&pool, &suffix).await;

    let storage = MatrixRTCStorage::new(pool.clone());
    let room_id = format!("!room_{suffix}:example.com");

    // Create two active sessions
    let session_id1 = format!("session1_{suffix}");
    let session_id2 = format!("session2_{suffix}");

    storage
        .create_session(CreateSessionParams {
            room_id: room_id.clone(),
            session_id: session_id1.clone(),
            application: "m.call".to_string(),
            call_id: Some(format!("call1_{suffix}")),
            creator: format!("@alice_{suffix}:example.com"),
            config: json!({}),
        })
        .await
        .unwrap();

    storage
        .create_session(CreateSessionParams {
            room_id: room_id.clone(),
            session_id: session_id2.clone(),
            application: "m.call".to_string(),
            call_id: Some(format!("call2_{suffix}")),
            creator: format!("@bob_{suffix}:example.com"),
            config: json!({}),
        })
        .await
        .unwrap();

    let sessions =
        storage.get_active_sessions_for_room(&room_id).await.expect("get_active_sessions_for_room should succeed");

    assert_eq!(sessions.len(), 2);
    // Second created should come first (ORDER BY created_ts DESC)
    assert_eq!(sessions[0].session_id, session_id2);
    assert_eq!(sessions[1].session_id, session_id1);
    assert!(sessions.iter().all(|s| s.is_active));

    // End one session and verify it is excluded
    storage.end_session(&room_id, &session_id1).await.expect("end_session should succeed");

    let sessions_after =
        storage.get_active_sessions_for_room(&room_id).await.expect("get_active_sessions_for_room should succeed");

    assert_eq!(sessions_after.len(), 1);
    assert_eq!(sessions_after[0].session_id, session_id2);

    cleanup_matrixrtc_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_end_session() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_matrixrtc_data(&pool, &suffix).await;

    let storage = MatrixRTCStorage::new(pool.clone());
    let room_id = format!("!room_{suffix}:example.com");
    let session_id = format!("session_{suffix}");

    storage
        .create_session(CreateSessionParams {
            room_id: room_id.clone(),
            session_id: session_id.clone(),
            application: "m.call".to_string(),
            call_id: None,
            creator: format!("@alice_{suffix}:example.com"),
            config: json!({}),
        })
        .await
        .unwrap();

    storage.end_session(&room_id, &session_id).await.expect("end_session should succeed");

    // After ending, get_session should return None (filters on is_active=true)
    let result = storage.get_session(&room_id, &session_id).await.expect("get_session query should succeed");

    assert!(result.is_none(), "ended session should not be returned by get_session");

    cleanup_matrixrtc_data(&pool, &suffix).await;
}
