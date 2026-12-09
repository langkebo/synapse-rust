use super::*;

#[tokio::test]
async fn test_create_event_returns_valid_record() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!evt_create_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$evt_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@sender:example.com";

    // Cleanup from previous runs
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "hello", "msgtype": "m.text"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };

    let event = storage.create_event(params, None).await.expect("create_event should succeed");
    assert_eq!(event.event_id, event_id);
    assert_eq!(event.room_id, room_id);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_event_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!evt_get_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$evt_get_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@getter:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "test"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let found = storage.get_event(&event_id).await.expect("get_event should succeed");
    assert!(found.is_some());
    assert_eq!(found.unwrap().event_id, event_id);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_event_not_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let result = storage.get_event("$nonexistent:example.com").await.expect("get_event should succeed");
    assert!(result.is_none());
}

#[tokio::test]
async fn test_get_room_events_returns_list() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!evt_list_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@lister:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    for i in 0..3 {
        let params = CreateEventParams {
            event_id: format!("$list_{}_{}:example.com", i, uuid::Uuid::new_v4()),
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({"body": format!("msg {}", i)}),
            state_key: None,
            origin_server_ts: current_timestamp_millis(),
            redacts: None,
        };
        storage.create_event(params, None).await.unwrap();
    }

    let events = storage.get_room_events(&room_id, 10).await.expect("get_room_events should succeed");
    assert!(events.len() >= 3);

    let _ = storage.delete_room_events(&room_id).await;
}

// --- Count, Pagination, Delete ---

#[tokio::test]
async fn test_count_room_events() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!evt_count_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@counter:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let before = storage.count_room_events(&room_id).await.expect("count should succeed");

    let params = CreateEventParams {
        event_id: format!("$count_{}:example.com", uuid::Uuid::new_v4()),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "count me"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let after = storage.count_room_events(&room_id).await.expect("count should succeed");
    assert!(after > before);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_room_events_paginated() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!evt_page_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@pager:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let events = storage.get_room_events_paginated(&room_id, None, 5, "b").await.expect("paginated should succeed");
    assert!(events.len() <= 5);

    let _ = storage.delete_room_events(&room_id).await;
}

/// PERF-11: 批量 timeline 查询必须与逐房查询**逐条一致**（顺序、裁剪、水位线过滤），
/// 否则 sliding sync 在「命中批量预取」与「回落逐房」之间会返回不同 timeline。
#[tokio::test]
async fn test_room_events_batch_matches_per_room_queries() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let user_id = "@batch:example.com";
    ensure_test_user(&pool, user_id).await;

    let base = current_timestamp_millis();
    let rooms: Vec<String> = (0..2).map(|i| format!("!evt_batch_{}_{}:example.com", i, uuid::Uuid::new_v4())).collect();
    for (ri, room_id) in rooms.iter().enumerate() {
        ensure_test_room(&pool, room_id).await;
        for i in 0..5i64 {
            let params = CreateEventParams {
                event_id: format!("$batch_{}_{}:example.com", ri, uuid::Uuid::new_v4()),
                room_id: room_id.clone(),
                user_id: user_id.to_string(),
                event_type: "m.room.message".to_string(),
                content: serde_json::json!({ "body": format!("m{i}") }),
                state_key: None,
                origin_server_ts: base + (ri as i64) * 1000 + i,
                redacts: None,
            };
            storage.create_event(params, None).await.expect("seed batch event");
        }
    }

    let spec: Vec<(String, i64)> = rooms.iter().map(|room_id| (room_id.clone(), 3)).collect();

    // 初始语义：每房按 origin_server_ts DESC 取最新 3 条。
    let batch_latest = storage.get_room_events_latest_batch(&spec).await.expect("latest batch");
    for room_id in &rooms {
        let per_room = storage.get_room_events_paginated(room_id, None, 3, "b").await.expect("paginated");
        let expected: Vec<String> = per_room.iter().map(|event| event.event_id.clone()).collect();
        let actual: Vec<String> =
            batch_latest.get(room_id).cloned().unwrap_or_default().iter().map(|event| event.event_id.clone()).collect();
        assert_eq!(actual, expected, "latest batch must match per-room order for {room_id}");
    }

    // 增量语义：水位线之后最新 3 条，升序输出。取第二早事件的 stream_ordering 作为水位线。
    let all_first_room =
        storage.get_room_events_after_stream_ordering(&rooms[0], 0, 10).await.expect("first room events");
    let watermark = all_first_room.get(1).and_then(|event| event.stream_ordering).expect("watermark");
    let batch_incremental =
        storage.get_room_events_after_stream_ordering_batch(&spec, watermark).await.expect("incremental batch");
    for room_id in &rooms {
        let per_room =
            storage.get_room_events_after_stream_ordering(room_id, watermark, 3).await.expect("per-room incremental");
        let expected: Vec<String> = per_room.iter().map(|event| event.event_id.clone()).collect();
        let actual: Vec<String> = batch_incremental
            .get(room_id)
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|event| event.event_id.clone())
            .collect();
        assert_eq!(actual, expected, "incremental batch must match per-room order for {room_id}");
    }

    for room_id in &rooms {
        let _ = storage.delete_room_events(room_id).await;
    }
}

