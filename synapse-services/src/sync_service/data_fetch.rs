use super::types::*;
use super::SyncService;
use crate::map_internal;
use crate::room::messaging::history_visibility::HistoryCut;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use synapse_common::current_timestamp_millis;
use synapse_common::*;
use synapse_storage::event::SinceFilter;

/// Canonical presence state used for incremental dedup comparison.
type PresenceCanonical = HashMap<String, (String, Option<String>, Option<i64>)>;

impl SyncService {
    /// See [`update_presence`].
    ///
    /// BE-11: `/sync` is not an explicit presence update — use `touch_presence`
    /// so a `status_msg` set via `PUT .../presence/{userId}/status` survives.
    pub(crate) async fn update_presence(&self, user_id: &str, set_presence: &str) -> ApiResult<()> {
        self.presence_storage.touch_presence(user_id, set_presence).await.ok();
        Ok(())
    }

    /// See [`aggregate_ephemeral_events`].
    pub(crate) fn aggregate_ephemeral_events(events: Vec<serde_json::Value>) -> Vec<serde_json::Value> {
        let events_len = events.len();
        let mut receipt_content = serde_json::Map::new();
        let mut typing_events: Vec<serde_json::Value> = Vec::with_capacity(8);

        for event in events {
            let event_type = event.get("type").and_then(|v| v.as_str()).unwrap_or("");
            match event_type {
                "m.receipt" => {
                    if let Some(content) = event.get("content").and_then(|v| v.as_object()) {
                        for (event_id, receipt_data) in content {
                            let entry = receipt_content
                                .entry(event_id.clone())
                                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
                            if let Some(entry_obj) = entry.as_object_mut() {
                                if let Some(data_obj) = receipt_data.as_object() {
                                    for (receipt_type, user_data) in data_obj {
                                        entry_obj.insert(receipt_type.clone(), user_data.clone());
                                    }
                                }
                            }
                        }
                    }
                }
                "m.typing" => {
                    typing_events.push(event);
                }
                _ => {
                    typing_events.push(event);
                }
            }
        }

        let mut result: Vec<serde_json::Value> = Vec::with_capacity(events_len.min(64));

        if !receipt_content.is_empty() {
            result.push(json!({
                "type": "m.receipt",
                "content": serde_json::Value::Object(receipt_content)
            }));
        }

        result.extend(typing_events);
        result
    }

    /// See [`get_room_state_events_batch`].
    pub(crate) async fn get_room_state_events_batch(
        &self,
        room_ids: &[String],
        event_format: SyncEventFormat,
    ) -> ApiResult<HashMap<String, Vec<Value>>> {
        let state_events = self
            .event_reader
            .get_state_events_batch(room_ids)
            .await
            .map_err(map_internal!("Failed to get room state events"))?;

        Ok(state_events
            .into_iter()
            .map(|(room_id, events)| {
                let values = events.iter().map(|event| Self::state_event_to_json(event, event_format)).collect();
                (room_id, values)
            })
            .collect())
    }

