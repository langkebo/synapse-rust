use super::*;
use crate::event::writer::EventWriter;

fn make_event(event_id: &str, room_id: &str, ts: i64, event_type: &str) -> crate::event::RoomEvent {
    crate::event::RoomEvent {
        event_id: event_id.to_string(),
        room_id: room_id.to_string(),
        user_id: "@sender:example.com".to_string(),
        event_type: event_type.to_string(),
        content: serde_json::json!({}),
        state_key: None,
        depth: 0,
        origin_server_ts: ts,
        processed_ts: 0,
        not_before: 0,
        status: None,
        origin: String::new(),
        stream_ordering: None,
        redacts: None,
        unsigned: None,
    }
}

#[tokio::test]
async fn delete_remote_events_before_dry_run_does_not_delete() {
    let store = InMemoryEventStore::new();
    let room_id = "!room:example.com";
    // Two deletable message events before the cutoff, plus one create event
    // (create events are preserved) and one event after the cutoff.
    store
        .events
        .write()
        .await
        .insert("$old1:example.com".to_string(), make_event("$old1:example.com", room_id, 1000, "m.room.message"));
    store
        .events
        .write()
        .await
        .insert("$old2:example.com".to_string(), make_event("$old2:example.com", room_id, 2000, "m.room.message"));
    store
        .events
        .write()
        .await
        .insert("$create:example.com".to_string(), make_event("$create:example.com", room_id, 500, "m.room.create"));
    store
        .events
        .write()
        .await
        .insert("$future:example.com".to_string(), make_event("$future:example.com", room_id, 5000, "m.room.message"));

    // dry_run=true: should return count of deletable events (2) but NOT remove them.
    let count = store
        .delete_remote_events_before(room_id, 3000, true)
        .await
        .expect("dry-run delete_remote_events_before should succeed");
    assert_eq!(count, 2, "dry-run should report 2 deletable events");

    // All events must still be present — dry-run must not mutate state.
    let remaining = store.events.read().await;
    assert_eq!(remaining.len(), 4, "dry-run must not delete any events");
    assert!(remaining.contains_key("$old1:example.com"), "old1 must still exist after dry-run");
    assert!(remaining.contains_key("$old2:example.com"), "old2 must still exist after dry-run");
    assert!(remaining.contains_key("$create:example.com"), "create event must still exist");
    assert!(remaining.contains_key("$future:example.com"), "future event must still exist");
}

#[tokio::test]
async fn delete_remote_events_before_actual_delete_removes_events() {
    let store = InMemoryEventStore::new();
    let room_id = "!room:example.com";
    store
        .events
        .write()
        .await
        .insert("$old1:example.com".to_string(), make_event("$old1:example.com", room_id, 1000, "m.room.message"));
    store
        .events
        .write()
        .await
        .insert("$create:example.com".to_string(), make_event("$create:example.com", room_id, 500, "m.room.create"));

    // dry_run=false: should delete the message event but preserve the create event.
    let deleted = store
        .delete_remote_events_before(room_id, 3000, false)
        .await
        .expect("delete_remote_events_before should succeed");
    assert_eq!(deleted, 1, "should delete 1 message event");

    let remaining = store.events.read().await;
    assert_eq!(remaining.len(), 1, "only the create event should remain");
    assert!(remaining.contains_key("$create:example.com"), "create event must be preserved");
}
