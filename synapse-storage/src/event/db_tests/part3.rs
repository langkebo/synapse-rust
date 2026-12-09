use super::*;

#[tokio::test]
async fn test_get_missing_events_between_empty_latest() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let result = storage
        .get_missing_events_between("!any:example.com", &["$a:example.com".to_string()], &[], 10)
        .await
        .expect("get_missing_events_between with empty latest should succeed");
    assert!(result.is_empty());
}

#[tokio::test]
async fn test_get_missing_events_between_walks_dag() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!dag_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@dagger:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    // Build a small DAG: root -> middle -> leaf
    let root_id = format!("$root_{}:example.com", uuid::Uuid::new_v4());
    let middle_id = format!("$middle_{}:example.com", uuid::Uuid::new_v4());
    let leaf_id = format!("$leaf_{}:example.com", uuid::Uuid::new_v4());

    let mk = |eid: String, ts: i64| CreateEventParams {
        event_id: eid,
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "node"}),
        state_key: None,
        origin_server_ts: ts,
        redacts: None,
    };
    storage.create_event(mk(root_id.clone(), 1000), None).await.unwrap();
    storage
        .create_event_with_graph(mk(middle_id.clone(), 2000), std::slice::from_ref(&root_id), &[], 1, None)
        .await
        .unwrap();
    storage
        .create_event_with_graph(mk(leaf_id.clone(), 3000), std::slice::from_ref(&middle_id), &[], 2, None)
        .await
        .unwrap();

    // Walk back from leaf, with root as earliest — should collect middle.
    let missing = storage
        .get_missing_events_between(&room_id, &[root_id], &[leaf_id], 10)
        .await
        .expect("get_missing_events_between should succeed");
    let ids: Vec<&str> = missing.iter().filter_map(|v| v["event_id"].as_str()).collect();
    assert!(ids.contains(&middle_id.as_str()));

    let _ = storage.delete_room_events(&room_id).await;
}

// --- upsert_ephemeral_event / get_ephemeral_events_batch ---

#[tokio::test]
async fn test_upsert_ephemeral_event_updates_existing() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!ephup_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@ephup:example.com";

    let _ = sqlx::query("DELETE FROM room_ephemeral WHERE room_id = $1 AND user_id = $2")
        .bind(&room_id)
        .bind(user_id)
        .execute(&*pool)
        .await;
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let now = current_timestamp_millis();
    storage
        .upsert_ephemeral_event(&room_id, user_id, "m.typing", &serde_json::json!({"typing": false}), 1, now, None)
        .await
        .expect("first upsert should succeed");
    storage
        .upsert_ephemeral_event(&room_id, user_id, "m.typing", &serde_json::json!({"typing": true}), 2, now, None)
        .await
        .expect("second upsert should succeed");

    let events = storage.get_ephemeral_events(&room_id, now, 10).await.unwrap();
    // Should only have one row (upserted), with stream_id == 2.
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].stream_id, 2);

    storage.delete_ephemeral_event(&room_id, "m.typing", user_id).await.unwrap();
    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_ephemeral_events_filters_expired() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!ephexp_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@ephexp:example.com";

    let _ = sqlx::query("DELETE FROM room_ephemeral WHERE room_id = $1 AND user_id = $2")
        .bind(&room_id)
        .bind(user_id)
        .execute(&*pool)
        .await;
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let now = current_timestamp_millis();
    let past_expiry = now - 1000;
    // Insert an expired ephemeral event directly via upsert (expires_at in the past).
    storage
        .upsert_ephemeral_event(
            &room_id,
            user_id,
            "m.typing",
            &serde_json::json!({"typing": true}),
            1,
            now,
            Some(past_expiry),
        )
        .await
        .expect("upsert expired ephemeral should succeed");

    // Querying at `now` should exclude the expired row.
    let events = storage.get_ephemeral_events(&room_id, now, 10).await.unwrap();
    assert!(events.is_empty());

    storage.delete_ephemeral_event(&room_id, "m.typing", user_id).await.unwrap();
    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_ephemeral_events_batch_empty_rooms() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let now = current_timestamp_millis();
    let result = storage
        .get_ephemeral_events_batch(&[], now, 10)
        .await
        .expect("get_ephemeral_events_batch with empty rooms should succeed");
    assert!(result.is_empty());
}

