use super::*;
use synapse_storage::EventReader;

#[test]
fn test_event_since_ts_none_token_returns_zero() {
    assert_eq!(SyncService::event_since_ts(&None), 0);
}

#[test]
fn test_event_since_ts_timestamp_token_returns_zero() {
    // S6: timestamp-based tokens (stream_id >= 1e12) must NOT be treated as
    // origin_server_ts. Return 0 so the caller falls back to a full resync
    // via StreamOrdering(0) instead of the racy OriginServerTs path.
    let token = make_token(1700000000000);
    assert_eq!(SyncService::event_since_ts(&Some(token)), 0);
}

#[test]
fn test_event_since_ts_below_timestamp_min_returns_zero() {
    let token = make_token(999_999_999_999);
    assert_eq!(SyncService::event_since_ts(&Some(token)), 0);
}

#[test]
fn test_event_since_ts_below_min_with_to_device_returns_stream_id() {
    let mut token = make_token(100);
    token.to_device_stream_id = Some(200);
    assert_eq!(SyncService::event_since_ts(&Some(token)), 100);
}

#[test]
fn test_event_since_ts_below_min_with_device_list_returns_stream_id() {
    let mut token = make_token(50);
    token.device_list_stream_id = Some(150);
    assert_eq!(SyncService::event_since_ts(&Some(token)), 50);
}

#[test]
fn test_event_since_ts_negative_stream_id_clamped_to_zero() {
    let mut token = make_token(-5);
    token.to_device_stream_id = Some(1);
    assert_eq!(SyncService::event_since_ts(&Some(token)), 0);
}

// ---------------------------------------------------------------------------
// next_event_stream_id tests
// ---------------------------------------------------------------------------

#[test]
fn test_next_event_stream_id_no_events_no_token_returns_zero() {
    // S6: no events and no token → 0 (not current_timestamp_millis).
    // Returning a timestamp would create a timestamp-based token that has
    // same-millisecond race conditions.
    let room_events: HashMap<String, Vec<synapse_storage::RoomEvent>> = HashMap::new();
    let result = SyncService::next_event_stream_id(&None, &room_events, None);
    assert_eq!(result, 0);
}

#[test]
fn test_next_event_stream_id_uses_max_stream_ordering() {
    let mut room_events: HashMap<String, Vec<synapse_storage::RoomEvent>> = HashMap::new();
    let mut event1 = make_timeline_event("@a:b", "m.room.message", None);
    event1.stream_ordering = Some(100);
    let mut event2 = make_timeline_event("@b:b", "m.room.message", None);
    event2.stream_ordering = Some(200);
    room_events.insert("!r1:b".into(), vec![event1, event2]);
    let result = SyncService::next_event_stream_id(&None, &room_events, None);
    assert_eq!(result, 200);
}

#[test]
fn test_next_event_stream_id_respects_since_token() {
    let mut room_events: HashMap<String, Vec<synapse_storage::RoomEvent>> = HashMap::new();
    let mut event1 = make_timeline_event("@a:b", "m.room.message", None);
    event1.stream_ordering = Some(100);
    room_events.insert("!r1:b".into(), vec![event1]);
    let result = SyncService::next_event_stream_id(&Some(make_token(300)), &room_events, None);
    assert_eq!(result, 300);
}

#[test]
fn test_next_event_stream_id_event_max_exceeds_token() {
    let mut room_events: HashMap<String, Vec<synapse_storage::RoomEvent>> = HashMap::new();
    let mut event1 = make_timeline_event("@a:b", "m.room.message", None);
    event1.stream_ordering = Some(500);
    room_events.insert("!r1:b".into(), vec![event1]);
    let result = SyncService::next_event_stream_id(&Some(make_token(300)), &room_events, None);
    assert_eq!(result, 500);
}

