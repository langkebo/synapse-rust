use super::*;

#[tokio::test]
async fn test_get_sender_events_filters() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!sender_{}:example.com", uuid::Uuid::new_v4());
    let user_id = format!("@sender_{}:example.com", uuid::Uuid::new_v4());

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    let params = CreateEventParams {
        event_id: format!("$send_{}:example.com", uuid::Uuid::new_v4()),
        room_id: room_id.clone(),
        user_id: user_id.clone(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "from sender"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let events = storage.get_sender_events(&user_id, 10).await.expect("get_sender_events should succeed");
    assert!(events.iter().all(|e| e.user_id == user_id));

    let _ = storage.delete_room_events(&room_id).await;
}

// --- report score updates ---

#[tokio::test]
async fn test_update_event_report_score_by_id() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!rscore_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$rscore_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@reporter2:example.com";

    let _ = sqlx::query("DELETE FROM event_reports WHERE event_id = $1").bind(&event_id).execute(&*pool).await;
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "report me"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let report_id = storage
        .report_event(&event_id, &room_id, user_id, user_id, Some("bad"), -10)
        .await
        .expect("report_event should succeed");

    storage.update_event_report_score(report_id, -100).await.expect("update_event_report_score should succeed");

    let reports = storage.get_event_report(&event_id).await.unwrap();
    let updated = reports.iter().find(|r| r.id == report_id).expect("report should exist");
    assert_eq!(updated.score, -100);

    let _ = sqlx::query("DELETE FROM event_reports WHERE event_id = $1").bind(&event_id).execute(&*pool).await;
    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_update_event_report_score_by_event() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!rscoreev_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$rscoreev_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@reporter3:example.com";

    let _ = sqlx::query("DELETE FROM event_reports WHERE event_id = $1").bind(&event_id).execute(&*pool).await;
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "report me by event"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    storage.report_event(&event_id, &room_id, user_id, user_id, Some("bad"), 0).await.unwrap();
    storage
        .update_event_report_score_by_event(&event_id, -42)
        .await
        .expect("update_event_report_score_by_event should succeed");

    let reports = storage.get_event_report(&event_id).await.unwrap();
    assert!(reports.iter().all(|r| r.score == -42));

    let _ = sqlx::query("DELETE FROM event_reports WHERE event_id = $1").bind(&event_id).execute(&*pool).await;
    let _ = storage.delete_room_events(&room_id).await;
}

// --- power levels / context / search / latest ---

#[tokio::test]
async fn test_upsert_power_levels_event_insert_and_update() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!pl_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$pl_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@power:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let content = serde_json::json!({"ban": 50, "kick": 50});
    storage
        .upsert_power_levels_event(&event_id, &room_id, user_id, content.clone(), 1_000, user_id)
        .await
        .expect("upsert_power_levels_event insert should succeed");

    // Upsert again to update content.
    let new_content = serde_json::json!({"ban": 75});
    storage
        .upsert_power_levels_event(&event_id, &room_id, user_id, new_content.clone(), 2_000, user_id)
        .await
        .expect("upsert_power_levels_event update should succeed");

    let event = storage.get_event(&event_id).await.unwrap().expect("power_levels event should exist");
    assert_eq!(event.event_type, "m.room.power_levels");
    assert_eq!(event.content, new_content);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_events_before_context() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!ctxb_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@ctxb:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let base = 6_000_000_i64;
    for i in 0..3 {
        let params = CreateEventParams {
            event_id: format!("$ctxb_{}_{}:example.com", i, uuid::Uuid::new_v4()),
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({"body": format!("ctx {i}")}),
            state_key: None,
            origin_server_ts: base + i,
            redacts: None,
        };
        storage.create_event(params, None).await.unwrap();
    }

    let before = storage
        .get_events_before_context(&room_id, base + 2, 10)
        .await
        .expect("get_events_before_context should succeed");
    assert!(!before.is_empty());
    assert!(before.iter().all(|e| e["origin_server_ts"].as_i64().unwrap_or(0) < base + 2));

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_events_after_context() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!ctxa_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@ctxa:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let base = 7_000_000_i64;
    for i in 0..3 {
        let params = CreateEventParams {
            event_id: format!("$ctxa_{}_{}:example.com", i, uuid::Uuid::new_v4()),
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({"body": format!("ctxa {i}")}),
            state_key: None,
            origin_server_ts: base + i,
            redacts: None,
        };
        storage.create_event(params, None).await.unwrap();
    }

    let after =
        storage.get_events_after_context(&room_id, base, 10).await.expect("get_events_after_context should succeed");
    assert!(!after.is_empty());
    assert!(after.iter().all(|e| e["origin_server_ts"].as_i64().unwrap_or(0) > base));

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_search_room_messages_admin_matches() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!adminsearch_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@adminsearch:example.com";
    let needle = format!("uniqueneedle_{}", uuid::Uuid::new_v4());

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: format!("$as_{}:example.com", uuid::Uuid::new_v4()),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": needle.clone()}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let pattern = format!("%{}%", needle.to_lowercase());
    let results = storage
        .search_room_messages_admin(&room_id, &pattern, 10, None, None)
        .await
        .expect("search_room_messages_admin should succeed");
    assert!(!results.is_empty());

    let _ = storage.delete_room_events(&room_id).await;
}