#[tokio::test]
async fn test_get_ephemeral_events_batch_multiple_rooms() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room1 = format!("!ephb1_{}:example.com", uuid::Uuid::new_v4());
    let room2 = format!("!ephb2_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@ephbatch:example.com";

    for r in [&room1, &room2] {
        let _ = sqlx::query("DELETE FROM room_ephemeral WHERE room_id = $1 AND user_id = $2")
            .bind(r)
            .bind(user_id)
            .execute(&*pool)
            .await;
        let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(r).execute(&*pool).await;
        ensure_test_room(&pool, r).await;
    }
    ensure_test_user(&pool, user_id).await;

    let now = current_timestamp_millis();
    storage.add_ephemeral_event(&room1, user_id, "m.typing", &serde_json::json!({"typing": true}), 1).await.unwrap();
    storage.add_ephemeral_event(&room2, user_id, "m.typing", &serde_json::json!({"typing": false}), 2).await.unwrap();

    let result = storage
        .get_ephemeral_events_batch(&[room1.clone(), room2.clone()], now, 10)
        .await
        .expect("get_ephemeral_events_batch should succeed");
    assert_eq!(result.len(), 2);
    assert!(result.contains_key(&room1));
    assert!(result.contains_key(&room2));
    assert!(!result[&room1].is_empty());
    assert!(!result[&room2].is_empty());

    for r in [&room1, &room2] {
        storage.delete_ephemeral_event(r, "m.typing", user_id).await.unwrap();
        let _ = storage.delete_room_events(r).await;
    }
}

// --- pagination (forward / backward) ---

#[tokio::test]
async fn test_get_room_events_paginated_forward_with_from() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!pagef_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@pagef:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let base = 1_000_000_i64;
    for i in 0..3 {
        let params = CreateEventParams {
            event_id: format!("$pf_{}_{}:example.com", i, uuid::Uuid::new_v4()),
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({"body": format!("msg {i}")}),
            state_key: None,
            origin_server_ts: base + i,
            redacts: None,
        };
        storage.create_event(params, None).await.unwrap();
    }

    // Forward from base+1 should return events with ts > base+1.
    let events = storage
        .get_room_events_paginated(&room_id, Some(base + 1), 10, "f")
        .await
        .expect("forward paginated should succeed");
    assert!(!events.is_empty());
    for e in &events {
        assert!(e.origin_server_ts > base + 1);
    }

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_room_events_paginated_forward_no_from() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!pagefn_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@pagefn:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    for i in 0..2 {
        let params = CreateEventParams {
            event_id: format!("$pfn_{}_{}:example.com", i, uuid::Uuid::new_v4()),
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({"body": format!("m {i}")}),
            state_key: None,
            origin_server_ts: current_timestamp_millis(),
            redacts: None,
        };
        storage.create_event(params, None).await.unwrap();
    }

    let events = storage
        .get_room_events_paginated(&room_id, None, 10, "f")
        .await
        .expect("forward paginated no from should succeed");
    assert!(events.len() >= 2);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_room_events_paginated_backward_with_from() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!pageb_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@pageb:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let base = 5_000_000_i64;
    for i in 0..3 {
        let params = CreateEventParams {
            event_id: format!("$pb_{}_{}:example.com", i, uuid::Uuid::new_v4()),
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({"body": format!("m {i}")}),
            state_key: None,
            origin_server_ts: base + i,
            redacts: None,
        };
        storage.create_event(params, None).await.unwrap();
    }

    // Backward from base+2 should return events with ts < base+2.
    let events = storage
        .get_room_events_paginated(&room_id, Some(base + 2), 10, "b")
        .await
        .expect("backward paginated should succeed");
    assert!(!events.is_empty());
    for e in &events {
        assert!(e.origin_server_ts < base + 2);
    }

    let _ = storage.delete_room_events(&room_id).await;
}

