//! `filter` 的单元测试：按被测函数分组拆到子模块，共享夹具在本模块。

use super::*;
use serde_json::json;
use synapse_storage::RoomEvent;

mod filtering;
mod json_ops;
mod misc;
mod parsing;

fn make_event(event_id: &str, event_type: &str, sender: &str, room_id: &str) -> RoomEvent {
    RoomEvent {
        event_id: event_id.to_string(),
        room_id: room_id.to_string(),
        user_id: sender.to_string(),
        event_type: event_type.to_string(),
        content: serde_json::Value::Null,
        state_key: None,
        depth: 0,
        origin_server_ts: 0,
        processed_ts: 0,
        not_before: 0,
        status: None,
        origin: String::new(),
        stream_ordering: None,
        redacts: None,
        unsigned: None,
    }
}
