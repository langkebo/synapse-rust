use super::*;
use synapse_common::current_timestamp_millis;

/// In-memory member store mirroring [`crate::membership::RoomMemberStorage`].
#[derive(Clone, Default)]
pub struct InMemoryMemberStore {
    // reason: 内存 fake 的状态容器：`Arc<RwLock<…>>` 的嵌套（复合键 HashMap / Vec 队列）就是该状态本身的形状，没有再抽类型别名的价值
    #[allow(clippy::type_complexity)]
    members: Arc<RwLock<HashMap<(String, String), crate::membership::RoomMember>>>, // (room_id, user_id) → member
}

impl InMemoryMemberStore {
    /// See [`new`].
    pub fn new() -> Self {
        Self { members: Arc::new(RwLock::new(HashMap::new())) }
    }

    /// See [`add_member`].
    pub async fn add_member(
        &self,
        room_id: &str,
        user_id: &str,
        membership: &str,
        display_name: Option<&str>,
    ) -> Result<crate::membership::RoomMember, String> {
        let member = crate::membership::RoomMember {
            room_id: room_id.to_string(),
            user_id: user_id.to_string(),
            sender: None,
            membership: membership.to_string(),
            event_id: None,
            event_type: None,
            display_name: display_name.map(str::to_string),
            avatar_url: None,
            is_banned: Some(membership == "ban"),
            invite_token: None,
            updated_ts: Some(1_700_000_000_000),
            joined_ts: if membership == "join" { Some(1_700_000_000_000) } else { None },
            left_ts: None,
            reason: None,
            banned_by: None,
            ban_reason: None,
            banned_ts: None,
            join_reason: None,
        };
        self.members.write().await.insert((room_id.to_string(), user_id.to_string()), member.clone());
        Ok(member)
    }

    /// See [`get_member`].
    pub async fn get_member(
        &self,
        room_id: &str,
        user_id: &str,
    ) -> Result<Option<crate::membership::RoomMember>, String> {
        Ok(self.members.read().await.get(&(room_id.to_string(), user_id.to_string())).cloned())
    }

    /// See [`get_room_members`].
    pub async fn get_room_members(
        &self,
        room_id: &str,
        membership_type: &str,
    ) -> Result<Vec<crate::membership::RoomMember>, String> {
        let members = self.members.read().await;
        Ok(members.values().filter(|m| m.room_id == room_id && m.membership == membership_type).cloned().collect())
    }

    /// See [`get_joined_members`].
    pub async fn get_joined_members(&self, room_id: &str) -> Result<Vec<crate::membership::RoomMember>, String> {
        self.get_room_members(room_id, "join").await
    }

    /// See [`get_joined_rooms`].
    pub async fn get_joined_rooms(&self, user_id: &str) -> Result<Vec<String>, String> {
        let members = self.members.read().await;
        Ok(members
            .iter()
            .filter(|((_, uid), m)| uid == user_id && m.membership == "join")
            .map(|((rid, _), _)| rid.clone())
            .collect())
    }

    /// See [`get_membership_state`].
    pub async fn get_membership_state(&self, room_id: &str, user_id: &str) -> Result<Option<String>, String> {
        Ok(self.members.read().await.get(&(room_id.to_string(), user_id.to_string())).map(|m| m.membership.clone()))
    }

    /// See [`get_room_member_count`].
    pub async fn get_room_member_count(&self, room_id: &str) -> Result<i64, String> {
        let members = self.members.read().await;
        Ok(members.values().filter(|m| m.room_id == room_id && m.membership == "join").count() as i64)
    }

    /// See [`remove_member`].
    pub async fn remove_member(&self, room_id: &str, user_id: &str) -> Result<(), String> {
        self.members.write().await.remove(&(room_id.to_string(), user_id.to_string()));
        Ok(())
    }

