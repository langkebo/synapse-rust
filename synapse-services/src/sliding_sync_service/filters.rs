use futures::{StreamExt, TryStreamExt};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use synapse_common::ApiResult;
use synapse_storage::event::{RoomEvent, StateEvent};
use synapse_storage::sliding_sync::{
    SlidingSyncFilters, SlidingSyncListData, SlidingSyncListQuery, SlidingSyncRequest, SlidingSyncRoom,
};
use synapse_storage::sticky_event::StickyEvent;

use super::{RoomSubscriptionConfig, SlidingListRangeSnapshot, SlidingListWindowSnapshot, SlidingSyncService};
use crate::sync_helpers::TimelineOrder;

/// 「本次同步首次出现」相关的入参集合（P3-2）。
///
/// 两个字段都只影响房间是否按 `initial: true` 返回：
/// `force_initial` 是订阅关系发生变化时对本连接的强制标记，
/// `newly_materialized` 是本请求新物化（首次出现）的房间集合。
#[derive(Debug, Clone, Copy)]
pub(super) struct InitialRoomFlags<'a> {
    pub force_initial: bool,
    pub newly_materialized: &'a HashSet<String>,
}

/// 批量预取得到的逐房素材（PERF-11 timeline / PERF-12 required_state / PERF-13 sticky）。
///
/// 任一字段为 `None` 表示该房间没有命中预取，`build_room_json` 回落到逐房查询
/// （sticky 没有逐房回落：预取失败或未接线时按原语义省略该字段）。
#[derive(Default)]
struct RoomPrefetch {
    timeline: Option<Vec<RoomEvent>>,
    state: Option<Vec<StateEvent>>,
    sticky: Option<Vec<StickyEvent>>,
}

/// PERF-11: 逐房 JSON 构建的有界并发度。
///
/// 每个房间要 2–3 次彼此独立的往返（required_state / timeline / sticky），
/// 旧实现边收集边串行 `await`，1000 房时 p95 随房间数近似线性增长
/// （bench 实测 4 ms → 277 ms）。取 16 是在常见连接池大小下填满流水线、
/// 又不至于把池压成纯粹排队的折中值；再提高只会增加池等待时间。
const ROOM_BUILD_CONCURRENCY: usize = 16;

impl SlidingSyncService {
    /// See [`build_lists_response`].
    pub(super) async fn build_lists_response(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        lists: &std::collections::HashMap<String, SlidingSyncListData>,
        since_pos: Option<&str>,
    ) -> Result<serde_json::Value, sqlx::Error> {
        let mut lists_json = serde_json::Map::new();

        for (list_key, list_data) in lists {
            let mut range_snapshots = Vec::with_capacity(lists.len());

            for range in &list_data.ranges {
                if range.len() >= 2 {
                    let start = range[0];
                    let end = range[1];
                    let range_rooms = self
                        .storage
                        .get_rooms_for_list(SlidingSyncListQuery {
                            user_id,
                            device_id,
                            conn_id,
                            list_key,
                            start,
                            end,
                            filters: list_data.filters.as_ref(),
                        })
                        .await?;
                    let room_ids = range_rooms.into_iter().map(|room| room.room_id).collect();
                    range_snapshots.push(SlidingListRangeSnapshot { start, end, room_ids });
                }
            }

            let count =
                self.count_rooms_for_list(user_id, device_id, conn_id, list_key, list_data.filters.as_ref()).await?;

            lists_json.insert(
                list_key.clone(),
                json!({
                    "ops": self
                        .build_ops(
                            user_id,
                            device_id,
                            conn_id,
                            list_key,
                            &range_snapshots,
                            since_pos,
                        )
                        .await,
                    "count": count,
                }),
            );
        }

        Ok(serde_json::Value::Object(lists_json))
    }