    /// See [`get_state_events_for_sync_batch`].
    pub(crate) async fn get_state_events_for_sync_batch(
        &self,
        room_ids: &[String],
        event_format: SyncEventFormat,
        params: StateEventsBatchParams<'_>,
    ) -> ApiResult<HashMap<String, Vec<Value>>> {
        if room_ids.is_empty() {
            return Ok(HashMap::new());
        }

        if !params.is_incremental {
            return self.get_room_state_events_batch(room_ids, event_format).await;
        }

        let delta_state_by_room = if let Some(stream_ord) = params.since_stream_ordering {
            self.event_reader
                .get_state_events_since_batch(room_ids, SinceFilter::StreamOrdering(stream_ord))
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to get room state events", e))?
        } else {
            self.event_reader
                .get_state_events_since_batch(room_ids, SinceFilter::OriginServerTs(params.since_ts))
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to get room state events", e))?
        };

        let newly_visible_rooms: Vec<String> = delta_state_by_room
            .iter()
            .filter_map(|(room_id, events)| {
                let user_just_joined = events.iter().any(|e| {
                    e.event_type.as_deref() == Some("m.room.member")
                        && e.state_key.as_deref() == Some(params.user_id)
                        && matches!(e.content.get("membership").and_then(|v| v.as_str()), Some("join") | Some("invite"))
                        && e.stream_ordering.is_some()
                });
                if user_just_joined {
                    Some(room_id.clone())
                } else {
                    None
                }
            })
            .collect();

        let full_state_for_newly_visible = if newly_visible_rooms.is_empty() {
            HashMap::new()
        } else {
            self.event_reader
                .get_state_events_batch(&newly_visible_rooms)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to get full state for newly visible rooms", e))?
        };

        if !params.lazy_load_members {
            let mut result: HashMap<String, Vec<Value>> = HashMap::new();
            for (room_id, events) in delta_state_by_room {
                if let Some(full_state) = full_state_for_newly_visible.get(&room_id) {
                    let values =
                        full_state.iter().map(|event| Self::state_event_to_json(event, event_format)).collect();
                    result.insert(room_id, values);
                } else {
                    let values = events.iter().map(|event| Self::state_event_to_json(event, event_format)).collect();
                    result.insert(room_id, values);
                }
            }
            return Ok(result);
        }

        let current_member_state_by_room = self
            .event_reader
            .get_state_events_by_type_batch(room_ids, "m.room.member")
            .await
            .map_err(map_internal!("Failed to get room state events"))?;

        let mut result = HashMap::new();
        for room_id in room_ids {
            let mut values = Vec::new();

            if let Some(full_state) = full_state_for_newly_visible.get(room_id) {
                for event in full_state {
                    if event.event_type.as_deref() == Some("m.room.member") {
                        continue;
                    }
                    values.push(Self::state_event_to_json(event, event_format));
                }
            } else {
                for event in delta_state_by_room.get(room_id).into_iter().flatten() {
                    if event.event_type.as_deref() == Some("m.room.member") {
                        continue;
                    }
                    values.push(Self::state_event_to_json(event, event_format));
                }
            }

            for event in current_member_state_by_room.get(room_id).into_iter().flatten() {
                values.push(Self::state_event_to_json(event, event_format));
            }

            result.insert(room_id.clone(), values);
        }

        Ok(result)
    }

    /// ISSUE-01: presence 扇出目标列表 —— 用户自己 + 共享房间（join）用户 +
    /// 显式订阅（presence_subscriptions）目标。
    ///
    /// 目标列表走 60s 缓存：`get_shared_room_users` 是 room_memberships
    /// 自 join，在长轮询热路径上每次执行太贵；成员关系变化最坏 60s 后
    /// 反映到 presence 扇出，可接受。
    async fn presence_fanout_targets(&self, user_id: &str) -> ApiResult<Vec<String>> {
        let cache_key = format!("sync_v2:presence_targets:{user_id}");
        if let Ok(Some(cached)) = self.cache.get::<Vec<String>>(&cache_key).await {
            return Ok(cached);
        }

        // presence 是 best-effort：成员关系查询失败不应让整个 /sync 500，
        // 降级为只扇出用户自己（修复前的旧行为），并记 warn 日志。
        let mut set: HashSet<String> = match self.member_storage.get_shared_room_users(user_id).await {
            Ok(users) => users.into_iter().collect(),
            Err(e) => {
                ::tracing::warn!("Failed to get shared room users for presence, falling back to self only: {e}");
                HashSet::new()
            }
        };

        // 显式订阅关系（订阅失败不阻断共享房间扇出）
        match self.presence_storage.get_subscriptions(user_id).await {
            Ok(subs) => set.extend(subs),
            Err(e) => ::tracing::warn!("Failed to get presence subscriptions for {user_id}: {e}"),
        }

        set.insert(user_id.to_string());

        let mut targets: Vec<String> = set.into_iter().collect();
        targets.sort();

        if let Err(e) = self.cache.set(&cache_key, &targets, 60).await {
            ::tracing::warn!("Failed to cache presence fanout targets: {e}");
        }

        Ok(targets)
    }

