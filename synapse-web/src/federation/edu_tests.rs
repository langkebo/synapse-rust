//! `edu.rs` 的单元测试（2026-11-21 外置：`check_file_size_ratchet.py` 冻结了父文件上限）。
//!
//! 仍是 `federation::edu` 的子模块，`use super::*` 语义不变。

use super::*;
use serde_json::json;

// --- parse_profile_update_content ---

#[test]
fn test_parse_profile_update_content_all_fields() {
    let content = json!({
        "user_id": "@alice:example.com",
        "displayname": "Alice",
        "avatar_url": "mxc://example.com/abc"
    });
    let (user_id, displayname, avatar_url) =
        parse_profile_update_content(&content).expect("should parse valid content");
    assert_eq!(user_id, "@alice:example.com");
    assert_eq!(displayname, Some("Alice"));
    assert_eq!(avatar_url, Some("mxc://example.com/abc"));
}

#[test]
fn test_parse_profile_update_content_user_id_only() {
    let content = json!({
        "user_id": "@bob:matrix.org",
    });
    let (user_id, displayname, avatar_url) =
        parse_profile_update_content(&content).expect("should parse with user_id only");
    assert_eq!(user_id, "@bob:matrix.org");
    assert_eq!(displayname, None);
    assert_eq!(avatar_url, None);
}

#[test]
fn test_parse_profile_update_content_missing_user_id() {
    let content = json!({
        "displayname": "Alice",
        "avatar_url": "mxc://example.com/abc"
    });
    assert!(parse_profile_update_content(&content).is_none());
}

#[test]
fn test_parse_profile_update_content_empty_content() {
    let content = json!({});
    assert!(parse_profile_update_content(&content).is_none());
}

// --- validate_profile_update_content ---

#[test]
fn test_validate_profile_update_content_valid_with_matching_origin() {
    let edu = json!({
        "content": {
            "user_id": "@alice:example.com",
            "displayname": "Alice",
        }
    });
    let (user_id, displayname, avatar_url) =
        validate_profile_update_content(&edu, "example.com").expect("valid content with matching origin");
    assert_eq!(user_id, "@alice:example.com");
    assert_eq!(displayname, Some("Alice"));
    assert_eq!(avatar_url, None);
}

#[test]
fn test_validate_profile_update_content_origin_mismatch_rejected() {
    let edu = json!({
        "content": {
            "user_id": "@alice:example.com",
            "displayname": "Alice",
        }
    });
    // Origin mismatch: user_id domain ≠ origin server — reject to prevent
    // an EDU sender claiming a user that doesn't belong to their server.
    assert!(validate_profile_update_content(&edu, "evil.com").is_none());
}

#[test]
fn test_validate_profile_update_content_origin_mismatch_localpart() {
    // Localpart-only user IDs (no colon) are always rejected by
    // `user_matches_origin`, which prevents bypassing the origin check.
    let edu = json!({
        "content": {
            "user_id": "alice",
        }
    });
    assert!(validate_profile_update_content(&edu, "example.com").is_none());
}

#[test]
fn test_validate_profile_update_content_missing_content() {
    let edu = json!({
        "edu_type": "m.profile_update",
        // no "content" field
    });
    assert!(validate_profile_update_content(&edu, "example.com").is_none());
}

#[test]
fn test_validate_profile_update_content_missing_user_id() {
    let edu = json!({
        "content": {
            "displayname": "Alice",
        }
    });
    assert!(validate_profile_update_content(&edu, "example.com").is_none());
}

#[test]
fn test_validate_profile_update_content_empty_content_object() {
    let edu = json!({
        "content": {}
    });
    assert!(validate_profile_update_content(&edu, "example.com").is_none());
}

// --- presence: parse_presence_push + validate_presence_update ---

#[test]
fn test_parse_presence_push_present() {
    let edu = json!({
        "content": { "push": [{ "user_id": "@alice:example.com" }] }
    });
    let push = parse_presence_push(&edu).expect("should extract push array");
    assert_eq!(push.len(), 1);
}

#[test]
fn test_parse_presence_push_missing() {
    let edu = json!({ "content": {} });
    assert!(parse_presence_push(&edu).is_none());
    let edu = json!({});
    assert!(parse_presence_push(&edu).is_none());
}

#[test]
fn test_validate_presence_update_valid_with_defaults() {
    let update = json!({ "user_id": "@alice:example.com" });
    let (user_id, presence_str, status_msg) = validate_presence_update(&update, "example.com").expect("valid entry");
    assert_eq!(user_id, "@alice:example.com");
    assert_eq!(presence_str, "online"); // default
    assert_eq!(status_msg, None);
}

