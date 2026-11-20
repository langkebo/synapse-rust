//! InMemoryRoomStore / InMemoryEventStore / EventReader 状态事件查询用例。

use super::*;

// ── InMemoryRoomStore tests ──────────────────────────────────────

#[tokio::test]
async fn room_create_and_get() {
    let store = InMemoryRoomStore::new();
    store.create_room("!r:example.com", "@alice:example.com", "invite", "1", true).await.unwrap();
    let room = store.get_room("!r:example.com").await.unwrap().unwrap();
    assert_eq!(room.room_id, "!r:example.com");
    assert_eq!(room.creator_user_id.as_deref(), Some("@alice:example.com"));
    assert!(room.is_public);
}

#[tokio::test]
async fn room_not_found_returns_none() {
    let store = InMemoryRoomStore::new();
    assert!(store.get_room("!nonexistent:example.com").await.unwrap().is_none());
}

#[tokio::test]
async fn room_batch_fetch_filters_missing() {
    let store = InMemoryRoomStore::new();
    store.create_room("!a:example.com", "@u:example.com", "invite", "1", false).await.unwrap();
    let rooms = store.get_rooms_batch(&["!a:example.com".into(), "!b:example.com".into()]).await.unwrap();
    assert_eq!(rooms.len(), 1);
}

#[tokio::test]
async fn room_alias_round_trip() {
    let store = InMemoryRoomStore::new();
    store.create_room("!r:example.com", "@u:example.com", "invite", "1", false).await.unwrap();
    store.set_room_alias("!r:example.com", "#alias:example.com", "@u:example.com").await.unwrap();
    let room_id = store.get_room_by_alias("#alias:example.com").await.unwrap();
    assert_eq!(room_id.as_deref(), Some("!r:example.com"));
}

// ── InMemoryEventStore tests ─────────────────────────────────────

#[tokio::test]
async fn event_create_and_get() {
    let store = InMemoryEventStore::new();
    let params = crate::event::CreateEventParams {
        event_id: "$ev1:example.com".into(),
        room_id: "!r:example.com".into(),
        user_id: "@alice:example.com".into(),
        event_type: "m.room.message".into(),
        content: serde_json::json!({"body": "hello"}),
        state_key: None,
        origin_server_ts: 1_700_000_000_000,
        redacts: None,
    };
    let event = store.create_event(params).await.unwrap();
    assert_eq!(event.event_id, "$ev1:example.com");
    assert_eq!(event.event_type, "m.room.message");
}

#[tokio::test]
async fn event_find_missing_ids() {
    let store = InMemoryEventStore::new();
    let params = crate::event::CreateEventParams {
        event_id: "$ev1:example.com".into(),
        room_id: "!r:example.com".into(),
        user_id: "@alice:example.com".into(),
        event_type: "m.room.message".into(),
        content: serde_json::json!({}),
        state_key: None,
        origin_server_ts: 1_700_000_000_000,
        redacts: None,
    };
    store.create_event(params).await.unwrap();
    let missing = store.find_missing_event_ids(&["$ev1:example.com".into(), "$ev2:example.com".into()]).await.unwrap();
    assert_eq!(missing, vec!["$ev2:example.com"]);
}

#[tokio::test]
async fn event_redact_content_replaces_with_empty_json() {
    let store = InMemoryEventStore::new();
    let params = crate::event::CreateEventParams {
        event_id: "$ev1:example.com".into(),
        room_id: "!r:example.com".into(),
        user_id: "@alice:example.com".into(),
        event_type: "m.room.message".into(),
        content: serde_json::json!({"body": "secret"}),
        state_key: None,
        origin_server_ts: 1_700_000_000_000,
        redacts: None,
    };
    store.create_event(params).await.unwrap();
    store.redact_event_content("$ev1:example.com", "!r:example.com", None).await.unwrap();
    let redacted = store.get_event("$ev1:example.com").await.unwrap().unwrap();
    assert_eq!(redacted.content, serde_json::json!({}));
}

