//! state / stats / update queue / unread 通知用例。

use super::*;

// ── set_state / get_state / get_all_state ───────────────────────

#[tokio::test]
async fn test_state_crud_single() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_scs_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;

    let storage = RoomSummaryStorage::new(&pool);
    let content = json!({"creator": "@admin:localhost", "room_version": "1"});

    // Create state
    let state = storage.set_state(&room_id, "m.room.create", "", None, content.clone()).await.unwrap();
    assert_eq!(state.room_id, room_id);
    assert_eq!(state.event_type, "m.room.create");
    assert_eq!(state.state_key, "");
    assert_eq!(state.content, content);

    // Fetch it back
    let fetched = storage.get_state(&room_id, "m.room.create", "").await.unwrap();
    assert!(fetched.is_some());
    assert_eq!(fetched.unwrap().content, content);

    // Fetch nonexistent
    let nonexistent = storage.get_state(&room_id, "m.room.name", "").await.unwrap();
    assert!(nonexistent.is_none());

    cleanup_summary_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_state_upsert_overwrites_existing() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_suo_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;

    let storage = RoomSummaryStorage::new(&pool);

    let s1 =
        storage.set_state(&room_id, "m.room.name", "", Some("$ev1:localhost"), json!({"name": "First"})).await.unwrap();
    assert_eq!(s1.event_id.as_deref(), Some("$ev1:localhost"));
    assert_eq!(s1.content, json!({"name": "First"}));

    // Upsert same type+key with different data
    let s2 = storage
        .set_state(&room_id, "m.room.name", "", Some("$ev2:localhost"), json!({"name": "Second"}))
        .await
        .unwrap();
    assert_eq!(s2.event_id.as_deref(), Some("$ev2:localhost"));
    assert_eq!(s2.content, json!({"name": "Second"}));

    cleanup_summary_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_set_states_batch_inserts_all() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_ssb_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;

    let storage = RoomSummaryStorage::new(&pool);

    let affected = storage
        .set_states_batch(
            &room_id,
            &[
                RoomSummaryStateEntry {
                    event_type: "m.room.create".to_string(),
                    state_key: "".to_string(),
                    event_id: None,
                    content: json!({"creator": "@a:localhost"}),
                },
                RoomSummaryStateEntry {
                    event_type: "m.room.name".to_string(),
                    state_key: "".to_string(),
                    event_id: Some("$ev_n:localhost".to_string()),
                    content: json!({"name": "Batch Room"}),
                },
                RoomSummaryStateEntry {
                    event_type: "m.room.join_rules".to_string(),
                    state_key: "".to_string(),
                    event_id: None,
                    content: json!({"join_rule": "public"}),
                },
            ],
        )
        .await
        .unwrap();
    assert_eq!(affected, 3);

    let all = storage.get_all_state(&room_id).await.unwrap();
    assert_eq!(all.len(), 3);

    // Empty batch
    let zero = storage.set_states_batch(&room_id, &[]).await.unwrap();
    assert_eq!(zero, 0);

    cleanup_summary_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_get_all_state_returns_all_entries() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_gas_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;

    let storage = RoomSummaryStorage::new(&pool);
    storage
        .set_states_batch(
            &room_id,
            &[
                RoomSummaryStateEntry {
                    event_type: "m.room.create".to_string(),
                    state_key: "".to_string(),
                    event_id: None,
                    content: json!({}),
                },
                RoomSummaryStateEntry {
                    event_type: "m.room.member".to_string(),
                    state_key: "@alice:localhost".to_string(),
                    event_id: None,
                    content: json!({"membership": "join"}),
                },
            ],
        )
        .await
        .unwrap();

    let all = storage.get_all_state(&room_id).await.unwrap();
    assert_eq!(all.len(), 2);

    // Verify types
    let types: Vec<&str> = all.iter().map(|s| s.event_type.as_str()).collect();
    assert!(types.contains(&"m.room.create"));
    assert!(types.contains(&"m.room.member"));

    cleanup_summary_data(&pool, &suffix).await;
}

// ── get_stats / update_stats ────────────────────────────────────