    async fn count_rooms_for_list(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        list_key: &str,
        filters: Option<&SlidingSyncFilters>,
    ) -> Result<u32, sqlx::Error> {
        let count = self.storage.count_rooms_for_list(user_id, device_id, conn_id, list_key, filters).await?;
        Ok(count as u32)
    }

    async fn build_ops(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        list_key: &str,
        current_ranges: &[SlidingListRangeSnapshot],
        since_pos: Option<&str>,
    ) -> Vec<serde_json::Value> {
        let cache_key = Self::list_snapshot_cache_key(user_id, device_id, conn_id, list_key);
        // S7: 走 L1+L2 共享读，避免跨实例/重启后快照丢失导致全量 SYNC ops 回声
        let previous_snapshot = self
            .cache
            .get_raw_shared(&cache_key)
            .await
            .and_then(|raw| serde_json::from_str::<SlidingListWindowSnapshot>(&raw).ok());

        let ops = if let (Some(_), Some(previous)) = (since_pos, previous_snapshot.as_ref()) {
            Self::build_incremental_ops(previous, current_ranges)
                .unwrap_or_else(|| Self::build_sync_ops(current_ranges))
        } else {
            Self::build_sync_ops(current_ranges)
        };

        let snapshot = SlidingListWindowSnapshot { ranges: current_ranges.to_vec() };
        if let Ok(raw) = serde_json::to_string(&snapshot) {
            self.cache.set_raw(&cache_key, &raw, 3600).await;
        }

        ops
    }