/// ISSUE-03: txn 去重的 DB 持久化 —— 同一 (user, room, txn) 只能记录一次，
/// 缓存失效后仍能查到原始 event_id。
#[tokio::test]
async fn test_record_event_txn_dedups_and_lookups() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!txn_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@txnuser:example.com";

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    // 未知三元组 → None
    let miss = storage.get_event_id_by_txn(user_id, &room_id, "txn-unknown").await.expect("lookup should succeed");
    assert!(miss.is_none());

    // 首次记录成功
    let inserted = storage
        .record_event_txn(user_id, &room_id, "txn-1", "$evt_txn_1:example.com")
        .await
        .expect("record should succeed");
    assert!(inserted, "first record_event_txn must insert");

    // 重复记录 → false（ON CONFLICT DO NOTHING），且不覆盖原 event_id
    let dup = storage
        .record_event_txn(user_id, &room_id, "txn-1", "$evt_txn_1_dup:example.com")
        .await
        .expect("dup record should succeed");
    assert!(!dup, "duplicate record_event_txn must not insert");

    let found = storage.get_event_id_by_txn(user_id, &room_id, "txn-1").await.expect("lookup should succeed");
    assert_eq!(found.as_deref(), Some("$evt_txn_1:example.com"), "lookup must return the original event_id");

    // 不同 room / user / txn 互不影响
    let other_txn = storage
        .record_event_txn(user_id, &room_id, "txn-2", "$evt_txn_2:example.com")
        .await
        .expect("other txn should succeed");
    assert!(other_txn);

    let _ = sqlx::query("DELETE FROM room_event_txn_dedup WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
}

#[tokio::test]
async fn test_delete_room_events() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!evt_del_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@deleter:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: format!("$del_{}:example.com", uuid::Uuid::new_v4()),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "delete me"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    storage.delete_room_events(&room_id).await.expect("delete_room_events should succeed");
    let count = storage.count_room_events(&room_id).await.unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn test_get_room_message_count() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let count =
        storage.get_room_message_count("!any:example.com").await.expect("get_room_message_count should succeed");
    assert!(count >= 0);
}

// --- Ephemeral events, reporting, redaction, signatures ---

#[tokio::test]
async fn test_ephemeral_event_crud() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!eph_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@epher:example.com";

    // Cleanup from previous runs
    let _ = sqlx::query("DELETE FROM room_ephemeral WHERE room_id = $1 AND user_id = $2")
        .bind(&room_id)
        .bind(user_id)
        .execute(&*pool)
        .await;
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    storage
        .add_ephemeral_event(&room_id, user_id, "m.typing", &serde_json::json!({"typing": true}), 1)
        .await
        .expect("add_ephemeral_event should succeed");

    let now = current_timestamp_millis();
    let events = storage.get_ephemeral_events(&room_id, now, 10).await.expect("get_ephemeral_events should succeed");
    assert!(!events.is_empty());

    storage.delete_ephemeral_event(&room_id, "m.typing", user_id).await.expect("delete_ephemeral_event should succeed");

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_report_event() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!report_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$report_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@reporter:example.com";

    // Cleanup from previous runs
    let _ = sqlx::query("DELETE FROM event_reports WHERE event_id = $1").bind(&event_id).execute(&*pool).await;
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "bad content"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    storage
        .report_event(&event_id, &room_id, user_id, user_id, Some("spam"), -50)
        .await
        .expect("report_event should succeed");

    let reports = storage.get_event_report(&event_id).await.expect("get_event_report should succeed");
    assert!(!reports.is_empty());

    // Cleanup: delete reports first (FK constraint with events), then events
    let _ = sqlx::query("DELETE FROM event_reports WHERE event_id = $1").bind(&event_id).execute(&*pool).await;
    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_redact_event_content() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!redact_{}:example.com", suffix);
    let event_id = format!("$redact_{}:example.com", suffix);
    let redaction_event_id = format!("$redact_evt_{}:example.com", suffix);
    let user_id = "@redactor:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "to be redacted"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    // `redacted_by` is a foreign key to events.event_id, so the redaction
    // event itself must exist before we can record who performed the redact.
    let redaction_params = CreateEventParams {
        event_id: redaction_event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.redaction".to_string(),
        content: serde_json::json!({}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: Some(event_id.clone()),
    };
    storage.create_event(redaction_params, None).await.unwrap();

    storage
        .redact_event_content(&event_id, &room_id, Some(&redaction_event_id))
        .await
        .expect("redact_event_content should succeed");

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_save_and_get_event_signatures() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!sig_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$sig_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@signer:example.com";

    // Cleanup from previous runs
    let _ = sqlx::query("DELETE FROM event_signatures WHERE event_id = $1").bind(&event_id).execute(&*pool).await;
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "signed"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let now = current_timestamp_millis();
    storage
        .save_event_signature(&event_id, user_id, "DEVICE1", "sig_data", "ed25519:1", now)
        .await
        .expect("save_event_signature should succeed");

    let sigs = storage.get_event_signatures(&event_id).await.expect("get_event_signatures should succeed");
    assert!(!sigs.is_empty());
    assert_eq!(sigs[0].user_id, user_id);

    // Cleanup: delete signatures first, then events
    let _ = sqlx::query("DELETE FROM event_signatures WHERE event_id = $1").bind(&event_id).execute(&*pool).await;
    let _ = storage.delete_room_events(&room_id).await;
}