/// `start_date` / `end_date`（管理端 `POST …/rooms/{room_id}/search`）此前被
/// `deny_unknown_fields` 接受却从未参与查询；本测试锁定时间窗真的生效。
#[tokio::test]
async fn test_search_room_messages_admin_date_window() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!adminsearchwin_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@adminsearchwin:example.com";
    let needle = format!("windowneedle_{}", uuid::Uuid::new_v4());

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let base = current_timestamp_millis() - 10_000;
    for offset in [0_i64, 1_000, 2_000] {
        let params = CreateEventParams {
            event_id: format!("$asw_{}_{}:example.com", offset, uuid::Uuid::new_v4()),
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({"body": needle.clone()}),
            state_key: None,
            origin_server_ts: base + offset,
            redacts: None,
        };
        storage.create_event(params, None).await.unwrap();
    }

    let pattern = format!("%{}%", needle.to_lowercase());

    let unbounded =
        storage.search_room_messages_admin(&room_id, &pattern, 10, None, None).await.expect("unbounded search");
    assert_eq!(unbounded.len(), 3, "未传时间窗时必须返回全部命中");

    let windowed = storage
        .search_room_messages_admin(&room_id, &pattern, 10, Some(base + 1_000), Some(base + 2_000))
        .await
        .expect("windowed search");
    assert_eq!(windowed.len(), 2, "start_date / end_date 必须按 origin_server_ts 过滤");

    let before_window = storage
        .search_room_messages_admin(&room_id, &pattern, 10, None, Some(base - 1))
        .await
        .expect("end-only search");
    assert!(before_window.is_empty(), "end_date 早于全部事件时必须过滤掉全部命中");

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_latest_event_ids_in_room() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!latest_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@latest:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let base = 8_000_000_i64;
    let last_id = format!("$last_{}:example.com", uuid::Uuid::new_v4());
    for i in 0..3 {
        let eid = if i == 2 { last_id.clone() } else { format!("$l_{}_{}:example.com", i, uuid::Uuid::new_v4()) };
        let params = CreateEventParams {
            event_id: eid,
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({"body": "latest"}),
            state_key: None,
            origin_server_ts: base + i,
            redacts: None,
        };
        storage.create_event(params, None).await.unwrap();
    }

    let ids =
        storage.get_latest_event_ids_in_room(&room_id, 1).await.expect("get_latest_event_ids_in_room should succeed");
    assert_eq!(ids.len(), 1);
    assert_eq!(ids[0], last_id);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_room_events_paginated_with_filter_no_filter() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!filt_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@filt:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    for i in 0..2 {
        let params = CreateEventParams {
            event_id: format!("$filt_{}_{}:example.com", i, uuid::Uuid::new_v4()),
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({"body": format!("f {i}")}),
            state_key: None,
            origin_server_ts: current_timestamp_millis(),
            redacts: None,
        };
        storage.create_event(params, None).await.unwrap();
    }

    let events = storage
        .get_room_events_paginated_with_filter(&room_id, None, None, 10, None)
        .await
        .expect("get_room_events_paginated_with_filter should succeed");
    assert!(events.len() >= 2);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_room_create_event_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!createev_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$createev_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@creator:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.create".to_string(),
        content: serde_json::json!({"creator": user_id}),
        state_key: Some("".to_string()),
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let found = storage.get_room_create_event(&room_id).await.expect("get_room_create_event should succeed");
    assert!(found.is_some());
    assert_eq!(found.unwrap().event_id, event_id);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_search_room_postgres_messages_matches() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!pgfts_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@pgfts:example.com";
    let term = format!("zxcvunique_{}", uuid::Uuid::new_v4());

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: format!("$pgfts_{}:example.com", uuid::Uuid::new_v4()),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": term.clone()}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let results = storage
        .search_room_postgres_messages(&room_id, &term, 10)
        .await
        .expect("search_room_postgres_messages should succeed");
    assert!(results.iter().any(|e| e.event_type == "m.room.message"));

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_search_joined_room_events_empty_joined() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let results = storage
        .search_joined_room_events(&[], "%anything%", None, None, None, None, None, 10)
        .await
        .expect("search_joined_room_events with empty joined should succeed");
    assert!(results.is_empty());
}

