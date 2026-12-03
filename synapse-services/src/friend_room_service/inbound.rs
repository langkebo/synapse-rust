//! Inbound federation handling and the shared state-event writer.

use super::*;

impl FriendRoomService {
    /// See [`sync_dm_room_membership_change`].
    pub async fn sync_dm_room_membership_change(
        &self,
        dm_room_id: &str,
        affected_user_id: &str,
        dm_room_state: &str,
        changed_by: Option<&str>,
        reason: Option<&str>,
    ) -> Result<usize, FriendRoomError> {
        let links = self.friend_storage.find_friend_lists_by_dm_room_id(dm_room_id).await?;

        if links.is_empty() {
            return Ok(0);
        }

        let now = current_timestamp_millis();

        // B-1.4: Phase 1 — single SQL batch reads, then sequential in-memory
        // shard processing so we hold only `&self` at any point (no concurrent
        // mutable borrow of `self`).
        //
        // Before: per-link `get_friend_list_all_shards` was called inside the
        // fan-out for loop — 5 links × 28 shards fan-out → 5 sequential DB
        // roundtrips.
        //
        // After: one `get_friend_list_all_shards_batch` SQL returns all
        // `(friend_room_id, state_key, content)` rows; in-memory aggregation
        // by `friend_room_id` keeps the existing for-link body unchanged.
        //
        // Phase 2 — fire ALL state-event writes concurrently. Each
        // `send_state_event_inner` clones the room_service Arc so the borrow
        // checker is satisfied. Before: each `link × shard` pair was written
        // serially (O(N×M) async steps). After: a single `try_join_all` fans
        // out all writes (total wall time ≈ max latency of the slowest write).
        let mut all_writes: Vec<(String, String, String, Value)> = Vec::new();

        let room_ids: Vec<String> = links.iter().map(|link| link.friend_room_id.clone()).collect();
        let shard_index: std::collections::HashMap<String, Vec<(String, Value)>> =
            self.friend_storage.get_friend_list_all_shards_batch(&room_ids).await?;

        for link in &links {
            // W5 sharding：find_friend_lists_by_dm_room_id 内部 SQL 写死 state_key=''，
            // 老 v4 时代会直接返回 friend list content；W5 后 owner 的 friend 散在 28 个
            // shard 里，因此 service 端必须重新 fan-out 读 all_shards 拿全量。
            // link.content 在 W5 体系下语义不完整（只反映 legacy 通道），直接丢弃。
            //
            // B-1.4: shard_index pre-loaded via batch SQL — no per-link DB read.
            let Some(shards) = shard_index.get(&link.friend_room_id) else {
                // No shards for this room_id (shouldn't normally happen since
                // find_friend_lists_by_dm_room_id returned a link for it,
                // but stay defensive: skip).
                continue;
            };

            // 找出 dm_room_id 命中的 friend 所在 shard。
            // 同一个 dm_room_id 可能在不同 shard 各被一个 friend 引用（不常见但可能），
            // 因此需逐 shard 检查。
            for (state_key, shard_content) in shards {
                let mut shard_content = shard_content.clone();
                let mut touched = false;
                if let Some(friends) = shard_content.get_mut("friends").and_then(|value| value.as_array_mut()) {
                    for friend in friends.iter_mut() {
                        if friend.get("dm_room_id").and_then(|value| value.as_str()) != Some(dm_room_id) {
                            continue;
                        }
                        friend["dm_room_state"] = json!(dm_room_state);
                        friend["dm_room_active"] = json!(dm_room_state == "active");
                        friend["dm_room_updated_ts"] = json!(now);
                        friend["dm_room_affected_user_id"] = json!(affected_user_id);

                        if let Some(changed_by) = changed_by {
                            friend["dm_room_changed_by"] = json!(changed_by);
                        }

                        if let Some(reason) = reason {
                            friend["dm_room_reason"] = json!(reason);
                        }

                        touched = true;
                    }
                }
                if touched {
                    // 版本号无条件递增：列表缓存 fingerprint 由各 shard 的 version 组成，
                    // shard 缺 version 字段时若跳过自增，缓存会一直命中旧列表（B3）。
                    let next_version = shard_content.get("version").and_then(|value| value.as_i64()).unwrap_or(0) + 1;
                    shard_content["version"] = json!(next_version);
                    all_writes.push((
                        link.friend_room_id.clone(),
                        link.owner_user_id.clone(),
                        state_key.clone(),
                        shard_content,
                    ));
                }
            }
        }

        // W6：在消耗 links 前收集受影响 friend list room 的 snapshot key，
        // 写入完成后批量失效（strong consistency：DM 状态变更后读必须见最新）。
        let snapshot_keys: Vec<String> =
            links.iter().map(|link| format!("friends:list:v5:snapshot:{}", link.friend_room_id)).collect();

        // Phase 2: concurrent state writes
        let room_service = Arc::clone(&self.room_service);
        let server_name = self.server_name.clone();

        let write_futures: Vec<_> = all_writes
            .into_iter()
            .map(|(room_id, user_id, state_key, content)| {
                let room_service = Arc::clone(&room_service);
                let server_name = &server_name;
                async move {
                    Self::send_state_event_inner(
                        &room_service,
                        server_name,
                        &room_id,
                        &user_id,
                        "m.friends.list",
                        &state_key,
                        content,
                    )
                    .await
                }
            })
            .collect();

        let write_count = write_futures.len();

        try_join_all(write_futures).await?;

        // W6：写入后失效所有受影响的 snapshot cache（snapshot_keys 在消耗
        // links 前已收集）。sync_dm_room_membership_change 更新了 shard content，
        // get_friends_page 读取的 m.friends.list 快照必须立刻失效以保证 strong consistency。
        if !snapshot_keys.is_empty() {
            // CacheManager::delete_batch 内部已处理 Redis 错误并广播跨实例失效，
            // 返回 () 而非 Result，故此处无需 match。
            self.cache.delete_batch(&snapshot_keys).await;
        }

        Ok(write_count)
    }

