use super::*;

// ── sync_filter_from_json ───────────────────────────────────────────

#[test]
fn sync_filter_from_json_none_returns_none() {
    assert!(SyncService::sync_filter_from_json(None).is_none());
}

#[test]
fn sync_filter_from_json_parses_all_fields() {
    let value = json!({
        "limit": 20,
        "types": ["m.room.message"],
        "not_types": ["m.room.topic"],
        "rooms": ["!r:b"],
        "not_rooms": ["!o:b"],
        "contains_url": true,
        "lazy_load_members": true,
        "include_redundant_members": false,
        "senders": ["@a:b"],
        "not_senders": ["@b:b"]
    });
    let filter = SyncService::sync_filter_from_json(Some(&value)).unwrap();
    assert_eq!(filter.limit, Some(20));
    assert_eq!(filter.types, Some(vec!["m.room.message".to_string()]));
    assert_eq!(filter.not_types, Some(vec!["m.room.topic".to_string()]));
    assert_eq!(filter.rooms, Some(vec!["!r:b".to_string()]));
    assert_eq!(filter.not_rooms, Some(vec!["!o:b".to_string()]));
    assert_eq!(filter.contains_url, Some(true));
    assert_eq!(filter.lazy_load_members, Some(true));
    assert_eq!(filter.include_redundant_members, Some(false));
    assert_eq!(filter.senders, Some(vec!["@a:b".to_string()]));
    assert_eq!(filter.not_senders, Some(vec!["@b:b".to_string()]));
}

#[test]
fn sync_filter_from_json_empty() {
    let value = json!({});
    let filter = SyncService::sync_filter_from_json(Some(&value)).unwrap();
    assert_eq!(filter.limit, None);
    assert_eq!(filter.types, None);
    assert_eq!(filter.lazy_load_members, None);
}

// ── room_filter_from_filter_json ────────────────────────────────────

#[test]
fn room_filter_from_json_parses_room_section() {
    let value = json!({
        "room": {
            "rooms": ["!r:b"],
            "not_rooms": ["!o:b"],
            "include_leave": true,
            "state": {"lazy_load_members": true, "limit": 10},
            "timeline": {"limit": 20},
            "ephemeral": {"types": ["m.receipt"]},
            "account_data": {"types": ["m.direct"]}
        }
    });
    let filter = SyncService::room_filter_from_filter_json(&value);
    assert_eq!(filter.rooms, Some(vec!["!r:b".to_string()]));
    assert_eq!(filter.not_rooms, Some(vec!["!o:b".to_string()]));
    assert_eq!(filter.include_leave, Some(true));
    assert!(filter.state.is_some());
    assert!(filter.timeline.is_some());
    assert!(filter.ephemeral.is_some());
    assert!(filter.account_data.is_some());
    assert_eq!(filter.timeline.unwrap().limit, Some(20));
}

#[test]
fn room_filter_from_json_no_room_section() {
    let value = json!({});
    let filter = SyncService::room_filter_from_filter_json(&value);
    assert_eq!(filter.rooms, None);
    assert_eq!(filter.include_leave, None);
    assert!(filter.state.is_none());
}

// ── sync_response_filter_from_filter_json ───────────────────────────

#[test]
fn sync_response_filter_parses_all_sections() {
    let value = json!({
        "event_fields": ["type", "sender"],
        "event_format": "federation",
        "room": {"state": {"limit": 10}},
        "presence": {"senders": ["@a:b"]}
    });
    let filter = SyncService::sync_response_filter_from_filter_json(&value);
    assert_eq!(filter.event_fields, Some(vec!["type".to_string(), "sender".to_string()]));
    assert_eq!(filter.event_format, SyncEventFormat::Federation);
    assert!(filter.room.is_some());
    assert!(filter.presence.is_some());
}

#[test]
fn sync_response_filter_empty_json() {
    let value = json!({});
    let filter = SyncService::sync_response_filter_from_filter_json(&value);
    assert_eq!(filter.event_fields, None);
    assert_eq!(filter.event_format, SyncEventFormat::Client);
    assert!(filter.room.is_some()); // always created by room_filter_from_filter_json
}

// ── apply_event_fields_to_values ────────────────────────────────────

#[test]
fn apply_event_fields_maps_over_events() {
    let events = vec![
        json!({"type": "m.room.message", "sender": "@a:b", "content": {"body": "hi"}}),
        json!({"type": "m.room.topic", "sender": "@b:b", "content": {"topic": "chat"}}),
    ];
    let fields = vec!["type".to_string(), "sender".to_string()];
    let result = SyncService::apply_event_fields_to_values(events, Some(&fields));
    assert_eq!(result.len(), 2);
    assert_eq!(result[0]["type"], "m.room.message");
    assert_eq!(result[0]["sender"], "@a:b");
    assert_eq!(result[1]["type"], "m.room.topic");
}