    /// See [`ban_member`].
    pub async fn ban_member(&self, room_id: &str, user_id: &str, banned_by: &str) -> Result<(), String> {
        let mut members = self.members.write().await;
        if let Some(member) = members.get_mut(&(room_id.to_string(), user_id.to_string())) {
            member.membership = "ban".to_string();
            member.is_banned = Some(true);
            member.banned_by = Some(banned_by.to_string());
            member.banned_ts = Some(1_700_000_000_000);
        }
        Ok(())
    }

    /// See [`is_member`].
    pub async fn is_member(&self, room_id: &str, user_id: &str) -> Result<bool, String> {
        Ok(self.members.read().await.contains_key(&(room_id.to_string(), user_id.to_string())))
    }

    /// Seed multiple members at once for test setup.
    pub async fn seed_members(&self, members: Vec<crate::membership::RoomMember>) {
        let mut store = self.members.write().await;
        for member in members {
            store.insert((member.room_id.clone(), member.user_id.clone()), member);
        }
    }
}

#[async_trait::async_trait]
impl crate::membership::api::MemberStoreApi for InMemoryMemberStore {
    // reason: 内存替身没有真实连接池；调用即 panic 才能 fail-loud，而不是静默返回无效池
    #[allow(clippy::unimplemented)]
    fn pool(&self) -> &Arc<sqlx::PgPool> {
        unimplemented!("InMemoryMemberStore has no database pool")
    }

    async fn get_room_members(
        &self,
        room_id: &str,
        membership_type: &str,
    ) -> Result<Vec<crate::membership::RoomMember>, sqlx::Error> {
        let members = self.members.read().await;
        Ok(members.values().filter(|m| m.room_id == room_id && m.membership == membership_type).cloned().collect())
    }

    async fn get_members_batch(
        &self,
        room_ids: &[String],
        membership_type: &str,
    ) -> Result<HashMap<String, Vec<crate::membership::RoomMember>>, sqlx::Error> {
        let members = self.members.read().await;
        let mut result: HashMap<String, Vec<crate::membership::RoomMember>> =
            room_ids.iter().map(|id| (id.clone(), Vec::new())).collect();
        for member in members.values() {
            if member.membership == membership_type {
                if let Some(bucket) = result.get_mut(&member.room_id) {
                    bucket.push(member.clone());
                }
            }
        }
        Ok(result)
    }

    async fn get_joined_rooms(&self, user_id: &str) -> Result<Vec<String>, sqlx::Error> {
        let members = self.members.read().await;
        Ok(members
            .iter()
            .filter(|((_, uid), m)| uid == user_id && m.membership == "join")
            .map(|((rid, _), _)| rid.clone())
            .collect())
    }

    async fn get_joined_rooms_page(
        &self,
        user_id: &str,
        after_room_id: &str,
        limit: i64,
    ) -> Result<Vec<String>, sqlx::Error> {
        let members = self.members.read().await;
        let mut results: Vec<String> = members
            .iter()
            .filter(|((rid, uid), m)| uid == user_id && m.membership == "join" && rid.as_str() > after_room_id)
            .map(|((rid, _), _)| rid.clone())
            .collect();
        results.sort();
        results.truncate(limit as usize);
        Ok(results)
    }

    async fn get_shared_room_users(&self, user_id: &str) -> Result<Vec<String>, sqlx::Error> {
        let members = self.members.read().await;
        // Find rooms the user is joined to
        let user_rooms: Vec<String> = members
            .iter()
            .filter(|((_, uid), m)| uid == user_id && m.membership == "join")
            .map(|((rid, _), _)| rid.clone())
            .collect();
        // Collect all other users in those rooms
        let mut shared: Vec<String> = members
            .iter()
            .filter(|((_, uid), m)| uid != user_id && m.membership == "join" && user_rooms.contains(&m.room_id))
            .map(|((_, uid), _)| uid.clone())
            .collect();
        shared.sort();
        shared.dedup();
        Ok(shared)
    }