    /// ISSUE-01: v2 sync presence 扇出 —— 除用户自己外，下发共享房间与显式
    /// 订阅用户的状态变更，否则联系人列表的在线状态除自己外永不刷新。
    ///
    /// 增量去重（与 sliding sync S7 同一复发开关）：以用户粒度缓存上次下发
    /// 的规范化状态（`last_active_ts`，时间无关），增量 sync 只下发状态实际
    /// 变化或新增的目标；无变化时返回空，避免 250ms 轮询下 presence 回声
    /// 自激。初始 sync（since=None）永远全量并播种去重缓存。
    pub(crate) async fn get_presence_events(
        &self,
        user_id: &str,
        since: &Option<SyncToken>,
    ) -> ApiResult<Vec<serde_json::Value>> {
        let targets = self.presence_fanout_targets(user_id).await?;

        // best-effort：快照查询失败本轮不下发 presence（下一轮 sync 再试），
        // 不让整个 /sync 失败。
        let snapshots = match self.presence_storage.get_presence_snapshots(&targets).await {
            Ok(snapshots) => snapshots,
            Err(e) => {
                ::tracing::warn!("Failed to get presence snapshots for sync: {e}");
                return Ok(Vec::new());
            }
        };

        let now = current_timestamp_millis();

        // 规范化状态（时间无关）：用于增量去重比较。若用 wire 载荷比较，
        // last_active_ago 每毫秒漂移会导致永远判定 changed、回声复发。
        let canonical: PresenceCanonical = snapshots
            .iter()
            .map(|(uid, snap)| (uid.clone(), (snap.presence.clone(), snap.status_msg.clone(), snap.last_active_ts)))
            .collect();

        let dedup_cache_key = format!("sync_v2:presence:{user_id}");
        let changed_senders: Option<HashSet<String>> = if since.is_some() {
            let prev: Option<PresenceCanonical> = self.cache.get(&dedup_cache_key).await.ok().flatten();
            let changed: HashSet<String> = match &prev {
                // 温缓存：只发状态变化或新增的目标
                Some(prev) => canonical
                    .iter()
                    .filter(|(uid, state)| prev.get(*uid) != Some(state))
                    .map(|(uid, _)| uid.clone())
                    .collect(),
                // 冷缓存（首次增量 / 缓存过期）：全量扇出
                None => canonical.keys().cloned().collect(),
            };
            if let Err(e) = self.cache.set(&dedup_cache_key, &canonical, 1800).await {
                ::tracing::warn!("Failed to update presence dedup cache: {e}");
            }
            if changed.is_empty() {
                return Ok(Vec::new());
            }
            Some(changed)
        } else {
            // 初始 sync：全量下发，同时播种去重缓存，避免紧接的增量 sync 重发
            if let Err(e) = self.cache.set(&dedup_cache_key, &canonical, 1800).await {
                ::tracing::warn!("Failed to seed presence dedup cache: {e}");
            }
            None
        };

        // 排序保证输出稳定（HashMap 迭代序不稳定）
        let mut sorted: Vec<_> = snapshots.iter().collect();
        sorted.sort_by(|a, b| a.0.cmp(b.0));

        let mut events: Vec<serde_json::Value> = Vec::with_capacity(sorted.len());
        for (uid, snap) in sorted {
            if let Some(changed) = &changed_senders {
                if !changed.contains(uid) {
                    continue;
                }
            }

            let last_active_ago =
                if snap.presence == "offline" { None } else { snap.last_active_ts.map(|ts| (now - ts).max(0)) };
            let currently_active = if snap.presence == "online" {
                Some(snap.last_active_ts.is_some_and(|ts| (now - ts) <= 5 * 60 * 1000))
            } else if snap.presence == "offline" {
                None
            } else {
                Some(false)
            };

            events.push(json!({
                "content": {
                    "user_id": uid,
                    "avatar_url": null,
                    "displayname": null,
                    "last_active_ago": last_active_ago,
                    "presence": snap.presence,
                    "status_msg": snap.status_msg,
                    "currently_active": currently_active
                },
                "sender": uid,
                "type": "m.presence"
            }));
        }

        Ok(events)
    }

