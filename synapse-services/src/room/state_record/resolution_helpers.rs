//! Pure helpers shared by the resolved-state read and write paths.

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use synapse_federation::event_auth::EventData;
use synapse_storage::event::RoomEvent;
use synapse_storage::state_groups::StateGroupStateEntry;

/// `(event_type, state_key)` as the resolver's state-map key.
pub(super) fn state_key_of(event_type: &str, state_key: &str) -> String {
    format!("{event_type}:{state_key}")
}

/// The event IDs of a persisted `prev_events` / `auth_events` column.
pub(super) fn id_array(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|entries| entries.iter().filter_map(|entry| entry.as_str().map(ToString::to_string)).collect())
        .unwrap_or_default()
}

/// One persisted event in the shape state resolution consumes.
pub(super) fn event_data(
    event: &RoomEvent,
    auth_events: Vec<String>,
    prev_events: Vec<String>,
    depth: i64,
) -> EventData {
    EventData {
        event_id: event.event_id.clone(),
        room_id: event.room_id.clone(),
        event_type: event.event_type.clone(),
        auth_events,
        prev_events,
        state_key: event.state_key.clone().map(Value::String),
        content: Some(event.content.clone()),
        sender: event.user_id.clone(),
        origin_server_ts: event.origin_server_ts,
        depth,
    }
}

/// The resolvable `(event_type, state_key) -> event_id` entries of a resolution
/// result, sorted so the state hash is deterministic.
///
/// Entries whose value carries no `event_id` are dropped: the read path serves
/// these rows as state, so an entry that cannot name its event is unusable.
pub(super) fn entries_from_resolved(resolved: &HashMap<String, Value>) -> Vec<StateGroupStateEntry> {
    let mut entries: Vec<StateGroupStateEntry> = resolved
        .iter()
        .filter_map(|(key, value)| {
            let (event_type, state_key) = key.split_once(':')?;
            let event_id = value.get("event_id").and_then(Value::as_str)?;
            Some(StateGroupStateEntry {
                event_type: event_type.to_string(),
                state_key: state_key.to_string(),
                event_id: event_id.to_string(),
            })
        })
        .collect();
    entries.sort_by(|a, b| (&a.event_type, &a.state_key).cmp(&(&b.event_type, &b.state_key)));
    entries
}

/// The record's content hash.
///
/// `state_groups.state_hash` is **globally** unique (`uq_state_groups_hash`), and
/// `create_state_group` upserts on it without touching `room_id`, so the room has
/// to be part of the hash — two rooms with identical state must not share a group.
pub(super) fn state_hash(room_id: &str, entries: &[StateGroupStateEntry]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(room_id.as_bytes());
    let mut sorted: Vec<&StateGroupStateEntry> = entries.iter().collect();
    sorted.sort_by(|a, b| (&a.event_type, &a.state_key).cmp(&(&b.event_type, &b.state_key)));
    for entry in sorted {
        hasher.update(b"\n");
        hasher.update(entry.event_type.as_bytes());
        hasher.update(b"\x1f");
        hasher.update(entry.state_key.as_bytes());
        hasher.update(b"\x1f");
        hasher.update(entry.event_id.as_bytes());
    }
    hex_lower(&hasher.finalize())
}

/// 小写十六进制（无前缀、无分隔符）—— `member_state_hash` 的输出是**持久化**的，
/// 格式必须逐字符稳定：`digest 0.11` 起 `finalize()` 返回 `hybrid_array::Array`，
/// 不再实现 `LowerHex`，所以原来那句 `format!("{:x}", ...)` 从"能编译"变成"编不过"。
/// 顺手改成显式逐字节格式化，避免有人用 `.as_slice()` 之类的变形蒙过编译而改了输出。
pub(super) fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _unused = write!(out, "{byte:02x}");
    }
    out
}
