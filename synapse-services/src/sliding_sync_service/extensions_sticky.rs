// MSC4508 通用扩展格式：滑同步 `sticky_events` 扩展（MSC4354 置顶事件的增量下发）。
//
// 旧实现把置顶内联进每个房间对象的 `sticky_events` 数组（见
// `filters::build_room_json`）：每次 sync 全量下发，无法增量去重，而且只有房间
// 出现在响应里才看得到。此处按 MSC4508 的通用扩展格式下发
// `{ pos, rooms: { room_id: [{event_type, event_id, is_sticky}] } }`：
// - `pos` 取 `room_sticky_events.revision` 的最大值，客户端回传即可只拿增量；
// - 作用域 = 扩展配置 `lists` 命中的 list ranges ∪ `rooms` 命名的订阅；两者都
//   未配置时等于本次响应里全部可见房间（MSC4508 的 "in scope" 语义）；
// - 更新与清除都靠 `revision` 递增表达；清除行（`is_sticky = false`）是墓碑，
//   增量必须下发（否则客户端界面上的置顶永远删不掉），初始同步剔除。
//
// 旧内联字段保留一版，兼容已上线的客户端。

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{json, Value};
use synapse_storage::sliding_sync::SlidingSyncListQuery;

use super::extensions::is_extension_enabled;
use super::{SlidingSyncRequest, SlidingSyncService};

/// `sticky_events` 扩展去重基线的 TTL，与其它扩展保持一致（约束说明见
/// `extensions::EXTENSION_DEDUP_CACHE_TTL_SECS`）。
const STICKY_EXTENSION_CACHE_TTL_SECS: u64 = 30 * 60;

