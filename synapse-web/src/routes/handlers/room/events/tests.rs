//! Room-event handler tests (extracted from `events.rs` for the file-size ratchet).

use super::redaction::{edit_parent_event_id, redaction_exceeds_allowed_period};
use super::*;
use serde_json::json;
use synapse_common::current_timestamp_millis;
use synapse_common::ApiError;
use synapse_services::event::CreateEventParams;

#[test]
fn test_event_id_validation_starts_with_dollar() {
    let valid_event_id = "$abc123xyz";
    let invalid_event_id = "abc123xyz";

    assert!(valid_event_id.starts_with('$'));
    assert!(!invalid_event_id.starts_with('$'));
}

#[test]
fn test_room_id_validation_starts_with_exclamation() {
    let valid_room_id = "!room123:example.com";
    let invalid_room_id = "room123:example.com";

    assert!(valid_room_id.starts_with('!'));
    assert!(!invalid_room_id.starts_with('!'));
}

#[test]
fn test_event_url_encoding_patterns() {
    let encoded_room_id = "%21room123%3Aexample.com";
    let decoded_room_id = encoded_room_id.replace("%21", "!").replace("%3A", ":");

    assert_eq!(decoded_room_id, "!room123:example.com");
}

#[test]
fn test_event_keys_semantics_are_not_a_success_shaped_empty_array() {
    // C-1 / BE-02: `GET /rooms/{room_id}/keys/{event_id}` has no storage
    // behind it. Answering `200 {"keys": []}` reads as "this event has no
    // keys", so the handler answers 404 `M_UNRECOGNIZED` instead — a 5xx
    // would read as a server fault and be logged at ERROR.
    let err = ApiError::unrecognized("Event keys are not implemented by this server");
    assert!(err.code_is(synapse_common::MatrixErrorCode::Unrecognized));
}

#[test]
fn event_perspective_query_requires_event_id() {
    // D-14: the endpoint is about one event, so `event_id` is required. It
    // used to be absent from the extractor entirely and silently ignored.
    let query: EventPerspectiveQuery = serde_json::from_value(json!({
        "event_id": "$abc:example.com",
        "room_version": "10",
        "unrelated": "ignored"
    }))
    .expect("query should parse");
    assert_eq!(query.event_id, "$abc:example.com");
    assert_eq!(query.room_version.as_deref(), Some("10"));

    assert!(serde_json::from_value::<EventPerspectiveQuery>(json!({ "room_version": "10" })).is_err());
}

#[test]
fn event_perspective_rejects_unsupported_room_version() {
    assert!(synapse_common::is_supported_room_version("10"));
    assert!(!synapse_common::is_supported_room_version("not-a-version"));

    let err = ApiError::unsupported_room_version("Room version not-a-version is not supported by this server");
    assert!(err.code_is(synapse_common::MatrixErrorCode::UnsupportedRoomVersion));
}

#[test]
fn test_redaction_event_content_structure() {
    let reason = Some("spam".to_string());
    let content = json!({
        "reason": reason
    });

    assert!(content.get("reason").is_some());
    assert_eq!(content.get("reason").unwrap(), "spam");
}

#[test]
fn test_redaction_event_id_generation() {
    let new_event_id = synapse_common::crypto::generate_event_id("example.com");

    assert!(new_event_id.starts_with('$'));
    assert!(new_event_id.contains("example.com"));
}

#[test]
fn test_message_type_classification() {
    let message_types = ["m.room.message", "m.room.redaction", "m.room.member", "m.reaction", "m.sticker"];

    assert_eq!(message_types.len(), 5);
    assert!(message_types.iter().all(|t| t.starts_with("m.")));
}

#[test]
fn test_event_relation_types() {
    let relation_types = ["m.reference", "m.replace", "m.thread", "m.annotation"];

    assert_eq!(relation_types.len(), 4);
    assert!(relation_types.iter().all(|t| t.starts_with("m.")));
}

#[test]
fn test_room_message_payload_structure() {
    let payload = json!({
        "msgtype": "m.text",
        "body": "Hello, World!",
        "format": "org.matrix.custom.html",
        "formatted_body": "<p>Hello, <strong>World</strong>!</p>"
    });

    assert_eq!(payload.get("msgtype").unwrap(), "m.text");
    assert_eq!(payload.get("body").unwrap(), "Hello, World!");
    assert!(payload.get("format").is_some());
}

#[test]
fn test_room_message_msgtype_variants() {
    let msgtypes = ["m.text", "m.image", "m.audio", "m.video", "m.file"];

    assert_eq!(msgtypes.len(), 5);
    assert!(msgtypes.iter().all(|t| t.starts_with("m.")));
}

#[test]
fn test_event_timestamp_validation() {
    let now = current_timestamp_millis();
    let past = now - 86400000; // 1 day ago
    let future = now + 86400000; // 1 day from now

    assert!(now > 0);
    assert!(past > 0);
    assert!(future > now);
}

#[test]
fn test_event_content_structure() {
    let content = json!({
        "body": "Hello, World!",
        "msgtype": "m.text"
    });

    assert_eq!(content.get("body").unwrap(), "Hello, World!");
    assert_eq!(content.get("msgtype").unwrap(), "m.text");
}