    /// See [`build_rooms_response`].
    ///
    /// `initial_flags` 汇聚「首次出现」相关的两个判据（见 [`InitialRoomFlags`]）。
    /// `newly_materialized` 持有的是本连接本次请求新物化的房间：它们正在被
    /// 第一次展示，因此即使请求是增量的也必须带 `initial: true` —— 只用
    /// `pos.is_none()` 判断会让 `pos` 之后加入的房间看起来像普通更新。
    /// 返回 `ApiResult` 而不是 `sqlx::Error`：本函数现在要解析各房间的可见性下限
    /// （`history_cuts_for_rooms`，它与 `/messages`、`/search` 共用），那条路径的错误
    /// 类型是 `ApiError`。调用方本来就把这里的失败包成 `ApiError`。
    pub(super) async fn build_rooms_response(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        request: &SlidingSyncRequest,
        since_stream: Option<i64>,
        initial_flags: InitialRoomFlags<'_>,
    ) -> ApiResult<serde_json::Value> {
        let mut rooms_json = serde_json::Map::new();
        let mut room_configs: HashMap<String, RoomSubscriptionConfig> = HashMap::new();
        // PERF-11: 先收集待构建的房间，再有界并发构建；语义与顺序同旧实现，只是把
        // 各房间之间彼此独立的往返重叠起来。没有改用 `get_room_events_batch`：它的
        // 排序语义与逐房查询不同（初始同步按 `stream_ordering` 取最新而非按
        // `origin_server_ts`；增量取水位线后**最早** N 条而非最新 N 条），替换会改变
        // `/sync` 结果。
        let mut pending: Vec<(String, SlidingSyncRoom, RoomSubscriptionConfig, bool)> = Vec::new();
        let mut planned: HashSet<String> = HashSet::new();

        if let Some(subscriptions) = &request.room_subscriptions {
            if let Some(subs_obj) = subscriptions.as_object() {
                // One query resolves every subscribed room; only the misses
                // (never materialised) fall back to the per-room materialiser.
                let subscribed_ids: Vec<String> = subs_obj.keys().cloned().collect();
                let mut rooms = self.storage.get_rooms_batch(user_id, device_id, &subscribed_ids, conn_id).await?;

                for (room_id, config_value) in subs_obj {
                    let config = Self::subscription_config_from_value(Some(config_value));
                    room_configs.insert(room_id.clone(), config.clone());
                    // Missing from the batch read means the row was never
                    // materialised for this connection: the room is first seen now.
                    let (room, first_seen) = match rooms.remove(room_id) {
                        Some(room) => (Some(room), false),
                        None => (
                            self.storage
                                .materialize_room_from_activity(user_id, device_id, room_id, conn_id, None)
                                .await?,
                            true,
                        ),
                    };

                    if let Some(room) = room {
                        let initial = request.pos.is_none()
                            || initial_flags.force_initial
                            || first_seen
                            || initial_flags.newly_materialized.contains(room_id);
                        planned.insert(room_id.clone());
                        pending.push((room_id.clone(), room, config, initial));
                    }
                }
            }
        }

        for (list_key, list_data) in &request.lists {
            for range in &list_data.ranges {
                if range.len() >= 2 {
                    let start = range[0];
                    let end = range[1];
                    let rooms = self
                        .storage
                        .get_rooms_for_list(SlidingSyncListQuery {
                            user_id,
                            device_id,
                            conn_id,
                            list_key,
                            start,
                            end,
                            filters: list_data.filters.as_ref(),
                        })
                        .await?;

                    for room in rooms {
                        let room_id = room.room_id.clone();
                        if planned.contains(&room_id) {
                            continue;
                        }
                        let config = room_configs
                            .entry(room_id.clone())
                            .or_insert_with(|| Self::subscription_config_from_list(list_data))
                            .clone();

                        let initial = request.pos.is_none() || initial_flags.newly_materialized.contains(&room_id);
                        planned.insert(room_id.clone());
                        pending.push((room_id, room, config, initial));
                    }
                }
            }
        }

        // RED-04：未读数按请求现算，不信任物化行里的快照。
        //
        // `sliding_sync_rooms.highlight_count` / `notification_count` 只在物化那一刻
        // 写一次，之后来一条新消息就已过期（生产侧甚至没有写入方），而客户端一直读它。
        // 这里换成与 `/sync` 完全相同的实现 `sync_helpers::unread_counts_for_rooms`：
        // 同一份已读游标、同一份可见性下限（`history_cuts_for_rooms`），一次批量覆盖
        // 本次响应里的全部房间，两栈数值不会分叉。
        if !pending.is_empty() {
            let room_ids: Vec<String> = pending.iter().map(|(room_id, ..)| room_id.clone()).collect();
            let history_cuts = crate::room::messaging::history_visibility::history_cuts_for_rooms(
                &*self.event_reader,
                &room_ids,
                user_id,
            )
            .await?;
            let unread =
                crate::sync_helpers::unread_counts_for_rooms(&*self.event_reader, &room_ids, user_id, &history_cuts)
                    .await?;

            for (room_id, room, ..) in &mut pending {
                if let Some((highlight, notification)) = unread.get(room_id) {
                    room.highlight_count = i32::try_from(*highlight).unwrap_or(i32::MAX);
                    room.notification_count = i32::try_from(*notification).unwrap_or(i32::MAX);
                }
            }
        }

        // PERF-11: 批量预取 timeline。逐房 `build_timeline` 会为每个房间各发一次查询
        // （1000 房 = 1000 次往返），这是列表路径上剩余的那条 N+1。这里把
        // `(room_id, limit+1)` 一次性下发，用一个往返取回全部分组结果，语义与逐房
        // 查询逐字一致：
        //   · 初始：`origin_server_ts DESC` 取最新 N+1（对应 `direction=b`）；
        //   · 增量：`stream_ordering > watermark` 取最新 N+1 后升序
        //     （对应旧方法 `ORDER BY stream_ordering DESC LIMIT n` + `reverse()`）。
        // 只有 `timeline_limit` 为 Some(>0) 的房间才需要 timeline，其余不会被预取，
        // `build_room_json` 会回落到原路径（此时也只是返回空 timeline，不发查询）。
        let mut latest_rooms: Vec<(String, i64)> = Vec::new();
        let mut incremental_rooms: Vec<(String, i64)> = Vec::new();
        for (room_id, _, config, initial) in &pending {
            let Some(limit) = config.timeline_limit.filter(|limit| *limit > 0) else {
                continue;
            };
            let effective_since = if *initial { None } else { since_stream };
            let entry = (room_id.clone(), limit as i64 + 1);
            match effective_since {
                Some(_) => incremental_rooms.push(entry),
                None => latest_rooms.push(entry),
            }
        }

        let mut prefetched = self.event_reader.get_room_events_latest_batch(&latest_rooms).await?;
        if let Some(watermark) = since_stream {
            if !incremental_rooms.is_empty() {
                prefetched.extend(
                    self.event_reader
                        .get_room_events_after_stream_ordering_batch(&incremental_rooms, watermark)
                        .await?,
                );
            }
        }

        // PERF-12: 批量预取 required_state。逐房 `build_required_state_events` 在冷缓存时
        // 每个房间各发两次查询（最新 state group + 该组状态事件），1000 房 = 2000 次往返；
        // P2-2 冷缓存消融实测 `required_state` 使 1000 房 p95 从 146.78ms 涨到 390.10ms。
        // 这里与 timeline 同款：先按同一 `room_state:{room_id}` 键 / TTL 查缓存，未命中的
        // 房间合并成固定两次查询（与逐房 `get_state_events` 语义一致：读决议记录、缺记录
        // fail-closed），回填缓存后由 `required_state_events_from_state` 过滤。
        let state_room_ids: Vec<String> = pending
            .iter()
            .filter(|(_, _, config, _)| config.required_state.is_some())
            .map(|(room_id, ..)| room_id.clone())
            .collect();
        let mut prefetched_state = if state_room_ids.is_empty() {
            HashMap::new()
        } else {
            crate::room_state_cache::cached_room_states_batch(&self.cache, self.event_reader.as_ref(), &state_room_ids)
                .await?
        };

        // PERF-13: 批量预取 sticky events（原逐房 `get_all_is_sticky_events`，
        // 生产已接线 sticky 存储，1000 房 = 1000 次往返）。失败语义见
        // `prefetch_sticky_events_for_rooms`。
        let mut prefetched_sticky = if pending.is_empty() {
            HashMap::new()
        } else {
            let sticky_room_ids: Vec<String> = pending.iter().map(|(room_id, ..)| room_id.clone()).collect();
            self.prefetch_sticky_events_for_rooms(&sticky_room_ids, user_id).await
        };

        let built = futures::stream::iter(pending.into_iter().map(|(room_id, room, config, initial)| {
            let prefetch = RoomPrefetch {
                timeline: prefetched.remove(&room_id),
                state: prefetched_state.remove(&room_id),
                sticky: prefetched_sticky.remove(&room_id),
            };
            async move {
                let payload = self.build_room_json(&room, &config, initial, since_stream, prefetch).await?;
                Ok::<_, sqlx::Error>((room_id, payload))
            }
        }))
        .buffered(ROOM_BUILD_CONCURRENCY)
        .try_collect::<Vec<_>>()
        .await?;

        for (room_id, payload) in built {
            rooms_json.insert(room_id, payload);
        }

        Ok(serde_json::Value::Object(rooms_json))
    }