#[test]
fn test_next_event_stream_id_no_fallback_to_origin_server_ts() {
    // S6: events without stream_ordering must NOT fall back to origin_server_ts.
    // Return 0 instead — the client will get s0 and do a full resync on the
    // next poll, which is safe (no data loss, just a larger response).
    let mut room_events: HashMap<String, Vec<synapse_storage::RoomEvent>> = HashMap::new();
    let mut event1 = make_timeline_event("@a:b", "m.room.message", None);
    event1.stream_ordering = None;
    event1.origin_server_ts = 1700000000500;
    let mut event2 = make_timeline_event("@b:b", "m.room.message", None);
    event2.stream_ordering = None;
    event2.origin_server_ts = 1700000001000;
    room_events.insert("!r1:b".into(), vec![event1, event2]);
    let result = SyncService::next_event_stream_id(&None, &room_events, None);
    assert_eq!(result, 0);
}

#[test]
fn test_next_event_stream_id_uses_state_change_stream_ordering() {
    // S6: state-change positions are now stream_ordering (get_state_change_timestamps_batch
    // is called with SinceFilter::StreamOrdering, returning MAX(stream_ordering)), so they
    // advance the next_batch token. They are NOT timestamps anymore.
    let room_events: HashMap<String, Vec<synapse_storage::RoomEvent>> = HashMap::new();
    let mut state_stream: HashMap<String, i64> = HashMap::new();
    state_stream.insert("!r1:b".into(), 42);
    let result = SyncService::next_event_stream_id(&None, &room_events, Some(&state_stream));
    assert_eq!(result, 42);
}

#[test]
fn test_next_event_stream_id_event_origin_ts_ignored_without_stream_ordering() {
    // S6: events without stream_ordering must NOT fall back to origin_server_ts,
    // even when a state-change stream_ordering position is also present.
    let mut room_events: HashMap<String, Vec<synapse_storage::RoomEvent>> = HashMap::new();
    let mut event1 = make_timeline_event("@a:b", "m.room.message", None);
    event1.stream_ordering = None;
    event1.origin_server_ts = 1700000003000;
    room_events.insert("!r1:b".into(), vec![event1]);
    let mut state_stream: HashMap<String, i64> = HashMap::new();
    state_stream.insert("!r1:b".into(), 42);
    let result = SyncService::next_event_stream_id(&None, &room_events, Some(&state_stream));
    // Result comes from the state stream_ordering (42), NOT the event's origin_server_ts
    // (1700000003000), which must be ignored when stream_ordering is None.
    assert_eq!(result, 42);
}

// ---------------------------------------------------------------------------
// room_sections_from_memberships tests
// ---------------------------------------------------------------------------

#[test]
fn test_room_sections_join_membership_maps_to_join() {
    let memberships = vec![UserRoomMembership { room_id: "!r1:b".into(), membership: "join".into() }];
    let sections = SyncService::room_sections_from_memberships(&memberships);
    assert_eq!(sections.len(), 1);
    assert_eq!(sections.get("!r1:b").copied(), Some(SyncRoomSection::Join));
}

#[test]
fn test_room_sections_leave_membership_maps_to_leave() {
    let memberships = vec![UserRoomMembership { room_id: "!r2:b".into(), membership: "leave".into() }];
    let sections = SyncService::room_sections_from_memberships(&memberships);
    assert_eq!(sections.len(), 1);
    assert_eq!(sections.get("!r2:b").copied(), Some(SyncRoomSection::Leave));
}

#[test]
fn test_room_sections_invite_membership_maps_to_invite() {
    let memberships = vec![UserRoomMembership { room_id: "!r3:b".into(), membership: "invite".into() }];
    let sections = SyncService::room_sections_from_memberships(&memberships);
    assert_eq!(sections.get("!r3:b").copied(), Some(SyncRoomSection::Invite));
}

/// H-2：`knock` 会员关系此前落到 catch-all 分支 ⇒ 被当成 **joined** 房间渲染进
/// `/sync`（房间明明只被敲过门）。C-S 规范给 knock 单独的 `rooms.knock` 段。
#[test]
fn test_room_sections_knock_membership_maps_to_knock() {
    let memberships = vec![UserRoomMembership { room_id: "!r4:b".into(), membership: "knock".into() }];
    let sections = SyncService::room_sections_from_memberships(&memberships);
    assert_eq!(sections.len(), 1);
    assert_eq!(sections.get("!r4:b").copied(), Some(SyncRoomSection::Knock), "knock 必须有自己的段，而不是落进 Join");
}