impl SlidingSyncService {
    /// PERF-13: 批量预取各房间生效中的置顶（内联 `sticky_events` 字段用）。
    ///
    /// 读取失败按原语义记 warn 并吞掉（sticky 故障不得打断整个 sync），返回空 map，
    /// 本批房间一律省略 `sticky_events`。
    pub(super) async fn prefetch_sticky_events_for_rooms(
        &self,
        room_ids: &[String],
        user_id: &str,
    ) -> HashMap<String, Vec<synapse_storage::sticky_event::StickyEvent>> {
        let Some(sticky_storage) = &self.sticky_event_storage else {
            return HashMap::new();
        };
        if room_ids.is_empty() {
            return HashMap::new();
        }
        match sticky_storage.get_all_is_sticky_events_batch(room_ids, user_id).await {
            Ok(sticky) => sticky,
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    user_id = %user_id,
                    "Failed to batch load sticky events for sliding sync response; omitting sticky_events"
                );
                HashMap::new()
            }
        }
    }

    /// 见 [`apply_sticky_events_extension`]。
    ///
    /// 调用点固定在 `build_extensions_response` 之后、rooms 响应装配完之后：
    /// 此时命名订阅的房间已被物化，`rooms_response` 就是本次请求真正可见的房间集合。
    pub(super) async fn apply_sticky_events_extension(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        request: &SlidingSyncRequest,
        rooms_response: &Value,
        extensions_response: &mut Option<Value>,
    ) {
        let Some(request_extensions) = request.extensions.as_ref() else {
            return;
        };
        if !is_extension_enabled(request_extensions, "sticky_events") {
            return;
        }

        let payload = self
            .build_sticky_events_payload(
                user_id,
                device_id,
                conn_id,
                request,
                rooms_response,
                request_extensions.get("sticky_events"),
            )
            .await;

        let Some(map) =
            extensions_response.get_or_insert_with(|| Value::Object(serde_json::Map::new())).as_object_mut()
        else {
            return;
        };
        // 请求侧的扩展配置只是开关，响应体必须是 {pos, rooms}，先清掉回显。
        map.remove("sticky_events");
        if let Some(payload) = payload {
            map.insert("sticky_events".to_string(), payload);
        }
        // 清掉回显后可能已空：空对象会被上层当成"有新扩展数据"，破坏 is_idle。
        let is_empty = map.is_empty();
        if is_empty {
            *extensions_response = None;
        }
    }

    /// 组装 `sticky_events` 扩展载荷；无数据或未变化时返回 `None`（按 MSC4508 省略）。
    ///
    /// 存储错误只告警并省略扩展，不让一次置顶读失败打断整次 sync（与
    /// `filters::build_room_json` 内联字段的处理一致）。
    async fn build_sticky_events_payload(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        request: &SlidingSyncRequest,
        rooms_response: &Value,
        config: Option<&Value>,
    ) -> Option<Value> {
        let storage = self.sticky_event_storage.as_ref()?;

        let scope = match self.sticky_scope_rooms(user_id, device_id, conn_id, request, rooms_response, config).await {
            Ok(scope) => scope,
            Err(e) => {
                tracing::warn!(error = %e, "Failed to resolve sticky_events extension scope; omitting it");
                return None;
            }
        };
        if scope.is_empty() {
            return None;
        }

        let since_revision = sticky_pos_from_config(config);
        let deltas = match storage.get_sticky_events_since(&scope, user_id, since_revision).await {
            Ok(deltas) => deltas,
            Err(e) => {
                tracing::warn!(error = %e, "Failed to load sticky events for sliding sync; omitting extension");
                return None;
            }
        };

        let is_initial = request.pos.is_none();
        let mut max_revision = since_revision;
        let mut rooms: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for delta in deltas {
            // 位点按**全部**返回行推进：初始同步里被剔除的墓碑也必须算进去，
            // 否则下一次增量会把它们再发一遍。
            max_revision = max_revision.max(delta.revision);
            if is_initial && !delta.is_sticky {
                continue;
            }
            rooms.entry(delta.room_id).or_default().push(json!({
                "event_type": delta.event_type,
                "event_id": delta.event_id,
                "is_sticky": delta.is_sticky,
            }));
        }
        if rooms.is_empty() {
            return None;
        }

        let rooms_value =
            Value::Object(rooms.into_iter().map(|(room_id, events)| (room_id, Value::Array(events))).collect());
        let payload = json!({ "pos": max_revision.to_string(), "rooms": rooms_value });

        // 与 presence / receipts / account_data 相同的按连接去重：载荷（含 pos）完全
        // 相同就不再下发，避免扩展非空使 is_idle 失效、客户端忙循环。
        let cache_key = Self::sticky_events_cache_key(user_id, device_id, conn_id);
        let canonical = payload.to_string();
        let changed = is_initial || self.cache.get_raw_shared(&cache_key).await.is_none_or(|prev| prev != canonical);
        if !changed {
            return None;
        }
        self.cache.set_raw(&cache_key, &canonical, STICKY_EXTENSION_CACHE_TTL_SECS).await;
        Some(payload)
    }

    /// 计算扩展作用域：扩展配置 `lists` 命中的 ranges ∪ `rooms` 命名的订阅。
    ///
    /// 两个来源都与本次 `rooms_response` 的键取交集 —— 那是本次请求真正可见
    /// （已物化 / 有成员关系）的房间集合，天然挡住"摸别人房间的置顶"。
    /// 配置里 `lists` 与 `rooms` 都缺省时，作用域就是整份可见集合。
    async fn sticky_scope_rooms(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        request: &SlidingSyncRequest,
        rooms_response: &Value,
        config: Option<&Value>,
    ) -> Result<Vec<String>, sqlx::Error> {
        let visible: HashSet<String> =
            rooms_response.as_object().map(|obj| obj.keys().cloned().collect()).unwrap_or_default();

        let mut scope: HashSet<String> = match config.and_then(|c| c.get("lists")).and_then(Value::as_array) {
            Some(lists) => {
                let mut scoped = HashSet::new();
                for list_key in lists.iter().filter_map(Value::as_str) {
                    let Some(list_data) = request.lists.get(list_key) else {
                        continue;
                    };
                    for range in &list_data.ranges {
                        if range.len() < 2 {
                            continue;
                        }
                        let rooms = self
                            .storage
                            .get_rooms_for_list(SlidingSyncListQuery {
                                user_id,
                                device_id,
                                conn_id,
                                list_key,
                                start: range[0],
                                end: range[1],
                                filters: list_data.filters.as_ref(),
                            })
                            .await?;
                        for room in rooms {
                            if visible.contains(&room.room_id) {
                                scoped.insert(room.room_id);
                            }
                        }
                    }
                }
                scoped
            }
            None => visible.clone(),
        };

        if let Some(rooms) = config.and_then(|c| c.get("rooms")).and_then(Value::as_array) {
            for room_id in rooms.iter().filter_map(Value::as_str) {
                if visible.contains(room_id) {
                    scope.insert(room_id.to_string());
                }
            }
        }

        let mut scope: Vec<String> = scope.into_iter().collect();
        // `ANY($1)` 不关心顺序，但固定顺序便于日志与快照比对。
        scope.sort_unstable();
        Ok(scope)
    }

    /// `sticky_events` 扩展去重缓存的 key（按连接）。
    pub(crate) fn sticky_events_cache_key(user_id: &str, device_id: &str, conn_id: Option<&str>) -> String {
        match conn_id {
            Some(conn_id) => format!("sliding_sync:sticky_events:{user_id}:{device_id}:{conn_id}"),
            None => format!("sliding_sync:sticky_events:{user_id}:{device_id}:"),
        }
    }
}

/// 解析客户端回传的扩展游标。响应里是十进制字符串，也接受 JSON 数字。
fn sticky_pos_from_config(config: Option<&Value>) -> i64 {
    config
        .and_then(|c| c.get("pos"))
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok())))
        .unwrap_or(0)
}