#[tokio::test]
async fn test_search_joined_room_events_matches() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!jrsearch_{}:example.com", uuid::Uuid::new_v4());
    let user_id = format!("@jrsearch_{}:example.com", uuid::Uuid::new_v4());
    let needle = format!("jrneedle_{}", uuid::Uuid::new_v4());

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    let params = CreateEventParams {
        event_id: format!("$jr_{}:example.com", uuid::Uuid::new_v4()),
        room_id: room_id.clone(),
        user_id: user_id.clone(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": needle.clone()}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let pattern = format!("%{}%", needle.to_lowercase());
    let results = storage
        .search_joined_room_events(std::slice::from_ref(&room_id), &pattern, None, None, None, None, None, 10)
        .await
        .expect("search_joined_room_events should succeed");
    assert!(!results.is_empty());

    let _ = storage.delete_room_events(&room_id).await;
}

// --- P1-7: notification count bloat after purge_history ---

/// P1-7 RED test: After `purge_history` deletes the event referenced by
/// `read_markers.event_id`, `get_unread_counts` must NOT bloat.
///
/// Scenario:
/// - e1_local  @ ts=1000  (origin='self', sender=@other) — survives purge
/// - e2_remote @ ts=2000  (origin='remote', sender=@other) — MARKER event, purged
/// - e3_remote @ ts=3000  (origin='remote', sender=@other) — unread, survives purge
/// - Reader @me sets read marker to e2 → e3 is the only unread (count=1)
/// - Purge before ts=2500 → deletes e2_remote (marker). e1_local + e3_remote remain.
/// - Expected: count still 1 (only e3; e1_local was already read before marker e2)
/// - BUG (current): last_read_ts=0 because e2 is gone, so e1_local (ts=1000 > 0)
///   is counted as unread → count=2 (bloat)
#[tokio::test]
async fn test_p1_7_unread_count_not_bloated_after_purge_history() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_storage = crate::room::RoomStorage::new(&pool);

    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!p17_{}:example.com", suffix);
    let reader = format!("@p17me_{}:example.com", suffix);
    let other = format!("@p17other_{}:example.com", suffix);
    let e1_id = format!("$p17_e1_{}:example.com", suffix);
    let e2_id = format!("$p17_e2_{}:remote.example.com", suffix);
    let e3_id = format!("$p17_e3_{}:remote.example.com", suffix);

    // Cleanup
    let _ = sqlx::query("DELETE FROM read_markers WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &reader).await;
    join_room(&pool, &room_id, &reader).await;
    ensure_test_user(&pool, &other).await;

    // e1: LOCAL event from @other (origin='self', survives purge)
    insert_remote_event(&pool, &e1_id, &room_id, &other, 1_000_000, "self").await;
    // e2: REMOTE event from @other (origin='remote', will be purged) — MARKER
    insert_remote_event(&pool, &e2_id, &room_id, &other, 1_000_001, "remote.example.com").await;
    // e3: REMOTE event from @other (origin='remote', after cutoff, survives)
    insert_remote_event(&pool, &e3_id, &room_id, &other, 1_000_002, "remote.example.com").await;

    // Reader @me sets read marker to e2 (read up to e2; e3 is unread)
    room_storage.update_read_marker(&room_id, &reader, &e2_id).await.expect("update_read_marker should succeed");

    // Baseline: only e3 is unread (e1 is before marker e2)
    let baseline =
        storage.get_unread_counts(&room_id, &reader, 0).await.expect("baseline get_unread_counts should succeed");
    assert_eq!(baseline.notification_count, 1, "baseline: only e3 should be unread (e1 is before marker e2)");

    // Purge history before ts=1_000_002 → deletes e2 (ts=1_000_001 < cutoff, origin=remote)
    // e1 survives (origin='self'), e3 survives (ts=1_000_002 is NOT < cutoff)
    let purge_cutoff = 1_000_002;
    let deleted = storage
        .delete_remote_events_before(&room_id, purge_cutoff, false)
        .await
        .expect("delete_remote_events_before should succeed");
    assert_eq!(deleted, 1, "purge should delete exactly 1 remote event (e2, the marker)");

    // Verify e2 is gone and e1/e3 remain
    assert!(storage.get_event(&e2_id).await.unwrap().is_none(), "e2 (marker) should be purged");
    assert!(storage.get_event(&e1_id).await.unwrap().is_some(), "e1 (local) should survive purge");
    assert!(storage.get_event(&e3_id).await.unwrap().is_some(), "e3 (after cutoff) should survive purge");

    // P1-7 assertion: count must still be 1 (only e3), NOT 2 (e1+e3)
    let after_purge =
        storage.get_unread_counts(&room_id, &reader, 0).await.expect("post-purge get_unread_counts should succeed");
    assert_eq!(
        after_purge.notification_count, 1,
        "P1-7: after purge_history deletes the marker event, unread count must NOT bloat. \
         Expected 1 (only e3), got {}. e1_local was already read before marker e2 and must not be recounted.",
        after_purge.notification_count
    );

    // Cleanup
    let _ = sqlx::query("DELETE FROM read_markers WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    let _ = storage.delete_room_events(&room_id).await;
}
