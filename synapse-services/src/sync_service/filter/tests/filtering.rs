use super::*;

// ── matches_wildcard ────────────────────────────────────────────────

#[test]
fn matches_wildcard_exact_match() {
    assert!(SyncService::matches_wildcard("m.room.message", "m.room.message"));
}

#[test]
fn matches_wildcard_exact_mismatch() {
    assert!(!SyncService::matches_wildcard("m.room.topic", "m.room.message"));
}

#[test]
fn matches_wildcard_prefix_match() {
    assert!(SyncService::matches_wildcard("m.room.message", "m.room.*"));
}

#[test]
fn matches_wildcard_prefix_mismatch() {
    assert!(!SyncService::matches_wildcard("m.room.message", "m.space.*"));
}

#[test]
fn matches_wildcard_star_only_matches_everything() {
    assert!(SyncService::matches_wildcard("anything", "*"));
}

#[test]
fn matches_wildcard_empty_pattern_matches_empty_actual() {
    assert!(SyncService::matches_wildcard("", ""));
}

#[test]
fn matches_wildcard_pattern_longer_than_actual() {
    // Pattern "m.room.*" with prefix "m.room." (8 chars) — actual "m.ro" (4 chars) fails
    assert!(!SyncService::matches_wildcard("m.ro", "m.room.*"));
}

// ── value_matches_sync_filter ───────────────────────────────────────

#[test]
fn value_matches_empty_filter() {
    let event = json!({"type": "m.room.message", "sender": "@a:b", "room_id": "!r:b"});
    let filter = SyncFilter::default();
    assert!(SyncService::value_matches_sync_filter(&event, &filter));
}

#[test]
fn value_matches_type_filter() {
    let event = json!({"type": "m.room.message", "sender": "@a:b", "room_id": "!r:b"});
    let filter = SyncFilter { types: Some(vec!["m.room.*".to_string()]), ..Default::default() };
    assert!(SyncService::value_matches_sync_filter(&event, &filter));
}

#[test]
fn value_rejects_nonmatching_type() {
    let event = json!({"type": "m.room.topic", "sender": "@a:b", "room_id": "!r:b"});
    let filter = SyncFilter { types: Some(vec!["m.room.message".to_string()]), ..Default::default() };
    assert!(!SyncService::value_matches_sync_filter(&event, &filter));
}

#[test]
fn value_matches_not_types_filter() {
    let event = json!({"type": "m.room.message", "sender": "@a:b", "room_id": "!r:b"});
    let filter = SyncFilter { not_types: Some(vec!["m.room.topic".to_string()]), ..Default::default() };
    assert!(SyncService::value_matches_sync_filter(&event, &filter));
}

#[test]
fn value_rejects_excluded_not_type() {
    let event = json!({"type": "m.room.topic", "sender": "@a:b", "room_id": "!r:b"});
    let filter = SyncFilter { not_types: Some(vec!["m.room.*".to_string()]), ..Default::default() };
    assert!(!SyncService::value_matches_sync_filter(&event, &filter));
}

#[test]
fn value_matches_room_filter() {
    let event = json!({"type": "m.room.message", "sender": "@a:b", "room_id": "!room:b"});
    let filter = SyncFilter { rooms: Some(vec!["!room:b".to_string()]), ..Default::default() };
    assert!(SyncService::value_matches_sync_filter(&event, &filter));
}

#[test]
fn value_rejects_wrong_room() {
    let event = json!({"type": "m.room.message", "sender": "@a:b", "room_id": "!other:b"});
    let filter = SyncFilter { rooms: Some(vec!["!room:b".to_string()]), ..Default::default() };
    assert!(!SyncService::value_matches_sync_filter(&event, &filter));
}

#[test]
fn value_matches_not_rooms_filter() {
    let event = json!({"type": "m.room.message", "sender": "@a:b", "room_id": "!room:b"});
    let filter = SyncFilter { not_rooms: Some(vec!["!other:b".to_string()]), ..Default::default() };
    assert!(SyncService::value_matches_sync_filter(&event, &filter));
}

#[test]
fn value_matches_sender_filter() {
    let event = json!({"type": "m.room.message", "sender": "@alice:b", "room_id": "!r:b"});
    let filter = SyncFilter { senders: Some(vec!["@alice:b".to_string()]), ..Default::default() };
    assert!(SyncService::value_matches_sync_filter(&event, &filter));
}

#[test]
fn value_rejects_not_sender() {
    let event = json!({"type": "m.room.message", "sender": "@alice:b", "room_id": "!r:b"});
    let filter = SyncFilter { not_senders: Some(vec!["@alice:b".to_string()]), ..Default::default() };
    assert!(!SyncService::value_matches_sync_filter(&event, &filter));
}

#[test]
fn value_matches_contains_url_true() {
    let event = json!({"type": "m.room.message", "sender": "@a:b", "room_id": "!r:b", "content": {"url": "https://example.com"}});
    let filter = SyncFilter { contains_url: Some(true), ..Default::default() };
    assert!(SyncService::value_matches_sync_filter(&event, &filter));
}

#[test]
fn value_rejects_contains_url_when_absent() {
    let event = json!({"type": "m.room.message", "sender": "@a:b", "room_id": "!r:b", "content": {}});
    let filter = SyncFilter { contains_url: Some(true), ..Default::default() };
    assert!(!SyncService::value_matches_sync_filter(&event, &filter));
}

#[test]
fn value_matches_contains_url_false() {
    let event = json!({"type": "m.room.message", "sender": "@a:b", "room_id": "!r:b", "content": {}});
    let filter = SyncFilter { contains_url: Some(false), ..Default::default() };
    assert!(SyncService::value_matches_sync_filter(&event, &filter));
}

