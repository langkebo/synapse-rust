//! Friend-request lifecycle: send / accept / reject / cancel, membership
//! mutation, and the buddy-list read (`get_friends`).

use super::*;

impl FriendRoomService {
    /// 发送好友请求 (创建 pending 状态的请求)
    #[::tracing::instrument(skip(self, message), fields(request_id = %request_id))]
    pub async fn send_friend_request(
        &self,
        request_id: &str,
        sender_id: &str,
        receiver_id: &str,
        message: Option<&str>,
    ) -> Result<i64, FriendRoomError> {
        if receiver_id == sender_id {
            return Err(FriendRoomError::InvalidInput("Cannot send friend request to yourself".to_string()));
        }

        if let Some(msg) = message {
            if msg.len() > 500 {
                return Err(FriendRoomError::InvalidInput(
                    "Friend request message exceeds maximum length of 500 characters".to_string(),
                ));
            }
        }

        let sender_friend_room = self.create_friend_list_room(sender_id).await?;
        if self.friend_storage.is_friend(&sender_friend_room, receiver_id).await? {
            return Err(FriendRoomError::FriendshipConflict(format!("User {receiver_id} is already your friend")));
        }

        // B-3：被拉黑方不能发好友请求。
        // `blocked` 以前只是标签，谁都不看 —— 于是 A 拉黑 B 之后 B 仍能继续骚扰。
        if self.is_blocked_by(receiver_id, sender_id).await? {
            return Err(FriendRoomError::NotAuthorized("You are blocked by this user".to_string()));
        }

        if self.friend_storage.has_any_pending_request(sender_id, receiver_id).await? {
            // Idempotent: return the existing pending request instead of 409
            if let Some(existing) = self.friend_storage.get_pending_friend_request(sender_id, receiver_id).await? {
                tracing::info!(
                    %request_id,
                    sender_id = %sender_id,
                    receiver_id = %receiver_id,
                    friend_request_id = %existing.id,
                    request_direction = %"outgoing",
                    "Returning existing pending friend request"
                );
                return Ok(existing.id);
            }
            // The pending request was sent by the other direction (receiver -> sender)
            if let Some(existing) = self.friend_storage.get_pending_friend_request(receiver_id, sender_id).await? {
                tracing::info!(
                    %request_id,
                    sender_id = %sender_id,
                    receiver_id = %receiver_id,
                    friend_request_id = %existing.id,
                    request_direction = %"incoming",
                    "Returning existing reverse pending friend request"
                );
                return Ok(existing.id);
            }
            // Edge case: pending request disappeared between check and fetch
        }

        // I-14: a non-existent receiver used to surface as 500 — the mapped
        // `ApiError::not_found` was funnelled back through
        // `From<ApiError> for FriendRoomError` (→ `Internal`) by `?`.
        // Map at the domain-error level so the 404 survives to the HTTP layer.
        let friend_request_id =
            match self.friend_storage.create_friend_request_with_user_ensure(sender_id, receiver_id, message).await {
                Ok(id) => id,
                Err(sqlx::Error::RowNotFound) => {
                    return Err(FriendRoomError::NotFound(format!("User not found - {receiver_id}")));
                }
                Err(e) => {
                    // A foreign-key violation means the row vanished between the
                    // existence pre-check and the insert: still "user not found".
                    if e.to_string().contains("foreign key") {
                        return Err(FriendRoomError::NotFound(format!("User not found - {receiver_id}")));
                    }
                    return Err(FriendRoomError::Database(e));
                }
            };

        if self.is_remote_user(receiver_id) {
            tracing::info!(
                %request_id,
                sender_id = %sender_id,
                receiver_id = %receiver_id,
                remote_delivery = true,
                "Sending remote friend request"
            );
            let parts: Vec<&str> = receiver_id.split(':').collect();
            if parts.len() >= 2 {
                let domain = parts[1];
                let invite_content = json!({
                    "requester_id": sender_id,
                    "target_user_id": receiver_id,
                    "message": message,
                    "timestamp": current_timestamp_millis(),
                });

                if let Err(e) = self.federation_client.send_edu(domain, EduType::FriendRequest, &invite_content).await {
                    tracing::warn!(
                        %request_id,
                        error = %e,
                        sender_id = %sender_id,
                        receiver_id = %receiver_id,
                        "Failed to send federation friend request"
                    );
                }
            }
        }

        Ok(friend_request_id)
    }