// ── S14: 增量 timeline 水位线（EventReader stream-ordering API）──────────
//
// 增量 sliding sync 的 timeline 只允许下发 stream_ordering 大于上一轮
// 水位线的事件，否则客户端每次增量同步都会重复收到已收事件（SS-10）。

fn make_stream_event(event_id: &str, room_id: &str, stream_ordering: i64) -> crate::event::RoomEvent {
    crate::event::RoomEvent {
        event_id: event_id.into(),
        room_id: room_id.into(),
        user_id: "@alice:example.com".into(),
        event_type: "m.room.message".into(),
        content: serde_json::json!({"body": event_id}),
        state_key: None,
        depth: 0,
        origin_server_ts: 1_700_000_000_000 + stream_ordering,
        processed_ts: 1_700_000_000_000 + stream_ordering,
        not_before: 0,
        status: None,
        origin: "self".into(),
        stream_ordering: Some(stream_ordering),
        redacts: None,
        unsigned: None,
    }
}

#[tokio::test]
async fn get_room_events_after_stream_ordering_returns_only_newer_events_asc() {
    use crate::event::reader::EventReader;
    let store = InMemoryEventStore::new();
    store
        .seed_events(vec![
            make_stream_event("$e1", "!r:example.com", 10),
            make_stream_event("$e2", "!r:example.com", 20),
            make_stream_event("$e3", "!r:example.com", 30),
        ])
        .await;

    let events = store.get_room_events_after_stream_ordering("!r:example.com", 10, 100).await.unwrap();
    let ids: Vec<&str> = events.iter().map(|e| e.event_id.as_str()).collect();
    assert_eq!(ids, vec!["$e2", "$e3"], "水位线之后的事件按 stream_ordering 升序返回");

    // 水位线等于最大 stream_ordering 时不得返回任何事件（增量无新消息 → 空 timeline）
    let none = store.get_room_events_after_stream_ordering("!r:example.com", 30, 100).await.unwrap();
    assert!(none.is_empty(), "无新事件时增量 timeline 必须为空");
}

#[tokio::test]
async fn get_room_events_after_stream_ordering_limit_keeps_newest() {
    use crate::event::reader::EventReader;
    let store = InMemoryEventStore::new();
    store
        .seed_events(vec![
            make_stream_event("$e1", "!r:example.com", 10),
            make_stream_event("$e2", "!r:example.com", 20),
            make_stream_event("$e3", "!r:example.com", 30),
        ])
        .await;

    // 超过 limit 时保留最新的 N 条（客户端要的是最新消息，缺口由 prev_batch 回翻）
    let events = store.get_room_events_after_stream_ordering("!r:example.com", 0, 2).await.unwrap();
    let ids: Vec<&str> = events.iter().map(|e| e.event_id.as_str()).collect();
    assert_eq!(ids, vec!["$e2", "$e3"], "超限时必须保留最新 N 条而非最旧 N 条");
}

#[tokio::test]
async fn get_max_stream_ordering_returns_max_or_zero() {
    use crate::event::reader::EventReader;
    let store = InMemoryEventStore::new();
    assert_eq!(store.get_max_stream_ordering().await.unwrap(), 0, "空存储返回 0");

    store
        .seed_events(vec![
            make_stream_event("$e1", "!r:example.com", 10),
            make_stream_event("$e3", "!r:example.com", 30),
        ])
        .await;
    assert_eq!(store.get_max_stream_ordering().await.unwrap(), 30);
}

// ── EventReader state event tests ────────────────────────────────

