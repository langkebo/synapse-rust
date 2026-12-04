//! Direct-message map plumbing and DM-room provisioning/reuse.

use super::*;
use synapse_storage::friend_room::DirectRoomFallbackLink;

/// B20 纯函数：合并「持久化的单一 DM 房间」与「回退查询到的全部直聊」。
///
/// 好友列表里的 `dm_room_id` 只能记录一个房间，而同一对用户可能因重建 DM /
/// 多端流程留下多个直聊房间。删除好友时必须在**每一个**房间里撤销证明，
/// 否则未撤销的房间仍会被跨服阅后即焚判为「互为好友」。这里按 peer 过滤、
/// 排序去重，抽成纯函数以便不连数据库覆盖多房间 / 空集场景。
pub(crate) fn collect_dm_room_ids(
    persisted: Option<String>,
    links: Vec<DirectRoomFallbackLink>,
    friend_id: &str,
) -> Vec<String> {
    let mut room_ids: Vec<String> = persisted.into_iter().collect();
    room_ids.extend(links.into_iter().filter(|link| link.other_user_id == friend_id).map(|link| link.room_id));
    room_ids.sort();
    room_ids.dedup();
    room_ids
}

impl FriendRoomService {
    /// 读取用户好友列表里已持久化的 DM 关系。
    ///
    /// 该接口只读取现有好友列表房间，不会像 `create_friend_list_room` 那样
    /// 在只读场景里隐式创建新房间，适合 DM 查询路由的收敛读路径使用。
    pub async fn get_direct_message_links(&self, user_id: &str) -> Result<Vec<(String, String)>, FriendRoomError> {
        let Some(room_id) = self.friend_storage.get_friend_list_room_id(user_id).await? else {
            return Ok(Vec::new());
        };

        let content = self.friend_storage.get_friend_list_all_shards(&room_id).await?;
        let content = merge_friend_list_shards(&content);

        let links = content
            .get("friends")
            .and_then(|value| value.as_array())
            .map_or(&[][..], |arr| arr.as_slice())
            .iter()
            .filter_map(|friend| {
                let friend_id = friend.get("user_id").and_then(|value| value.as_str())?;
                let dm_room_id = friend.get("dm_room_id").and_then(|value| value.as_str())?;
                let is_active = friend.get("dm_room_active").and_then(|value| value.as_bool()).unwrap_or(true);

                is_active.then(|| (friend_id.to_owned(), dm_room_id.to_owned()))
            })
            .collect();

        Ok(links)
    }

    /// See [`load_direct_map`].
    pub async fn load_direct_map(&self, user_id: &str) -> Result<Map<String, Value>, FriendRoomError> {
        let content = self
            .account_data_storage
            .get_account_data_content(user_id, "m.direct")
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to load m.direct account data", e))?;

        match content {
            Some(Value::Object(map)) => Ok(map),
            // CODE-07: `m.direct` is client-owned account data, so a wrong shape
            // is the caller's mistake and must map to 400 rather than 500.
            Some(_) => Err(FriendRoomError::InvalidInput("Invalid m.direct account data format".to_string())),
            None => Ok(Map::new()),
        }
    }

    /// See [`save_direct_map`].
    pub async fn save_direct_map(&self, user_id: &str, direct_map: &Map<String, Value>) -> Result<(), FriendRoomError> {
        self.account_data_storage
            .upsert_account_data(user_id, "m.direct", Value::Object(direct_map.clone()))
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to save m.direct account data", e))?;

        // Invalidate the account-data cache for this user so the next /sync
        // will re-read the fresh m.direct data (OPT-015-b, audit 04 §5).
        crate::account_data_service::invalidate_account_data(&self.cache, user_id).await;

        Ok(())
    }

    /// See [`get_effective_direct_map`].
    pub async fn get_effective_direct_map(&self, user_id: &str) -> Result<Map<String, Value>, FriendRoomError> {
        let mut direct_map = self.load_direct_map(user_id).await?;
        merge_direct_links(&mut direct_map, self.get_direct_message_links(user_id).await?);

        if direct_map.is_empty() {
            let rows = self.friend_storage.get_effective_direct_links_fallback(user_id).await?;

            for row in rows {
                ensure_room_in_direct_map(&mut direct_map, &row.other_user_id, &row.room_id);
            }
        }

        Ok(direct_map)
    }

