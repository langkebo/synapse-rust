use super::*;
use serde_json::json;
use synapse_storage::event::{RoomEvent, StateEvent};

fn make_room_event() -> RoomEvent {
    RoomEvent {
        event_id: "$ev1:ex.com".into(),
        room_id: "!room:ex.com".into(),
        user_id: "@alice:ex.com".into(),
        event_type: "m.room.message".into(),
        content: json!({"body": "hello"}),
        state_key: None,
        depth: 5,
        origin_server_ts: 1700000000000,
        processed_ts: 1700000001000,
        not_before: 0,
        status: None,
        origin: "ex.com".into(),
        stream_ordering: Some(100),
        redacts: None,
        unsigned: None,
    }
}

#[test]
fn initial_rooms_omitted_is_surfaced_only_when_nonzero() {
    let body = json!({ "rooms": { "join": {} } });

    let with_omitted = SyncService::with_initial_rooms_omitted(body.clone(), 7);
    assert_eq!(with_omitted["org.synapse_rust.sync.initial_rooms_omitted"], 7);

    let without = SyncService::with_initial_rooms_omitted(body, 0);
    assert!(without.get("org.synapse_rust.sync.initial_rooms_omitted").is_none());
}

// ── event_to_json ────────────────────────────────────────────────

#[test]
fn event_to_json_client_format() {
    let event = make_room_event();
    let json = SyncService::event_to_json(&event, SyncEventFormat::Client);
    assert_eq!(json["type"], "m.room.message");
    assert_eq!(json["event_id"], "$ev1:ex.com");
    assert_eq!(json["room_id"], "!room:ex.com");
    assert_eq!(json["sender"], "@alice:ex.com");
    assert_eq!(json["content"]["body"], "hello");
    assert!(json["unsigned"]["age"].is_i64());
    // Client format excludes depth/origin
    assert!(json.get("depth").is_none());
    assert!(json.get("origin").is_none());
}

#[test]
fn event_to_json_federation_format() {
    let event = make_room_event();
    let json = SyncService::event_to_json(&event, SyncEventFormat::Federation);
    assert_eq!(json["depth"], 5);
    assert_eq!(json["origin"], "ex.com");
}

#[test]
fn event_to_json_with_state_key() {
    let mut event = make_room_event();
    event.state_key = Some("".into());
    let json = SyncService::event_to_json(&event, SyncEventFormat::Client);
    assert_eq!(json["state_key"], "");
}

// ── state_event_to_json ──────────────────────────────────────────

fn make_state_event() -> StateEvent {
    StateEvent {
        event_id: "$se1:ex.com".into(),
        room_id: "!room:ex.com".into(),
        sender: "@alice:ex.com".into(),
        event_type: Some("m.room.member".into()),
        content: json!({"membership": "join"}),
        state_key: Some("@alice:ex.com".into()),
        unsigned: None,
        is_redacted: None,
        origin_server_ts: 1700000000000,
        depth: Some(3),
        processed_ts: Some(1700000001000),
        not_before: None,
        status: None,
        origin: Some("ex.com".into()),
        user_id: None,
        stream_ordering: None,
        prev_events: None,
        auth_events: None,
        signatures: None,
        hashes: None,
    }
}

/// Helper: build a state event of a given type/state_key.
fn state_event_of(event_type: &str, state_key: Option<&str>) -> StateEvent {
    let mut ev = make_state_event();
    ev.event_type = Some(event_type.to_string());
    ev.state_key = state_key.map(|s| s.to_string());
    ev.event_id = format!("${event_type}:ex.com");
    ev
}

/// Fail-closed rule (MSC4311): without `m.room.create` the invitee cannot
/// determine the room version, so the room must be omitted from the invite
/// section rather than sent without critical state.
#[test]
fn stripped_state_is_none_without_create_event() {
    let events = vec![state_event_of("m.room.name", Some(""))];
    assert!(
        SyncService::assemble_room_stripped_state(&events, "@bob:ex.com", "invite_state").is_none(),
        "absence of m.room.create must yield None (fail-closed)"
    );
}

/// With `m.room.create` present the stripped state is produced and carries it.
#[test]
fn stripped_state_is_some_with_create_event() {
    let events = vec![state_event_of("m.room.create", Some("")), state_event_of("m.room.name", Some(""))];
    let value = SyncService::assemble_room_stripped_state(&events, "@bob:ex.com", "invite_state")
        .expect("m.room.create present ⇒ must assemble");
    let types: Vec<&str> = value["invite_state"]["events"]
        .as_array()
        .expect("events array")
        .iter()
        .filter_map(|e| e["type"].as_str())
        .collect();
    assert!(types.contains(&"m.room.create"), "create must be present: {types:?}");
    assert!(types.contains(&"m.room.name"), "name must be present: {types:?}");
}