    /// See [`get_account_data_events`].
    pub(crate) async fn get_account_data_events(&self, user_id: &str) -> ApiResult<Vec<serde_json::Value>> {
        // Cache-through: account data changes infrequently, so a 600 s TTL
        // with write-through invalidation is safe (OPT-015-b, audit 04 §5).
        const ACCOUNT_DATA_CACHE_TTL_SECS: u64 = 600;
        let cache_key = crate::account_data_service::account_data_cache_key(user_id);
        if let Ok(Some(cached)) = self.cache.get::<Vec<serde_json::Value>>(&cache_key).await {
            return Ok(cached);
        }

        let rows = self
            .account_data_storage
            .list_account_data(user_id)
            .await
            .map_err(map_internal!("Failed to get account data"))?;

        let mut events: Vec<serde_json::Value> = rows
            .iter()
            .map(|row| {
                json!({
                    "type": row.data_type,
                    "content": row.content
                })
            })
            .collect();

        let joined_room_ids: HashSet<String> = if events.iter().any(|e| e["type"] == "m.direct") {
            self.member_storage
                .get_joined_rooms(user_id)
                .await
                .map_err(map_internal!("Failed to load joined rooms"))?
                .into_iter()
                .collect()
        } else {
            HashSet::new()
        };
        if let Some(direct) = events.iter_mut().find(|e| e["type"] == "m.direct") {
            if let Some(map) = direct.get_mut("content").and_then(|c| c.as_object_mut()) {
                map.retain(|_, value| {
                    if let Some(rooms) = value.as_array_mut() {
                        rooms.retain(|room| {
                            room.as_str()
                                .is_some_and(|id| !id.is_empty() && id.starts_with('!') && joined_room_ids.contains(id))
                        });
                        !rooms.is_empty()
                    } else {
                        false
                    }
                });
            }
        }

        // I.2: the `push_rules` table is the single authority for a user's rules, so
        // the synced `m.push_rules` event is derived from it rather than from an
        // account-data key that no code path ever writes. With no storage wired in
        // (or no rows) the spec defaults are emitted, exactly as before.
        let username = user_id.trim_start_matches('@').split(':').next().unwrap_or("");
        let derived = match &self.push_storage {
            Some(push_storage) => {
                let rows = push_storage
                    .get_all_push_rules(user_id)
                    .await
                    .map_err(map_internal!("Failed to get push rules"))?;
                (!rows.is_empty()).then(|| crate::client_push_service::rules_to_content(rows))
            }
            None => None,
        };
        let content = match derived {
            Some(mut content) => {
                crate::sync_service::push_rules::merge_default_push_rules(
                    &mut content,
                    user_id,
                    username,
                    self.msc4210_enabled,
                    self.msc4075_enabled,
                );
                content
            }
            None => crate::sync_service::push_rules::default_push_rules_for_user(
                user_id,
                username,
                self.msc4210_enabled,
                self.msc4075_enabled,
            ),
        };
        if let Some(existing) = events.iter_mut().find(|e| e["type"] == "m.push_rules") {
            existing["content"] = content;
        } else {
            events.push(json!({
                "type": "m.push_rules",
                "content": content,
            }));
        }

        let _ = self.cache.set(&cache_key, &events, ACCOUNT_DATA_CACHE_TTL_SECS).await;

        Ok(events)
    }

    /// See [`get_to_device_events`].
    pub(crate) async fn get_to_device_events(
        &self,
        user_id: &str,
        device_id: Option<&str>,
        since: &Option<SyncToken>,
    ) -> ApiResult<(Vec<serde_json::Value>, i64)> {
        let Some(device_id) = device_id else {
            return Ok((Vec::new(), 0));
        };
        let since_stream_id = Self::to_device_since_stream_id(since);
        self.to_device_storage
            .get_messages_since(user_id, device_id, since_stream_id, self.sync_to_device_limit())
            .await
            .map_err(map_internal!("Failed to get to-device events"))
    }

