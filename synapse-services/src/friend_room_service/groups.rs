use super::error::FriendRoomError;
use super::models::*;
use super::read_friend_shard_for_update;
use super::sharding::{friend_groups_shard, FRIEND_GROUPS_LOCK_TTL_SECS};
use serde_json::json;
use synapse_common::current_timestamp_millis;

impl FriendRoomService {
    /// 串行化同一用户的 `m.friends.groups` 读改写（G7）。
    ///
    /// 分组是**一整条** `m.friends.groups` state event（`state_key=""`），每次
    /// 写入都是 get → 改 JSON → send。并发写会各自读到同一份旧快照，后写者
    /// 覆盖先写者（lost update）。这里先按 `user_id` 加进程内分片互斥，保证同
    /// 实例严格串行；多实例再叠加与建好友房同 key 的
    /// `friend_room_lock:{user_id}` 分布式锁。拿不到分布式锁就直接返回
    /// 409 让客户端重试 —— 不引入固定窗口重试（那是下一个 flake 来源），也
    /// 不在未串行化的情况下继续写回（会把对方的改动覆盖掉）。
    ///
    /// 传 future 而不是闭包，是为了让 future 在调用方作用域构造，从而能直接
    /// 借用 `&self` 与调用方的局部变量。
    async fn with_friend_groups_lock<T, Fut>(&self, user_id: &str, fut: Fut) -> Result<T, FriendRoomError>
    where
        Fut: std::future::Future<Output = Result<T, FriendRoomError>>,
    {
        let _local = friend_groups_shard(user_id).lock().await;

        let lock_key = format!("friend_room_lock:{user_id}");
        let distributed = match self.cache.try_acquire_lock(&lock_key, FRIEND_GROUPS_LOCK_TTL_SECS).await {
            Ok(true) => true,
            // 另一个实例正在写同一用户的同一组 state event：让客户端稍后重试。
            Ok(false) => {
                return Err(FriendRoomError::FriendshipConflict("好友分组正在被并发写入，请稍后重试".to_string()));
            }
            // Redis 不可用：无法跨实例互斥，进程内分片锁仍保证本实例串行。
            Err(e) => {
                tracing::warn!(user_id = %user_id, error = %e,
                    "好友分组写回：分布式锁不可用，降级为进程内串行化");
                false
            }
        };

        let result = fut.await;

        if distributed {
            self.cache.release_lock(&lock_key).await;
        }
        result
    }

    /// See [`calculate_suggestion_score`].
    pub(crate) fn calculate_suggestion_score(suggestion: &serde_json::Value) -> f64 {
        let mut score = 0.0;

        if let Some(mutual_count) = suggestion.get("mutual_friends_count").and_then(|c| c.as_i64()) {
            score += mutual_count as f64 * 2.0;
        }

        if let Some(room_count) = suggestion.get("shared_rooms_count").and_then(|c| c.as_i64()) {
            score += room_count as f64 * 1.0;
        }

        if suggestion.get("displayname").and_then(|d| d.as_str()).is_some() {
            score += 0.5;
        }

        if suggestion.get("avatar_url").and_then(|a| a.as_str()).is_some() {
            score += 0.3;
        }

        score
    }

    /// 更新好友备注
    pub async fn update_friend_note(&self, user_id: &str, friend_id: &str, note: &str) -> Result<(), FriendRoomError> {
        let friend_room = self.create_friend_list_room(user_id).await?;

        if !self.friend_storage.is_friend(&friend_room, friend_id).await? {
            return Err(FriendRoomError::NotFound(format!("Friend {friend_id} not found in list")));
        }

        // W5 sharding：单 friend 改动只触及一个 shard，避免单条事件随好友数膨胀。
        // v4 遗留好友可能在 legacy state_key=""，read_friend_shard_for_update 会回退定位。
        let (state_key, mut content) =
            read_friend_shard_for_update(self.friend_storage.as_ref(), &friend_room, friend_id).await?;

        let mut touched = false;
        if let Some(friends) = content.get_mut("friends").and_then(|f| f.as_array_mut()) {
            for friend in friends.iter_mut() {
                if friend.get("user_id").and_then(|u| u.as_str()) == Some(friend_id) {
                    friend["note"] = json!(note);
                    touched = true;
                    break;
                }
            }
        }

        if !touched {
            return Err(FriendRoomError::NotFound(format!("Friend {friend_id} not found")));
        }

        // 版本号无条件递增：列表缓存 fingerprint 由各 shard 的 version 组成，
        // shard 缺 version 字段时若跳过自增，缓存会一直命中旧列表（B3）。
        let next_version = content.get("version").and_then(|v| v.as_i64()).unwrap_or(0) + 1;
        content["version"] = json!(next_version);

        self.send_state_event(&friend_room, user_id, "m.friends.list", &state_key, content).await?;

        Ok(())
    }