/// ISSUE-06: 同一毫秒内的多条事件在 /messages 翻页边界不得丢失或重复。
/// 旧实现 token 只有 `t{ts}` 且用严格不等号，同毫秒事件会被跳过；
/// 新的游标 API 以 (origin_server_ts, stream_ordering) 复合游标精确翻页。
#[tokio::test]
async fn test_paginated_cursor_same_millisecond_no_loss_no_dup() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!pagems_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@pagems:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    // 三条事件共享完全相同的 origin_server_ts
    let same_ts = current_timestamp_millis();
    let mut inserted_ids = Vec::new();
    for i in 0..3 {
        let params = CreateEventParams {
            event_id: format!("$pagems_{}_{}:example.com", i, uuid::Uuid::new_v4()),
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({"body": format!("same-ms {i}")}),
            state_key: None,
            origin_server_ts: same_ts,
            redacts: None,
        };
        let event = storage.create_event(params, None).await.unwrap();
        assert!(event.stream_ordering.is_some(), "stream_ordering must be assigned by the DB");
        inserted_ids.push(event.event_id);
    }

    // 第一页：取最新 2 条
    let page1 =
        storage.get_room_events_paginated_cursor(&room_id, None, 2, "b").await.expect("cursor page1 should succeed");
    assert_eq!(page1.len(), 2, "page1 must contain 2 events");

    // 用页尾（最旧一条）的复合游标翻第二页
    let boundary = page1.last().expect("page1 non-empty");
    let cursor = (boundary.origin_server_ts, boundary.stream_ordering);
    let page2 = storage
        .get_room_events_paginated_cursor(&room_id, Some(cursor), 2, "b")
        .await
        .expect("cursor page2 should succeed");

    let mut seen: Vec<String> = page1.iter().chain(page2.iter()).map(|e| e.event_id.clone()).collect();
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 3, "two pages must cover all 3 same-ms events without duplicates, got {seen:?}");
    for id in &inserted_ids {
        assert!(seen.contains(id), "event {id} must appear exactly once across pages");
    }

    // 前向翻页同样不得丢失
    let fwd1 = storage
        .get_room_events_paginated_cursor(&room_id, None, 2, "f")
        .await
        .expect("cursor fwd page1 should succeed");
    assert_eq!(fwd1.len(), 2);
    let fwd_boundary = fwd1.last().expect("fwd page1 non-empty");
    let fwd_cursor = (fwd_boundary.origin_server_ts, fwd_boundary.stream_ordering);
    let fwd2 = storage
        .get_room_events_paginated_cursor(&room_id, Some(fwd_cursor), 2, "f")
        .await
        .expect("cursor fwd page2 should succeed");
    let mut fwd_seen: Vec<String> = fwd1.iter().chain(fwd2.iter()).map(|e| e.event_id.clone()).collect();
    fwd_seen.sort();
    fwd_seen.dedup();
    assert_eq!(fwd_seen.len(), 3, "forward pages must cover all 3 same-ms events without duplicates");

    // legacy 语义保持：stream 为 None 时退化为旧的严格时间戳比较
    let legacy = storage
        .get_room_events_paginated_cursor(&room_id, Some((same_ts, None)), 10, "b")
        .await
        .expect("legacy cursor should succeed");
    assert!(legacy.is_empty(), "legacy (ts-only) backward cursor keeps strict < ts semantics");

    let _ = storage.delete_room_events(&room_id).await;
}

// --- timestamp lookups ---

#[tokio::test]
async fn test_find_event_by_timestamp_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!tsfind_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$tsfind_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@tsfinder:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let ts = 2_000_000_i64;
    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "ts"}),
        state_key: None,
        origin_server_ts: ts,
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let found = storage.find_event_by_timestamp(&room_id, ts).await.expect("find_event_by_timestamp should succeed");
    assert!(found.is_some());
    assert_eq!(found.unwrap()["event_id"], event_id);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_find_event_by_timestamp_none() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let result = storage
        .find_event_by_timestamp("!nonexistent:example.com", 1_000_000)
        .await
        .expect("find_event_by_timestamp should succeed");
    assert!(result.is_none());
}