// --- Other queries ---

#[tokio::test]
async fn test_find_missing_event_ids() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let input = vec![format!("$missing_{}:example.com", uuid::Uuid::new_v4())];
    let missing = storage.find_missing_event_ids(&input).await.expect("find_missing_event_ids should succeed");
    assert_eq!(missing.len(), 1);
}

#[tokio::test]
async fn test_get_total_message_count() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let count = storage.get_total_message_count().await.expect("get_total_message_count should succeed");
    assert!(count >= 0);
}

#[tokio::test]
async fn test_get_daily_message_count() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let count = storage.get_daily_message_count().await.expect("get_daily_message_count should succeed");
    assert!(count >= 0);
}

#[tokio::test]
async fn test_delete_remote_events_before() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!evt_old_{}:example.com", uuid::Uuid::new_v4());

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;

    // Delete events before a far-future timestamp — should succeed even if 0 rows
    let _deleted = storage
        .delete_remote_events_before(&room_id, current_timestamp_millis() + 86400000, false)
        .await
        .expect("delete_remote_events_before should succeed");

    let _ = storage.delete_room_events(&room_id).await;
}

/// Security regression test (P0): purge history must preserve local events
/// (origin = 'self' or NULL) and only delete remote/federated events.
///
/// Mirrors the Element Synapse v1.156 fix that prevents accidental deletion
/// of locally-originated outbound events during history purge operations.
#[tokio::test]
async fn test_purge_history_preserves_local_events() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!purge_sec_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@purger:example.com";
    let local_event_id = format!("$local_{}:example.com", uuid::Uuid::new_v4());
    let remote_event_id = format!("$remote_{}:remote.example.com", uuid::Uuid::new_v4());

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    // Insert a LOCAL event via create_event (origin = 'self')
    let past_ts = current_timestamp_millis() - 60_000;
    let local_params = CreateEventParams {
        event_id: local_event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "local outbound"}),
        state_key: None,
        origin_server_ts: past_ts,
        redacts: None,
    };
    storage.create_event(local_params, None).await.expect("local event insert should succeed");

    // Insert a REMOTE event via direct SQL (origin = 'remote.example.com')
    sqlx::query(
        r#"INSERT INTO events (event_id, room_id, sender, user_id, event_type, content, state_key, origin_server_ts, is_redacted, origin)
           VALUES ($1, $2, $3, $3, 'm.room.message', $4, NULL, $5, false, 'remote.example.com')"#,
    )
    .bind(&remote_event_id)
    .bind(&room_id)
    .bind(user_id)
    .bind(serde_json::json!({"body": "remote inbound"}))
    .bind(past_ts)
    .execute(&*pool)
    .await
    .expect("remote event insert should succeed");

    // Purge all events before now+1s — both events satisfy the timestamp filter
    let purge_cutoff = current_timestamp_millis() + 1_000;
    let deleted = storage
        .delete_remote_events_before(&room_id, purge_cutoff, false)
        .await
        .expect("delete_remote_events_before should succeed");

    // Exactly one remote event should have been deleted
    assert_eq!(deleted, 1, "purge should delete exactly 1 remote event, got {}", deleted);

    // Local event MUST still exist
    let local_still_exists = storage.get_event(&local_event_id).await.expect("get_event for local should succeed");
    assert!(local_still_exists.is_some(), "LOCAL event must be preserved during purge history (security regression)");

    // Remote event MUST be deleted
    let remote_still_exists = storage.get_event(&remote_event_id).await.expect("get_event for remote should succeed");
    assert!(remote_still_exists.is_none(), "REMOTE event should have been purged");

    let _ = storage.delete_room_events(&room_id).await;
}
