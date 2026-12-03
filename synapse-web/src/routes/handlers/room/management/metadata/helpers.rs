//! Private helpers shared by the room metadata handlers.

use serde::Deserialize;
use serde_json::{Map, Value};

/// E10: strip null-valued keys from a response object built from a `Room`
/// record. `Room` fields such as `name`/`topic`/`avatar_url` are
/// `Option<String>` and serialize as JSON `null` rather than being absent,
/// but the client-server API expects them omitted.
pub(super) fn remove_null_keys(obj: &mut Map<String, Value>, keys: &[&str]) {
    for key in keys {
        if obj.get(*key).is_some_and(|v| v.is_null()) {
            obj.remove(*key);
        }
    }
}

pub(super) fn parse_u64_query_value(raw: &str) -> Option<u64> {
    raw.parse::<u64>().ok()
}

pub(super) fn parse_bool_query_value(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" => Some(true),
        "0" | "false" | "no" => Some(false),
        _ => None,
    }
}

pub(super) fn deserialize_optional_u64<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    Ok(raw.as_deref().and_then(parse_u64_query_value))
}

pub(super) fn deserialize_optional_bool<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    Ok(raw.as_deref().and_then(parse_bool_query_value))
}
