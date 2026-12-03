use super::helpers::{parse_bool_query_value, parse_u64_query_value};
use super::RoomRetentionPolicyRequest;

#[test]
fn test_room_sync_parse_u64_query_value_accepts_decimal_string() {
    assert_eq!(parse_u64_query_value("30000"), Some(30000));
    assert_eq!(parse_u64_query_value("0"), Some(0));
}

#[test]
fn test_room_sync_parse_bool_query_value_accepts_legacy_forms() {
    assert_eq!(parse_bool_query_value("true"), Some(true));
    assert_eq!(parse_bool_query_value("1"), Some(true));
    assert_eq!(parse_bool_query_value("false"), Some(false));
    assert_eq!(parse_bool_query_value("0"), Some(false));
}

// ── B-5: vendor retention body ──────────────────────────────────────────
//
// The fields are all optional so the endpoint can express "clear this
// value" (`null`) without a separate DELETE. `deny_unknown_fields` keeps a
// typo (`max_lifetime_ms`, the name the plan originally used) from being
// silently ignored — a silently-ignored TTL would look like retention is
// on while nothing expires.

#[test]
fn test_room_retention_request_accepts_empty_object() {
    let body: RoomRetentionPolicyRequest = serde_json::from_str("{}").expect("empty body must be valid");
    assert_eq!(body.max_lifetime, None);
    assert_eq!(body.min_lifetime, None);
    assert_eq!(body.is_expire_on_clients, None);
}

#[test]
fn test_room_retention_request_parses_millisecond_lifetimes() {
    let body: RoomRetentionPolicyRequest =
        serde_json::from_str(r#"{"max_lifetime":604800000,"min_lifetime":0,"is_expire_on_clients":true}"#)
            .expect("full body must parse");
    assert_eq!(body.max_lifetime, Some(604_800_000));
    assert_eq!(body.min_lifetime, Some(0));
    assert_eq!(body.is_expire_on_clients, Some(true));
}

#[test]
fn test_room_retention_request_rejects_unknown_field() {
    // `max_lifetime_ms` is the name the hardening plan originally proposed;
    // it must 400 instead of silently dropping the value.
    let err = serde_json::from_str::<RoomRetentionPolicyRequest>(r#"{"max_lifetime_ms":604800000}"#)
        .expect_err("unknown field must be rejected");
    assert!(err.to_string().contains("unknown field"), "unexpected error: {err}");
}

#[test]
fn test_room_retention_request_accepts_explicit_null() {
    let body: RoomRetentionPolicyRequest =
        serde_json::from_str(r#"{"max_lifetime":null}"#).expect("explicit null must parse as None");
    assert_eq!(body.max_lifetime, None, "null 表示清除该值，而不是 400");
}