#[test]
fn test_create_event_params_structure() {
    let params = CreateEventParams {
        event_id: "$event123".to_string(),
        room_id: "!room123:example.com".to_string(),
        user_id: "@user:example.com".to_string(),
        event_type: "m.room.message".to_string(),
        content: json!({"body": "test"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };

    assert_eq!(params.event_type, "m.room.message");
    assert!(params.state_key.is_none());
    assert!(params.redacts.is_none());
}

#[test]
fn test_create_event_params_with_state_key() {
    let params = CreateEventParams {
        event_id: "$state123".to_string(),
        room_id: "!room123:example.com".to_string(),
        user_id: "@user:example.com".to_string(),
        event_type: "m.room.name".to_string(),
        content: json!({"name": "Test Room"}),
        state_key: Some("".to_string()),
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };

    assert!(params.state_key.is_some());
    assert_eq!(params.event_type, "m.room.name");
}

#[test]
fn test_create_event_params_with_redacts() {
    let params = CreateEventParams {
        event_id: "$redact123".to_string(),
        room_id: "!room123:example.com".to_string(),
        user_id: "@user:example.com".to_string(),
        event_type: "m.room.redaction".to_string(),
        content: json!({"reason": "spam"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: Some("$target123".to_string()),
    };

    assert!(params.redacts.is_some());
    assert_eq!(params.redacts.unwrap(), "$target123");
}

#[test]
fn test_event_relationship_chain() {
    let thread_root = json!({
        "event_id": "$root123",
        "room_id": "!room123:example.com",
        "type": "m.room.message"
    });

    let reply = json!({
        "event_id": "$reply456",
        "room_id": "!room123:example.com",
        "type": "m.room.message",
        "m.relates_to": {
            "event_id": "$root123",
            "rel_type": "m.reply"
        }
    });

    assert!(thread_root.get("event_id").is_some());
    assert!(reply.get("m.relates_to").is_some());
}

#[test]
fn test_reaction_event_structure() {
    let reaction = json!({
        "type": "m.reaction",
        "content": {
            "m.relates_to": {
                "event_id": "$target123",
                "rel_type": "m.annotation",
                "key": "👍"
            }
        }
    });

    assert_eq!(reaction.get("type").unwrap(), "m.reaction");
    let relates_to = reaction.get("content").unwrap().get("m.relates_to").unwrap();
    assert_eq!(relates_to.get("key").unwrap(), "👍");
}

#[test]
fn test_sticker_event_structure() {
    let sticker = json!({
        "type": "m.sticker",
        "content": {
            "msgtype": "m.image",
            "body": "smile.png",
            "info": {
                "mimetype": "image/png",
                "size": 12345,
                "w": 200,
                "h": 200
            }
        }
    });

    assert_eq!(sticker.get("type").unwrap(), "m.sticker");
    let info = sticker.get("content").unwrap().get("info").unwrap();
    assert_eq!(info.get("w").unwrap(), 200);
    assert_eq!(info.get("h").unwrap(), 200);
}

#[test]
fn test_thread_event_structure() {
    let thread_event = json!({
        "type": "m.room.message",
        "content": {
            "body": "Thread reply",
            "m.relates_to": {
                "event_id": "$thread_root",
                "rel_type": "m.thread",
                "is_falling_back": true
            }
        }
    });

    let relates_to = thread_event.get("content").unwrap().get("m.relates_to").unwrap();
    assert_eq!(relates_to.get("rel_type").unwrap(), "m.thread");
    assert_eq!(relates_to.get("is_falling_back").unwrap(), true);
}

// ── redaction_allowed_period ────────────────────────────────────────────

#[test]
fn test_redaction_allowed_period_blocks_only_old_messages() {
    let period = 60_000_i64; // 1 minute
    let now = 1_700_000_000_000_i64;

    // A recent message is redactable.
    assert!(!redaction_exceeds_allowed_period(period, "m.room.message", now - 30_000, now));
    // A stale message is blocked.
    assert!(redaction_exceeds_allowed_period(period, "m.room.message", now - 120_000, now));
    // Exactly on the boundary is still allowed (`<`, not `<=`).
    assert!(!redaction_exceeds_allowed_period(period, "m.room.message", now - period, now));
    // Non-message events are never blocked, however old.
    assert!(!redaction_exceeds_allowed_period(period, "m.room.name", now - 10_000_000, now));
    assert!(!redaction_exceeds_allowed_period(period, "m.room.member", now - 10_000_000, now));
}

#[test]
fn test_edit_parent_event_id_extracts_replace_target() {
    let edit = json!({
        "body": "* corrected",
        "m.new_content": { "body": "corrected" },
        "m.relates_to": { "rel_type": "m.replace", "event_id": "$original" }
    });
    assert_eq!(edit_parent_event_id(&edit), Some("$original"));
}

#[test]
fn test_edit_parent_event_id_ignores_non_replace_relations() {
    // A reply/thread is not an edit — the redaction age must use the event's
    // own timestamp, not the referenced event's.
    let reply = json!({
        "body": "hi",
        "m.relates_to": { "rel_type": "m.thread", "event_id": "$root" }
    });
    assert_eq!(edit_parent_event_id(&reply), None);
    // A plain message carries no relation at all.
    assert_eq!(edit_parent_event_id(&json!({ "body": "hi" })), None);
    // A replace without a target id yields nothing.
    assert_eq!(edit_parent_event_id(&json!({ "m.relates_to": { "rel_type": "m.replace" } })), None);
}