    async fn get_users_no_longer_sharing_rooms_since(
        &self,
        user_id: &str,
        since_ts: i64,
    ) -> Result<Vec<String>, sqlx::Error> {
        let members = self.members.read().await;
        let mut result: std::collections::HashSet<String> = std::collections::HashSet::new();

        // Rooms the requester is still joined to.
        let joined_rooms: std::collections::HashSet<&str> = members
            .values()
            .filter(|m| m.user_id == user_id && m.membership == "join")
            .map(|m| m.room_id.as_str())
            .collect();

        // (A) Somebody left/banned a room the requester is still in.
        for other in members.values() {
            if other.user_id != user_id
                && other.membership != "join"
                && other.membership != "invite"
                && other.membership != "forget"
                && other.joined_ts.is_some()
                && joined_rooms.contains(other.room_id.as_str())
                && other.updated_ts.unwrap_or(0) > since_ts
            {
                result.insert(other.user_id.clone());
            }
        }

        // (B) The requester left a room: everyone already there stopped sharing.
        for mine in members.values() {
            if mine.user_id != user_id || mine.membership == "join" {
                continue;
            }
            let left_ts = mine.updated_ts.unwrap_or(0);
            if left_ts <= since_ts {
                continue;
            }
            for other in members.values() {
                if other.room_id == mine.room_id
                    && other.user_id != user_id
                    && matches!(other.membership.as_str(), "join" | "leave" | "ban")
                    && other.joined_ts.is_some_and(|joined| joined < left_ts)
                {
                    result.insert(other.user_id.clone());
                }
            }
        }

        // Drop anyone the requester still shares a joined room with.
        let shared: std::collections::HashSet<&str> = members
            .values()
            .filter(|m| m.user_id != user_id && m.membership == "join" && joined_rooms.contains(m.room_id.as_str()))
            .map(|m| m.user_id.as_str())
            .collect();
        let mut result: Vec<String> = result.into_iter().filter(|uid| !shared.contains(uid.as_str())).collect();
        result.sort();
        Ok(result)
    }

    async fn get_sync_rooms(
        &self,
        user_id: &str,
        include_leave: bool,
    ) -> Result<Vec<crate::membership::UserRoomMembership>, sqlx::Error> {
        let members = self.members.read().await;
        let mut result: Vec<crate::membership::UserRoomMembership> = members
            .iter()
            .filter(|((_, uid), m)| uid == user_id && (include_leave || m.membership != "leave"))
            .map(|((rid, _), m)| crate::membership::UserRoomMembership {
                room_id: rid.clone(),
                membership: m.membership.clone(),
            })
            .collect();
        result.sort_by(|a, b| a.room_id.cmp(&b.room_id));
        result.dedup_by(|a, b| a.room_id == b.room_id);
        Ok(result)
    }

