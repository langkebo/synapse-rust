//! Friend-list shard mutation and DM-link bookkeeping used by the
//! accept/add/inbound paths.

use super::*;

impl FriendRoomService {
    pub(super) async fn update_friend_list(
        &self,
        user_id: &str,
        room_id: &str,
        friend_id: &str,
        action: &str,
        dm_room_id: Option<&str>,
    ) -> Result<(), FriendRoomError> {
        // W5 sharding：按 friend_id 路由到对应 shard，只改该 shard。
        // 同 shard 内 add/remove 不动其他 shard，避免单 event 随好友数膨胀
        // （索引层的 2704 字节上限已由 BE-12 移除）。
        // v4 遗留好友可能在 legacy state_key=""，read_friend_shard_for_update 会回退定位。
        let (state_key, mut content) =
            read_friend_shard_for_update(self.friend_storage.as_ref(), room_id, friend_id).await?;

        let friends_array = content
            .get_mut("friends")
            .and_then(|f| f.as_array_mut())
            .ok_or_else(|| ApiError::internal("Invalid friend list format"))?;

        if action == "add" {
            let exists = friends_array.iter().any(|f| f["user_id"] == friend_id);
            if !exists {
                friends_array.push(json!({
                    "user_id": friend_id,
                    // 毫秒口径（规范 §2.2）：与同对象 added_at/dm_room_updated_ts 一律毫秒，
                    // 历史上此处为秒（timestamp()），已统一。
                    "since": current_timestamp_millis(),
                    "status": "normal",
                    "added_at": current_timestamp_millis(),
                    "dm_room_id": dm_room_id,
                    "dm_room_active": dm_room_id.is_some(),
                    "dm_room_state": if dm_room_id.is_some() { "active" } else { "none" },
                    "dm_room_updated_ts": current_timestamp_millis()
                }));
            }
        } else if action == "remove" {
            friends_array.retain(|f| f["user_id"] != friend_id);
        }

        // 版本号无条件递增：列表缓存 fingerprint 由各 shard 的 version 组成，
        // shard 缺 version 字段时若跳过自增，缓存会一直命中旧列表（B3）。
        let next_version = content.get("version").and_then(|v| v.as_i64()).unwrap_or(0) + 1;
        content["version"] = json!(next_version);

        self.send_state_event(room_id, user_id, "m.friends.list", &state_key, content).await?;
        Ok(())
    }

    pub(super) async fn update_existing_friend_dm_link(
        &self,
        owner_user_id: &str,
        friend_id: &str,
        dm_room_id: &str,
        dm_room_state: &str,
        changed_by: Option<&str>,
        reason: Option<&str>,
    ) -> Result<bool, FriendRoomError> {
        let Some(friend_room_id) = self.friend_storage.get_friend_list_room_id(owner_user_id).await? else {
            return Ok(false);
        };

        // v4 遗留好友可能在 legacy state_key=""，read_friend_shard_for_update 会回退定位。
        let (state_key, mut content) =
            read_friend_shard_for_update(self.friend_storage.as_ref(), &friend_room_id, friend_id).await?;

        let now = current_timestamp_millis();
        let mut touched = false;

        if let Some(friends) = content.get_mut("friends").and_then(|value| value.as_array_mut()) {
            for friend in friends.iter_mut() {
                if friend.get("user_id").and_then(|value| value.as_str()) != Some(friend_id) {
                    continue;
                }

                friend["dm_room_id"] = json!(dm_room_id);
                friend["dm_room_state"] = json!(dm_room_state);
                friend["dm_room_active"] = json!(dm_room_state == "active");
                friend["dm_room_updated_ts"] = json!(now);

                if let Some(changed_by) = changed_by {
                    friend["dm_room_changed_by"] = json!(changed_by);
                }

                if let Some(reason) = reason {
                    friend["dm_room_reason"] = json!(reason);
                }

                touched = true;
                break;
            }
        }

        if !touched {
            return Ok(false);
        }

        // 版本号无条件递增：列表缓存 fingerprint 由各 shard 的 version 组成，
        // shard 缺 version 字段时若跳过自增，缓存会一直命中旧列表（B3）。
        let next_version = content.get("version").and_then(|value| value.as_i64()).unwrap_or(0) + 1;
        content["version"] = json!(next_version);

        self.send_state_event(&friend_room_id, owner_user_id, "m.friends.list", &state_key, content).await?;

        Ok(true)
    }

    pub(super) async fn create_friend_dm_room(
        &self,
        user_id: &str,
        friend_id: &str,
    ) -> Result<String, FriendRoomError> {
        let config = FriendRoomCreateRoomConfig {
            visibility: Some("private".to_string()),
            preset: Some("trusted_private_chat".to_string()),
            invite_list: Some(vec![friend_id.to_string()]),
            is_direct: Some(true),
            // B-1：这条是「加好友/接受好友后自动建 DM」的路径，
            // 同样必须写 m.room.encryption —— 之前三条 DM 创建路径各写一份配置，
            // 只改路由层会漏掉这里（`trusted_private_chat` 依然不加密消息）。
            encryption: Some(crate::room::MEGOLM_V1_ALGORITHM.to_string()),
            // B-6：同好友 DM 端点，按 1 天 / 50 条轮换。
            encryption_rotation_period_ms: Some(crate::room::DM_MEGOLM_ROTATION_PERIOD_MS),
            encryption_rotation_period_msgs: Some(crate::room::DM_MEGOLM_ROTATION_PERIOD_MSGS),
            ..Default::default()
        };

        self.ensure_direct_room(user_id, friend_id, config, Some(user_id)).await.map(|result| result.room_id)
    }
}