    /// 更新好友状态 (favorite, normal, blocked, hidden)
    pub async fn update_friend_status(
        &self,
        user_id: &str,
        friend_id: &str,
        status: &str,
    ) -> Result<(), FriendRoomError> {
        let valid_statuses = ["favorite", "normal", "blocked", "hidden"];
        if !valid_statuses.contains(&status) {
            return Err(FriendRoomError::InvalidInput(format!(
                "Invalid status '{}'. Valid values: {}",
                status,
                valid_statuses.join(", ")
            )));
        }

        let friend_room = self.create_friend_list_room(user_id).await?;

        if !self.friend_storage.is_friend(&friend_room, friend_id).await? {
            return Err(FriendRoomError::NotFound(format!("Friend {friend_id} not found in list")));
        }

        // v4 遗留好友可能在 legacy state_key=""，read_friend_shard_for_update 会回退定位。
        let (state_key, mut content) =
            read_friend_shard_for_update(self.friend_storage.as_ref(), &friend_room, friend_id).await?;

        let mut touched = false;
        if let Some(friends) = content.get_mut("friends").and_then(|f| f.as_array_mut()) {
            for friend in friends.iter_mut() {
                if friend.get("user_id").and_then(|u| u.as_str()) == Some(friend_id) {
                    friend["status"] = json!(status);
                    friend["status_updated_ts"] = json!(current_timestamp_millis());
                    touched = true;
                    break;
                }
            }
        }

        if !touched {
            return Err(FriendRoomError::NotFound(format!("Friend {friend_id} not found")));
        }

        // 版本号无条件递增：列表缓存 fingerprint 由各 shard 的 version 组成，
        // shard 缺 version 字段时若跳过自增，缓存会一直命中旧列表（B3）。
        let next_version = content.get("version").and_then(|v| v.as_i64()).unwrap_or(0) + 1;
        content["version"] = json!(next_version);

        self.send_state_event(&friend_room, user_id, "m.friends.list", &state_key, content).await?;

        Ok(())
    }

    /// 更新好友显示名
    pub async fn update_friend_displayname(
        &self,
        user_id: &str,
        friend_id: &str,
        displayname: &str,
    ) -> Result<(), FriendRoomError> {
        let friend_room = self.create_friend_list_room(user_id).await?;

        if !self.friend_storage.is_friend(&friend_room, friend_id).await? {
            return Err(FriendRoomError::NotFound(format!("Friend {friend_id} not found in list")));
        }

        // v4 遗留好友可能在 legacy state_key=""，read_friend_shard_for_update 会回退定位。
        let (state_key, mut content) =
            read_friend_shard_for_update(self.friend_storage.as_ref(), &friend_room, friend_id).await?;

        let mut touched = false;
        if let Some(friends) = content.get_mut("friends").and_then(|f| f.as_array_mut()) {
            for friend in friends.iter_mut() {
                if friend.get("user_id").and_then(|u| u.as_str()) == Some(friend_id) {
                    friend["displayname"] = json!(displayname);
                    friend["displayname_updated_ts"] = json!(current_timestamp_millis());
                    touched = true;
                    break;
                }
            }
        }

        if !touched {
            return Err(FriendRoomError::NotFound(format!("Friend {friend_id} not found")));
        }

        // 版本号无条件递增：列表缓存 fingerprint 由各 shard 的 version 组成，
        // shard 缺 version 字段时若跳过自增，缓存会一直命中旧列表（B3）。
        let next_version = content.get("version").and_then(|v| v.as_i64()).unwrap_or(0) + 1;
        content["version"] = json!(next_version);

        self.send_state_event(&friend_room, user_id, "m.friends.list", &state_key, content).await?;

        Ok(())
    }

    /// 获取好友详细信息
    pub async fn get_friend_info(
        &self,
        user_id: &str,
        friend_id: &str,
    ) -> Result<Option<serde_json::Value>, FriendRoomError> {
        let friend_room = self.create_friend_list_room(user_id).await?;
        self.friend_storage.get_friend_info(&friend_room, friend_id).await.map_err(FriendRoomError::Database)
    }

