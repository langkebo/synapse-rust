//! MSC4156 / spec `via` extraction for `join` and `knock`.
//!
//! Regression context: the join handler previously read a **non-standard
//! body key** `via_servers`, so the standard client payload
//! `{"via":[...]}` (and the spec's `?via=` query parameter) was silently
//! ignored and federated joins fell back to the room-id domain. `knock`
//! ignored `via` entirely.
//!
//! Reference: ruma `join_room_by_id_or_alias` (via is a repeated query
//! parameter) and MSC4156 ("Migrate server_name to via").

use super::{extract_via_servers, ViaQuery};
use crate::routes::extractors::MatrixQuery;

use serde_json::json;

/// Parses a query string the way Axum does for the handlers under test.
fn parse_via_query(query: &str) -> Vec<String> {
    let uri: axum::http::Uri = format!("/_matrix/client/v3/join/x{query}").parse().expect("valid uri");
    MatrixQuery::<ViaQuery>::try_from_uri(&uri).expect("query parses").0.via
}

// ------------------------------------------------------------------
// typed query decoding
// ------------------------------------------------------------------

#[test]
fn reads_repeated_via_query_parameter() {
    assert_eq!(parse_via_query("?via=srv1.example&via=srv2.example"), vec!["srv1.example", "srv2.example"]);
}

#[test]
fn percent_decodes_encoded_via_values() {
    assert_eq!(parse_via_query("?via=srv%3A8448"), vec!["srv:8448"]);
    // `+` is form-encoded space; a bad hint must not turn a join into a 400.
    assert_eq!(parse_via_query("?via=a+b"), vec!["a b"]);
    assert_eq!(parse_via_query("?via=100%"), vec!["100%"]);
    assert_eq!(parse_via_query("?via=%zz"), vec!["%zz"]);
}

#[test]
fn unrelated_query_parameters_are_ignored_by_the_extractor_type() {
    assert_eq!(parse_via_query("?limit=10&dir=f&via=srv1.example"), vec!["srv1.example"]);
}

#[test]
fn absent_via_yields_no_values() {
    assert!(parse_via_query("").is_empty());
}

// ------------------------------------------------------------------
// spec-defined query parameter
// ------------------------------------------------------------------

#[test]
fn drops_empty_via_values() {
    assert_eq!(extract_via_servers(&["".to_string(), "srv1.example".to_string()], None), vec!["srv1.example"]);
}

// ------------------------------------------------------------------
// back-compat: pre-fix body key
// ------------------------------------------------------------------

#[test]
fn falls_back_to_legacy_body_key_when_no_query_via() {
    let legacy = json!(["legacy.example"]);
    assert_eq!(extract_via_servers(&[], Some(&legacy)), vec!["legacy.example"]);
}

#[test]
fn query_via_wins_over_legacy_body_key() {
    let legacy = json!(["legacy.example"]);
    assert_eq!(
        extract_via_servers(&["query.example".to_string()], Some(&legacy)),
        vec!["query.example"],
        "规范参数 `via` 必须优先于遗留 body 键 `via_servers`"
    );
}

#[test]
fn legacy_body_key_ignores_non_string_entries() {
    let legacy = json!(["ok.example", 42, null, {"nested": true}]);
    assert_eq!(extract_via_servers(&[], Some(&legacy)), vec!["ok.example"]);
}

#[test]
fn legacy_body_key_that_is_not_an_array_yields_empty() {
    let legacy = json!("srv1.example");
    assert!(extract_via_servers(&[], Some(&legacy)).is_empty());
}

// ------------------------------------------------------------------
// no hints at all
// ------------------------------------------------------------------

#[test]
fn returns_empty_when_no_via_anywhere() {
    assert!(extract_via_servers(&[], None).is_empty());
    assert!(extract_via_servers(&[], Some(&json!([]))).is_empty());
}