#[test]
fn test_room_sections_mixed_memberships() {
    let memberships = vec![
        UserRoomMembership { room_id: "!r1:b".into(), membership: "join".into() },
        UserRoomMembership { room_id: "!r2:b".into(), membership: "leave".into() },
        UserRoomMembership { room_id: "!r3:b".into(), membership: "invite".into() },
        UserRoomMembership { room_id: "!r4:b".into(), membership: "knock".into() },
    ];
    let sections = SyncService::room_sections_from_memberships(&memberships);
    assert_eq!(sections.len(), 4);
    assert_eq!(sections.get("!r1:b").copied(), Some(SyncRoomSection::Join));
    assert_eq!(sections.get("!r2:b").copied(), Some(SyncRoomSection::Leave));
    assert_eq!(sections.get("!r3:b").copied(), Some(SyncRoomSection::Invite));
    assert_eq!(sections.get("!r4:b").copied(), Some(SyncRoomSection::Knock));
}

#[test]
fn test_room_sections_empty() {
    let memberships: Vec<UserRoomMembership> = vec![];
    let sections = SyncService::room_sections_from_memberships(&memberships);
    assert!(sections.is_empty());
}

/// S6-D Red→Green: When an `EventNotifier` is wired and a room notification
/// fires, `wait_for_incremental_update` must wake immediately instead of
/// waiting for the full timeout.
#[tokio::test]
async fn s6d_wait_wakes_on_room_notification() {
    let event_store = Arc::new(synapse_storage::test_mocks::InMemoryEventStore::new());
    let notifier = crate::event_notifier::EventNotifier::new();
    // 1 s poll interval: if the implementation still polls, the 1 s test
    // timeout will expire. Only event-driven wake-up can pass.
    let service = sync_service_for_notifier_test(event_store.clone(), Some(notifier.clone()), 1000);

    let room_id = "!s6d-wake:example.com".to_string();
    let room_ids = vec![room_id.clone()];

    // Start wait_for_incremental_update with a 5 s timeout.
    // device_id = None so the to-device check short-circuits to false.
    let start = std::time::Instant::now();
    let handle = tokio::spawn({
        let room_ids = room_ids.clone();
        async move {
            service
                .wait_for_incremental_update(
                    "@alice:example.com",
                    None,
                    &room_ids,
                    0,    // since_stream_ord
                    None, // since_token
                    5000, // 5 s timeout
                )
                .await
        }
    });

    // Give the waiter time to register.
    // sleep-reason: 等 waiter 注册（后台订阅者就绪）
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // Add an event with stream_ordering > 0, then notify.
    event_store
        .create_event(synapse_storage::event::CreateEventParams {
            event_id: "$ev1:example.com".to_string(),
            room_id: room_id.clone(),
            user_id: "@bob:example.com".to_string(),
            event_type: "m.room.message".to_string(),
            content: json!({}),
            state_key: None,
            origin_server_ts: 12345,
            redacts: None,
        })
        .await
        .expect("create event");
    event_store.set_stream_ordering("$ev1:example.com", 1).await;
    notifier.notify_room(&room_id);

    // Should return well before the 5 s timeout.
    let result = tokio::time::timeout(std::time::Duration::from_secs(1), handle).await;
    let elapsed = start.elapsed();

    assert!(result.is_ok(), "should be woken by notification, not wait for timeout");
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "should return quickly after notification, took {:?}",
        elapsed
    );
    let update = result.unwrap().unwrap().unwrap();
    assert_eq!(update, IncrementalUpdate::Events);
}

/// S6-D Red→Green: Without any notification, `wait_for_incremental_update`
/// must wait for the full timeout (event-driven, not busy-polling).
#[tokio::test]
async fn s6d_wait_times_out_without_notification() {
    let event_store = Arc::new(synapse_storage::test_mocks::InMemoryEventStore::new());
    let notifier = crate::event_notifier::EventNotifier::new();
    // 1 s poll interval: if the implementation still polls, it would sleep
    // for 1 s. Event-driven select! must timeout at 200 ms.
    let service = sync_service_for_notifier_test(event_store, Some(notifier), 1000);

    let room_ids = vec!["!s6d-timeout:example.com".to_string()];

    let start = std::time::Instant::now();
    let result = service
        .wait_for_incremental_update(
            "@alice:example.com",
            None,
            &room_ids,
            0,
            None,
            200, // 200 ms timeout
        )
        .await;
    let elapsed = start.elapsed();

    assert!(result.is_ok());
    assert_eq!(result.unwrap(), IncrementalUpdate::Timeout);
    assert!(
        elapsed >= std::time::Duration::from_millis(150),
        "should wait for most of the timeout, took {:?}",
        elapsed
    );
    assert!(
        elapsed < std::time::Duration::from_millis(500),
        "should not wait much longer than timeout, took {:?}",
        elapsed
    );
}