    async fn build_room_json(
        &self,
        room: &SlidingSyncRoom,
        config: &RoomSubscriptionConfig,
        initial: bool,
        since_stream: Option<i64>,
        prefetch: RoomPrefetch,
    ) -> Result<serde_json::Value, sqlx::Error> {
        let mut room_json = Self::room_to_json(room);
        let required_state_events = match prefetch.state {
            Some(state_events) => match config.required_state.as_ref() {
                Some(required_state) => Self::required_state_events_from_state(state_events, required_state),
                None => Vec::new(),
            },
            None => self.build_required_state_events(&room.room_id, config.required_state.as_ref()).await?,
        };
        // D-03: `sliding_sync_rooms.name/avatar` 是入房物化时的快照，房间改名/换头像后不更新；
        // 用本次下发的 required_state 里最新的 m.room.name / m.room.avatar 覆盖摘要字段，
        // 避免客户端被陈旧摘要拉回旧值。
        Self::override_room_metadata_from_events(&mut room_json, &required_state_events);
        // S14: 增量同步按水位线过滤 timeline；初始同步取最新 N 条。
        // PERF-11: 命中批量预取时只做窗口裁剪（与逐房路径共用 `timeline_from_events`），
        // 未命中才回落逐房查询。
        let (timeline, limited, prev_batch) = match prefetch.timeline {
            Some(events) => {
                let limit = config.timeline_limit.filter(|limit| *limit > 0).map_or(0, |limit| limit as usize);
                let order = if initial { TimelineOrder::NewestFirst } else { TimelineOrder::OldestFirst };
                Self::timeline_from_events(events, limit, order)
            }
            None => {
                self.build_timeline(&room.room_id, config.timeline_limit, if initial { None } else { since_stream })
                    .await?
            }
        };

        let state_value = json!(required_state_events);
        room_json["required_state"] = state_value.clone();
        room_json["state"] = state_value;
        room_json["timeline"] = json!(timeline);
        room_json["initial"] = json!(initial);
        room_json["limited"] = json!(limited);
        room_json["prev_batch"] = json!(prev_batch);
        room_json["num_live"] = json!(config.timeline_limit.filter(|limit| *limit > 0).map_or(0, |_| timeline.len()));
        room_json["bump_stamp"] = json!(room.bump_stamp.unwrap_or(0));

        // MSC4354: Inject sticky events into the sliding sync room response.
        // PERF-13: 已由 `build_rooms_response` 按房列表批量预取；未接线 / 预取失败 /
        // 该房没有生效置顶时 `prefetch.sticky` 为 None，按原语义省略该字段。
        if let Some(sticky_events) = prefetch.sticky.filter(|events| !events.is_empty()) {
            let sticky_json: Vec<serde_json::Value> = sticky_events
                .iter()
                .map(|e| {
                    json!({
                        "event_type": e.event_type,
                        "event_id": e.event_id,
                        "is_sticky": e.is_sticky,
                    })
                })
                .collect();
            room_json["sticky_events"] = json!(sticky_json);
        }

        Ok(room_json)
    }