#[tokio::test]
async fn get_state_event_returns_matching_state_event() {
    let store = InMemoryEventStore::new();
    let params = crate::event::CreateEventParams {
        event_id: "$s1:example.com".into(),
        room_id: "!r:example.com".into(),
        user_id: "@alice:example.com".into(),
        event_type: "m.room.name".into(),
        content: serde_json::json!({"name": "Test Room"}),
        state_key: Some("".into()),
        origin_server_ts: 1_700_000_001_000,
        redacts: None,
    };
    store.create_event(params).await.unwrap();

    // Also create a non-state event (no state_key) — should be ignored.
    let non_state = crate::event::CreateEventParams {
        event_id: "$m1:example.com".into(),
        room_id: "!r:example.com".into(),
        user_id: "@alice:example.com".into(),
        event_type: "m.room.message".into(),
        content: serde_json::json!({"body": "hi"}),
        state_key: None,
        origin_server_ts: 1_700_000_002_000,
        redacts: None,
    };
    store.create_event(non_state).await.unwrap();

    let result = store.get_state_event("!r:example.com", "m.room.name", "").await.unwrap();
    assert!(result.is_some(), "should return state event for matching type+key");
    let ev = result.unwrap();
    assert_eq!(ev.event_id, "$s1:example.com");
    assert_eq!(ev.room_id, "!r:example.com");
    assert_eq!(ev.sender, "@alice:example.com");
    assert_eq!(ev.event_type.as_deref(), Some("m.room.name"));
}

#[tokio::test]
async fn get_state_event_returns_none_for_missing_state_key() {
    let store = InMemoryEventStore::new();
    let result = store.get_state_event("!r:example.com", "m.room.name", "").await.unwrap();
    assert!(result.is_none(), "should return None when no matching state event");
}

#[tokio::test]
async fn get_state_event_returns_none_for_non_matching_room() {
    let store = InMemoryEventStore::new();
    let params = crate::event::CreateEventParams {
        event_id: "$s1:example.com".into(),
        room_id: "!room_a:example.com".into(),
        user_id: "@alice:example.com".into(),
        event_type: "m.room.name".into(),
        content: serde_json::json!({"name": "A"}),
        state_key: Some("".into()),
        origin_server_ts: 1_700_000_000_000,
        redacts: None,
    };
    store.create_event(params).await.unwrap();

    let result = store.get_state_event("!room_b:example.com", "m.room.name", "").await.unwrap();
    assert!(result.is_none(), "should return None for different room");
}

// ── get_state_events_by_type tests ──────────────────────────────

#[tokio::test]
async fn get_state_events_by_type_returns_only_matching_type() {
    let store = InMemoryEventStore::new();
    // m.room.name state events (2 different state_keys)
    store
        .create_event(crate::event::CreateEventParams {
            event_id: "$n1:example.com".into(),
            room_id: "!r:example.com".into(),
            user_id: "@alice:example.com".into(),
            event_type: "m.room.name".into(),
            content: serde_json::json!({"name": "First"}),
            state_key: Some("".into()),
            origin_server_ts: 1_700_000_001_000,
            redacts: None,
        })
        .await
        .unwrap();
    store
        .create_event(crate::event::CreateEventParams {
            event_id: "$n2:example.com".into(),
            room_id: "!r:example.com".into(),
            user_id: "@alice:example.com".into(),
            event_type: "m.room.name".into(),
            content: serde_json::json!({"name": "Second"}),
            state_key: Some("alt".into()),
            origin_server_ts: 1_700_000_002_000,
            redacts: None,
        })
        .await
        .unwrap();
    // m.room.topic state event (different type, should be excluded)
    store
        .create_event(crate::event::CreateEventParams {
            event_id: "$t1:example.com".into(),
            room_id: "!r:example.com".into(),
            user_id: "@alice:example.com".into(),
            event_type: "m.room.topic".into(),
            content: serde_json::json!({"topic": "Chat"}),
            state_key: Some("".into()),
            origin_server_ts: 1_700_000_003_000,
            redacts: None,
        })
        .await
        .unwrap();

    let results = store.get_state_events_by_type("!r:example.com", "m.room.name").await.unwrap();
    assert_eq!(results.len(), 2, "should return exactly 2 m.room.name events");
    let event_ids: Vec<&str> = results.iter().map(|e| e.event_id.as_str()).collect();
    assert!(event_ids.contains(&"$n1:example.com"));
    assert!(event_ids.contains(&"$n2:example.com"));
}