    /// 获取好友状态
    pub async fn get_friend_status(
        &self,
        user_id: &str,
        friend_id: &str,
    ) -> Result<serde_json::Value, FriendRoomError> {
        let friend_room = self.create_friend_list_room(user_id).await?;

        let info = self.friend_storage.get_friend_info(&friend_room, friend_id).await?;

        if let Some(info) = info {
            Ok(info)
        } else {
            Ok(json!({
                "user_id": friend_id,
                "status": "none",
                "is_friend": false
            }))
        }
    }

    /// 检查好友关系
    pub async fn check_friendship(&self, user_id: &str, target_id: &str) -> Result<bool, FriendRoomError> {
        let friend_room = self.create_friend_list_room(user_id).await?;
        self.friend_storage.is_friend(&friend_room, target_id).await.map_err(FriendRoomError::Database)
    }

    /// `owner_id` 是否拉黑了 `other_id`（单向）。
    ///
    /// 只读路径，不会为了查询顺手建好友房 —— 见
    /// [`crate::friend_room_service::blocked_relation::is_blocked_by`]。
    pub async fn is_blocked_by(&self, owner_id: &str, other_id: &str) -> Result<bool, FriendRoomError> {
        crate::friend_room_service::blocked_relation::is_blocked_by(self.friend_storage.as_ref(), owner_id, other_id)
            .await
            .map_err(FriendRoomError::Database)
    }

    /// 获取好友推荐
    pub async fn get_friend_suggestions(
        &self,
        user_id: &str,
        limit: Option<i64>,
    ) -> Result<Vec<serde_json::Value>, FriendRoomError> {
        let _friend_room = self.create_friend_list_room(user_id).await?;

        // 规范化请求 limit：默认 20（与历史行为一致），上限 100 以防 DoS。
        let effective_limit = synapse_common::pagination::clamp_page_limit(limit, 20, 100);
        // Mutual-friend 池预取 `effective_limit`，room-based fallback 用剩余额度补齐。
        let mutual_fetch_limit = effective_limit;

        let mut suggestions: Vec<serde_json::Value> = Vec::new();
        let mut suggested_user_ids: std::collections::HashSet<String> = std::collections::HashSet::new();

        let mutual_suggestions =
            self.friend_storage.get_friend_suggestions_from_mutual_friends(user_id, mutual_fetch_limit).await?;

        for suggestion in mutual_suggestions {
            if let Some(uid) = suggestion.get("user_id").and_then(|u| u.as_str()) {
                suggested_user_ids.insert(uid.to_string());
            }
            suggestions.push(suggestion);
        }

        if (suggestions.len() as i64) < effective_limit {
            let remaining = effective_limit - suggestions.len() as i64;
            let room_suggestions =
                self.friend_storage.get_friend_suggestions_from_shared_rooms(user_id, remaining).await?;

            for suggestion in room_suggestions {
                if let Some(uid) = suggestion.get("user_id").and_then(|u| u.as_str()) {
                    if !suggested_user_ids.contains(uid) {
                        suggested_user_ids.insert(uid.to_string());
                        suggestions.push(suggestion);
                    }
                }
            }
        }

        suggestions.sort_by(|a, b| {
            let score_a = Self::calculate_suggestion_score(a);
            let score_b = Self::calculate_suggestion_score(b);
            score_b.partial_cmp(&score_a).unwrap_or(std::cmp::Ordering::Equal)
        });

        suggestions.truncate(effective_limit as usize);

        Ok(suggestions)
    }

    /// 创建好友分组
    pub async fn create_friend_group(&self, user_id: &str, name: &str) -> Result<serde_json::Value, FriendRoomError> {
        let friend_room = self.create_friend_list_room(user_id).await?;
        let group_id = format!("group_{}_{}", current_timestamp_millis(), uuid::Uuid::new_v4());

        let group = json!({
            "id": group_id,
            "name": name,
            "members": [],
            "created_at": current_timestamp_millis()
        });

        self.with_friend_groups_lock(user_id, async {
            let mut groups =
                self.friend_storage.get_friend_groups(&friend_room).await?.unwrap_or_else(|| json!({ "groups": [] }));

            if let Some(groups_array) = groups.get_mut("groups").and_then(|g| g.as_array_mut()) {
                groups_array.push(group.clone());
            } else {
                groups = json!({ "groups": [group.clone()] });
            }

            self.send_state_event(&friend_room, user_id, "m.friends.groups", "", groups).await
        })
        .await?;

        Ok(group)
    }