// ── apply_sync_filter_to_values ─────────────────────────────────────

#[test]
fn apply_sync_filter_no_filter_returns_all() {
    let events = vec![
        json!({"type": "m.room.message", "sender": "@a:b", "room_id": "!r:b"}),
        json!({"type": "m.room.topic", "sender": "@b:b", "room_id": "!r:b"}),
    ];
    let result = SyncService::apply_sync_filter_to_values(events, None);
    assert_eq!(result.len(), 2);
}

#[test]
fn apply_sync_filter_filters_by_type() {
    let events = vec![
        json!({"type": "m.room.message", "sender": "@a:b", "room_id": "!r:b"}),
        json!({"type": "m.room.topic", "sender": "@b:b", "room_id": "!r:b"}),
    ];
    let filter = SyncFilter { types: Some(vec!["m.room.message".to_string()]), ..Default::default() };
    let result = SyncService::apply_sync_filter_to_values(events, Some(&filter));
    assert_eq!(result.len(), 1);
    assert_eq!(result[0]["type"], "m.room.message");
}

// ── room_filter_requests_lazy_members ───────────────────────────────

#[test]
fn lazy_members_requested_via_state() {
    let filter = RoomFilter {
        state: Some(SyncFilter { lazy_load_members: Some(true), ..Default::default() }),
        ..Default::default()
    };
    assert!(SyncService::room_filter_requests_lazy_members(Some(&filter)));
}

#[test]
fn lazy_members_requested_via_timeline() {
    let filter = RoomFilter {
        state: None,
        timeline: Some(SyncFilter { lazy_load_members: Some(true), ..Default::default() }),
        ..Default::default()
    };
    assert!(SyncService::room_filter_requests_lazy_members(Some(&filter)));
}

#[test]
fn lazy_members_not_requested_by_default() {
    assert!(!SyncService::room_filter_requests_lazy_members(None));
    let filter = RoomFilter::default();
    assert!(!SyncService::room_filter_requests_lazy_members(Some(&filter)));
}

// ── room_filter_requests_redundant_members ──────────────────────────

#[test]
fn redundant_members_requested_via_state() {
    let filter = RoomFilter {
        state: Some(SyncFilter { include_redundant_members: Some(true), ..Default::default() }),
        ..Default::default()
    };
    assert!(SyncService::room_filter_requests_redundant_members(Some(&filter)));
}

#[test]
fn redundant_members_not_requested_by_default() {
    assert!(!SyncService::room_filter_requests_redundant_members(None));
}

// ── timeline_limit_from_room_filter ─────────────────────────────────

#[test]
fn timeline_limit_uses_filter_value() {
    let filter =
        RoomFilter { timeline: Some(SyncFilter { limit: Some(30), ..Default::default() }), ..Default::default() };
    assert_eq!(SyncService::timeline_limit_from_room_filter(Some(&filter), 50), 30);
}

#[test]
fn timeline_limit_clamps_to_default() {
    let filter =
        RoomFilter { timeline: Some(SyncFilter { limit: Some(100), ..Default::default() }), ..Default::default() };
    assert_eq!(SyncService::timeline_limit_from_room_filter(Some(&filter), 50), 50);
}

#[test]
fn timeline_limit_default_when_no_filter() {
    assert_eq!(SyncService::timeline_limit_from_room_filter(None, 50), 50);
}

#[test]
fn timeline_limit_ignores_zero_or_negative() {
    let filter =
        RoomFilter { timeline: Some(SyncFilter { limit: Some(0), ..Default::default() }), ..Default::default() };
    assert_eq!(SyncService::timeline_limit_from_room_filter(Some(&filter), 30), 30);
}

// ── event_query_filter_from_sync_filter ─────────────────────────────

#[test]
fn event_query_filter_converts_populated_filter() {
    let sf = SyncFilter {
        types: Some(vec!["m.room.message".to_string()]),
        not_types: Some(vec!["m.room.topic".to_string()]),
        senders: Some(vec!["@a:b".to_string()]),
        not_senders: Some(vec!["@b:b".to_string()]),
        ..Default::default()
    };
    let result = SyncService::event_query_filter_from_sync_filter(Some(&sf));
    assert!(result.is_some());
    let eqf = result.unwrap();
    assert_eq!(eqf.types, Some(vec!["m.room.message".to_string()]));
    assert_eq!(eqf.not_types, Some(vec!["m.room.topic".to_string()]));
}

#[test]
fn event_query_filter_returns_none_for_empty() {
    let result = SyncService::event_query_filter_from_sync_filter(None);
    assert!(result.is_none());
}

#[test]
fn event_query_filter_returns_none_when_all_fields_empty() {
    let sf = SyncFilter::default();
    let result = SyncService::event_query_filter_from_sync_filter(Some(&sf));
    assert!(result.is_none());
}