    /// See [`get_direct_room_snapshot`].
    pub async fn get_direct_room_snapshot(
        &self,
        user_id: &str,
        room_id: &str,
    ) -> Result<DirectRoomSnapshot, FriendRoomError> {
        let direct_map = self.get_effective_direct_map(user_id).await?;
        Ok(Self::build_direct_room_snapshot(direct_map, room_id))
    }

    /// See [`upsert_direct_room_links`].
    pub async fn upsert_direct_room_links(
        &self,
        user_id: &str,
        target_user_ids: &[String],
        room_id: &str,
    ) -> Result<Map<String, Value>, FriendRoomError> {
        let mut direct_map = self.load_direct_map(user_id).await?;
        for target_user_id in target_user_ids {
            ensure_room_in_direct_map(&mut direct_map, target_user_id, room_id);
        }
        self.save_direct_map(user_id, &direct_map).await?;
        Ok(direct_map)
    }

    /// See [`apply_direct_map_update`].
    pub async fn apply_direct_map_update(
        &self,
        user_id: &str,
        action: DirectMapUpdateAction,
    ) -> Result<Map<String, Value>, FriendRoomError> {
        match action {
            DirectMapUpdateAction::ReplaceRoomTargets { room_id, target_user_ids } => {
                let mut direct_map = self.load_direct_map(user_id).await?;
                remove_room_from_direct_map(&mut direct_map, &room_id);
                for target_user_id in &target_user_ids {
                    ensure_room_in_direct_map(&mut direct_map, target_user_id, &room_id);
                }
                self.save_direct_map(user_id, &direct_map).await?;
                Ok(direct_map)
            }
            DirectMapUpdateAction::OverwriteMap(direct_map) => {
                self.save_direct_map(user_id, &direct_map).await?;
                Ok(direct_map)
            }
        }
    }

    /// See [`update_direct_room_snapshot`].
    pub async fn update_direct_room_snapshot(
        &self,
        user_id: &str,
        room_id: &str,
        action: DirectMapUpdateAction,
    ) -> Result<DirectRoomSnapshot, FriendRoomError> {
        let direct_map = self.apply_direct_map_update(user_id, action).await?;
        Ok(Self::build_direct_room_snapshot(direct_map, room_id))
    }

    /// See [`replace_direct_room_targets`].
    pub async fn replace_direct_room_targets(
        &self,
        user_id: &str,
        room_id: &str,
        target_user_ids: &[String],
    ) -> Result<Map<String, Value>, FriendRoomError> {
        self.apply_direct_map_update(
            user_id,
            DirectMapUpdateAction::ReplaceRoomTargets {
                room_id: room_id.to_string(),
                target_user_ids: target_user_ids.to_vec(),
            },
        )
        .await
    }

    /// See [`overwrite_direct_map`].
    pub async fn overwrite_direct_map(
        &self,
        user_id: &str,
        direct_map: Map<String, Value>,
    ) -> Result<Map<String, Value>, FriendRoomError> {
        self.apply_direct_map_update(user_id, DirectMapUpdateAction::OverwriteMap(direct_map)).await
    }

    /// 当双方已存在好友关系时，将新创建的 DM 房间写回好友列表。
    ///
    /// 这是一个渐进式收敛入口:
    /// - 若不存在好友列表或好友关系，则返回 `0`，不报错
    /// - 若存在单边或双边好友关系，则将对应好友条目的 `dm_room_*` 字段更新为最新值
    pub async fn attach_dm_room_to_existing_friendship(
        &self,
        user_id: &str,
        friend_id: &str,
        dm_room_id: &str,
        changed_by: Option<&str>,
    ) -> Result<usize, FriendRoomError> {
        let mut updated = 0usize;

        if self.update_existing_friend_dm_link(user_id, friend_id, dm_room_id, "active", changed_by, None).await? {
            updated += 1;
        }

        if self.update_existing_friend_dm_link(friend_id, user_id, dm_room_id, "active", changed_by, None).await? {
            updated += 1;
        }

        Ok(updated)
    }