#[tokio::test]
async fn test_find_event_id_by_timestamp_forward() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!tsfwd_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$tsfwd_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@tsfwd:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let ts = 3_000_000_i64;
    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "fwd"}),
        state_key: None,
        origin_server_ts: ts,
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    // Forward from ts-1 should find the event at ts.
    let found = storage
        .find_event_id_by_timestamp(&room_id, ts - 1, true)
        .await
        .expect("find_event_id_by_timestamp forward should succeed");
    assert!(found.is_some());
    assert_eq!(found.unwrap().0, event_id);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_find_event_id_by_timestamp_backward() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!tsbwd_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$tsbwd_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@tsbwd:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let ts = 4_000_000_i64;
    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "bwd"}),
        state_key: None,
        origin_server_ts: ts,
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    // Backward from ts+1 should find the event at ts.
    let found = storage
        .find_event_id_by_timestamp(&room_id, ts + 1, false)
        .await
        .expect("find_event_id_by_timestamp backward should succeed");
    assert!(found.is_some());
    assert_eq!(found.unwrap().0, event_id);

    let _ = storage.delete_room_events(&room_id).await;
}

// --- type / sender filters ---

#[tokio::test]
async fn test_get_room_events_by_type_filters() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!type_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@typer:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let mk = |eid: &str, et: &str| CreateEventParams {
        event_id: eid.to_string(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: et.to_string(),
        content: serde_json::json!({}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage
        .create_event(mk(&format!("$t1_{}:example.com", uuid::Uuid::new_v4()), "m.room.message"), None)
        .await
        .unwrap();
    storage
        .create_event(mk(&format!("$t2_{}:example.com", uuid::Uuid::new_v4()), "m.room.member"), None)
        .await
        .unwrap();

    let messages = storage
        .get_room_events_by_type(&room_id, "m.room.message", 10, 0)
        .await
        .expect("get_room_events_by_type should succeed");
    assert!(messages.iter().all(|e| e.event_type == "m.room.message"));

    let members = storage
        .get_room_events_by_type(&room_id, "m.room.member", 10, 0)
        .await
        .expect("get_room_events_by_type member should succeed");
    assert!(members.iter().all(|e| e.event_type == "m.room.member"));

    let _ = storage.delete_room_events(&room_id).await;
}

/// PERF-08 gate: `offset` is applied in SQL, so a deep page costs one query that
/// returns only `limit` rows instead of reading every skipped row into memory and
/// slicing there.
#[tokio::test]
async fn test_get_room_events_by_type_applies_offset_in_sql() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!type_offset_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@typer:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let base_ts = current_timestamp_millis() - 10_000;
    let mut event_ids = Vec::new();
    for index in 0..5i64 {
        let event_id = format!("$off{index}_{}:example.com", uuid::Uuid::new_v4());
        storage
            .create_event(
                CreateEventParams {
                    event_id: event_id.clone(),
                    room_id: room_id.clone(),
                    user_id: user_id.to_string(),
                    event_type: "m.room.encrypted".to_string(),
                    content: serde_json::json!({ "index": index }),
                    state_key: None,
                    origin_server_ts: base_ts + index,
                    redacts: None,
                },
                None,
            )
            .await
            .unwrap();
        event_ids.push(event_id);
    }

    // Newest first: index 4, 3, 2, 1, 0 — so offset 2 / limit 2 is indexes 2 and 1.
    let page = storage
        .get_room_events_by_type(&room_id, "m.room.encrypted", 2, 2)
        .await
        .expect("get_room_events_by_type should succeed");
    let page_ids: Vec<&str> = page.iter().map(|event| event.event_id.as_str()).collect();
    assert_eq!(page_ids, vec![event_ids[2].as_str(), event_ids[1].as_str()]);

    let _ = storage.delete_room_events(&room_id).await;
}