#[test]
fn test_validate_presence_update_explicit_fields() {
    let update = json!({
        "user_id": "@alice:example.com",
        "presence": "unavailable",
        "status_msg": "away"
    });
    let (user_id, presence_str, status_msg) = validate_presence_update(&update, "example.com").expect("valid entry");
    assert_eq!(user_id, "@alice:example.com");
    assert_eq!(presence_str, "unavailable");
    assert_eq!(status_msg, Some("away"));
}

#[test]
fn test_validate_presence_update_origin_mismatch_rejected() {
    let update = json!({ "user_id": "@alice:example.com" });
    assert!(validate_presence_update(&update, "evil.com").is_none());
}

#[test]
fn test_validate_presence_update_missing_user_id() {
    let update = json!({ "presence": "online" });
    assert!(validate_presence_update(&update, "example.com").is_none());
}

#[test]
fn test_validate_presence_update_localpart_only_user_id_rejected() {
    let update = json!({ "user_id": "alice" });
    assert!(validate_presence_update(&update, "example.com").is_none());
}

// --- typing: extract_typing_room_id + filter_typing_user_ids ---

#[test]
fn test_extract_typing_room_id_present() {
    let edu = json!({ "room_id": "!room:example.com" });
    assert_eq!(extract_typing_room_id(&edu), Some("!room:example.com"));
}

#[test]
fn test_extract_typing_room_id_missing() {
    let edu = json!({});
    assert!(extract_typing_room_id(&edu).is_none());
}

#[test]
fn test_filter_typing_user_ids_filters_by_origin() {
    let edu = json!({
        "content": {
            "user_ids": ["@alice:example.com", "@bob:other.com", "@carol:example.com"]
        }
    });
    let ids = filter_typing_user_ids(&edu, "example.com").expect("user_ids array present");
    assert_eq!(ids, vec!["@alice:example.com".to_string(), "@carol:example.com".to_string()]);
}

#[test]
fn test_filter_typing_user_ids_missing_content_is_dropped() {
    let edu = json!({});
    assert!(filter_typing_user_ids(&edu, "example.com").is_none());
}

#[test]
fn test_filter_typing_user_ids_empty_array_is_meaningful() {
    // An explicit empty list is the "nobody is typing" signal, not a malformed EDU.
    let edu = json!({ "content": { "user_ids": [] } });
    assert_eq!(filter_typing_user_ids(&edu, "example.com"), Some(Vec::new()));
}

#[test]
fn test_filter_typing_user_ids_invalid_entries_filtered() {
    let edu = json!({
        "content": {
            "user_ids": [123, "@alice:example.com", null]
        }
    });
    let ids = filter_typing_user_ids(&edu, "example.com").expect("user_ids array present");
    assert_eq!(ids, vec!["@alice:example.com".to_string()]);
}

#[path = "edu_tests_device_list.rs"]
mod device_list_tests;

/// P2-4: the historical-user-id predicate is shared by every inbound EDU
/// parser, not only device-list updates. Presence, typing and to-device all
/// drop `@bad user:example.com`; receipts and the remaining user-keyed
/// handlers call the same predicate inline.
#[test]
fn test_non_compliant_user_id_dropped_across_edu_handlers() {
    let bad = "@bad user:example.com";
    let good = "@ok:example.com";

    let presence = json!({ "content": { "push": [{ "user_id": bad, "presence": "online" }] } });
    let push = parse_presence_push(&presence).expect("push array should parse");
    assert!(validate_presence_update(&push[0], "example.com").is_none());

    let typing = json!({ "room_id": "!r:example.com", "content": { "user_ids": [bad, good] } });
    assert_eq!(
        filter_typing_user_ids(&typing, "example.com").expect("user_ids array should parse"),
        vec![good.to_string()]
    );

    let to_device = json!({ "sender": bad, "type": "m.room_key", "content": { "messages": {} } });
    assert!(validate_direct_to_device_content(&to_device, "example.com").is_none());

    // Receipts (and signing-key / profile / delayed-event) gate inline on the
    // same predicate; assert it directly so the rule stays single-sourced.
    assert!(!user_is_acceptable_from_origin(bad, "example.com"));
    assert!(user_is_acceptable_from_origin(good, "example.com"));
}

// --- direct_to_device: validate_direct_to_device_content ---