/// S6-D Red→Green: `has_room_events_since` must check `stream_ordering`,
/// not `origin_server_ts`. An event with `origin_server_ts > 0` but
/// `stream_ordering <= since` must NOT trigger an "events available" signal.
#[tokio::test]
async fn s6d_has_events_checks_stream_ordering_not_origin_ts() {
    let event_store = Arc::new(synapse_storage::test_mocks::InMemoryEventStore::new());

    // Insert an event with a large origin_server_ts but stream_ordering = 5.
    event_store
        .create_event(synapse_storage::event::CreateEventParams {
            event_id: "$ev2:example.com".to_string(),
            room_id: "!s6d-so:example.com".to_string(),
            user_id: "@bob:example.com".to_string(),
            event_type: "m.room.message".to_string(),
            content: json!({}),
            state_key: None,
            origin_server_ts: 1_700_000_000_000,
            redacts: None,
        })
        .await
        .expect("create event");
    event_store.set_stream_ordering("$ev2:example.com", 5).await;

    let room_ids = vec!["!s6d-so:example.com".to_string()];

    // since = 5 → stream_ordering (5) is NOT > 5 → false
    let has = event_store.has_room_events_since(&room_ids, 5).await.unwrap();
    assert!(!has, "stream_ordering == since should not match");

    // since = 4 → stream_ordering (5) > 4 → true
    let has = event_store.has_room_events_since(&room_ids, 4).await.unwrap();
    assert!(has, "stream_ordering > since should match");

    // since = 0 → stream_ordering (5) > 0 → true (but NOT because origin_server_ts > 0)
    let has = event_store.has_room_events_since(&room_ids, 0).await.unwrap();
    assert!(has, "stream_ordering > 0 should match");
}

/// S6-D Red→Green: When `event_notifier` is `None` (not wired), the function
/// must fall back to sleep-based polling and still eventually time out.
#[tokio::test]
async fn s6d_wait_falls_back_to_polling_without_notifier() {
    let event_store = Arc::new(synapse_storage::test_mocks::InMemoryEventStore::new());
    // 100 ms poll interval for the fallback path (no notifier wired).
    let service = sync_service_for_notifier_test(event_store, None, 100);

    let room_ids = vec!["!s6d-nofifier:example.com".to_string()];

    let start = std::time::Instant::now();
    let result = service
        .wait_for_incremental_update(
            "@alice:example.com",
            None,
            &room_ids,
            0,
            None,
            300, // 300 ms timeout
        )
        .await;
    let elapsed = start.elapsed();

    assert!(result.is_ok());
    assert_eq!(result.unwrap(), IncrementalUpdate::Timeout);
    assert!(
        elapsed >= std::time::Duration::from_millis(250),
        "should wait for most of the timeout even without notifier, took {:?}",
        elapsed
    );
}

// ===========================================================================
// MSC3967 — incremental per-room state tokens
// https://github.com/matrix-org/matrix-spec-proposals/pull/3967
//
// The per-room `build_room_sync` path was incorrectly:
//  1. Passing `None` for `since_stream_ordering` (fixed in response.rs:365)
//  2. Clearing the already-computed state delta to `Vec::new()` when incremental
//     (fixed in response.rs:395, now a comment)
//
// Both bugs caused incremental sync responses to return empty `state` arrays
// instead of the state-change events that occurred since the given token.
// This test verifies the fix using the InMemoryEventStore mock, which correctly
// implements `get_state_events_since_batch` with stream_ordering filtering.
// ===========================================================================