    async fn remove_member(
        &self,
        room_id: &str,
        user_id: &str,
        _tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<(), sqlx::Error> {
        let mut members = self.members.write().await;
        if let Some(member) = members.get_mut(&(room_id.to_string(), user_id.to_string())) {
            member.membership = "leave".to_string();
        }
        Ok(())
    }

    async fn is_member(&self, room_id: &str, user_id: &str) -> Result<bool, sqlx::Error> {
        Ok(self.members.read().await.contains_key(&(room_id.to_string(), user_id.to_string())))
    }

    async fn get_room_member(
        &self,
        room_id: &str,
        user_id: &str,
    ) -> Result<Option<crate::membership::RoomMember>, sqlx::Error> {
        Ok(self.members.read().await.get(&(room_id.to_string(), user_id.to_string())).cloned())
    }

    // reason: `add_member` 是测试夹具：逐列构造数据行/对齐 trait 方法签名，打包只会增加无谓间接
    #[allow(clippy::too_many_arguments)]
    async fn add_member(
        &self,
        room_id: &str,
        user_id: &str,
        membership: &str,
        display_name: Option<&str>,
        _join_reason: Option<&str>,
        sender: Option<&str>,
        _tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<crate::membership::RoomMember, sqlx::Error> {
        let now = current_timestamp_millis();
        let joined_ts = if membership == "join" { Some(now) } else { None };
        let member = crate::membership::RoomMember {
            room_id: room_id.to_string(),
            user_id: user_id.to_string(),
            sender: sender.map(|s| s.to_string()),
            membership: membership.to_string(),
            event_id: Some(format!("$auto_{}", current_timestamp_millis())),
            event_type: Some("m.room.member".to_string()),
            display_name: display_name.map(|s| s.to_string()),
            avatar_url: None,
            is_banned: None,
            invite_token: None,
            updated_ts: Some(now),
            joined_ts,
            left_ts: None,
            reason: None,
            banned_by: None,
            ban_reason: None,
            banned_ts: None,
            join_reason: _join_reason.map(|s| s.to_string()),
        };
        self.members.write().await.insert((room_id.to_string(), user_id.to_string()), member.clone());
        Ok(member)
    }

    async fn get_joined_room_count(&self, user_id: &str) -> Result<i64, sqlx::Error> {
        let members = self.members.read().await;
        Ok(members.iter().filter(|((_, uid), m)| uid == user_id && m.membership == "join").count() as i64)
    }

    // ── Extended membership queries (in-memory implementations) ──

    async fn get_joined_members(&self, room_id: &str) -> Result<Vec<crate::membership::RoomMember>, sqlx::Error> {
        let members = self.members.read().await;
        Ok(members.values().filter(|m| m.room_id == room_id && m.membership == "join").cloned().collect())
    }

    async fn get_room_members_with_profiles(
        &self,
        room_id: &str,
        membership_type: &str,
    ) -> Result<Vec<(crate::membership::RoomMember, Option<String>, Option<String>)>, sqlx::Error> {
        let members = self.members.read().await;
        Ok(members
            .values()
            .filter(|m| m.room_id == room_id && m.membership == membership_type)
            .map(|m| (m.clone(), m.display_name.clone(), m.avatar_url.clone()))
            .collect())
    }

    async fn get_membership_history(
        &self,
        room_id: &str,
        limit: i64,
    ) -> Result<Vec<crate::membership::RoomMember>, sqlx::Error> {
        let members = self.members.read().await;
        let mut history: Vec<crate::membership::RoomMember> =
            members.values().filter(|m| m.room_id == room_id).cloned().collect();
        history.sort_by(|a, b| b.updated_ts.cmp(&a.updated_ts));
        history.truncate(limit as usize);
        Ok(history)
    }

    async fn get_membership_state(&self, room_id: &str, user_id: &str) -> Result<Option<String>, sqlx::Error> {
        Ok(self.members.read().await.get(&(room_id.to_string(), user_id.to_string())).map(|m| m.membership.clone()))
    }

    async fn get_room_members_paginated(
        &self,
        room_id: &str,
        membership_type: &str,
        limit: i64,
        from_user_id: Option<&str>,
    ) -> Result<Vec<crate::membership::RoomMember>, sqlx::Error> {
        let members = self.members.read().await;
        let mut filtered: Vec<crate::membership::RoomMember> = members
            .values()
            .filter(|m| m.room_id == room_id && m.membership == membership_type)
            .filter(|m| from_user_id.is_none_or(|from| m.user_id.as_str() > from))
            .cloned()
            .collect();
        filtered.sort_by(|a, b| a.user_id.cmp(&b.user_id));
        // P5-fix: clamp like the sibling `_with_profiles` mock below (and like the
        // real PostgreSQL implementation's callers). Without this, a negative
        // `limit` became `-1 as usize` = usize::MAX and the mock silently returned
        // EVERY member, whereas PostgreSQL raises "LIMIT must not be negative"
        // (⇒ HTTP 500). That divergence left the mock unable to surface the
        // negative-limit defect class; see P5 report §3.3.
        let limit = limit.clamp(1, 1000);
        filtered.truncate(limit as usize);
        Ok(filtered)
    }

    async fn get_room_members_paginated_with_profiles(
        &self,
        room_id: &str,
        membership_type: Option<&str>,
        not_membership: Option<&str>,
        limit: i64,
        from_user_id: Option<&str>,
        dir: Option<&str>,
    ) -> Result<Vec<(crate::membership::RoomMember, Option<String>, Option<String>)>, sqlx::Error> {
        let members = self.members.read().await;
        let is_backward = dir.is_some_and(|d| d == "b");
        let limit = limit.clamp(1, 1000);

        let mut filtered: Vec<crate::membership::RoomMember> = members
            .values()
            // `None` means "no membership filter" (every state), matching the
            // real implementation's optional predicate (I-13).
            .filter(|m| m.room_id == room_id && membership_type.is_none_or(|t| m.membership == t))
                .filter(|m| not_membership.is_none_or(|nm| nm.split(',').all(|n| m.membership != n.trim())))
                .filter(|m| {
                    from_user_id.is_none_or(|from| {
                        if is_backward {
                            m.user_id.as_str() < from
                        } else {
                            m.user_id.as_str() > from
                        }
                    })
                })
                .cloned()
                .collect();

        if is_backward {
            filtered.sort_by(|a, b| b.user_id.cmp(&a.user_id));
        } else {
            filtered.sort_by(|a, b| a.user_id.cmp(&b.user_id));
        }
        filtered.truncate(limit as usize);

        // Mock user profile data (in real impl, these come from JOIN)
        let result: Vec<(crate::membership::RoomMember, Option<String>, Option<String>)> = filtered
            .into_iter()
            .map(|m| {
                let displayname = m.display_name.clone();
                let avatar = m.avatar_url.clone();
                (m, displayname, avatar)
            })
            .collect();

        Ok(result)
    }

    async fn get_room_member_count(&self, room_id: &str) -> Result<i64, sqlx::Error> {
        let members = self.members.read().await;
        Ok(members.values().filter(|m| m.room_id == room_id && m.membership == "join").count() as i64)
    }

    async fn share_common_room(&self, user_id_1: &str, user_id_2: &str) -> Result<bool, sqlx::Error> {
        let members = self.members.read().await;
        let rooms_1: std::collections::HashSet<String> = members
            .iter()
            .filter(|((_, uid), m)| uid == user_id_1 && m.membership == "join")
            .map(|((rid, _), _)| rid.clone())
            .collect();
        Ok(members.iter().any(|((rid, uid), m)| uid == user_id_2 && m.membership == "join" && rooms_1.contains(rid)))
    }

    async fn share_common_rooms_batch(
        &self,
        user_id: &str,
        other_user_ids: &[String],
    ) -> Result<Vec<String>, sqlx::Error> {
        let members = self.members.read().await;
        let user_rooms: std::collections::HashSet<String> = members
            .iter()
            .filter(|((_, uid), m)| uid == user_id && m.membership == "join")
            .map(|((rid, _), _)| rid.clone())
            .collect();
        let mut shared: Vec<String> = members
            .iter()
            .filter(|((_, uid), m)| {
                other_user_ids.iter().any(|o| o == uid) && m.membership == "join" && user_rooms.contains(&m.room_id)
            })
            .map(|((_, uid), _)| uid.clone())
            .collect();
        shared.sort();
        shared.dedup();
        Ok(shared)
    }

    async fn has_any_non_banned_member_from_server(
        &self,
        room_id: &str,
        server_name: &str,
    ) -> Result<bool, sqlx::Error> {
        let members = self.members.read().await;
        Ok(members.values().any(|m| {
            m.room_id == room_id
                && m.membership != "ban"
                && m.user_id.rsplit_once(':').is_some_and(|(_, srv)| srv == server_name)
        }))
    }

    async fn user_shares_room_with_server(&self, user_id: &str, server_name: &str) -> Result<bool, sqlx::Error> {
        let members = self.members.read().await;
        let user_rooms: std::collections::HashSet<String> = members
            .iter()
            .filter(|((_, uid), m)| uid == user_id && m.membership == "join")
            .map(|((rid, _), _)| rid.clone())
            .collect();
        Ok(members.iter().any(|((rid, uid), m)| {
            m.membership == "join"
                && user_rooms.contains(rid)
                && uid.rsplit_once(':').is_some_and(|(_, srv)| srv == server_name)
        }))
    }

    async fn filter_users_sharing_room_with_server(
        &self,
        user_ids: &[String],
        server_name: &str,
    ) -> Result<std::collections::HashSet<String>, sqlx::Error> {
        let members = self.members.read().await;
        let mut result = std::collections::HashSet::new();
        for user_id in user_ids {
            let user_rooms: std::collections::HashSet<String> = members
                .iter()
                .filter(|((_, uid), m)| uid == user_id && m.membership == "join")
                .map(|((rid, _), _)| rid.clone())
                .collect();
            let shares = members.iter().any(|((rid, _), m)| {
                m.membership == "join"
                    && user_rooms.contains(rid)
                    && m.user_id.rsplit_once(':').is_some_and(|(_, srv)| srv == server_name)
            });
            if shares {
                result.insert(user_id.clone());
            }
        }
        Ok(result)
    }

    async fn ban_member(&self, room_id: &str, user_id: &str, banned_by: &str) -> Result<(), sqlx::Error> {
        let mut members = self.members.write().await;
        if let Some(member) = members.get_mut(&(room_id.to_string(), user_id.to_string())) {
            member.membership = "ban".to_string();
            member.is_banned = Some(true);
            member.banned_by = Some(banned_by.to_string());
            member.banned_ts = Some(current_timestamp_millis());
        }
        Ok(())
    }

    async fn unban_member(&self, room_id: &str, user_id: &str) -> Result<(), sqlx::Error> {
        let mut members = self.members.write().await;
        if let Some(member) = members.get_mut(&(room_id.to_string(), user_id.to_string())) {
            if member.membership == "ban" {
                member.membership = "leave".to_string();
                member.banned_by = None;
                member.is_banned = Some(false);
                // Mirrors `MembershipStorage::unban_member`: the reason must not
                // outlive the ban.
                member.ban_reason = None;
            }
        }
        Ok(())
    }

    async fn set_ban_reason(&self, room_id: &str, user_id: &str, reason: Option<&str>) -> Result<(), sqlx::Error> {
        let mut members = self.members.write().await;
        if let Some(member) = members.get_mut(&(room_id.to_string(), user_id.to_string())) {
            member.ban_reason = reason.map(str::to_string);
        }
        Ok(())
    }

    async fn force_leave_membership(&self, room_id: &str, user_id: &str, now: i64) -> Result<(), sqlx::Error> {
        let mut members = self.members.write().await;
        if let Some(member) = members.get_mut(&(room_id.to_string(), user_id.to_string())) {
            member.membership = "leave".to_string();
            member.left_ts = Some(now);
        }
        Ok(())
    }

    async fn forget_member(
        &self,
        room_id: &str,
        user_id: &str,
        _tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<(), sqlx::Error> {
        let mut members = self.members.write().await;
        if let Some(member) = members.get_mut(&(room_id.to_string(), user_id.to_string())) {
            member.membership = "forget".to_string();
        }
        Ok(())
    }

    async fn remove_all_members(&self, room_id: &str) -> Result<(), sqlx::Error> {
        let mut members = self.members.write().await;
        members.retain(|(rid, _), _| rid != room_id);
        Ok(())
    }

    async fn get_joined_servers_in_room(
        &self,
        room_id: &str,
        local_server_name: &str,
    ) -> Result<Vec<String>, sqlx::Error> {
        let members = self.members.read().await;
        let mut servers: std::collections::HashSet<String> = std::collections::HashSet::new();
        for ((rid, _), member) in members.iter() {
            if rid == room_id && member.membership == "join" {
                if let Some(pos) = member.user_id.find(':') {
                    let server = &member.user_id[pos + 1..];
                    if server != local_server_name {
                        servers.insert(server.to_string());
                    }
                }
            }
        }
        Ok(servers.into_iter().collect())
    }

    async fn get_mutual_rooms_between(
        &self,
        user_id: &str,
        other_user_id: &str,
        limit: i64,
        after_room_id: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>), sqlx::Error> {
        let members = self.members.read().await;
        let user_a_rooms: std::collections::HashSet<String> = members
            .iter()
            .filter(|((_, uid), m)| uid == user_id && m.membership == "join")
            .map(|((rid, _), _)| rid.clone())
            .collect();
        let user_b_rooms: std::collections::HashSet<String> = members
            .iter()
            .filter(|((_, uid), m)| uid == other_user_id && m.membership == "join")
            .map(|((rid, _), _)| rid.clone())
            .collect();
        // Intersection
        let mut rooms: Vec<String> = user_a_rooms.intersection(&user_b_rooms).cloned().collect();
        rooms.sort();
        if let Some(after) = after_room_id {
            rooms.retain(|r| r.as_str() > after);
        }
        let has_more = rooms.len() as i64 > limit;
        let result: Vec<String> = if has_more { rooms.into_iter().take(limit as usize).collect() } else { rooms };
        let next_batch_token = if has_more { result.last().cloned() } else { None };
        Ok((result, next_batch_token))
    }
}

#[cfg(test)]
mod tests {
    use super::InMemoryMemberStore;
    use crate::membership::api::MemberStoreApi;

    #[tokio::test]
    async fn get_room_members_by_user_ids_returns_only_matching_members() {
        let store = InMemoryMemberStore::new();
        store.add_member("!room:test", "@alice:test", "leave", None).await.unwrap();
        store.add_member("!room:test", "@bob:test", "join", None).await.unwrap();

        let user_ids = vec!["@alice:test".to_string(), "@bob:test".to_string(), "@missing:test".to_string()];
        let members = store.get_room_members_by_user_ids("!room:test", &user_ids).await.unwrap();

        assert_eq!(members.len(), 2, "missing user should not appear in result");
        assert_eq!(members.get("@alice:test").unwrap().membership, "leave");
        assert_eq!(members.get("@bob:test").unwrap().membership, "join");
        assert!(!members.contains_key("@missing:test"));
    }

    // ── MSC2666: get_mutual_rooms_between ─────────────────────────────

    #[tokio::test]
    async fn mutual_rooms_returns_only_common_joined_rooms() {
        let store = InMemoryMemberStore::new();
        // alice joined r1, r2, r3; bob joined r2, r3, r4.
        for room in ["!r1:t", "!r2:t", "!r3:t"] {
            store.add_member(room, "@alice:t", "join", None).await.unwrap();
        }
        for room in ["!r2:t", "!r3:t", "!r4:t"] {
            store.add_member(room, "@bob:t", "join", None).await.unwrap();
        }

        let (rooms, token) = store.get_mutual_rooms_between("@alice:t", "@bob:t", 100, None).await.unwrap();
        assert_eq!(rooms, vec!["!r2:t".to_string(), "!r3:t".to_string()]);
        assert!(token.is_none(), "no pagination token when not truncated");
    }

    #[tokio::test]
    async fn mutual_rooms_excludes_non_join_membership() {
        let store = InMemoryMemberStore::new();
        store.add_member("!r1:t", "@alice:t", "join", None).await.unwrap();
        // bob invited but not joined r1
        store.add_member("!r1:t", "@bob:t", "invite", None).await.unwrap();
        store.add_member("!r2:t", "@alice:t", "join", None).await.unwrap();
        store.add_member("!r2:t", "@bob:t", "join", None).await.unwrap();

        let (rooms, _) = store.get_mutual_rooms_between("@alice:t", "@bob:t", 100, None).await.unwrap();
        assert_eq!(rooms, vec!["!r2:t".to_string()], "invite-only room must be excluded");
    }

    #[tokio::test]
    async fn mutual_rooms_empty_when_no_common() {
        let store = InMemoryMemberStore::new();
        store.add_member("!r1:t", "@alice:t", "join", None).await.unwrap();
        store.add_member("!r2:t", "@bob:t", "join", None).await.unwrap();

        let (rooms, token) = store.get_mutual_rooms_between("@alice:t", "@bob:t", 100, None).await.unwrap();
        assert!(rooms.is_empty());
        assert!(token.is_none());
    }

    #[tokio::test]
    async fn mutual_rooms_pagination_truncates_and_emits_token() {
        let store = InMemoryMemberStore::new();
        for room in ["!r1:t", "!r2:t", "!r3:t", "!r4:t"] {
            store.add_member(room, "@alice:t", "join", None).await.unwrap();
            store.add_member(room, "@bob:t", "join", None).await.unwrap();
        }

        // limit=2 → returns first two + token pointing to last returned
        let (page1, token1) = store.get_mutual_rooms_between("@alice:t", "@bob:t", 2, None).await.unwrap();
        assert_eq!(page1, vec!["!r1:t".to_string(), "!r2:t".to_string()]);
        assert_eq!(token1.as_deref(), Some("!r2:t"), "token is the last room of the page");

        // second page: after !r2:t
        let (page2, token2) = store.get_mutual_rooms_between("@alice:t", "@bob:t", 2, token1.as_deref()).await.unwrap();
        assert_eq!(page2, vec!["!r3:t".to_string(), "!r4:t".to_string()]);
        assert!(token2.is_none(), "last page has no further token");
    }

    #[tokio::test]
    async fn mutual_rooms_after_filter_is_strictly_greater() {
        let store = InMemoryMemberStore::new();
        for room in ["!r1:t", "!r2:t", "!r3:t"] {
            store.add_member(room, "@alice:t", "join", None).await.unwrap();
            store.add_member(room, "@bob:t", "join", None).await.unwrap();
        }
        let (rooms, _) = store.get_mutual_rooms_between("@alice:t", "@bob:t", 100, Some("!r1:t")).await.unwrap();
        assert_eq!(rooms, vec!["!r2:t".to_string(), "!r3:t".to_string()], "after cursor must exclude !r1:t itself");
    }

    /// The mock must not silently accept a nonsensical limit.
    ///
    /// Regression guard for the divergence documented in
    /// `docs/audit/P5_engineering_2026-09-11.md` §3.3: this mock used to do
    /// `truncate(limit as usize)`, so `limit = -1` became `usize::MAX` and the
    /// mock returned **every** member while the real PostgreSQL implementation
    /// raised "LIMIT must not be negative" (surfacing as HTTP 500). A mock that
    /// behaves *better* than production hides the defect instead of exposing it.
    #[tokio::test]
    async fn paginated_mock_clamps_non_positive_and_huge_limits() {
        let store = InMemoryMemberStore::new();
        for uid in ["@a:t", "@b:t", "@c:t"] {
            store.add_member("!r:t", uid, "join", None).await.unwrap();
        }

        // Negative must clamp to the floor (1), NOT degenerate into "return all".
        let page = store.get_room_members_paginated("!r:t", "join", -1, None).await.unwrap();
        assert_eq!(page.len(), 1, "negative limit must clamp to 1, not return every member");

        // Zero must clamp to the floor too.
        let page = store.get_room_members_paginated("!r:t", "join", 0, None).await.unwrap();
        assert_eq!(page.len(), 1, "zero limit must clamp to 1");

        // Oversized must clamp to the ceiling (1000) — here simply bounded by rows.
        let page = store.get_room_members_paginated("!r:t", "join", i64::MAX, None).await.unwrap();
        assert_eq!(page.len(), 3, "huge limit must not overflow; returns all available rows");
    }
}

// =============================================================================
// Phase 3 complete: all storage traits extracted
// =============================================================================
//
// EventReader (event/reader.rs) + EventWriter (event/writer.rs) — 47 methods
//   covering single-event, bulk-read, state events, helpers, and mutation operations.
// RoomStoreApi (room/api.rs) — 11 methods covering room CRUD, aliases, join rules,
//   and member counts.
// MemberStoreApi (membership/api.rs) — 6 methods covering member queries, batches,
//   shared-room discovery, sync, and removal.
//
// Remaining work: update service consumers from Arc<ConcreteType> to Arc<dyn Trait>.