    /// 接受好友请求
    ///
    /// 幂等设计：
    /// 1. 若双方已是好友 → 直接返回已有 DM 房间 ID（幂等成功）
    /// 2. 若请求已被接受过 → 标记为 accepted 并返回 DM 房间（幂等修复）
    /// 3. 若请求不存在 → 返回 404
    /// 4. 正常 pending 请求 → 执行完整 accept 流程
    #[::tracing::instrument(skip(self), fields(request_id = %request_id))]
    pub async fn accept_friend_request(
        &self,
        request_id: &str,
        user_id: &str,
        requester_id: &str,
    ) -> Result<String, FriendRoomError> {
        // --- 幂等检查 1：双方已是好友，直接返回已有 DM 房间 ---
        let user_friend_room = self.create_friend_list_room(user_id).await?;
        if self.friend_storage.is_friend(&user_friend_room, requester_id).await? {
            tracing::info!(
                %request_id,
                user_id = %user_id,
                requester_id = %requester_id,
                "Accept skipped: already friends, returning existing DM room"
            );
            if let Some(dm_room_id) = self.get_existing_dm_room_id(user_id, requester_id).await? {
                // Defensive join: ensure both users are joined to the DM room.
                // Covers rooms created before P0 fix where acceptor has invite-only membership.
                for uid in [&user_id, &requester_id] {
                    if let Err(e) = self.room_service.membership().join_room(&dm_room_id, uid).await {
                        tracing::warn!(
                            user_id = %uid,
                            dm_room_id = %dm_room_id,
                            error = %e,
                            "accept_friend_request: failed to join DM room (non-fatal)"
                        );
                    }
                }
                // B18：幂等命中已有好友关系时也补写本人证明。
                self.certify_friendship_proof_best_effort(&dm_room_id, user_id, requester_id).await;
                return Ok(dm_room_id);
            }
            // 已是好友但找不到 DM 房间（数据不一致），继续执行创建流程
        }

        // --- 查找 pending 请求 ---
        let pending_request = self.friend_storage.get_pending_friend_request(requester_id, user_id).await?;

        if let Some(_request) = pending_request {
            // 正常 pending 请求，执行完整 accept 流程
            return self.execute_accept_flow(request_id, user_id, requester_id, &user_friend_room).await;
        }

        // --- 幂等检查 2：请求非 pending，检查是否已被接受过 ---
        let existing_request = self.friend_storage.get_friend_request(requester_id, user_id).await?;

        if let Some(ref request) = existing_request {
            if request.status == "accepted" {
                // 请求已被接受过，确保好友关系和 DM 房间存在
                tracing::info!(
                    %request_id,
                    user_id = %user_id,
                    requester_id = %requester_id,
                    "Accept skipped: request already accepted, ensuring friend state"
                );
                return self.ensure_accept_state(request_id, user_id, requester_id, &user_friend_room).await;
            }
            // 请求存在但状态是 rejected/cancelled，返回 409
            return Err(FriendRoomError::FriendshipConflict(format!(
                "Friend request from {requester_id} has been {request_status}",
                request_status = request.status
            )));
        }

        // --- 请求完全不存在，返回 404 ---
        Err(FriendRoomError::NotFound(format!("No friend request from {requester_id}")))
    }

