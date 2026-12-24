//! D-03: 用本次下发的 required_state 事件刷新房间摘要字段。

use serde_json::{json, Value};

use super::SlidingSyncService;

impl SlidingSyncService {
    /// D-03: 用本次下发的 required_state 事件刷新房间摘要字段。
    pub(super) fn override_room_metadata_from_events(room_json: &mut Value, state_events: &[Value]) {
        for event in state_events {
            match event.get("type").and_then(|value| value.as_str()) {
                Some("m.room.name") => {
                    if let Some(name) = event.pointer("/content/name").and_then(|value| value.as_str()) {
                        if !name.is_empty() {
                            room_json["name"] = json!(name);
                        }
                    }
                }
                Some("m.room.avatar") => {
                    if let Some(url) = event.pointer("/content/url").and_then(|value| value.as_str()) {
                        room_json["avatar"] = json!(url);
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod metadata_tests {
    use super::*;

    #[test]
    fn override_room_metadata_uses_latest_required_state_events() {
        let mut room_json = json!({ "room_id": "!r:test", "name": "旧群名", "avatar": null });
        let events = vec![
            json!({ "type": "m.room.name", "state_key": "", "content": { "name": "新群名" } }),
            json!({ "type": "m.room.avatar", "state_key": "", "content": { "url": "mxc://test/new" } }),
        ];
        SlidingSyncService::override_room_metadata_from_events(&mut room_json, &events);
        assert_eq!(room_json["name"], json!("新群名"));
        assert_eq!(room_json["avatar"], json!("mxc://test/new"));
    }

    #[test]
    fn override_room_metadata_ignores_empty_name_and_missing_avatar() {
        let mut room_json = json!({ "room_id": "!r:test", "name": "保留群名", "avatar": "mxc://test/old" });
        let events = vec![
            json!({ "type": "m.room.name", "state_key": "", "content": { "name": "" } }),
            json!({ "type": "m.room.topic", "state_key": "", "content": { "topic": "x" } }),
        ];
        SlidingSyncService::override_room_metadata_from_events(&mut room_json, &events);
        assert_eq!(room_json["name"], json!("保留群名"));
        assert_eq!(room_json["avatar"], json!("mxc://test/old"));
    }
}
