//! Device-list-update EDU validation tests (`validate_device_list_update_content`).
//!
//! Split out of `edu_tests.rs` to stay under the file-size ratchet ceiling.

use super::*;
use serde_json::json;

// --- device_list_update: validate_device_list_update_content ---

#[test]
fn test_validate_device_list_update_content_valid_updated() {
    let edu = json!({
        "content": { "user_id": "@alice:example.com", "device_id": "DEV", "stream_id": 42 }
    });
    let (user_id, device_id, stream_id, change_type) =
        validate_device_list_update_content(&edu, "example.com").expect("valid entry");
    assert_eq!(user_id, "@alice:example.com");
    assert_eq!(device_id, Some("DEV"));
    assert_eq!(stream_id, 42);
    assert_eq!(change_type, "updated");
}

#[test]
fn test_validate_device_list_update_content_deleted_flag() {
    let edu = json!({
        "content": { "user_id": "@alice:example.com", "deleted": true }
    });
    let (_, _, _, change_type) = validate_device_list_update_content(&edu, "example.com").expect("valid entry");
    assert_eq!(change_type, "deleted");
}

#[test]
fn test_validate_device_list_update_content_origin_mismatch() {
    let edu = json!({ "content": { "user_id": "@alice:example.com" } });
    assert!(validate_device_list_update_content(&edu, "evil.com").is_none());
}

#[test]
fn test_validate_device_list_update_content_missing_content() {
    let edu = json!({});
    assert!(validate_device_list_update_content(&edu, "example.com").is_none());
}

#[test]
fn test_validate_device_list_update_content_missing_user_id() {
    let edu = json!({ "content": { "device_id": "DEV" } });
    assert!(validate_device_list_update_content(&edu, "example.com").is_none());
}

#[test]
fn test_validate_device_list_update_content_localpart_only_rejected() {
    // A bare localpart (no `:domain`) must not pass the origin gate.
    let edu = json!({ "content": { "user_id": "alice", "device_id": "DEV" } });
    assert!(validate_device_list_update_content(&edu, "example.com").is_none());
}

#[test]
fn test_validate_device_list_update_content_missing_device_id_allowed() {
    // `device_id` is optional: a user-level device-list change (e.g. all
    // devices deleted) legitimately omits it.
    let edu = json!({ "content": { "user_id": "@alice:example.com", "stream_id": 7 } });
    let (user_id, device_id, stream_id, change_type) =
        validate_device_list_update_content(&edu, "example.com").expect("valid entry");
    assert_eq!(user_id, "@alice:example.com");
    assert_eq!(device_id, None);
    assert_eq!(stream_id, 7);
    assert_eq!(change_type, "updated");
}

#[test]
fn test_validate_device_list_update_content_missing_stream_id_defaults_to_now() {
    let before = current_timestamp_millis();
    let edu = json!({ "content": { "user_id": "@alice:example.com", "device_id": "DEV" } });
    let (_, _, stream_id, _) = validate_device_list_update_content(&edu, "example.com").expect("valid entry");
    let after = current_timestamp_millis();
    assert!(stream_id >= before && stream_id <= after, "stream_id should fall back to current ms timestamp");
}

#[test]
fn test_validate_device_list_update_content_non_integer_stream_id_defaults() {
    // Spec says stream_id is an integer; a non-numeric value must not
    // poison the persisted change with 0 — it falls back to wall clock.
    let edu = json!({ "content": { "user_id": "@alice:example.com", "stream_id": "not-a-number" } });
    let (_, _, stream_id, _) = validate_device_list_update_content(&edu, "example.com").expect("valid entry");
    assert!(stream_id > 1_700_000_000_000, "expected ms-epoch fallback, got {stream_id}");
}

#[test]
fn test_validate_device_list_update_content_non_bool_deleted_treated_as_updated() {
    // `deleted` must be a real boolean to flip the change type; a string
    // or number is spec-invalid and must not silently delete devices.
    let edu = json!({ "content": { "user_id": "@alice:example.com", "deleted": "true" } });
    let (_, _, _, change_type) = validate_device_list_update_content(&edu, "example.com").expect("valid entry");
    assert_eq!(change_type, "updated");
}

#[test]
fn test_validate_device_list_update_content_deleted_false_is_updated() {
    let edu = json!({ "content": { "user_id": "@alice:example.com", "deleted": false } });
    let (_, _, _, change_type) = validate_device_list_update_content(&edu, "example.com").expect("valid entry");
    assert_eq!(change_type, "updated");
}

#[test]
fn test_validate_device_list_update_content_malformed_content_type() {
    // content is not an object → whole EDU dropped.
    let edu = json!({ "content": "string" });
    assert!(validate_device_list_update_content(&edu, "example.com").is_none());
}

#[test]
fn test_validate_device_list_update_content_user_id_not_string() {
    let edu = json!({ "content": { "user_id": 42 } });
    assert!(validate_device_list_update_content(&edu, "example.com").is_none());
}

#[test]
fn test_validate_device_list_update_content_non_compliant_localpart_rejected() {
    // Synapse PR #20115 / "Historical user IDs": a device-list update for a
    // user whose localpart is empty or holds characters outside U+0021..=U+007E
    // must be dropped even though the origin matches.
    for user_id in ["@:example.com", "@bob smith:example.com", "@bo\u{7f}b:example.com", "@\u{e9}b:example.com"] {
        let edu = json!({ "content": { "user_id": user_id, "device_id": "DEV" } });
        assert!(
            validate_device_list_update_content(&edu, "example.com").is_none(),
            "non-compliant localpart {user_id:?} must be dropped"
        );
    }
}

#[test]
fn test_validate_device_list_update_content_compliant_localpart_accepted() {
    // Boundary: U+0021 and U+007E are the last compliant characters.
    let edu = json!({ "content": { "user_id": "@!!~~:example.com", "device_id": "DEV" } });
    let (user_id, _, _, _) =
        validate_device_list_update_content(&edu, "example.com").expect("compliant localpart must pass");
    assert_eq!(user_id, "@!!~~:example.com");
}