#[test]
fn value_matches_multiple_criteria() {
    let event = json!({"type": "m.room.message", "sender": "@alice:b", "room_id": "!r:b"});
    let filter = SyncFilter {
        types: Some(vec!["m.room.*".to_string()]),
        senders: Some(vec!["@alice:b".to_string()]),
        ..Default::default()
    };
    assert!(SyncService::value_matches_sync_filter(&event, &filter));
}

#[test]
fn value_handles_missing_event_fields() {
    let event = json!({"type": "m.room.message"});
    let filter = SyncFilter { rooms: Some(vec!["!r:b".to_string()]), ..Default::default() };
    assert!(!SyncService::value_matches_sync_filter(&event, &filter));
}

#[test]
fn value_with_empty_type_list_matches_all() {
    let event = json!({"type": "m.room.message", "sender": "@a:b", "room_id": "!r:b"});
    let filter = SyncFilter { types: Some(vec![]), ..Default::default() };
    assert!(SyncService::value_matches_sync_filter(&event, &filter));
}

// ── apply_timeline_limit ────────────────────────────────────────────

#[test]
fn timeline_limit_zero_returns_empty_and_limited() {
    let events = vec![make_event("e1", "m.room.message", "@a:b", "!r:b")];
    let (result, limited) = SyncService::apply_timeline_limit(&events, 0);
    assert!(result.is_empty());
    assert!(limited);
}

#[test]
fn timeline_limit_negative_returns_empty_and_limited() {
    let events = vec![make_event("e1", "m.room.message", "@a:b", "!r:b")];
    let (result, limited) = SyncService::apply_timeline_limit(&events, -1);
    assert!(result.is_empty());
    assert!(limited);
}

#[test]
fn timeline_limit_zero_with_no_events() {
    let events: Vec<RoomEvent> = vec![];
    let (result, limited) = SyncService::apply_timeline_limit(&events, 0);
    assert!(result.is_empty());
    assert!(!limited);
}

#[test]
fn timeline_limit_reverses_events() {
    let events = vec![
        make_event("e1", "m.room.message", "@a:b", "!r:b"),
        make_event("e2", "m.room.message", "@a:b", "!r:b"),
        make_event("e3", "m.room.message", "@a:b", "!r:b"),
    ];
    let (result, limited) = SyncService::apply_timeline_limit(&events, 10);
    assert_eq!(result.len(), 3);
    assert_eq!(result[0].event_id, "e3");
    assert_eq!(result[1].event_id, "e2");
    assert_eq!(result[2].event_id, "e1");
    assert!(!limited);
}

#[test]
fn timeline_limit_truncates_and_reverses() {
    let events = vec![
        make_event("e1", "m.room.message", "@a:b", "!r:b"),
        make_event("e2", "m.room.message", "@a:b", "!r:b"),
        make_event("e3", "m.room.message", "@a:b", "!r:b"),
        make_event("e4", "m.room.message", "@a:b", "!r:b"),
        make_event("e5", "m.room.message", "@a:b", "!r:b"),
    ];
    let (result, limited) = SyncService::apply_timeline_limit(&events, 3);
    assert_eq!(result.len(), 3);
    assert_eq!(result[0].event_id, "e3");
    assert_eq!(result[1].event_id, "e2");
    assert_eq!(result[2].event_id, "e1");
    assert!(limited);
}

#[test]
fn timeline_limit_exact_length_not_limited() {
    let events = vec![
        make_event("e1", "m.room.message", "@a:b", "!r:b"),
        make_event("e2", "m.room.message", "@a:b", "!r:b"),
        make_event("e3", "m.room.message", "@a:b", "!r:b"),
    ];
    let (result, limited) = SyncService::apply_timeline_limit(&events, 3);
    assert_eq!(result.len(), 3);
    assert!(!limited);
}

// ── filter_event_fields ─────────────────────────────────────────────

#[test]
fn filter_event_fields_no_fields_returns_original() {
    let event = json!({"type": "m.room.message", "sender": "@a:b"});
    let result = SyncService::filter_event_fields(event.clone(), None);
    assert_eq!(result, event);
}

#[test]
fn filter_event_fields_extracts_specified_fields() {
    let event = json!({"type": "m.room.message", "sender": "@a:b", "content": {"body": "hello"}});
    let fields = vec!["type".to_string(), "sender".to_string()];
    let result = SyncService::filter_event_fields(event, Some(&fields));
    let obj = result.as_object().unwrap();
    assert_eq!(obj.len(), 2);
    assert_eq!(obj["type"], "m.room.message");
    assert_eq!(obj["sender"], "@a:b");
    assert!(obj.get("content").is_none());
}

#[test]
fn filter_event_fields_nonexistent_field_ignored() {
    let event = json!({"type": "m.room.message"});
    let fields = vec!["type".to_string(), "missing".to_string()];
    let result = SyncService::filter_event_fields(event, Some(&fields));
    let obj = result.as_object().unwrap();
    assert_eq!(obj.len(), 1);
    assert_eq!(obj["type"], "m.room.message");
}

#[test]
fn filter_event_fields_non_object_event_passed_through() {
    let event = json!("not an object");
    let fields = vec!["type".to_string()];
    let result = SyncService::filter_event_fields(event.clone(), Some(&fields));
    assert_eq!(result, event);
}

#[test]
fn filter_event_fields_nested_path() {
    let event = json!({"content": {"body": "hello", "msgtype": "m.text"}});
    let fields = vec!["content.body".to_string()];
    let result = SyncService::filter_event_fields(event, Some(&fields));
    let obj = result.as_object().unwrap();
    assert!(obj.get("content").is_some());
    let content = obj["content"].as_object().unwrap();
    assert_eq!(content["body"], "hello");
}