    /// See [`room_to_json`].
    pub(super) fn room_to_json(room: &SlidingSyncRoom) -> Value {
        json!({
            "room_id": room.room_id,
            "name": room.name,
            "avatar": room.avatar,
            "is_dm": room.is_dm,
            "is_encrypted": room.is_encrypted,
            "is_tombstoned": room.is_tombstoned,
            "invited": room.is_invited,
            "highlight_count": room.highlight_count,
            "notification_count": room.notification_count,
            "timestamp": room.timestamp.unwrap_or(0),
        })
    }

    /// See [`subscription_config_from_list`].
    pub(crate) fn subscription_config_from_list(list_data: &SlidingSyncListData) -> RoomSubscriptionConfig {
        RoomSubscriptionConfig {
            timeline_limit: list_data.timeline_limit,
            required_state: list_data.required_state.clone(),
        }
    }

    /// See [`subscription_config_from_value`].
    pub(crate) fn subscription_config_from_value(value: Option<&serde_json::Value>) -> RoomSubscriptionConfig {
        let Some(value) = value else {
            return RoomSubscriptionConfig::default();
        };

        let timeline_limit = value
            .get("timeline_limit")
            .or_else(|| value.get("timelineLimit"))
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok());
        let required_state =
            value.get("required_state").and_then(|v| serde_json::from_value::<Vec<Vec<String>>>(v.clone()).ok());