    /// 执行完整的 accept 流程（创建 DM、更新好友列表、标记请求状态）
    async fn execute_accept_flow(
        &self,
        request_id: &str,
        user_id: &str,
        requester_id: &str,
        user_friend_room: &str,
    ) -> Result<String, FriendRoomError> {
        let dm_room_id = self.create_friend_dm_room(user_id, requester_id).await?;

        // P0 fix: ensure_direct_room 可能返回已存在的 DM 房间（对方已创建并
        // invite 了本方），此时本方的 membership 是 invite 而非 join。显式 join
        // 幂等——已 join 则无操作。若不 join，所有房间操作（发消息/typing/
        // unread_count）均 403。
        if let Err(e) = self.room_service.membership().join_room(&dm_room_id, user_id).await {
            tracing::warn!(
                user_id = %user_id,
                dm_room_id = %dm_room_id,
                error = %e,
                "Failed to join DM room during friend accept (non-fatal)"
            );
        }

        let requester_friend_room = self.create_friend_list_room(requester_id).await?;

        self.update_friend_list(user_id, user_friend_room, requester_id, "add", Some(&dm_room_id)).await?;
        self.update_friend_list(requester_id, &requester_friend_room, user_id, "add", Some(&dm_room_id)).await?;

        self.friend_storage.update_friend_request_status(requester_id, user_id, "accepted").await?;

        // B18：接受方以本人身份写入好友证明，供跨服焚毁准入读取。
        self.certify_friendship_proof_best_effort(&dm_room_id, user_id, requester_id).await;

        self.presence_storage.add_subscription(user_id, requester_id).await?;
        self.presence_storage.add_subscription(requester_id, user_id).await?;

        if self.is_remote_user(requester_id) {
            let parts: Vec<&str> = requester_id.split(':').collect();
            if parts.len() >= 2 {
                let domain = parts[1];
                let accept_content = json!({
                    "requester_id": requester_id,
                    "accepter_id": user_id,
                    "room_id": dm_room_id,
                    "timestamp": current_timestamp_millis(),
                });

                if let Err(e) =
                    self.federation_client.send_edu(domain, EduType::FriendRequestAccepted, &accept_content).await
                {
                    tracing::warn!(
                        %request_id,
                        error = %e,
                        user_id = %user_id,
                        requester_id = %requester_id,
                        "Failed to send federation friend accept"
                    );
                }
            }
        }

        Ok(dm_room_id)
    }

    /// 幂等修复：请求已被 accept 过但好友状态可能不完整时，补齐关系和房间
    async fn ensure_accept_state(
        &self,
        request_id: &str,
        user_id: &str,
        requester_id: &str,
        user_friend_room: &str,
    ) -> Result<String, FriendRoomError> {
        // 确保 DM 房间存在
        let dm_room_id = self.create_friend_dm_room(user_id, requester_id).await?;

        // Ensure the user joins the DM room (same as execute_accept_flow).
        if let Err(e) = self.room_service.membership().join_room(&dm_room_id, user_id).await {
            tracing::warn!(
                user_id = %user_id,
                dm_room_id = %dm_room_id,
                error = %e,
                "Failed to join DM room during ensure_accept_state (non-fatal)"
            );
        }

        // 确保双方好友列表中包含对方
        let requester_friend_room = self.create_friend_list_room(requester_id).await?;

        self.update_friend_list(user_id, user_friend_room, requester_id, "add", Some(&dm_room_id)).await?;
        self.update_friend_list(requester_id, &requester_friend_room, user_id, "add", Some(&dm_room_id)).await?;

        // B18：幂等修复路径同样补写接受方的好友证明。
        self.certify_friendship_proof_best_effort(&dm_room_id, user_id, requester_id).await;

        // 确保 presence 订阅
        drop(self.presence_storage.add_subscription(user_id, requester_id).await);
        drop(self.presence_storage.add_subscription(requester_id, user_id).await);

        tracing::info!(
            %request_id,
            user_id = %user_id,
            requester_id = %requester_id,
            dm_room_id = %dm_room_id,
            "Accept state ensured for already-accepted request"
        );

        Ok(dm_room_id)
    }