    /// 查询两名用户之间已存在的 DM 房间。
    ///
    /// 优先读取好友持久化视图中的 `dm_room_id`，若不存在则回退到
    /// `room_memberships + room_summaries` 查询。
    pub async fn get_existing_dm_room_id(
        &self,
        user_id: &str,
        friend_id: &str,
    ) -> Result<Option<String>, FriendRoomError> {
        if let Some(info) = self.get_friend_info(user_id, friend_id).await? {
            let dm_room_id = info.get("dm_room_id").and_then(|value| value.as_str()).map(ToOwned::to_owned);
            let dm_room_active = info.get("dm_room_active").and_then(|value| value.as_bool()).unwrap_or(true);

            if dm_room_active && dm_room_id.is_some() {
                return Ok(dm_room_id);
            }
        }

        self.friend_storage.get_existing_direct_room_id(user_id, friend_id).await.map_err(FriendRoomError::Database)
    }

    /// See [`get_dm_partner_for_room`].
    pub async fn get_dm_partner_for_room(
        &self,
        user_id: &str,
        room_id: &str,
    ) -> Result<Option<DmPartnerInfo>, FriendRoomError> {
        if let Some((partner_user_id, _)) =
            self.get_direct_message_links(user_id).await?.into_iter().find(|(_, dm_room_id)| dm_room_id == room_id)
        {
            if let Some(profile) = self.user_storage.get_user_profile(&partner_user_id).await? {
                return Ok(Some(DmPartnerInfo {
                    user_id: partner_user_id,
                    display_name: profile.displayname.unwrap_or_default(),
                    avatar_url: profile.avatar_url.unwrap_or_default(),
                }));
            }

            return Ok(Some(DmPartnerInfo {
                user_id: partner_user_id,
                display_name: String::new(),
                avatar_url: String::new(),
            }));
        }

        let partner = self.friend_storage.get_dm_partner_for_room(room_id, user_id).await?;

        Ok(partner.map(|row| DmPartnerInfo {
            user_id: row.user_id,
            display_name: row.display_name,
            avatar_url: row.avatar_url,
        }))
    }

    /// 判断两名用户是否**互为**好友（B0-2，阅后即焚准入的前置条件）。
    ///
    /// 好友关系分散在双方各自的 `m.friends.list` 房间里，单向添加（A 已加 B、
    /// B 未回加 A）不构成 1:1 私密关系。这里要求双向 `is_friend` 同时成立；
    /// 任意一侧没有好友列表房间都直接判否，不抛错。
    pub async fn is_mutual_friend(&self, user_id: &str, peer_user_id: &str) -> Result<bool, FriendRoomError> {
        if user_id == peer_user_id {
            return Ok(false);
        }

        let Some(user_room) =
            self.friend_storage.get_friend_list_room_id(user_id).await.map_err(FriendRoomError::Database)?
        else {
            return Ok(false);
        };
        if !self.friend_storage.is_friend(&user_room, peer_user_id).await.map_err(FriendRoomError::Database)? {
            return Ok(false);
        }

        let Some(peer_room) =
            self.friend_storage.get_friend_list_room_id(peer_user_id).await.map_err(FriendRoomError::Database)?
        else {
            return Ok(false);
        };
        self.friend_storage.is_friend(&peer_room, user_id).await.map_err(FriendRoomError::Database)
    }

    /// 以**本人**身份写入一条 `com.hula.friendship` 好友证明（B18）。
    ///
    /// - `state_key == sender == user_id`：对端无法代写，单方也无法伪造对方那一条；
    /// - `content.peer` 必须是房间内的另一名成员（`join` 或 `invite`，接受好友后
    ///   对端可能仍处于 invite 状态），避免在任意房间伪造好友关系；
    /// - 幂等：同一 `state_key` 已指向同一 `peer` 时直接返回 `false`。
    ///
    /// 返回 `true` 表示本次真的写入了新证明。
    pub async fn certify_friendship_proof(
        &self,
        room_id: &str,
        user_id: &str,
        peer_user_id: &str,
    ) -> Result<bool, FriendRoomError> {
        if user_id == peer_user_id {
            return Err(FriendRoomError::InvalidInput("cannot certify friendship with self".to_string()));
        }

        for uid in [user_id, peer_user_id] {
            let membership = self.room_service.membership().get_room_membership(room_id, uid).await?;
            if !matches!(membership.as_deref(), Some("join") | Some("invite")) {
                return Err(FriendRoomError::NotAuthorized(format!("{uid} is not a member of {room_id}")));
            }
        }

        let now = current_timestamp_millis();
        let existing =
            self.room_service.messaging().get_state_events_by_type(room_id, FRIENDSHIP_PROOF_EVENT_TYPE).await?;
        // B20：只有「指向对方且仍在有效期内」的证明才算已认证。过期证明要在
        // 重新打开 DM 时刷新，否则读取侧会因 `certified_at` 过期而拒绝准入。
        let already_certified = existing.iter().any(|event| {
            event.get("state_key").and_then(Value::as_str) == Some(user_id)
                && event.get("content").and_then(|content| content.get("peer")).and_then(Value::as_str)
                    == Some(peer_user_id)
                && is_fresh_friendship_proof(
                    event.get("content").and_then(|content| content.get("certified_at")).and_then(Value::as_i64),
                    now,
                )
        });
        if already_certified {
            return Ok(false);
        }

        self.send_state_event(
            room_id,
            user_id,
            FRIENDSHIP_PROOF_EVENT_TYPE,
            user_id,
            json!({
                "peer": peer_user_id,
                "certified_at": now,
                "source": "friend_dm",
            }),
        )
        .await?;
        Ok(true)
    }

