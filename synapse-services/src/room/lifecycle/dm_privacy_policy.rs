use super::super::service::CreateRoomConfig;
use serde_json::json;

/// 1:1 私聊房间的初始 `m.room.power_levels.events` 中显式开放 `com.hula.privacy: 0`。
///
/// 仅当 `is_direct = true` 且邀请列表恰好 1 人（即 1:1 DM）时生效；群聊与多人 DM
/// 保持 `state_default`。已存在的同值条目（包括调用方 override）不被覆盖。
pub(super) fn allow_single_dm_privacy_write(power_levels: &mut serde_json::Value, config: &CreateRoomConfig) {
    let is_single_dm =
        config.is_direct == Some(true) && config.invite_list.as_ref().is_some_and(|invitees| invitees.len() == 1);
    if !is_single_dm {
        return;
    }
    let Some(root) = power_levels.as_object_mut() else {
        return;
    };
    let events = root.entry("events".to_string()).or_insert_with(|| json!({}));
    if let Some(events) = events.as_object_mut() {
        events.entry("com.hula.privacy".to_string()).or_insert_with(|| json!(0));
    }
}
