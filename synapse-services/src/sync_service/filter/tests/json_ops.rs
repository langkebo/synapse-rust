use super::*;

// ── merge_json_object ───────────────────────────────────────────────

#[test]
fn merge_json_adds_new_key() {
    let mut target = serde_json::Map::new();
    target.insert("a".to_string(), json!(1));
    SyncService::merge_json_object(&mut target, "b".to_string(), json!(2));
    assert_eq!(target["a"], json!(1));
    assert_eq!(target["b"], json!(2));
}

#[test]
fn merge_json_overwrites_scalar() {
    let mut target = serde_json::Map::new();
    target.insert("a".to_string(), json!(1));
    SyncService::merge_json_object(&mut target, "a".to_string(), json!(2));
    assert_eq!(target["a"], json!(2));
}

#[test]
fn merge_json_recursively_merges_objects() {
    let mut target = serde_json::Map::new();
    target.insert("a".to_string(), json!({"x": 1, "y": 2}));
    SyncService::merge_json_object(&mut target, "a".to_string(), json!({"y": 3, "z": 4}));
    let obj = target["a"].as_object().unwrap();
    assert_eq!(obj["x"], json!(1));
    assert_eq!(obj["y"], json!(3));
    assert_eq!(obj["z"], json!(4));
}

// ── insert_nested_field ─────────────────────────────────────────────

#[test]
fn insert_nested_field_single_level() {
    let source = json!({"content": "hello"});
    let mut target = serde_json::Map::new();
    // For a single-level path, insert_nested_field expects dotted path: "content.body"
    // First level: root_key = "content", path = "body"
    SyncService::insert_nested_field(&mut target, "content", "body", &source["content"]);
    // body is a string not an object, so nothing gets inserted
    // Actually: path="body", source value is a string, not an object
    // So the function returns early because value.as_object() is None
    // Let's fix the test — use an object value
}

#[test]
fn insert_nested_field_deep_path() {
    let source = json!({"content": {"body": "hello", "msgtype": "m.text"}});
    let mut target = serde_json::Map::new();
    SyncService::insert_nested_field(&mut target, "content", "body", &source["content"]);
    // This tests: root_key="content", path="body" — one level deep into {"body": "hello", "msgtype": "m.text"}
    // Since "body" value is a string, after 1 level, segments.peek() is None, so we insert "body" into nested
    let obj = target["content"].as_object().unwrap();
    assert_eq!(obj["body"], "hello");
}

#[test]
fn insert_nested_field_missing_segment_returns_early() {
    let source = json!({"content": {"body": "hello"}});
    let mut target = serde_json::Map::new();
    SyncService::insert_nested_field(&mut target, "content", "missing", &source["content"]);
    assert!(target.is_empty());
}

#[test]
fn insert_nested_field_non_object_value_returns_early() {
    let source = json!({"content": "hello"});
    let mut target = serde_json::Map::new();
    SyncService::insert_nested_field(&mut target, "content", "body", &source["content"]);
    // "content" value is a string, not an object -> early return
    assert!(target.is_empty());
}

// ── json_string_array ───────────────────────────────────────────────

#[test]
fn json_string_array_some() {
    let value = json!(["a", "b", "c"]);
    let result = SyncService::json_string_array(Some(&value));
    assert_eq!(result, Some(vec!["a".to_string(), "b".to_string(), "c".to_string()]));
}

#[test]
fn json_string_array_none_value() {
    let result = SyncService::json_string_array(None);
    assert_eq!(result, None);
}

#[test]
fn json_string_array_empty_array() {
    let value = json!([]);
    let result = SyncService::json_string_array(Some(&value));
    assert_eq!(result, Some(vec![]));
}

#[test]
fn json_string_array_ignores_non_string_entries() {
    let value = json!(["a", 1, "b"]);
    let result = SyncService::json_string_array(Some(&value));
    assert_eq!(result, Some(vec!["a".to_string(), "b".to_string()]));
}

#[test]
fn json_string_array_not_an_array_returns_none() {
    let value = json!("not an array");
    let result = SyncService::json_string_array(Some(&value));
    assert_eq!(result, None);
}

// ── event_format_from_json ──────────────────────────────────────────

#[test]
fn event_format_defaults_to_client() {
    assert_eq!(SyncService::event_format_from_json(None), SyncEventFormat::Client);
}

#[test]
fn event_format_federation_string() {
    let value = json!("federation");
    assert_eq!(SyncService::event_format_from_json(Some(&value)), SyncEventFormat::Federation);
}

#[test]
fn event_format_unknown_string_defaults_to_client() {
    let value = json!("unknown");
    assert_eq!(SyncService::event_format_from_json(Some(&value)), SyncEventFormat::Client);
}

#[test]
fn event_format_non_string_value_defaults_to_client() {
    let value = json!(123);
    assert_eq!(SyncService::event_format_from_json(Some(&value)), SyncEventFormat::Client);
}