    /// Stateless helper that sends a state event, accepting an explicit `Arc` so
    /// callers can clone the reference for concurrent execution.
    async fn send_state_event_inner(
        room_service: &crate::room::RoomService,
        server_name: &str,
        room_id: &str,
        user_id: &str,
        event_type: &str,
        state_key: &str,
        content: Value,
    ) -> Result<(), FriendRoomError> {
        let now = current_timestamp_millis();
        room_service
            .messaging()
            .create_event(
                CreateEventParams {
                    event_id: generate_event_id(server_name),
                    room_id: room_id.to_string(),
                    user_id: user_id.to_string(),
                    event_type: event_type.to_string(),
                    content,
                    state_key: Some(state_key.to_string()),
                    origin_server_ts: now,
                    redacts: None,
                },
                None,
            )
            .await
            .map(|_room_event| ())
            .map_err(|e| {
                let error_msg = e.to_string();
                if error_msg.contains("foreign key") {
                    if error_msg.contains("room_id") {
                        FriendRoomError::NotFound("Room not found".to_string())
                    } else if error_msg.contains("sender") || error_msg.contains("user_id") {
                        FriendRoomError::NotFound("User not found".to_string())
                    } else {
                        FriendRoomError::Internal(error_msg)
                    }
                } else {
                    FriendRoomError::Internal(error_msg)
                }
            })
    }

    /// 处理收到的好友请求 (Federation)
    pub async fn handle_incoming_friend_request(
        &self,
        user_id: &str,
        requester_id: &str,
        content: serde_json::Value,
    ) -> Result<(), FriendRoomError> {
        let message = content.get("message").and_then(|m| m.as_str());

        self.friend_storage.create_friend_request_with_user_ensure(requester_id, user_id, message).await.map_err(
            |e| {
                let error_msg = e.to_string();
                if error_msg.contains("foreign key") {
                    FriendRoomError::Internal(format!("Failed to create friend request: user not found: {}", error_msg))
                } else {
                    FriendRoomError::Internal(format!("Failed to create friend request: {}", error_msg))
                }
            },
        )?;

        Ok(())
    }

    /// 处理收到的联邦好友接受通知（本方为请求发起方 / requester）。
    ///
    /// 对端 accepter 已在其服务器创建 DM 房间并把共享 `room_id` 回传；本方需要：
    /// 1. 确保 requester 已加入该 DM 房间（幂等；依赖对端发出的邀请，失败仅告警）
    /// 2. 把 accepter 写入 requester 的好友列表（携带共享 DM 房间）
    /// 3. 建立双向 presence 订阅
    /// 4. 把本地好友请求标记为 accepted
    pub async fn handle_incoming_friend_accept(
        &self,
        requester_id: &str,
        accepter_id: &str,
        room_id: &str,
    ) -> Result<(), FriendRoomError> {
        if let Err(e) = self.room_service.membership().join_room(room_id, requester_id).await {
            tracing::warn!(
                requester_id = %requester_id,
                room_id = %room_id,
                error = %e,
                "Failed to join DM room on incoming friend accept (non-fatal)"
            );
        }

        let requester_friend_room = self.create_friend_list_room(requester_id).await?;
        self.update_friend_list(requester_id, &requester_friend_room, accepter_id, "add", Some(room_id)).await?;

        // B18：请求发起方（跨服场景下为本服用户）以本人身份写入好友证明。
        self.certify_friendship_proof_best_effort(room_id, requester_id, accepter_id).await;

        self.presence_storage.add_subscription(requester_id, accepter_id).await?;
        self.presence_storage.add_subscription(accepter_id, requester_id).await?;

        self.friend_storage.update_friend_request_status(requester_id, accepter_id, "accepted").await?;

        Ok(())
    }

    // --- Helpers ---

    /// See [`is_remote_user`].
    pub(crate) fn is_remote_user(&self, user_id: &str) -> bool {
        !user_id.ends_with(&format!(":{}", self.server_name))
    }

    /// See [`send_state_event`].
    pub(crate) async fn send_state_event(
        &self,
        room_id: &str,
        user_id: &str,
        event_type: &str,
        state_key: &str,
        content: serde_json::Value,
    ) -> Result<(), FriendRoomError> {
        Self::send_state_event_inner(
            &self.room_service,
            &self.server_name,
            room_id,
            user_id,
            event_type,
            state_key,
            content,
        )
        .await?;

        // W5：m.friends.list 写入后失效 shard 快照缓存，确保 strong consistency。
        // CacheManager::delete 内部已处理 Redis 错误并广播跨实例失效。
        if event_type == "m.friends.list" {
            let shard_cache_key = format!("friends:list:v5:snapshot:{}", room_id);
            self.cache.delete(&shard_cache_key).await;
        }

        Ok(())
    }
}