    /// 撤销本人在 `room_id` 里的好友证明（B20）。
    ///
    /// 写一条同类型 / 同 `state_key` 的新状态事件，`content` 不再包含 `peer`，
    /// 读取侧因此判定「已撤销」。`state_key` 与 `sender` 仍为本人才有权限。
    pub(crate) async fn revoke_friendship_proof(&self, room_id: &str, user_id: &str) -> Result<(), FriendRoomError> {
        self.send_state_event(
            room_id,
            user_id,
            FRIENDSHIP_PROOF_EVENT_TYPE,
            user_id,
            json!({
                "revoked_at": current_timestamp_millis(),
                "source": "friend_dm",
            }),
        )
        .await?;
        Ok(())
    }

    /// 好友证明撤销的 best-effort 包装：失败只告警，不影响删除好友主流程。
    pub(crate) async fn revoke_friendship_proof_best_effort(&self, room_id: &str, user_id: &str) {
        if let Err(e) = self.revoke_friendship_proof(room_id, user_id).await {
            tracing::warn!(
                room_id = %room_id,
                user_id = %user_id,
                error = %e,
                "revoke_friendship_proof failed (non-fatal)"
            );
        }
    }

    /// B20：枚举两名用户之间的**全部** DM 房间（去重）。
    pub(crate) async fn list_dm_room_ids(
        &self,
        user_id: &str,
        friend_id: &str,
    ) -> Result<Vec<String>, FriendRoomError> {
        let persisted = self.get_existing_dm_room_id(user_id, friend_id).await?;
        let links = self.friend_storage.get_effective_direct_links_fallback(user_id).await?;
        Ok(collect_dm_room_ids(persisted, links, friend_id))
    }

    /// 好友证明写入的 best-effort 包装：失败只告警，不影响加好友 / 建 DM 主流程。
    pub(crate) async fn certify_friendship_proof_best_effort(&self, room_id: &str, user_id: &str, peer_user_id: &str) {
        if let Err(e) = self.certify_friendship_proof(room_id, user_id, peer_user_id).await {
            tracing::warn!(
                room_id = %room_id,
                user_id = %user_id,
                peer_user_id = %peer_user_id,
                error = %e,
                "certify_friendship_proof failed (non-fatal)"
            );
        }
    }