        RoomSubscriptionConfig { timeline_limit, required_state }
    }

    /// See [`build_sync_ops`].
    pub(super) fn build_sync_ops(ranges: &[SlidingListRangeSnapshot]) -> Vec<Value> {
        ranges
            .iter()
            .filter(|range| !range.room_ids.is_empty())
            .map(|range| {
                json!({
                    "op": "SYNC",
                    "range": [range.start, range.start + range.room_ids.len().saturating_sub(1) as u32],
                    "room_ids": range.room_ids,
                })
            })
            .collect()
    }

    /// See [`build_incremental_ops`].
    pub(super) fn build_incremental_ops(
        previous: &SlidingListWindowSnapshot,
        current: &[SlidingListRangeSnapshot],
    ) -> Option<Vec<Value>> {
        if previous.ranges.len() != 1 || current.len() != 1 {
            return None;
        }

        let previous = previous.ranges.first()?;
        let current = current.first()?;
        if previous.start != current.start || previous.end != current.end {
            return None;
        }

        let mut working: Vec<Option<String>> = previous.room_ids.iter().map(|s| Some(s.clone())).collect();
        let mut ops = Vec::with_capacity(current.room_ids.len());
        let mut index = 0usize;

        while index < current.room_ids.len() || index < working.len() {
            if index >= current.room_ids.len() {
                if working[index].is_some() {
                    ops.push(json!({
                        "op": "DELETE",
                        "index": previous.start + index as u32,
                    }));
                }
                working[index] = None;
                let next_some = working[index + 1..].iter().position(|s| s.is_some());
                match next_some {
                    Some(offset) => index += offset + 1,
                    None => break,
                }
                continue;
            }

            if index >= working.len() {
                let room_id = current.room_ids[index].clone();
                ops.push(json!({
                    "op": "INSERT",
                    "index": previous.start + index as u32,
                    "room_id": room_id,
                }));
                working.push(Some(room_id));
                index += 1;
                continue;
            }

            if working[index].as_deref() == Some(&current.room_ids[index]) {
                index += 1;
                continue;
            }

            let find_offset = working[index + 1..].iter().position(|s| s.as_deref() == Some(&current.room_ids[index]));
            if let Some(offset) = find_offset {
                // Delete entries from index to index+offset (they shift left)
                for (del_idx, item) in working.iter_mut().enumerate().take(index + offset + 1).skip(index) {
                    if item.is_some() {
                        ops.push(json!({
                            "op": "DELETE",
                            "index": previous.start + del_idx as u32,
                        }));
                        *item = None;
                    }
                }
                // After deletions, the target room is now at `index` — insert current room here
                let room_id = current.room_ids[index].clone();
                ops.push(json!({
                    "op": "INSERT",
                    "index": previous.start + index as u32,
                    "room_id": room_id,
                }));
                working[index] = Some(room_id);
                index += 1;
                continue;
            }

            let room_id = current.room_ids[index].clone();
            // If the slot is occupied, delete first before inserting
            if working[index].is_some() {
                ops.push(json!({
                    "op": "DELETE",
                    "index": previous.start + index as u32,
                }));
            }
            ops.push(json!({
                "op": "INSERT",
                "index": previous.start + index as u32,
                "room_id": room_id,
            }));
            working[index] = Some(room_id);
            index += 1;
        }

        let working_ids: Vec<String> = working.iter().filter_map(|s| s.clone()).collect();
        if working_ids == current.room_ids {
            Some(ops)
        } else {
            None
        }
    }

    /// See [`list_snapshot_cache_key`].
    pub(crate) fn list_snapshot_cache_key(
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        list_key: &str,
    ) -> String {
        match conn_id {
            Some(conn_id) => {
                format!("sliding_sync:list:{user_id}:{device_id}:{conn_id}:{list_key}")
            }
            None => format!("sliding_sync:list:{user_id}:{device_id}::{list_key}"),
        }
    }
}