    /// 拒绝好友请求
    #[::tracing::instrument(skip(self), fields(request_id = %request_id))]
    pub async fn reject_friend_request(
        &self,
        request_id: &str,
        user_id: &str,
        requester_id: &str,
    ) -> Result<(), FriendRoomError> {
        let updated = self.friend_storage.update_friend_request_status(requester_id, user_id, "rejected").await?;

        if !updated {
            tracing::warn!(
                %request_id,
                user_id = %user_id,
                requester_id = %requester_id,
                "Reject friend request missed pending row"
            );
            return Err(FriendRoomError::NotFound(format!("No pending friend request from {requester_id}")));
        }

        Ok(())
    }

    /// 取消发出的好友请求
    #[::tracing::instrument(skip(self), fields(request_id = %request_id))]
    pub async fn cancel_friend_request(
        &self,
        request_id: &str,
        user_id: &str,
        target_id: &str,
    ) -> Result<(), FriendRoomError> {
        let updated = self.friend_storage.update_friend_request_status(user_id, target_id, "cancelled").await?;

        if !updated {
            tracing::warn!(
                %request_id,
                user_id = %user_id,
                target_id = %target_id,
                "Cancel friend request missed pending row"
            );
            return Err(FriendRoomError::NotFound(format!("No pending friend request to {target_id}")));
        }

        Ok(())
    }

    /// 获取收到的好友请求列表
    pub async fn get_incoming_requests(&self, user_id: &str) -> Result<Vec<serde_json::Value>, FriendRoomError> {
        let requests = self.friend_storage.get_incoming_friend_requests(user_id).await?;

        Ok(requests
            .into_iter()
            .map(|r| {
                json!({
                    "request_id": r.id.to_string(),
                    "request_id_num": r.id,
                    "requester": r.sender_id,
                    "recipient": r.receiver_id,
                    "created_ts": r.created_ts,
                    "user_id": r.sender_id,
                    "message": r.message,
                    "timestamp": r.created_ts,
                    "status": r.status
                })
            })
            .collect())
    }

    /// 获取发出的好友请求列表
    pub async fn get_outgoing_requests(&self, user_id: &str) -> Result<Vec<serde_json::Value>, FriendRoomError> {
        let requests = self.friend_storage.get_outgoing_friend_requests(user_id).await?;

        Ok(requests
            .into_iter()
            .map(|r| {
                json!({
                    "request_id": r.id.to_string(),
                    "request_id_num": r.id,
                    "requester": r.sender_id,
                    "recipient": r.receiver_id,
                    "created_ts": r.created_ts,
                    "user_id": r.receiver_id,
                    "message": r.message,
                    "timestamp": r.created_ts,
                    "status": r.status
                })
            })
            .collect())
    }