    /// 删除好友分组
    pub async fn delete_friend_group(&self, user_id: &str, group_id: &str) -> Result<(), FriendRoomError> {
        let friend_room = self.create_friend_list_room(user_id).await?;

        self.with_friend_groups_lock(user_id, async {
            let mut groups =
                self.friend_storage.get_friend_groups(&friend_room).await?.unwrap_or_else(|| json!({ "groups": [] }));

            if let Some(groups_array) = groups.get_mut("groups").and_then(|g| g.as_array_mut()) {
                let original_len = groups_array.len();
                groups_array.retain(|g| g.get("id").and_then(|id| id.as_str()) != Some(group_id));

                if groups_array.len() == original_len {
                    return Err(FriendRoomError::NotFound(format!("Group {group_id} not found")));
                }

                self.send_state_event(&friend_room, user_id, "m.friends.groups", "", groups).await?;
            }

            Ok(())
        })
        .await
    }

    /// 重命名好友分组
    pub async fn rename_friend_group(
        &self,
        user_id: &str,
        group_id: &str,
        new_name: &str,
    ) -> Result<(), FriendRoomError> {
        let friend_room = self.create_friend_list_room(user_id).await?;

        self.with_friend_groups_lock(user_id, async {
            let mut groups =
                self.friend_storage.get_friend_groups(&friend_room).await?.unwrap_or_else(|| json!({ "groups": [] }));

            if let Some(groups_array) = groups.get_mut("groups").and_then(|g| g.as_array_mut()) {
                let mut found = false;
                for group in groups_array.iter_mut() {
                    if group.get("id").and_then(|id| id.as_str()) == Some(group_id) {
                        group["name"] = json!(new_name);
                        found = true;
                        break;
                    }
                }

                if !found {
                    return Err(FriendRoomError::NotFound(format!("Group {group_id} not found")));
                }

                self.send_state_event(&friend_room, user_id, "m.friends.groups", "", groups).await?;
            }

            Ok(())
        })
        .await
    }

    /// 添加好友到分组
    pub async fn add_friend_to_group(
        &self,
        user_id: &str,
        group_id: &str,
        friend_id: &str,
    ) -> Result<(), FriendRoomError> {
        let friend_room = self.create_friend_list_room(user_id).await?;

        // 检查好友关系
        if !self.friend_storage.is_friend(&friend_room, friend_id).await? {
            return Err(FriendRoomError::NotFound(format!("User {friend_id} is not your friend")));
        }

        self.with_friend_groups_lock(user_id, async {
            let mut groups =
                self.friend_storage.get_friend_groups(&friend_room).await?.unwrap_or_else(|| json!({ "groups": [] }));

            if let Some(groups_array) = groups.get_mut("groups").and_then(|g| g.as_array_mut()) {
                let mut found = false;
                for group in groups_array.iter_mut() {
                    if group.get("id").and_then(|id| id.as_str()) == Some(group_id) {
                        if let Some(members) = group.get_mut("members").and_then(|m| m.as_array_mut()) {
                            if !members.iter().any(|m| m.as_str() == Some(friend_id)) {
                                members.push(json!(friend_id));
                            }
                        } else {
                            group["members"] = json!([friend_id]);
                        }
                        found = true;
                        break;
                    }
                }

                if !found {
                    return Err(FriendRoomError::NotFound(format!("Group {group_id} not found")));
                }

                self.send_state_event(&friend_room, user_id, "m.friends.groups", "", groups).await?;
            }

            Ok(())
        })
        .await
    }

    /// 从分组中移除好友
    pub async fn remove_friend_from_group(
        &self,
        user_id: &str,
        group_id: &str,
        friend_id: &str,
    ) -> Result<(), FriendRoomError> {
        let friend_room = self.create_friend_list_room(user_id).await?;

        self.with_friend_groups_lock(user_id, async {
            let mut groups =
                self.friend_storage.get_friend_groups(&friend_room).await?.unwrap_or_else(|| json!({ "groups": [] }));

            if let Some(groups_array) = groups.get_mut("groups").and_then(|g| g.as_array_mut()) {
                let mut found = false;
                for group in groups_array.iter_mut() {
                    if group.get("id").and_then(|id| id.as_str()) == Some(group_id) {
                        if let Some(members) = group.get_mut("members").and_then(|m| m.as_array_mut()) {
                            members.retain(|m| m.as_str() != Some(friend_id));
                        }
                        found = true;
                        break;
                    }
                }

                if !found {
                    return Err(FriendRoomError::NotFound(format!("Group {group_id} not found")));
                }

                self.send_state_event(&friend_room, user_id, "m.friends.groups", "", groups).await?;
            }

            Ok(())
        })
        .await
    }