    /// See [`get_device_lists`].
    pub(crate) async fn get_device_lists(
        &self,
        user_id: &str,
        since: &Option<SyncToken>,
    ) -> ApiResult<(serde_json::Value, i64)> {
        let since_stream_id = Self::device_list_since_stream_id(since);
        let (changed, _) = self
            .device_storage
            .get_device_lists_since_with_shared_rooms(since_stream_id, user_id)
            .await
            .map_err(map_internal!("Failed to get device lists"))?;
        let left = self.get_device_list_left_users_for_sync(user_id, since).await?;

        // Cache the GLOBAL (not per-user) device-list max stream id on the /sync
        // hot path with a short 5s TTL and no invalidation: staleness is bounded
        // because the next sync (≤5s later) re-reads it (OPT-015-c, audit 04 §5).
        const DEVICE_LIST_MAX_STREAM_CACHE_KEY: &str = "device_list_max_stream_id";
        const DEVICE_LIST_MAX_STREAM_TTL_SECS: u64 = 5;
        let max_stream_id: i64 = match self.cache.get::<i64>(DEVICE_LIST_MAX_STREAM_CACHE_KEY).await {
            Ok(Some(v)) => v,
            _ => {
                let v = self
                    .device_storage
                    .get_max_device_list_stream_id()
                    .await
                    .map_err(map_internal!("Failed to get device list stream position"))?;
                let _ = self.cache.set(DEVICE_LIST_MAX_STREAM_CACHE_KEY, v, DEVICE_LIST_MAX_STREAM_TTL_SECS).await;
                v
            }
        };

        Ok((
            json!({
                "changed": changed,
                "left": left
            }),
            max_stream_id,
        ))
    }

    async fn get_device_list_left_users_for_sync(
        &self,
        user_id: &str,
        since: &Option<SyncToken>,
    ) -> ApiResult<Vec<String>> {
        let Some(since_token) = since.as_ref() else {
            return Ok(Vec::new());
        };
        if since_token.stream_id <= 0 {
            return Ok(Vec::new());
        }

        let room_memberships = self
            .member_storage
            .get_sync_rooms(user_id, true)
            .await
            .map_err(map_internal!("Failed to get sync rooms for device list left users"))?;
        let room_ids: Vec<String> = room_memberships.into_iter().map(|membership| membership.room_id).collect();
        if room_ids.is_empty() {
            return Ok(Vec::new());
        }

        let filter =
            synapse_storage::EventQueryFilter { types: Some(vec!["m.room.member".to_string()]), ..Default::default() };
        let membership_events_by_room = self
            .event_reader
            .get_room_events_batch_since_filtered(
                &room_ids,
                SinceFilter::StreamOrdering(since_token.stream_id),
                1000,
                &filter,
            )
            .await
            .map_err(map_internal!("Failed to get membership delta for device list left users"))?;

        let current_shared_users: HashSet<String> = self
            .member_storage
            .get_shared_room_users(user_id)
            .await
            .map_err(map_internal!("Failed to get current shared room users"))?
            .into_iter()
            .collect();

        let mut left_candidates: HashSet<String> = HashSet::new();

        for (room_id, mut events) in membership_events_by_room {
            events.sort_by_key(|event| (event.stream_ordering.unwrap_or_default(), event.origin_server_ts));

            let mut users_with_join_in_delta: HashSet<String> = HashSet::new();
            let mut requester_left_room = false;
            let mut latest_membership_by_user: HashMap<String, String> = HashMap::new();

            for event in &events {
                if event.event_type != "m.room.member" {
                    continue;
                }
                let Some(state_key) = event.state_key.as_deref() else {
                    continue;
                };
                let Some(membership) = event.content.get("membership").and_then(|value| value.as_str()) else {
                    continue;
                };

                if membership == "join" {
                    users_with_join_in_delta.insert(state_key.to_string());
                }
                latest_membership_by_user.insert(state_key.to_string(), membership.to_string());
            }

            // Collect users whose current membership row must be loaded, then fetch
            // them in a single batch query — avoids N+1 on the device-list "left
            // users" path when a large room disbands (审查 #20).
            let members_needing_lookup: Vec<String> = latest_membership_by_user
                .iter()
                .filter(|(state_key, membership)| {
                    *state_key != user_id
                        && *membership != "join"
                        && *membership != "invite"
                        && !users_with_join_in_delta.contains(*state_key)
                })
                .map(|(state_key, _)| state_key.clone())
                .collect();

            let members_by_user = if members_needing_lookup.is_empty() {
                HashMap::new()
            } else {
                self.member_storage
                    .get_room_members_by_user_ids(&room_id, &members_needing_lookup)
                    .await
                    .map_err(map_internal!("Failed to load room members for device list left users"))?
            };

            for (state_key, membership) in latest_membership_by_user {
                if state_key == user_id {
                    if membership != "join" && membership != "invite" {
                        requester_left_room = true;
                    }
                    continue;
                }

                if membership == "join" || membership == "invite" {
                    continue;
                }

                let should_report_left = if users_with_join_in_delta.contains(&state_key) {
                    membership == "leave" || membership == "ban"
                } else {
                    members_by_user.get(&state_key).is_some_and(|member| {
                        let was_joined = member.joined_ts.is_some();
                        match membership.as_str() {
                            // A ban can directly terminate sharing even if the storage row has not
                            // been stamped with `left_ts`.
                            "ban" => was_joined,
                            // A real leave/kick path stamps `left_ts`; unban transitions back to
                            // `leave` without creating a new sharing loss and should not re-emit.
                            "leave" => was_joined && member.left_ts.is_some(),
                            // Forget only hides an already-left room and must not create a fresh
                            // device_lists.left entry.
                            "forget" => false,
                            _ => false,
                        }
                    })
                };

                if should_report_left {
                    left_candidates.insert(state_key);
                }
            }

            if requester_left_room {
                let joined_members = self
                    .member_storage
                    .get_room_members(&room_id, "join")
                    .await
                    .map_err(map_internal!("Failed to load joined members for requester left room"))?;
                for member in joined_members {
                    if member.user_id != user_id {
                        left_candidates.insert(member.user_id);
                    }
                }
            }
        }

        let mut left: Vec<String> =
            left_candidates.into_iter().filter(|candidate| !current_shared_users.contains(candidate)).collect();
        left.sort();
        left.dedup();
        Ok(left)
    }