    /// 添加好友 (直接添加，用于向后兼容)
    pub async fn add_friend(&self, user_id: &str, friend_id: &str) -> Result<String, FriendRoomError> {
        if friend_id == user_id {
            return Err(FriendRoomError::InvalidInput("Cannot add yourself as a friend".to_string()));
        }

        let user_friend_room = self.create_friend_list_room(user_id).await?;

        if self.friend_storage.is_friend(&user_friend_room, friend_id).await? {
            return Err(FriendRoomError::FriendshipConflict(format!("User {friend_id} is already your friend")));
        }

        let dm_room_id = self.create_friend_dm_room(user_id, friend_id).await?;

        // Ensure the adding user joins the DM room (same as execute_accept_flow).
        if let Err(e) = self.room_service.membership().join_room(&dm_room_id, user_id).await {
            tracing::warn!(
                user_id = %user_id,
                dm_room_id = %dm_room_id,
                error = %e,
                "Failed to join DM room during add_friend (non-fatal)"
            );
        }

        self.update_friend_list(user_id, &user_friend_room, friend_id, "add", Some(&dm_room_id)).await?;

        self.presence_storage.add_subscription(user_id, friend_id).await?;

        if self.is_remote_user(friend_id) {
            tracing::info!(user_id = %user_id, friend_id = %friend_id, remote_delivery = true, "Adding remote friend");
            let parts: Vec<&str> = friend_id.split(':').collect();
            if parts.len() < 2 {
                return Err(FriendRoomError::InvalidInput("Invalid user ID format".to_string()));
            }
            let domain = parts[1];

            let invite_content = json!({
                "requester_id": user_id,
                "target_user_id": friend_id,
                "timestamp": current_timestamp_millis(),
            });

            if let Err(e) = self.federation_client.send_edu(domain, EduType::FriendRequest, &invite_content).await {
                tracing::warn!(
                    error = %e,
                    domain = %domain,
                    user_id = %user_id,
                    friend_id = %friend_id,
                    "Failed to send federation friend request"
                );
            }
        }

        Ok(dm_room_id)
    }

    /// 删除好友
    pub async fn remove_friend(&self, user_id: &str, friend_id: &str) -> Result<(), FriendRoomError> {
        let friend_room = self.create_friend_list_room(user_id).await?;

        if !self.friend_storage.is_friend(&friend_room, friend_id).await? {
            return Err(FriendRoomError::NotFound(format!("User {friend_id} is not in your friend list")));
        }

        // B20/B34：先枚举两人之间的**全部** DM 房间（删除好友后好友列表里已无该
        // 条目，且同一对用户可能留下多个直聊房间），并先撤销本人写下的好友证明。
        // 撤销失败时整体失败、好友仍在列表里，客户端可以重试；若先删好友再
        // best-effort 撤销，失败后重试只会得到 NotFound，证明将永久有效，
        // 跨服阅后即焚会继续把两人当成好友（隐私泄漏）。
        let dm_room_ids = self.list_dm_room_ids(user_id, friend_id).await?;
        for room_id in &dm_room_ids {
            match self.revoke_friendship_proof(room_id, user_id).await {
                Ok(()) => {}
                // 房间已被删除时没有可撤销的证明，不因此阻塞删好友。
                Err(FriendRoomError::NotFound(_)) => {
                    tracing::warn!(
                        room_id = %room_id,
                        user_id = %user_id,
                        "DM room missing; skip friendship proof revocation"
                    );
                }
                Err(e) => return Err(e),
            }
        }

        // K-72：好友关系按「互为好友」口径维护（is_mutual_friend 要求双向），
        // 删除必须同步从对端好友列表移除本人，否则对端 /friends 仍保留单向关系。
        // 先更新对端再更新本人：对端写失败时本人仍是好友，客户端可安全重试。
        if friend_id != user_id {
            if let Some(friend_room) =
                self.friend_storage.get_friend_list_room_id(friend_id).await.map_err(FriendRoomError::Database)?
            {
                if self.friend_storage.is_friend(&friend_room, user_id).await.map_err(FriendRoomError::Database)? {
                    self.update_friend_list(friend_id, &friend_room, user_id, "remove", None).await?;
                }
            }
        }

        self.update_friend_list(user_id, &friend_room, friend_id, "remove", None).await?;
        drop(self.presence_storage.remove_subscription(user_id, friend_id).await);
        drop(self.presence_storage.remove_subscription(friend_id, user_id).await);

        Ok(())
    }

    /// 获取好友列表
    pub async fn get_friends(&self, user_id: &str) -> Result<Vec<serde_json::Value>, FriendRoomError> {
        let page = self.get_friends_page(user_id, FriendListRequest::default()).await?;
        Ok(page.items.into_iter().filter_map(|item| serde_json::to_value(item).ok()).collect())
    }
}