    /// 获取所有好友分组
    pub async fn get_friend_groups(&self, user_id: &str) -> Result<Vec<serde_json::Value>, FriendRoomError> {
        let friend_room = self.create_friend_list_room(user_id).await?;
        let groups = self.friend_storage.get_friend_groups(&friend_room).await?;

        if let Some(g) = groups {
            if let Some(groups_array) = g.get("groups").and_then(|g| g.as_array()) {
                return Ok(groups_array.clone());
            }
        }

        Ok(Vec::new())
    }

    /// 获取用户所在的分组
    pub async fn get_groups_for_user(
        &self,
        user_id: &str,
        friend_id: &str,
    ) -> Result<Vec<serde_json::Value>, FriendRoomError> {
        let friend_room = self.create_friend_list_room(user_id).await?;
        let groups = self.friend_storage.get_friend_groups(&friend_room).await?;

        if let Some(g) = groups {
            if let Some(groups_array) = g.get("groups").and_then(|g| g.as_array()) {
                return Ok(groups_array
                    .iter()
                    .filter(|group| {
                        group
                            .get("members")
                            .and_then(|m| m.as_array())
                            .is_some_and(|members| members.iter().any(|m| m.as_str() == Some(friend_id)))
                    })
                    .cloned()
                    .collect());
            }
        }

        Ok(Vec::new())
    }

    /// 获取分组中的好友
    pub async fn get_friends_in_group(
        &self,
        user_id: &str,
        group_id: &str,
    ) -> Result<Vec<serde_json::Value>, FriendRoomError> {
        let friend_room = self.create_friend_list_room(user_id).await?;
        let groups = self.friend_storage.get_friend_groups(&friend_room).await?;

        if let Some(group) = groups.iter().find(|g| g.get("id").and_then(|id| id.as_str()) == Some(group_id)) {
            if let Some(members) = group.get("members").and_then(|m| m.as_array()) {
                let friends = self.get_friends(user_id).await?;
                return Ok(friends
                    .into_iter()
                    .filter(|f| members.iter().any(|m| m.as_str() == f.get("user_id").and_then(|u| u.as_str())))
                    .collect());
            }
        }

        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn calculate_suggestion_score_full() {
        let suggestion = json!({
            "mutual_friends_count": 5,
            "shared_rooms_count": 3,
            "displayname": "Alice",
            "avatar_url": "mxc://ex.com/avatar"
        });
        let score = FriendRoomService::calculate_suggestion_score(&suggestion);
        // 5*2 + 3*1 + 0.5 + 0.3 = 13.8
        assert!((score - 13.8).abs() < 0.001);
    }

    #[test]
    fn calculate_suggestion_score_no_mutual_friends() {
        let suggestion = json!({
            "shared_rooms_count": 3,
            "displayname": "Alice"
        });
        let score = FriendRoomService::calculate_suggestion_score(&suggestion);
        assert!((score - 3.5).abs() < 0.001); // 3*1 + 0.5
    }

    #[test]
    fn calculate_suggestion_score_only_avatar() {
        let suggestion = json!({"avatar_url": "mxc://ex.com/avatar"});
        let score = FriendRoomService::calculate_suggestion_score(&suggestion);
        assert!((score - 0.3).abs() < 0.001);
    }

    #[test]
    fn calculate_suggestion_score_empty() {
        let suggestion = json!({});
        let score = FriendRoomService::calculate_suggestion_score(&suggestion);
        assert_eq!(score, 0.0);
    }

    #[test]
    fn calculate_suggestion_score_sorts_higher_score_first() {
        let a = json!({"mutual_friends_count": 10, "shared_rooms_count": 0});
        let b = json!({"mutual_friends_count": 2, "shared_rooms_count": 2});
        let score_a = FriendRoomService::calculate_suggestion_score(&a);
        let score_b = FriendRoomService::calculate_suggestion_score(&b);
        assert!(score_a > score_b); // 20 > 6
    }
}
