//! `invite_room_state_for` 的纯函数用例。
//!
//! 2026-11-21 从 `federation.rs` 外置：仍是源码子模块，
//! 只是因为 `check_file_size_ratchet.py` 冻结了父文件上限。

use super::invite_room_state_for;
use serde_json::{json, Value};
use synapse_storage::event::StateEvent;

fn state_event(event_type: &str, state_key: &str, content: Value, sender: &str) -> StateEvent {
    StateEvent {
        event_id: format!("${event_type}${state_key}"),
        room_id: "!r:remote.example".to_string(),
        sender: sender.to_string(),
        event_type: Some(event_type.to_string()),
        content,
        state_key: Some(state_key.to_string()),
        unsigned: None,
        is_redacted: Some(false),
        origin_server_ts: 1,
        depth: Some(1),
        processed_ts: None,
        not_before: None,
        status: None,
        origin: Some("remote.example".to_string()),
        user_id: Some(sender.to_string()),
        stream_ordering: None,
        prev_events: None,
        auth_events: None,
        signatures: None,
        hashes: None,
    }
}

/// P-18 (outbound half): the invitee renders its invite from this list, so
/// MSC4311 makes `m.room.create` mandatory — an empty list (which this used
/// to send unconditionally) makes every conforming receiver log
/// `Stripped state must include m.room.create event`.
#[test]
fn create_comes_first_and_every_entry_is_stripped() {
    let inviter = "@inviter:remote.example";
    let state = vec![
        state_event("m.room.name", "", json!({"name": "Room"}), inviter),
        state_event("m.room.create", "", json!({"creator": inviter}), inviter),
        state_event("m.room.member", inviter, json!({"membership": "join"}), inviter),
        // Not pre-join state: must not leak into the invitee's invite_state.
        state_event("m.room.power_levels", "", json!({"users": {}}), inviter),
        state_event("m.room.message", "", json!({"body": "hi"}), inviter),
    ];

    let stripped = invite_room_state_for(&state);
    let types: Vec<&str> = stripped.iter().filter_map(|entry| entry["type"].as_str()).collect();
    assert_eq!(types, vec!["m.room.create", "m.room.name", "m.room.member"], "got {stripped:?}");

    // Exactly the four keys a stripped-state event may carry — a full PDU
    // echoed verbatim would leak `hashes`/`signatures`/graph fields to a
    // client that was never in the room.
    for entry in &stripped {
        let mut keys: Vec<&str> = entry.as_object().expect("an object").keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, vec!["content", "sender", "state_key", "type"], "got {entry}");
    }
}

/// A room with nothing but a create event still yields a usable payload.
#[test]
fn create_only_still_produces_the_mandatory_entry() {
    let stripped = invite_room_state_for(&[state_event(
        "m.room.create",
        "",
        json!({"creator": "@a:remote.example"}),
        "@a:remote.example",
    )]);
    assert_eq!(stripped.len(), 1);
    assert_eq!(stripped[0]["type"], json!("m.room.create"));
}