/// MSC3967: incremental per-room sync must return state delta, not empty array.
///
/// When `is_incremental=true` and a valid `since_token` (stream_ordering-based)
/// is provided, `build_room_sync` must include state events that changed since
/// that token — not an empty `state` array.
#[tokio::test]
async fn incremental_room_sync_returns_state_delta_not_empty() {
    // Wire up an in-memory event store so we can seed state events with
    // precise stream_ordering values.  The mock's `get_state_events_since_batch`
    // correctly filters on `stream_ordering > since`.
    let event_store = std::sync::Arc::new(synapse_storage::test_mocks::InMemoryEventStore::new());
    let service = sync_service_for_notifier_test(event_store.clone(), None, 100);

    let room_id = "!msc3967:example.com";
    let user_id = "@alice:example.com";

    // ── Seed one state event at stream_ordering=5 ─────────────────────────
    // This event sits before the since-token, so it must NOT appear in the
    // incremental delta.
    let _old = event_store
        .create_event(synapse_storage::event::CreateEventParams {
            event_id: "$old_state:example.com".into(),
            room_id: room_id.into(),
            user_id: user_id.into(),
            event_type: "m.room.name".into(),
            content: json!({ "name": "Old Name" }),
            state_key: Some("".into()),
            origin_server_ts: 1_777_000_000_000,
            redacts: None,
        })
        .await
        .unwrap();
    event_store.set_stream_ordering("$old_state:example.com", 5).await;

    // ── Seed a newer state event at stream_ordering=10 ────────────────────
    // This event comes after the since-token, so it MUST appear in the delta.
    let _new_state = event_store
        .create_event(synapse_storage::event::CreateEventParams {
            event_id: "$new_state:example.com".into(),
            room_id: room_id.into(),
            user_id: user_id.into(),
            event_type: "m.room.name".into(),
            content: json!({ "name": "New Room Name" }),
            state_key: Some("".into()),
            origin_server_ts: 1_777_000_000_500,
            redacts: None,
        })
        .await
        .unwrap();
    event_store.set_stream_ordering("$new_state:example.com", 10).await;

    // ── Call build_room_sync with since_token at stream_ordering=5 ─────────
    // stream_id=5 is below TIMESTAMP_TOKEN_MIN (1_000_000_000_000), so it is
    // correctly recognised as a stream_ordering-based token (not a timestamp).
    let since_token = SyncToken {
        stream_id: 5, // recognised as stream_ordering=5
        room_id: None,
        event_type: None,
        to_device_stream_id: None,
        device_list_stream_id: None,
        ephemeral_stream_id: None,
    };

    let result = service
        .build_room_sync(BuildRoomSyncRequest {
            room_id,
            user_id,
            device_id: None,
            events: Vec::new(),
            since_token: Some(&since_token),
            is_incremental: true,
            room_filter: None, // default: lazy_load_members=false
            use_state_after: false,
            state_after_is_unstable: false,
            // This case is about state-since semantics, not visibility.
            history_cut: crate::room::messaging::history_visibility::HistoryCut::Unrestricted,
            response_position: 5,
        })
        .await
        .expect("build_room_sync must not fail");

    // ── Assertions ────────────────────────────────────────────────────────
    let state_events = result["state"]["events"].as_array().expect("state.events must be an array");

    // CRITICAL: the state array must NOT be empty (was Vec::new() before fix)
    assert!(
        !state_events.is_empty(),
        "MSC3967: incremental sync returned empty state; \
         expected exactly 1 state-delta event (stream_ordering=10) \
         but got []"
    );

    // Must contain exactly the newer state event
    assert_eq!(
        state_events.len(),
        1,
        "MSC3967: expected exactly 1 delta state event, got {}: {state_events:?}",
        state_events.len()
    );

    // Verify it's the "$new_state" event (stream_ordering=10)
    let delta = &state_events[0];
    assert_eq!(
        delta["event_id"],
        "$new_state:example.com",
        "MSC3967: delta event_id mismatch; got {event_id}",
        event_id = delta["event_id"]
    );
    assert_eq!(delta["type"], "m.room.name", "MSC3967: expected m.room.name, got {t}", t = delta["type"]);
    assert_eq!(
        delta["content"]["name"],
        "New Room Name",
        "MSC3967: expected 'New Room Name', got {name}",
        name = delta["content"]["name"]
    );
}