    /// See [`to_device_since_stream_id`].
    pub(crate) fn to_device_since_stream_id(since: &Option<SyncToken>) -> i64 {
        since.as_ref().and_then(|token| token.to_device_stream_id).unwrap_or(0)
    }

    /// See [`device_list_since_stream_id`].
    pub(crate) fn device_list_since_stream_id(since: &Option<SyncToken>) -> i64 {
        since.as_ref().and_then(|token| token.device_list_stream_id).unwrap_or(0)
    }

    /// See [`get_room_ephemeral_events`].
    pub(crate) async fn get_room_ephemeral_events(
        &self,
        room_id: &str,
        _user_id: &str,
    ) -> ApiResult<Vec<serde_json::Value>> {
        let now = current_timestamp_millis();
        let limit = self.sync_ephemeral_limit();
        let rows = self
            .event_reader
            .get_ephemeral_events(room_id, now, limit)
            .await
            .map_err(map_internal!("Failed to get ephemeral events"))?;

        let events: Vec<serde_json::Value> = rows
            .iter()
            .map(|row| {
                json!({
                    "type": row.event_type,
                    "content": row.content
                })
            })
            .collect();

        let events = Self::aggregate_ephemeral_events(events);

        Ok(events)
    }

    /// See [`get_room_ephemeral_events_batch`].
    pub(crate) async fn get_room_ephemeral_events_batch(
        &self,
        room_ids: &[String],
    ) -> ApiResult<HashMap<String, Vec<serde_json::Value>>> {
        let limit = self.sync_ephemeral_limit();
        let mut result: HashMap<String, Vec<serde_json::Value>> =
            room_ids.iter().cloned().map(|room_id| (room_id, Vec::new())).collect();
        if room_ids.is_empty() {
            return Ok(result);
        }

        let now = current_timestamp_millis();
        let rows = self
            .event_reader
            .get_ephemeral_events_batch(room_ids, now, limit)
            .await
            .map_err(map_internal!("Failed to get room ephemeral events"))?;

        for (room_id, room_events) in rows {
            if let Some(events) = result.get_mut(&room_id) {
                for row in room_events {
                    events.push(json!({
                        "type": row.event_type,
                        "content": row.content
                    }));
                }
            }
        }

        for (_room_id, events) in result.iter_mut() {
            *events = Self::aggregate_ephemeral_events(std::mem::take(events));
        }

        Ok(result)
    }