/// H-2：knock 段与 invite 段**同一份 stripped state 形状**，只是键不同
/// （`knock_state` vs `invite_state`）；`m.room.create` 缺失时同样 fail-closed。
#[test]
fn knock_stripped_state_uses_knock_state_key_and_keeps_create() {
    let events = vec![state_event_of("m.room.create", Some("")), state_event_of("m.room.name", Some(""))];
    let value = SyncService::assemble_room_stripped_state(&events, "@bob:ex.com", "knock_state")
        .expect("m.room.create present ⇒ must assemble");
    assert!(value.get("knock_state").is_some(), "key 必须是 knock_state：{value}");
    assert!(value.get("invite_state").is_none(), "不得复用 invite_state 键：{value}");
    let types: Vec<&str> = value["knock_state"]["events"]
        .as_array()
        .expect("events array")
        .iter()
        .filter_map(|e| e["type"].as_str())
        .collect();
    assert!(types.contains(&"m.room.create"), "create 必须在：{types:?}");

    // fail-closed 与 invite 一致：缺 create 就不下发该房间。
    let without_create = vec![state_event_of("m.room.name", Some(""))];
    assert!(
        SyncService::assemble_room_stripped_state(&without_create, "@bob:ex.com", "knock_state").is_none(),
        "缺 m.room.create 的 knock 房间必须被省略（与 invite 同一判据）"
    );
}

/// `insert_room_stripped_state` 是 invite/knock 两段共用的唯一写入点：
/// 它必须把房间放进传入的 map（而不是"构造出来却没人用"）。
#[test]
fn insert_room_stripped_state_populates_the_target_map() {
    let events = vec![state_event_of("m.room.create", Some(""))];
    let mut target: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    SyncService::insert_room_stripped_state(&mut target, "!knock:b", &events, "@bob:ex.com", "knock_state", "knock");
    assert!(target.contains_key("!knock:b"), "房间必须进入目标段：{target:?}");
    assert!(target["!knock:b"].get("knock_state").is_some());
}

/// Only the invitee's own `m.room.member` event belongs in stripped state;
/// other members' membership events must not leak the room's member list.
#[test]
fn stripped_state_keeps_only_the_invitee_member_event() {
    let events = vec![
        state_event_of("m.room.create", Some("")),
        state_event_of("m.room.member", Some("@bob:ex.com")),
        state_event_of("m.room.member", Some("@carol:ex.com")),
    ];
    let value =
        SyncService::assemble_room_stripped_state(&events, "@bob:ex.com", "invite_state").expect("create present");
    let state_keys: Vec<&str> = value["invite_state"]["events"]
        .as_array()
        .expect("events array")
        .iter()
        .filter(|e| e["type"] == "m.room.member")
        .filter_map(|e| e["state_key"].as_str())
        .collect();
    assert_eq!(
        state_keys,
        vec!["@bob:ex.com"],
        "only the invitee's membership event may be included (no member-list leak)"
    );
}

#[test]
fn state_event_to_json_client_format() {
    let event = make_state_event();
    let json = SyncService::state_event_to_json(&event, SyncEventFormat::Client);
    assert_eq!(json["type"], "m.room.member");
    assert_eq!(json["event_id"], "$se1:ex.com");
    assert_eq!(json["state_key"], "@alice:ex.com");
    assert_eq!(json["sender"], "@alice:ex.com");
    assert_eq!(json["content"]["membership"], "join");
    assert!(json["unsigned"]["age"].is_i64());
    assert!(json.get("depth").is_none());
}

#[test]
fn state_event_to_json_falls_back_to_sender() {
    let mut event = make_state_event();
    event.user_id = Some("@bob:ex.com".into());
    let json = SyncService::state_event_to_json(&event, SyncEventFormat::Client);
    assert_eq!(json["sender"], "@bob:ex.com");
}

#[test]
fn state_event_to_json_falls_back_to_default_event_type() {
    let mut event = make_state_event();
    event.event_type = None;
    let json = SyncService::state_event_to_json(&event, SyncEventFormat::Client);
    assert_eq!(json["type"], "m.room.message");
}

// ── build_room_sync_value ─────────────────────────────────────────

#[test]
fn build_room_sync_value_prev_batch_uses_composite_token() {
    // ISSUE 2.1.1: prev_batch 必须为复合 `t{ts}_{stream}` 格式，
    // 与 /messages 的 generate_pagination_token 对齐，避免 backfill
    // 时同毫秒事件被跳过。
    let event = make_room_event(); // origin_server_ts=1700000000000, stream_ordering=Some(100)
    let request = BuildRoomSyncValueRequest {
        events: vec![event],
        state_list: vec![],
        ephemeral_events: vec![],
        account_data_events: vec![],
        timeline_limit: 10,
        counts: RoomSyncCounts { highlight_count: 0, notification_count: 0 },
        event_fields: None,
        event_format: SyncEventFormat::Client,
        use_state_after: false,
        state_after_is_unstable: false,
    };
    let value = SyncService::build_room_sync_value(request);
    let prev_batch = value["timeline"]["prev_batch"].as_str().unwrap();
    assert_eq!(prev_batch, "t1700000000000_100");
}