    /// See [`ensure_direct_room`].
    pub async fn ensure_direct_room(
        &self,
        owner_user_id: &str,
        friend_user_id: &str,
        config: FriendRoomCreateRoomConfig,
        actor_user_id: Option<&str>,
    ) -> Result<EnsureDirectRoomResult, FriendRoomError> {
        // B-3：被拉黑方不能拉人建 DM。
        // 放在「查已有房间」之前：否则对方只要曾经有过 DM，就能靠复用拿到 room_id。
        if self.is_blocked_by(friend_user_id, owner_user_id).await? {
            return Err(FriendRoomError::NotAuthorized("You are blocked by this user".to_string()));
        }

        if let Some(room_id) = self.get_existing_dm_room_id(owner_user_id, friend_user_id).await? {
            // Defensive join: if either user is only "invite" (not yet joined), auto-join.
            // This covers rooms created before the P0 fix and edge cases where the
            // acceptor's join event was lost. join_room is idempotent but does 3 DB
            // queries even in the no-op case, so we check membership first.
            for uid in [&owner_user_id, &friend_user_id] {
                let membership = self
                    .room_service
                    .membership()
                    .resolve_membership_from(&room_id, uid)
                    .await
                    .ok()
                    .and_then(|(m, _)| m);
                if membership != Some(synapse_common::Membership::Join) {
                    if let Err(e) = self.room_service.membership().join_room(&room_id, uid).await {
                        tracing::warn!(
                            user_id = %uid,
                            room_id = %room_id,
                            error = %e,
                            "ensure_direct_room: failed to join existing DM room (non-fatal)"
                        );
                    }
                }
            }

            self.attach_dm_room_to_existing_friendship(
                owner_user_id,
                friend_user_id,
                &room_id,
                actor_user_id.or(Some(owner_user_id)),
            )
            .await?;

            // B18：打开既有好友 DM 时补写本人证明（历史好友的迁移路径）。
            self.certify_friendship_proof_best_effort(&room_id, owner_user_id, friend_user_id).await;

            return Ok(EnsureDirectRoomResult { room_id, created: false });
        }

        let result = self
            .room_service
            .lifecycle()
            .create_room(owner_user_id, config.into())
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?;

        let room_id = result
            .get("room_id")
            .and_then(|value| value.as_str())
            .ok_or_else(|| ApiError::internal("Failed to get room_id from create_room response"))?
            .to_string();

        self.attach_dm_room_to_existing_friendship(
            owner_user_id,
            friend_user_id,
            &room_id,
            actor_user_id.or(Some(owner_user_id)),
        )
        .await?;

        // B18：新建好友 DM 时由创建者写入本人证明（对端接受/打开时再写自己那条）。
        self.certify_friendship_proof_best_effort(&room_id, owner_user_id, friend_user_id).await;

        Ok(EnsureDirectRoomResult { room_id, created: true })
    }

    /// B-2 / P1-2.3：给**新建**的私密 DM 写入默认 retention（7 天）。
    ///
    /// B-5 只提供 per-room retention 端点、没有默认值；不写这条策略，
    /// 「私密房间 N 天后消失」就完全依赖客户端自觉。
    ///
    /// 只应在 `created == true` 时调用：命中已有房间时改写既有配置会违背幂等语义。
    /// `is_expire_on_clients = true` 让客户端在 TTL 到期后一并隐藏消息，
    /// 与服务端 `retention` 清理行为保持一致。
    ///
    /// 注意：retention 只删除本服务器事件，不联邦删除、也不删媒体。
    pub async fn apply_private_dm_default_retention(&self, room_id: &str) -> Result<(), FriendRoomError> {
        self.retention_storage
            .create_room_policy(synapse_storage::retention::CreateRoomRetentionPolicyRequest {
                room_id: room_id.to_string(),
                max_lifetime: Some(crate::room::PRIVATE_DM_RETENTION_MAX_LIFETIME_MS),
                min_lifetime: None,
                is_expire_on_clients: Some(true),
            })
            .await?;
        Ok(())
    }

    /// See [`create_or_reuse_direct_message_room`].
    pub async fn create_or_reuse_direct_message_room(
        &self,
        owner_user_id: &str,
        target_user_ids: &[String],
        config: FriendRoomCreateRoomConfig,
        actor_user_id: Option<&str>,
    ) -> Result<EnsureDirectRoomResult, FriendRoomError> {
        if target_user_ids.len() == 1 {
            let result = self.ensure_direct_room(owner_user_id, &target_user_ids[0], config, actor_user_id).await?;
            self.upsert_direct_room_links(owner_user_id, target_user_ids, &result.room_id).await?;
            return Ok(result);
        }

        let response = self
            .room_service
            .lifecycle()
            .create_room(owner_user_id, config.into())
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?;

        let room_id = response
            .get("room_id")
            .and_then(|value| value.as_str())
            .ok_or_else(|| ApiError::internal("Failed to get room_id from create_room response"))?
            .to_string();

        self.upsert_direct_room_links(owner_user_id, target_user_ids, &room_id).await?;

        Ok(EnsureDirectRoomResult { room_id, created: true })
    }

    /// See [`build_direct_room_snapshot`].
    pub(crate) fn build_direct_room_snapshot(direct_map: Map<String, Value>, room_id: &str) -> DirectRoomSnapshot {
        let users = get_room_direct_users(&direct_map, room_id);
        let is_direct = !users.is_empty();

        DirectRoomSnapshot { direct_map, users, is_direct }
    }
}