#[test]
fn test_validate_direct_to_device_content_valid() {
    let edu = json!({
        "sender": "@alice:example.com",
        "type": "m.room_key",
        "content": { "messages": { "@bob:example.com": { "DEV": {} } } }
    });
    let (sender, event_type, messages) = validate_direct_to_device_content(&edu, "example.com").expect("valid EDU");
    assert_eq!(sender, "@alice:example.com");
    assert_eq!(event_type, "m.room_key");
    assert!(messages.as_object().is_some());
    assert!(messages.get("@bob:example.com").and_then(|v| v.get("DEV")).is_some());
}

#[test]
fn test_validate_direct_to_device_content_origin_mismatch() {
    let edu = json!({
        "sender": "@alice:example.com",
        "type": "m.room_key",
        "content": { "messages": {} }
    });
    assert!(validate_direct_to_device_content(&edu, "evil.com").is_none());
}

#[test]
fn test_validate_direct_to_device_content_missing_sender() {
    let edu = json!({ "type": "m.room_key", "content": { "messages": {} } });
    assert!(validate_direct_to_device_content(&edu, "example.com").is_none());
}

#[test]
fn test_validate_direct_to_device_content_empty_type() {
    let edu = json!({ "sender": "@alice:example.com", "type": "", "content": { "messages": {} } });
    assert!(validate_direct_to_device_content(&edu, "example.com").is_none());
}

#[test]
fn test_validate_direct_to_device_content_missing_messages() {
    let edu = json!({ "sender": "@alice:example.com", "type": "m.room_key", "content": {} });
    assert!(validate_direct_to_device_content(&edu, "example.com").is_none());
}

#[test]
fn test_validate_direct_to_device_content_sender_localpart_only_rejected() {
    // sender without `:domain` must not pass the origin gate.
    let edu = json!({ "sender": "alice", "type": "m.room_key", "content": { "messages": {} } });
    assert!(validate_direct_to_device_content(&edu, "example.com").is_none());
}

#[test]
fn test_validate_direct_to_device_content_missing_type() {
    // No `type` field at all → empty-string default → dropped.
    let edu = json!({ "sender": "@alice:example.com", "content": { "messages": {} } });
    assert!(validate_direct_to_device_content(&edu, "example.com").is_none());
}

#[test]
fn test_validate_direct_to_device_content_type_not_string() {
    let edu = json!({ "sender": "@alice:example.com", "type": 123, "content": { "messages": {} } });
    assert!(validate_direct_to_device_content(&edu, "example.com").is_none());
}

#[test]
fn test_validate_direct_to_device_content_missing_content() {
    let edu = json!({ "sender": "@alice:example.com", "type": "m.room_key" });
    assert!(validate_direct_to_device_content(&edu, "example.com").is_none());
}

// --- direct_to_device: collect_to_device_messages (flattening + limits) ---

#[test]
fn test_collect_to_device_messages_flattens_and_preserves_order() {
    let messages = json!({
        "@bob:example.com": { "DEV1": { "ciphertext": "a" }, "DEV2": { "ciphertext": "b" } },
        "@carol:example.com": { "DEV3": { "ciphertext": "c" } }
    });
    let (batches, dropped) = collect_to_device_messages(&messages);
    assert_eq!(dropped, 0);
    assert_eq!(batches.len(), 3);
    assert_eq!(batches[0].0, "@bob:example.com");
    assert_eq!(batches[0].1, "DEV1");
    assert_eq!(batches[1].1, "DEV2");
    assert_eq!(batches[2].0, "@carol:example.com");
}

#[test]
fn test_collect_to_device_messages_empty_map() {
    let messages = json!({});
    let (batches, dropped) = collect_to_device_messages(&messages);
    assert!(batches.is_empty());
    assert_eq!(dropped, 0);
}

#[test]
fn test_collect_to_device_messages_not_object_drops_whole_edu() {
    // Previously this fell through the `if let Some(msg_map)` and produced
    // a silent all-zero result; now it must count as dropped.
    let messages = json!("not-an-object");
    let (batches, dropped) = collect_to_device_messages(&messages);
    assert!(batches.is_empty());
    assert_eq!(dropped, 1);
}

#[test]
fn test_collect_to_device_messages_device_map_not_object_skipped() {
    let messages = json!({
        "@bob:example.com": "malformed",
        "@carol:example.com": { "DEV": { "ok": true } }
    });
    let (batches, dropped) = collect_to_device_messages(&messages);
    assert_eq!(dropped, 0, "non-object device map is skipped, not counted");
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].0, "@carol:example.com");
}