    /// See [`get_room_account_data_events`].
    pub(crate) async fn get_room_account_data_events(
        &self,
        room_id: &str,
        user_id: &str,
    ) -> ApiResult<Vec<serde_json::Value>> {
        let rows = self
            .room_account_data_storage
            .list_room_account_data(user_id, room_id)
            .await
            .map_err(map_internal!("Failed to get room account data"))?;

        Ok(rows
            .iter()
            .map(|row| {
                json!({
                    "type": row.data_type,
                    "content": row.content
                })
            })
            .collect())
    }

    /// See [`get_room_account_data_events_batch`].
    pub(crate) async fn get_room_account_data_events_batch(
        &self,
        user_id: &str,
        room_ids: &[String],
    ) -> ApiResult<HashMap<String, Vec<serde_json::Value>>> {
        let mut result: HashMap<String, Vec<serde_json::Value>> =
            room_ids.iter().cloned().map(|room_id| (room_id, Vec::new())).collect();
        if room_ids.is_empty() {
            return Ok(result);
        }

        let rows = self
            .room_account_data_storage
            .list_room_account_data_batch(user_id, room_ids)
            .await
            .map_err(map_internal!("Failed to get room account data"))?;

        for row in rows {
            if let Some(events) = result.get_mut(&row.room_id) {
                events.push(json!({
                    "type": row.data_type,
                    "content": row.content
                }));
            }
        }

        Ok(result)
    }

    /// See [`get_unread_counts`].
    ///
    /// `visibility_floor_ts` is the room's `m.room.history_visibility` floor as a
    /// wall clock (see [`HistoryCut::unread_floor_ts`]); `0` means "no policy".
    pub(crate) async fn get_unread_counts(
        &self,
        room_id: &str,
        user_id: &str,
        visibility_floor_ts: i64,
    ) -> ApiResult<(i64, i64)> {
        let counts = self
            .event_reader
            .get_unread_counts(room_id, user_id, visibility_floor_ts)
            .await
            .map_err(map_internal!("Failed to get unread counts"))?;
        Ok((counts.highlight_count, counts.notification_count))
    }

    /// See [`get_unread_counts_batch`].
    ///
    /// Takes the already-resolved `history_cuts` rather than deriving its own:
    /// the counts must use the **same** boundary the timeline filter used, and
    /// `/sync` resolves that once for every room (see `response.rs`).
    pub(crate) async fn get_unread_counts_batch(
        &self,
        room_ids: &[String],
        user_id: &str,
        history_cuts: &HashMap<String, HistoryCut>,
    ) -> ApiResult<HashMap<String, (i64, i64)>> {
        let mut result: HashMap<String, (i64, i64)> =
            room_ids.iter().cloned().map(|room_id| (room_id, (0, 0))).collect();
        if room_ids.is_empty() {
            return Ok(result);
        }

        // A missing entry means the room was not part of the cut resolution, which
        // only happens for rooms the caller is leaving; `Unrestricted` (floor 0) is
        // the neutral value there, and the read marker keeps deciding.
        let room_floors: Vec<(String, i64)> = room_ids
            .iter()
            .map(|room_id| {
                let cut = history_cuts.get(room_id).copied().unwrap_or(HistoryCut::Unrestricted);
                (room_id.clone(), cut.unread_floor_ts())
            })
            .collect();

        let rows = self
            .event_reader
            .get_unread_counts_batch(&room_floors, user_id)
            .await
            .map_err(map_internal!("Failed to get unread counts"))?;

        for row in rows {
            result.insert(row.room_id, (row.highlight_count, row.notification_count));
        }

        Ok(result)
    }
}

#[cfg(test)]
mod tests;