#[tokio::test]
async fn get_state_events_by_type_deduplicates_by_state_key() {
    let store = InMemoryEventStore::new();
    // Two m.room.name events with same state_key "" — only the latest should be returned.
    store
        .create_event(crate::event::CreateEventParams {
            event_id: "$old:example.com".into(),
            room_id: "!r:example.com".into(),
            user_id: "@alice:example.com".into(),
            event_type: "m.room.name".into(),
            content: serde_json::json!({"name": "Old"}),
            state_key: Some("".into()),
            origin_server_ts: 1_700_000_001_000,
            redacts: None,
        })
        .await
        .unwrap();
    store
        .create_event(crate::event::CreateEventParams {
            event_id: "$new:example.com".into(),
            room_id: "!r:example.com".into(),
            user_id: "@alice:example.com".into(),
            event_type: "m.room.name".into(),
            content: serde_json::json!({"name": "New"}),
            state_key: Some("".into()),
            origin_server_ts: 1_700_000_002_000,
            redacts: None,
        })
        .await
        .unwrap();

    let results = store.get_state_events_by_type("!r:example.com", "m.room.name").await.unwrap();
    assert_eq!(results.len(), 1, "should deduplicate by state_key, keeping latest");
    assert_eq!(results[0].event_id, "$new:example.com");
}

#[tokio::test]
async fn get_state_events_by_type_returns_empty_for_no_match() {
    let store = InMemoryEventStore::new();
    let results = store.get_state_events_by_type("!r:example.com", "m.room.name").await.unwrap();
    assert!(results.is_empty());
}

// ── get_state_events_at_or_before tests ─────────────────────────

#[tokio::test]
async fn get_state_events_at_or_before_filters_by_timestamp() {
    let store = InMemoryEventStore::new();
    // Event at t=1000
    store
        .create_event(crate::event::CreateEventParams {
            event_id: "$old:example.com".into(),
            room_id: "!r:example.com".into(),
            user_id: "@alice:example.com".into(),
            event_type: "m.room.name".into(),
            content: serde_json::json!({"name": "Old"}),
            state_key: Some("".into()),
            origin_server_ts: 1000,
            redacts: None,
        })
        .await
        .unwrap();
    // Event at t=3000
    store
        .create_event(crate::event::CreateEventParams {
            event_id: "$new:example.com".into(),
            room_id: "!r:example.com".into(),
            user_id: "@alice:example.com".into(),
            event_type: "m.room.name".into(),
            content: serde_json::json!({"name": "New"}),
            state_key: Some("".into()),
            origin_server_ts: 3000,
            redacts: None,
        })
        .await
        .unwrap();

    // Query at t=2000 — only the t=1000 event should be visible.
    let results = store.get_state_events_at_or_before("!r:example.com", 2000).await.unwrap();
    assert_eq!(results.len(), 1, "only the old event should be visible at t=2000");
    assert_eq!(results[0].event_id, "$old:example.com");
}

#[tokio::test]
async fn get_state_events_at_or_before_deduplicates_by_state_key() {
    let store = InMemoryEventStore::new();
    // Two events with same state_key, both at or before t=2000 — latest should win.
    store
        .create_event(crate::event::CreateEventParams {
            event_id: "$first:example.com".into(),
            room_id: "!r:example.com".into(),
            user_id: "@alice:example.com".into(),
            event_type: "m.room.name".into(),
            content: serde_json::json!({"name": "First"}),
            state_key: Some("".into()),
            origin_server_ts: 1000,
            redacts: None,
        })
        .await
        .unwrap();
    store
        .create_event(crate::event::CreateEventParams {
            event_id: "$second:example.com".into(),
            room_id: "!r:example.com".into(),
            user_id: "@alice:example.com".into(),
            event_type: "m.room.name".into(),
            content: serde_json::json!({"name": "Second"}),
            state_key: Some("".into()),
            origin_server_ts: 1500,
            redacts: None,
        })
        .await
        .unwrap();

    let results = store.get_state_events_at_or_before("!r:example.com", 2000).await.unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].event_id, "$second:example.com");
}