#[test]
fn test_collect_to_device_messages_recipient_cap_exceeded() {
    // Build 5000 valid + 3 over-cap entries; the over-cap ones must be
    // dropped and the first 5000 kept.
    let mut devices = serde_json::Map::new();
    for i in 0..5003 {
        devices.insert(format!("DEV{i}"), json!({ "idx": i }));
    }
    let messages = json!({ "@bob:example.com": devices });
    let (batches, dropped) = collect_to_device_messages(&messages);
    assert_eq!(batches.len(), MAX_FEDERATION_TO_DEVICE_RECIPIENTS);
    assert_eq!(dropped, 3);
}

#[test]
fn test_collect_to_device_messages_recipient_cap_exactly_at_limit_kept() {
    let mut devices = serde_json::Map::new();
    for i in 0..MAX_FEDERATION_TO_DEVICE_RECIPIENTS {
        devices.insert(format!("DEV{i}"), json!({ "idx": i }));
    }
    let messages = json!({ "@bob:example.com": devices });
    let (batches, dropped) = collect_to_device_messages(&messages);
    assert_eq!(batches.len(), MAX_FEDERATION_TO_DEVICE_RECIPIENTS);
    assert_eq!(dropped, 0, "exactly at the limit must not drop");
}

#[test]
fn test_collect_to_device_messages_oversized_content_dropped() {
    // 64KB limit: build content larger than the cap.
    let big = "x".repeat(MAX_FEDERATION_TO_DEVICE_MSG_BYTES + 1);
    let messages = json!({
        "@bob:example.com": {
            "DEV_BIG": { "payload": big },
            "DEV_OK": { "payload": "small" }
        }
    });
    let (batches, dropped) = collect_to_device_messages(&messages);
    assert_eq!(dropped, 1);
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].1, "DEV_OK");
}

#[test]
fn test_exceeds_to_device_recipient_limit_boundary() {
    assert!(!exceeds_to_device_recipient_limit(0));
    assert!(!exceeds_to_device_recipient_limit(MAX_FEDERATION_TO_DEVICE_RECIPIENTS));
    assert!(exceeds_to_device_recipient_limit(MAX_FEDERATION_TO_DEVICE_RECIPIENTS + 1));
}

#[test]
fn test_exceeds_to_device_msg_size_boundary() {
    let small = json!({ "a": 1 });
    assert!(!exceeds_to_device_msg_size(&small));
    let big = json!({ "payload": "x".repeat(MAX_FEDERATION_TO_DEVICE_MSG_BYTES + 1) });
    assert!(exceeds_to_device_msg_size(&big));
}

// --- receipt: parse_receipt_content ---

#[test]
fn test_parse_receipt_content_present() {
    let edu = json!({ "content": { "!room:example.com": {} } });
    assert!(parse_receipt_content(&edu).is_some());
}

#[test]
fn test_parse_receipt_content_missing() {
    let edu = json!({});
    assert!(parse_receipt_content(&edu).is_none());
}

#[test]
fn test_parse_receipt_content_not_object() {
    let edu = json!({ "content": [] });
    assert!(parse_receipt_content(&edu).is_none());
}

// --- signing_key_update: validate_signing_key_type + parse_signing_key_content ---

#[test]
fn test_validate_signing_key_type_valid() {
    assert!(validate_signing_key_type("master_key"));
    assert!(validate_signing_key_type("self_signing_key"));
    assert!(validate_signing_key_type("user_signing_key"));
}

#[test]
fn test_validate_signing_key_type_invalid() {
    assert!(!validate_signing_key_type("unknown_key"));
    assert!(!validate_signing_key_type(""));
    assert!(!validate_signing_key_type("master"));
}

// --- receipts: B13-4 (private receipts) + B19 (joined users only) ---

#[test]
fn test_private_receipt_types_are_not_federated() {
    assert!(is_private_receipt_type("m.read.private"));
    assert!(!is_private_receipt_type("m.read"));
    assert!(!is_private_receipt_type("m.fully_read"));
}

#[test]
fn test_federated_receipts_require_joined_membership() {
    assert!(receipt_user_is_joined(Some("join")));
    assert!(!receipt_user_is_joined(Some("invite")));
    assert!(!receipt_user_is_joined(Some("leave")));
    assert!(!receipt_user_is_joined(Some("ban")));
    assert!(!receipt_user_is_joined(None));
}

#[path = "edu_tests_more.rs"]
mod more;
