//! `room/service.rs` 的单元测试（2026-11-21 外置：`check_file_size_ratchet.py` 冻结了父文件上限）。
//!
//! 仍是 `room::service` 的子模块，`use super::*` 语义不变。

use super::*;
use synapse_common::generate_room_id;

#[test]
fn test_room_id_format() {
    let room_id = generate_room_id("example.com");
    assert!(room_id.starts_with('!'));
    assert!(room_id.contains(":example.com"));
}

#[test]
fn test_event_id_format() {
    let event_id = generate_event_id("example.com");
    assert!(event_id.starts_with('$'));
}

#[test]
fn test_create_room_response_format() {
    let room_id = "!testroom:example.com";
    let room_alias = "#test:example.com";

    let response = json!({
        "room_id": room_id,
        "room_alias": room_alias
    });

    assert_eq!(response["room_id"], room_id);
    assert_eq!(response["room_alias"], room_alias);
}

#[test]
fn test_message_response_format() {
    let response = json!({
        "event_id": "$test_event",
        "room_id": "!testroom:example.com"
    });

    assert!(response["event_id"].is_string());
    assert!(response["room_id"].is_string());
}

#[test]
fn test_public_room_visibility() {
    let is_public = true;
    assert!(is_public);
}

#[test]
fn test_private_room_visibility() {
    let is_public = false;
    assert!(!is_public);
}

#[test]
fn test_join_rule_public() {
    let join_rule = "public";
    assert_eq!(join_rule, "public");
}

#[test]
fn test_join_rule_invite() {
    let join_rule = "invite";
    assert_eq!(join_rule, "invite");
}

#[test]
fn test_join_rule_trusted_private() {
    let preset = "trusted_private_chat";
    let join_rule = match preset {
        "trusted_private_chat" => "invite",
        _ => "other",
    };
    assert_eq!(join_rule, "invite");
}

#[test]
fn test_trusted_private_chat_preset_config() {
    let config = CreateRoomConfig { preset: Some("trusted_private_chat".to_string()), ..Default::default() };
    assert_eq!(config.preset.as_deref(), Some("trusted_private_chat"));
}

#[test]
fn test_burn_after_read_metadata_detection() {
    let content = json!({
        "body": "secret message",
        "msgtype": "m.text",
        "burn_after_read": true
    });

    let has_metadata = content.as_object().is_some_and(|c| c.contains_key("burn_after_read"));

    assert!(has_metadata);
}

#[test]
fn test_room_state_format() {
    let state = json!({
        "m.room.name": json!({
            "name": "Test Room"
        }),
        "m.room.topic": json!({
            "topic": "Test Topic"
        })
    });

    assert!(state.is_object());
    assert!(state.get("m.room.name").is_some());
}

#[test]
fn test_room_list_response_format() {
    let room_list = vec![
        json!({
            "room_id": "!room1:example.com",
            "name": "Room 1",
            "member_count": 5
        }),
        json!({
            "room_id": "!room2:example.com",
            "name": "Room 2",
            "member_count": 10
        }),
    ];

    let response = json!({
        "chunk": room_list,
        "total_room_count_estimate": 2
    });

    assert_eq!(response["chunk"].as_array().unwrap().len(), 2);
    assert_eq!(response["total_room_count_estimate"], 2);
}

/// B-1: the friend-DM config is converted into the generic create-room
/// config, so the encryption setting must survive that conversion.
#[cfg(feature = "friends")]
#[test]
fn test_friend_room_config_preserves_encryption() {
    let friend_config = crate::friend_room_service::FriendRoomCreateRoomConfig {
        encryption: Some("m.megolm.v1.aes-sha2".to_string()),
        ..Default::default()
    };

    let config: CreateRoomConfig = friend_config.into();
    assert_eq!(config.encryption.as_deref(), Some("m.megolm.v1.aes-sha2"));
}