#[tokio::test]
async fn test_stats_crud() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_st_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;

    let storage = RoomSummaryStorage::new(&pool);

    // Initially no stats
    let initial = storage.get_stats(&room_id).await.unwrap();
    assert!(initial.is_none());

    // Insert stats
    let stats = storage.update_stats(&room_id, 100, 20, 80, 5, 1048576).await.unwrap();
    assert_eq!(stats.total_events, 100);
    assert_eq!(stats.total_state_events, 20);
    assert_eq!(stats.total_messages, 80);
    assert_eq!(stats.total_media, 5);
    assert_eq!(stats.storage_size, 1048576);

    // Fetch back
    let fetched = storage.get_stats(&room_id).await.unwrap().unwrap();
    assert_eq!(fetched.total_events, 100);

    // Update — upsert
    let updated = storage.update_stats(&room_id, 200, 40, 160, 10, 2097152).await.unwrap();
    assert_eq!(updated.total_events, 200);
    assert_eq!(updated.storage_size, 2097152);

    cleanup_summary_data(&pool, &suffix).await;
}

// ── queue_update / get_pending_updates / mark_processed / mark_failed ─

#[tokio::test]
async fn test_queue_lifecycle() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_ql_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;

    let storage = RoomSummaryStorage::new(&pool);

    // Queue some updates
    storage.queue_update(&room_id, "$ev1", "m.room.message", None, 10).await.unwrap();
    storage.queue_update(&room_id, "$ev2", "m.room.member", Some("@alice:localhost"), 5).await.unwrap();
    storage.queue_update(&room_id, "$ev3", "m.room.name", Some(""), 1).await.unwrap();

    // Get pending (ordered by priority DESC) — may contain entries from other tests
    let pending = storage.get_pending_updates(100).await.unwrap();
    let ours_before: Vec<_> = pending.iter().filter(|p| p.room_id == room_id).collect();
    assert_eq!(ours_before.len(), 3, "should have 3 pending updates for our room");
    // Highest priority first
    assert_eq!(ours_before[0].event_id, "$ev1");
    assert_eq!(ours_before[0].priority, 10);
    assert_eq!(ours_before[1].event_id, "$ev2");
    assert_eq!(ours_before[2].event_id, "$ev3");

    // Respect limit — count of our items in limited result
    let limited = storage.get_pending_updates(1).await.unwrap();
    let ours_limited: Vec<_> = limited.iter().filter(|p| p.room_id == room_id).collect();
    // May be 0 or 1 depending on whether higher-priority items from other tests exist
    assert!(ours_limited.len() <= 1);

    // Mark one of ours as processed
    let target = ours_before[0];
    storage.mark_update_processed(target.id).await.unwrap();
    let after = storage.get_pending_updates(100).await.unwrap();
    let ours_after: Vec<_> = after.iter().filter(|p| p.room_id == room_id).collect();
    assert_eq!(ours_after.len(), 2, "should have 2 pending after marking one processed");

    // Mark another of ours as failed
    storage.mark_update_failed(ours_after[0].id, "test error").await.unwrap();

    cleanup_summary_data(&pool, &suffix).await;
}

// ── unread notifications ────────────────────────────────────────

#[tokio::test]
async fn test_unread_notifications_increment_and_clear() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_un_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;

    let storage = RoomSummaryStorage::new(&pool);
    storage
        .create_summary(CreateRoomSummaryRequest {
            room_id: room_id.clone(),
            room_type: None,
            name: None,
            topic: None,
            avatar_url: None,
            canonical_alias: None,
            join_rule: None,
            history_visibility: None,
            guest_access: None,
            is_direct: None,
            is_space: None,
        })
        .await
        .unwrap();

    // Increment regular
    storage.increment_unread_notifications(&room_id, false).await.unwrap();
    let s = storage.get_summary(&room_id).await.unwrap().unwrap();
    assert_eq!(s.unread_notifications, 1);
    assert_eq!(s.unread_highlight, 0);

    // Increment highlight
    storage.increment_unread_notifications(&room_id, true).await.unwrap();
    let s = storage.get_summary(&room_id).await.unwrap().unwrap();
    assert_eq!(s.unread_notifications, 2);
    assert_eq!(s.unread_highlight, 1);

    // Clear
    storage.clear_unread_notifications(&room_id).await.unwrap();
    let s = storage.get_summary(&room_id).await.unwrap().unwrap();
    assert_eq!(s.unread_notifications, 0);
    assert_eq!(s.unread_highlight, 0);

    cleanup_summary_data(&pool, &suffix).await;
}