#[test]
fn build_room_sync_value_prev_batch_falls_back_to_legacy_when_no_stream() {
    // 无 stream_ordering 的事件退化为 legacy `t{ts}`，保持向后兼容。
    let mut event = make_room_event();
    event.stream_ordering = None;
    let request = BuildRoomSyncValueRequest {
        events: vec![event],
        state_list: vec![],
        ephemeral_events: vec![],
        account_data_events: vec![],
        timeline_limit: 10,
        counts: RoomSyncCounts { highlight_count: 0, notification_count: 0 },
        event_fields: None,
        event_format: SyncEventFormat::Client,
        use_state_after: false,
        state_after_is_unstable: false,
    };
    let value = SyncService::build_room_sync_value(request);
    let prev_batch = value["timeline"]["prev_batch"].as_str().unwrap();
    assert_eq!(prev_batch, "t1700000000000");
}

// ── MSC4222: `state_after` opt-in（规范形状）──────────────────────────
// proposals/4222：客户端 `?use_state_after=true` opt-in 后，房间段**省略 `state`**、
// 改为 `state_after`（**必须出现**，可为空）；用不稳定拼写 opt-in 时响应字段镜像为
// `org.matrix.msc4222.state_after`。未 opt-in 的默认路径逐字不变（现有 /sync 快照即回归网）。

/// Build a minimal JSON state event value (mimics what `state_event_to_json` produces).
fn make_state_event_value(event_id: &str, event_type: &str, origin_server_ts: i64) -> Value {
    json!({
        "type": event_type,
        "event_id": event_id,
        "origin_server_ts": origin_server_ts,
        "sender": "@alice:ex.com",
        "content": {},
    })
}

fn state_after_value_request(
    use_state_after: bool,
    state_after_is_unstable: bool,
    state_list: Vec<Value>,
) -> BuildRoomSyncValueRequest<'static> {
    BuildRoomSyncValueRequest {
        events: Vec::new(),
        state_list,
        ephemeral_events: Vec::new(),
        account_data_events: Vec::new(),
        timeline_limit: 10,
        counts: RoomSyncCounts { highlight_count: 0, notification_count: 0 },
        event_fields: None,
        event_format: SyncEventFormat::Client,
        use_state_after,
        state_after_is_unstable,
    }
}

#[test]
fn msc4222_opt_in_replaces_state_with_state_after() {
    let state = vec![make_state_event_value("$s:ex.com", "m.room.name", 1000)];
    let value = SyncService::build_room_sync_value(state_after_value_request(true, false, state));
    assert!(value.get("state").is_none(), "opt-in 后必须**省略** `state`：{value}");
    let events = value["state_after"]["events"].as_array().expect("state_after.events 必须是数组");
    assert_eq!(events.len(), 1, "state_after 必须带上本次同步的状态变化");
    assert_eq!(events[0]["event_id"], "$s:ex.com");
}

#[test]
fn msc4222_unstable_opt_in_mirrors_the_unstable_field_name() {
    let value = SyncService::build_room_sync_value(state_after_value_request(
        true,
        true,
        vec![make_state_event_value("$s:ex.com", "m.room.name", 1000)],
    ));
    assert!(value.get("state").is_none(), "不稳定拼写同样要省略 `state`");
    assert!(
        value.get("org.matrix.msc4222.state_after").is_some(),
        "用不稳定参数 opt-in 时字段必须镜像为 org.matrix.msc4222.state_after：{value}"
    );
    assert!(value.get("state_after").is_none(), "不得同时给出稳定名：{value}");
}

#[test]
fn msc4222_state_after_is_present_even_when_empty() {
    // 规范：支持该 MSC 的服务端**必须**返回该字段，即使为空。
    let value = SyncService::build_room_sync_value(state_after_value_request(true, false, Vec::new()));
    assert!(value.get("state_after").is_some(), "空也必须出现：{value}");
    assert_eq!(value["state_after"]["events"].as_array().expect("array").len(), 0);
}

#[test]
fn msc4222_default_keeps_state_and_never_emits_state_after() {
    let state = vec![make_state_event_value("$s:ex.com", "m.room.name", 1000)];
    let value = SyncService::build_room_sync_value(state_after_value_request(false, false, state));
    assert_eq!(value["state"]["events"].as_array().expect("array").len(), 1, "默认路径必须照旧：{value}");
    assert!(value.get("state_after").is_none(), "未 opt-in 不得出现 state_after：{value}");
    assert!(value.get("org.matrix.msc4222.state_after").is_none());
}
