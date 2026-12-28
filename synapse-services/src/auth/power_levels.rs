use super::AuthService;
use super::DEFAULT_POWER_LEVEL;
use std::collections::BTreeSet;
use synapse_common::*;

/// `m.room.member` 目标维度鉴权（拆到子模块以控制本文件行数）。
mod membership;

/// The power level of a room v12+ creator (MSC4289).
///
/// MSC4289 gives the create event's `sender` and every `additional_creators`
/// entry **unlimited** power: they cannot be demoted by any `m.room.power_levels`
/// event, and any action gated on a numeric threshold passes for them. `i64::MAX`
/// is the sentinel for that — every consumer compares power levels, so a value
/// above any representable threshold is exactly "unlimited" without a second
/// code path per call site.
pub const CREATOR_POWER_LEVEL: i64 = i64::MAX;

impl AuthService {
    /// See [`get_user_power_level`].
    pub async fn get_user_power_level(&self, room_id: &str, user_id: &str) -> ApiResult<i64> {
        let membership = self
            .member_storage
            .get_membership_state(room_id, user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        if membership.is_none() {
            return Ok(-1);
        }

        let (creators, room_version) = self.room_creators_and_version(room_id).await?;

        // MSC4289 (room v12+): a creator's power is unlimited and **cannot be
        // demoted** by a `m.room.power_levels` event, so the creator check runs
        // *before* the event is read. Running it after (as this used to) let a
        // power-levels event set the creator to any value, including 0 — the
        // defect the plan records as G-32.
        //
        // The version must be **stated** by the create event: granting unlimited
        // power on an unknown version would be a fail-open privilege escalation,
        // so `None` (no `content.room_version`, or no create event at all) keeps
        // the pre-v12 behaviour.
        let is_v12_plus = room_version
            .as_deref()
            .is_some_and(|version| synapse_common::room_versions::room_version_at_least(version, 12));
        if is_v12_plus && creators.contains(user_id) {
            return Ok(CREATOR_POWER_LEVEL);
        }

        let power_levels_content = self.get_room_power_levels_content(room_id).await?;

        if let Some(content) = power_levels_content {
            if let Some(level) =
                content.get("users").and_then(|users| users.get(user_id)).and_then(|level| level.as_i64())
            {
                return Ok(level);
            }

            if let Some(level) = content.get("users_default").and_then(|level| level.as_i64()) {
                return Ok(level);
            }
        }

        // Below v12 the creator's fallback is the long-standing 100: v1-v11 have
        // no unlimited-creator concept, and their behaviour must not change.
        if creators.contains(user_id) {
            return Ok(100);
        }

        Ok(0)
    }

    /// See [`get_joined_user_power_level`].
    pub(crate) async fn get_joined_user_power_level(&self, room_id: &str, user_id: &str) -> ApiResult<i64> {
        let membership = self
            .member_storage
            .get_membership_state(room_id, user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        match membership {
            Some(m) if m == "join" => self.get_user_power_level(room_id, user_id).await,
            _ => Ok(-1),
        }
    }

    /// See [`get_room_power_levels_content`].
    pub(crate) async fn get_room_power_levels_content(&self, room_id: &str) -> ApiResult<Option<serde_json::Value>> {
        let events = self
            .event_reader
            .get_state_events_by_type(room_id, "m.room.power_levels")
            .await
            .map_err(|e| ApiError::internal_with_cause("Database error", e))?;
        Ok(events.first().map(|event| event.content.clone()))
    }

    /// 解析房间**创建者集合**与房间版本：从 `m.room.create` 状态事件一次读出。
    ///
    /// 创建者定义（MSC4289 / Matrix）：
    /// * v1–v10 的 `content.creator`；
    /// * v11+ 的创建者即 create 事件的 `sender`（`content.creator` 已被移除）；
    /// * v12+ 再加上 `content.additional_creators` 的每一项。
    ///
    /// 三者一并收集（对任意版本都成立：低版本里 sender 与 `content.creator` 本就应当一致）。
    /// 事件缺失时回退到 rooms 表；版本回落到 `DEFAULT_ROOM_VERSION`。
    ///
    /// 合并成一个 helper 是因为每次授权都要同时拿到两者，而它们同源于同一条 create 事件
    /// —— 分开取会让每次 power-level 查询多一次状态读取。
    async fn room_creators_and_version(&self, room_id: &str) -> ApiResult<(BTreeSet<String>, Option<String>)> {
        let events = self
            .event_reader
            .get_state_events_by_type(room_id, "m.room.create")
            .await
            .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        if let Some(event) = events.first() {
            // One implementation of "who is a creator", shared with the inbound
            // federation auth rules (`synapse_common::room_creator`).
            let sender = if event.sender.is_empty() { event.user_id.as_deref().unwrap_or("") } else { &event.sender };
            let creators = synapse_common::room_creator::creators_from_create_event(sender, &event.content);
            // `None` when the create event does not state one: an unknown version
            // must never be *assumed* to be v12+ — see `get_user_power_level`.
            let version = event.content.get("room_version").and_then(|v| v.as_str()).map(str::to_string);
            return Ok((creators, version));
        }

        let creator = self
            .room_storage
            .get_room_creator(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Database error", e))?;
        Ok((creator.into_iter().collect(), None))
    }

    /// The room's creator **set** (MSC4289: `sender` ∪ `additional_creators`,
    /// plus `content.creator` for v1-v10).
    pub(crate) async fn resolve_room_creators(&self, room_id: &str) -> ApiResult<BTreeSet<String>> {
        Ok(self.room_creators_and_version(room_id).await?.0)
    }

    /// Returns the room version string (e.g. `"10"`) from the `m.room.create`
    /// state event, or `DEFAULT_ROOM_VERSION` if not set.
    pub(crate) async fn get_room_version(&self, room_id: &str) -> ApiResult<String> {
        Ok(self
            .room_creators_and_version(room_id)
            .await?
            .1
            .unwrap_or_else(|| synapse_common::room_versions::DEFAULT_ROOM_VERSION.to_string()))
    }

    /// 是否为仅有两名已加入成员的 1:1 私聊房间（`m.room.create.is_direct = true`）。
    ///
    /// 用于兼容历史 DM：v12+ 初始 `power_levels.users` 会被 MSC4289 剥离创建者，
    /// 非创建者成员等级为 0；若 `events` 未显式声明 `com.hula.privacy`，其写入会
    /// 落在 `state_default`（50）上被 403 拒绝。仅 1:1 且已加入成员恰好 2 人时
    /// 才放宽，群聊/群 DM（≥3 人）保持 `state_default`。
    async fn is_single_direct_room(&self, room_id: &str) -> ApiResult<bool> {
        let create_events = self
            .event_reader
            .get_state_events_by_type(room_id, "m.room.create")
            .await
            .map_err(|e| ApiError::internal_with_cause("Database error", e))?;
        let is_direct = create_events
            .first()
            .and_then(|event| event.content.get("is_direct"))
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if !is_direct {
            return Ok(false);
        }

        let joined_members = self
            .member_storage
            .get_room_members(room_id, "join")
            .await
            .map_err(|e| ApiError::internal_with_cause("Database error", e))?;
        Ok(joined_members.len() == 2)
    }

    /// See [`get_required_state_event_power_level`].
    pub async fn get_required_state_event_power_level(&self, room_id: &str, event_type: &str) -> ApiResult<i64> {
        let power_levels_content = self.get_room_power_levels_content(room_id).await?;
        if let Some(content) = power_levels_content {
            if let Some(level) =
                content.get("events").and_then(|events| events.get(event_type)).and_then(|level| level.as_i64())
            {
                return Ok(level);
            }

            // B-18：DM 双方任一成员都应能切换/恢复「私密聊天」状态。新房间在初始
            // power_levels.events 中显式写入 `com.hula.privacy: 0`；历史房间没有该
            // 条目时在此兼容，避免非创建者（PL 0）被 state_default(50) 拦截。
            if event_type == "com.hula.privacy" && self.is_single_direct_room(room_id).await? {
                return Ok(0);
            }

            if let Some(level) = content.get("state_default").and_then(|level| level.as_i64()) {
                return Ok(level);
            }
        }

        if event_type == "m.room.power_levels" {
            return Ok(100);
        }

        Ok(DEFAULT_POWER_LEVEL)
    }

    /// See [`get_required_message_event_power_level`].
    pub async fn get_required_message_event_power_level(&self, room_id: &str, event_type: &str) -> ApiResult<i64> {
        let power_levels_content = self.get_room_power_levels_content(room_id).await?;
        if let Some(content) = power_levels_content {
            if let Some(level) =
                content.get("events").and_then(|events| events.get(event_type)).and_then(|level| level.as_i64())
            {
                return Ok(level);
            }

            if let Some(level) = content.get("events_default").and_then(|level| level.as_i64()) {
                return Ok(level);
            }
        }

        Ok(0)
    }

    /// See [`verify_message_event_write`].
    pub async fn verify_message_event_write(&self, room_id: &str, user_id: &str, event_type: &str) -> ApiResult<()> {
        let power_level = self.get_joined_user_power_level(room_id, user_id).await?;
        let required = self.get_required_message_event_power_level(room_id, event_type).await?;

        if power_level < required {
            ::tracing::warn!(
                target: "security_audit",
                event = "unauthorized_message_event_write",
                user_id = user_id,
                room_id = room_id,
                event_type = event_type,
                power_level = power_level,
                required = required,
                "User attempted to send message event without sufficient permission"
            );
            return Err(ApiError::forbidden("Insufficient permission to send this event".to_string()));
        }

        Ok(())
    }

    /// See [`verify_state_event_write`].
    pub async fn verify_state_event_write(&self, room_id: &str, user_id: &str, event_type: &str) -> ApiResult<()> {
        let power_level = self.get_joined_user_power_level(room_id, user_id).await?;
        let required = self.get_required_state_event_power_level(room_id, event_type).await?;

        if power_level < required {
            ::tracing::warn!(
                target: "security_audit",
                event = "unauthorized_state_event_write",
                user_id = user_id,
                room_id = room_id,
                event_type = event_type,
                power_level = power_level,
                required = required,
                "User attempted to send state event without sufficient permission"
            );
            return Err(ApiError::forbidden("Insufficient permission to send this state event".to_string()));
        }

        Ok(())
    }

    /// See [`verify_power_levels_change`].
    pub async fn verify_power_levels_change(
        &self,
        room_id: &str,
        user_id: &str,
        new_content: &serde_json::Value,
    ) -> ApiResult<()> {
        let actor_level = self.get_joined_user_power_level(room_id, user_id).await?;
        let current_content = self.get_room_power_levels_content(room_id).await?;
        let new_power_levels_content = new_content;

        // MSC4289 rule 10.4 (room v12+): `users` must not name a creator.
        //
        // A creator's power is unlimited (see `get_user_power_level`), so listing
        // one here is either redundant or an attempt to pin a number that the
        // event can never enforce. Checked before any threshold comparison so the
        // rejection reason is the real one.
        //
        // This runs on the *client* path. The local creation sequence writes its
        // initial power_levels directly (`LifecycleService::write_creation_event`)
        // and does not come through here, so building a room whose first
        // power_levels names the creator does not self-reject.
        let (creators, room_version) = self.room_creators_and_version(room_id).await?;
        if room_version
            .as_deref()
            .is_some_and(|version| synapse_common::room_versions::room_version_at_least(version, 12))
        {
            if let Some(new_users) = new_power_levels_content.get("users").and_then(|u| u.as_object()) {
                if let Some(creator) = new_users.keys().find(|target| creators.contains(*target)) {
                    ::tracing::warn!(
                        target: "security_audit",
                        event = "power_levels_names_room_creator",
                        user_id = user_id,
                        room_id = room_id,
                        creator = %creator,
                        "power_levels.users must not name a room creator (MSC4289 rule 10.4)"
                    );
                    return Err(ApiError::forbidden(
                        "power_levels.users must not name a room creator (MSC4289 rule 10.4)".to_string(),
                    ));
                }
            }
        }

        if let Some(current) = current_content {
            if let Some(new_users) = new_power_levels_content.get("users").and_then(|u| u.as_object()) {
                let current_users = current.get("users").and_then(|u| u.as_object());
                for (target_user, new_level_val) in new_users {
                    let new_level = new_level_val.as_i64().unwrap_or(0);
                    let current_level = current_users
                        .and_then(|cu| cu.get(target_user))
                        .and_then(|v| v.as_i64())
                        .unwrap_or_else(|| current.get("users_default").and_then(|v| v.as_i64()).unwrap_or(0));

                    if new_level > current_level && actor_level < new_level {
                        ::tracing::warn!(
                            target: "security_audit",
                            event = "unauthorized_power_level_elevation",
                            user_id = user_id,
                            room_id = room_id,
                            target_user = target_user,
                            actor_level = actor_level,
                            new_level = new_level,
                            "User attempted to set power level above their own"
                        );
                        return Err(ApiError::forbidden("Cannot set power level higher than your own".to_string()));
                    }

                    if current_level >= actor_level && new_level != current_level {
                        ::tracing::warn!(
                            target: "security_audit",
                            event = "unauthorized_power_level_change",
                            user_id = user_id,
                            room_id = room_id,
                            target_user = target_user,
                            actor_level = actor_level,
                            current_level = current_level,
                            new_level = new_level,
                            "User attempted to change power level of user at or above their own level"
                        );
                        return Err(ApiError::forbidden(
                            "Cannot change power level of user at or above your level".to_string(),
                        ));
                    }
                }
            }

            if let Some(new_events) = new_power_levels_content.get("events").and_then(|e| e.as_object()) {
                let current_events = current.get("events").and_then(|e| e.as_object());
                for (event_type, new_level_val) in new_events {
                    let new_level = new_level_val.as_i64().unwrap_or(0);
                    let current_level = current_events
                        .and_then(|ce| ce.get(event_type))
                        .and_then(|v| v.as_i64())
                        .unwrap_or_else(|| current.get("events_default").and_then(|v| v.as_i64()).unwrap_or(0));

                    if new_level > actor_level {
                        ::tracing::warn!(
                            target: "security_audit",
                            event = "unauthorized_event_level_change",
                            user_id = user_id,
                            room_id = room_id,
                            event_type = event_type,
                            actor_level = actor_level,
                            new_level = new_level,
                            "User attempted to set event power level above their own"
                        );
                        return Err(ApiError::forbidden("Cannot set event power level above your own".to_string()));
                    }

                    if current_level > actor_level && new_level != current_level {
                        ::tracing::warn!(
                            target: "security_audit",
                            event = "unauthorized_event_level_change_above_self",
                            user_id = user_id,
                            room_id = room_id,
                            event_type = event_type,
                            actor_level = actor_level,
                            current_level = current_level,
                            new_level = new_level,
                            "User attempted to change event power level above their own"
                        );
                        return Err(ApiError::forbidden("Cannot change event power level above your own".to_string()));
                    }
                }
            }

            let scalar_checks = [
                ("users_default", current.get("users_default").and_then(|v| v.as_i64()).unwrap_or(0)),
                ("events_default", current.get("events_default").and_then(|v| v.as_i64()).unwrap_or(0)),
                ("state_default", current.get("state_default").and_then(|v| v.as_i64()).unwrap_or(DEFAULT_POWER_LEVEL)),
                ("ban", current.get("ban").and_then(|v| v.as_i64()).unwrap_or(DEFAULT_POWER_LEVEL)),
                ("kick", current.get("kick").and_then(|v| v.as_i64()).unwrap_or(DEFAULT_POWER_LEVEL)),
                ("redact", current.get("redact").and_then(|v| v.as_i64()).unwrap_or(DEFAULT_POWER_LEVEL)),
                ("invite", current.get("invite").and_then(|v| v.as_i64()).unwrap_or(0)),
                (
                    "notifications",
                    current
                        .get("notifications")
                        .and_then(|v| v.as_object())
                        .and_then(|n| n.get("room").and_then(|r| r.as_i64()))
                        .unwrap_or(DEFAULT_POWER_LEVEL),
                ),
            ];

            for (key, current_level) in &scalar_checks {
                if let Some(new_level) = new_power_levels_content.get(key).and_then(|v| v.as_i64()) {
                    if new_level != *current_level {
                        if *current_level > actor_level {
                            return Err(ApiError::forbidden(format!(
                                "Cannot change {key} level: current level {current_level} is above your own {actor_level}"
                            )));
                        }
                        if new_level > actor_level {
                            return Err(ApiError::forbidden(format!(
                                "Cannot set {key} level above your own: {new_level} > {actor_level}"
                            )));
                        }
                    }
                }
            }
        }

        Ok(())
    }

    /// See [`verify_room_moderator`].
    pub async fn verify_room_moderator(&self, room_id: &str, user_id: &str) -> ApiResult<()> {
        let power_level = self.get_user_power_level(room_id, user_id).await?;

        let required_level = self
            .get_room_power_levels_content(room_id)
            .await?
            .and_then(|content| content.get("state_default").and_then(|level| level.as_i64()))
            .unwrap_or(DEFAULT_POWER_LEVEL);

        if power_level < required_level {
            ::tracing::warn!(
                target: "security_audit",
                event = "unauthorized_room_moderator_action",
                user_id = user_id,
                room_id = room_id,
                power_level = power_level,
                required_level = required_level,
                "User attempted moderator action without sufficient permission"
            );
            return Err(ApiError::forbidden("Room moderator permission required".to_string()));
        }

        Ok(())
    }

    /// See [`verify_room_admin`].
    pub async fn verify_room_admin(&self, room_id: &str, user_id: &str) -> ApiResult<()> {
        let power_level = self.get_user_power_level(room_id, user_id).await?;

        let required_level = 100;

        if power_level < required_level {
            return Err(ApiError::forbidden("Room admin permission required".to_string()));
        }

        Ok(())
    }

    /// See [`can_kick_user`].
    pub async fn can_kick_user(&self, room_id: &str, actor_user_id: &str, target_user_id: &str) -> ApiResult<()> {
        let actor_power = self.get_joined_user_power_level(room_id, actor_user_id).await?;
        let target_power = self.get_user_power_level(room_id, target_user_id).await?;

        let required_power = self
            .get_room_power_levels_content(room_id)
            .await?
            .and_then(|content| content.get("kick").and_then(|level| level.as_i64()))
            .unwrap_or(DEFAULT_POWER_LEVEL);

        if actor_power < required_power {
            ::tracing::warn!(
                target: "security_audit",
                event = "unauthorized_kick_action",
                actor_user_id = actor_user_id,
                target_user_id = target_user_id,
                room_id = room_id,
                actor_power = actor_power,
                "User attempted to kick without moderator permission"
            );
            return Err(ApiError::forbidden("Moderator permission required to kick users".to_string()));
        }

        if actor_power <= target_power {
            ::tracing::warn!(
                target: "security_audit",
                event = "insufficient_power_to_kick",
                actor_user_id = actor_user_id,
                target_user_id = target_user_id,
                room_id = room_id,
                actor_power = actor_power,
                target_power = target_power,
                "User attempted to kick user with equal or higher power level"
            );
            return Err(ApiError::forbidden("Cannot kick users with equal or higher power level".to_string()));
        }

        // MSC4289: **every** creator is protected, not just the single "the"
        // creator — `sender` ∪ `additional_creators` for v12+, and the one
        // `content.creator` below it.
        if self.resolve_room_creators(room_id).await?.contains(target_user_id) {
            ::tracing::warn!(
                target: "security_audit",
                event = "attempted_kick_room_creator",
                actor_user_id = actor_user_id,
                target_user_id = target_user_id,
                room_id = room_id,
                "User attempted to kick room creator"
            );
            return Err(ApiError::forbidden("Cannot kick the room creator".to_string()));
        }

        Ok(())
    }

    /// See [`can_ban_user`].
    pub async fn can_ban_user(&self, room_id: &str, actor_user_id: &str, target_user_id: &str) -> ApiResult<()> {
        let actor_power = self.get_joined_user_power_level(room_id, actor_user_id).await?;
        let target_power = self.get_user_power_level(room_id, target_user_id).await?;

        let required_power = self
            .get_room_power_levels_content(room_id)
            .await?
            .and_then(|content| content.get("ban").and_then(|level| level.as_i64()))
            .unwrap_or(DEFAULT_POWER_LEVEL);

        if actor_power < required_power {
            ::tracing::warn!(
                target: "security_audit",
                event = "unauthorized_ban_action",
                actor_user_id = actor_user_id,
                target_user_id = target_user_id,
                room_id = room_id,
                actor_power = actor_power,
                required_power = required_power,
                "User attempted to ban without sufficient permission"
            );
            return Err(ApiError::forbidden("Insufficient permission to ban users".to_string()));
        }

        if actor_power <= target_power {
            ::tracing::warn!(
                target: "security_audit",
                event = "insufficient_power_to_ban",
                actor_user_id = actor_user_id,
                target_user_id = target_user_id,
                room_id = room_id,
                actor_power = actor_power,
                target_power = target_power,
                "User attempted to ban user with equal or higher power level"
            );
            return Err(ApiError::forbidden("Cannot ban users with equal or higher power level".to_string()));
        }

        // MSC4289: **every** creator is protected, not just the single "the"
        // creator — `sender` ∪ `additional_creators` for v12+, and the one
        // `content.creator` below it.
        if self.resolve_room_creators(room_id).await?.contains(target_user_id) {
            ::tracing::warn!(
                target: "security_audit",
                event = "attempted_ban_room_creator",
                actor_user_id = actor_user_id,
                target_user_id = target_user_id,
                room_id = room_id,
                "User attempted to ban room creator"
            );
            return Err(ApiError::forbidden("Cannot ban the room creator".to_string()));
        }

        Ok(())
    }

    /// See [`can_unban_user`].
    pub async fn can_unban_user(&self, room_id: &str, actor_user_id: &str, target_user_id: &str) -> ApiResult<()> {
        let actor_power = self.get_joined_user_power_level(room_id, actor_user_id).await?;
        let target_power = self.get_user_power_level(room_id, target_user_id).await?;

        let required_power = self
            .get_room_power_levels_content(room_id)
            .await?
            .and_then(|content| content.get("ban").and_then(|level| level.as_i64()))
            .unwrap_or(DEFAULT_POWER_LEVEL);

        if actor_power < required_power {
            ::tracing::warn!(
                target: "security_audit",
                event = "unauthorized_unban_action",
                actor_user_id = actor_user_id,
                target_user_id = target_user_id,
                room_id = room_id,
                actor_power = actor_power,
                "User attempted to unban without sufficient permission"
            );
            return Err(ApiError::forbidden("Insufficient permission to unban users".to_string()));
        }

        if actor_power <= target_power {
            ::tracing::warn!(
                target: "security_audit",
                event = "insufficient_power_to_unban",
                actor_user_id = actor_user_id,
                target_user_id = target_user_id,
                room_id = room_id,
                actor_power = actor_power,
                target_power = target_power,
                "User attempted to unban user with equal or higher power level"
            );
            return Err(ApiError::forbidden("Cannot unban users with equal or higher power level".to_string()));
        }

        Ok(())
    }

    /// See [`can_invite_user`].
    pub async fn can_invite_user(&self, room_id: &str, actor_user_id: &str) -> ApiResult<()> {
        let actor_power = self.get_joined_user_power_level(room_id, actor_user_id).await?;

        let required_power = self
            .get_room_power_levels_content(room_id)
            .await?
            .and_then(|content| content.get("invite").and_then(|level| level.as_i64()))
            .unwrap_or(0);

        if actor_power < required_power {
            return Err(ApiError::forbidden("Insufficient permission to invite users".to_string()));
        }

        Ok(())
    }

    /// Checks whether `actor_user_id` may redact an event originally sent by
    /// `event_sender_id` in `room_id` (P0-09).
    ///
    /// Matrix auth rules for `m.room.redaction`:
    /// - **v1-v10**: the redactor must have power level >= `redact` (default
    ///   50).  There is NO self-redaction exemption — even the original author
    ///   must meet the `redact` threshold.
    /// - **v11+** (MSC2174): the original author may redact their own event
    ///   without meeting the `redact` threshold.  v11+ room creation is now
    ///   enabled (the redaction chain is fully landed).
    pub async fn can_redact_event(&self, room_id: &str, actor_user_id: &str, event_sender_id: &str) -> ApiResult<()> {
        let actor_power = self.get_joined_user_power_level(room_id, actor_user_id).await?;

        if actor_power < 0 {
            ::tracing::warn!(
                target: "security_audit",
                event = "non_member_redact_attempt",
                actor_user_id = actor_user_id,
                room_id = room_id,
                "Non-member attempted to redact a room event"
            );
            return Err(ApiError::forbidden("You must be a member of this room to redact events".to_string()));
        }

        // v11+ allows the original author to redact their own event without
        // meeting the `redact` power level (MSC2174).  v1-v10 does not.
        let room_version = self.get_room_version(room_id).await.unwrap_or_else(|_| {
            ::tracing::warn!(
                target: "security_audit",
                room_id = %room_id,
                "Failed to fetch room version for redaction auth; assuming v1-v10 rules"
            );
            synapse_common::room_versions::DEFAULT_ROOM_VERSION.to_string()
        });

        let supports_self_redact = room_version.parse::<u32>().is_ok_and(|v| v >= 11);

        if supports_self_redact && actor_user_id == event_sender_id {
            return Ok(());
        }

        let required_power = self
            .get_room_power_levels_content(room_id)
            .await?
            .and_then(|content| content.get("redact").and_then(|level| level.as_i64()))
            .unwrap_or(DEFAULT_POWER_LEVEL);

        if actor_power < required_power {
            ::tracing::warn!(
                target: "security_audit",
                event = "unauthorized_redact_action",
                actor_user_id = actor_user_id,
                event_sender_id = event_sender_id,
                room_id = room_id,
                actor_power = actor_power,
                required_power = required_power,
                room_version = %room_version,
                "User attempted to redact an event without sufficient power level"
            );
            return Err(ApiError::forbidden("Moderator permission required to redact events".to_string()));
        }

        Ok(())
    }
}

#[cfg(test)]
mod dm_privacy_tests;
#[cfg(test)]
mod tests;
