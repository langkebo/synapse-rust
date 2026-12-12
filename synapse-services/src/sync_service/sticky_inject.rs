//! `/sync` 的 MSC4354 `sticky_events` 注入（BE-11 抽出，避免 `response.rs` 继续膨胀）。
//!
//! 与 `GET /rooms/{room_id}/sticky_events` 落到**同一个**
//! `get_all_is_sticky_events(room_id, user_id)`（过期过滤也在该读取内），因此两者集合恒等。
//! 该读取现为「本人行 ∪ 房级行」，新加入的成员也能看到远端置顶（UG-7）。
//! catch-up 走 `room/sticky_catch_up.rs` 的 per-destination 游标 + join 后定向补发（EDU/后台对账），
//! 不改变本处 `/sync` 读取的结论。
//!
//! STICKY-LAZY-01（上游 #20376）补两件事：
//! 1. `lazy_load_members` 下，置顶事件的 **sender** 必须进本房间的懒加载白名单 —— 置顶不骑
//!    timeline，作者不会被「timeline 发送者」那条规则带出来，而 `state` 是整份成员表经白名单
//!    过滤得到的，不放行作者就会把他的成员事件挡掉，客户端只看到置顶、拼不出作者；
//! 2. 每房间置顶条数要有上限（上游把 MSC4354 扩展的 `limit` 做成按房间生效）。

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};
use synapse_storage::sticky_event::StickyEvent;

use super::SyncService;

/// 每个房间下发的置顶条数上限。
///
/// 上游 #20376 把 MSC4354 扩展的 `limit` 做成**按房间**生效（缺省 100、硬上限 100，
/// `MAX_EVENTS_PER_ROOM_IN_SLIDING_SYNC`）。本地 `/sync` 没有该扩展的请求契约，故恒定按
/// 上游缺省 100 截断：配额是房间维度独立的，不是整次响应的共享预算。
pub(super) const MAX_STICKY_EVENTS_PER_ROOM: usize = 100;

/// 一个房间待注入的置顶数据。
pub(super) struct RoomSticky {
    /// 已按 [`MAX_STICKY_EVENTS_PER_ROOM`] 截断，直接写进 `sticky_events`。
    pub events: Vec<StickyEvent>,
    /// STICKY-LAZY-01：置顶事件的 sender，用于放行本房间的懒加载白名单。
    /// 仅 `lazy_load_members` 请求下收集，其余情况为空。
    pub senders: Vec<String>,
}

/// 预取 `room_ids` 内可见的置顶（`include_senders` 时连同 sender 一起取）。
///
/// 范围必须锁定在本次响应要下发的房间：房级行（`user_id NOT LIKE '@%'`）也在可见集合里，
/// 无界预取会退化成「任一对端曾置顶过的每个房间」。
///
/// Fail-open：存储缺失或读取失败都退化为「该房间没有置顶」，不让单个房间的 sticky 故障
/// 拖垮整次 `/sync`。
pub(super) async fn load_for_sync(
    service: &SyncService,
    user_id: &str,
    room_ids: &[String],
    include_senders: bool,
) -> HashMap<String, RoomSticky> {
    let Some(storage) = service.sticky_event_storage.as_ref() else {
        return HashMap::new();
    };
    let rooms = match storage.get_rooms_with_is_sticky_events(room_ids, user_id).await {
        Ok(rooms) => rooms,
        Err(e) => {
            ::tracing::warn!(
                user_id = %user_id,
                error = %e,
                "failed to fetch sticky event rooms; omitting sticky_events (fail-open)"
            );
            return HashMap::new();
        }
    };
    let mut kept: HashMap<String, Vec<StickyEvent>> = HashMap::new();
    for room_id in rooms {
        match storage.get_all_is_sticky_events(&room_id, user_id).await {
            Ok(mut events) if !events.is_empty() => {
                // 按房间截断：上游的 `limit` 是「每个房间最多 N 条」，不是全局配额。
                events.truncate(MAX_STICKY_EVENTS_PER_ROOM);
                kept.insert(room_id, events);
            }
            Ok(_) => {}
            Err(e) => {
                ::tracing::warn!(
                    room_id = %room_id,
                    error = %e,
                    "failed to load sticky events for /sync; omitting sticky_events for this room"
                );
            }
        }
    }
    let mut senders_by_room = if include_senders { sender_user_ids(service, &kept).await } else { HashMap::new() };
    kept.into_iter()
        .map(|(room_id, events)| {
            let senders = senders_by_room.remove(&room_id).unwrap_or_default();
            (room_id, RoomSticky { events, senders })
        })
        .collect()
}

/// 置顶事件的 sender（按房间去重）。
///
/// 一次批量取事件行（`get_events_map`）就够：置顶行只记 `event_id`，sender 只能从事件本身拿。
/// 数量受 [`MAX_STICKY_EVENTS_PER_ROOM`] 约束，且只对请求了 `lazy_load_members` 的同步发生。
async fn sender_user_ids(
    service: &SyncService,
    by_room: &HashMap<String, Vec<StickyEvent>>,
) -> HashMap<String, Vec<String>> {
    let event_ids: Vec<String> = by_room.values().flatten().map(|event| event.event_id.clone()).collect();
    if event_ids.is_empty() {
        return HashMap::new();
    }
    let events = match service.event_reader.get_events_map(&event_ids).await {
        Ok(events) => events,
        Err(e) => {
            ::tracing::warn!(error = %e, "failed to load sticky event bodies; omitting lazy-loaded senders");
            return HashMap::new();
        }
    };
    let mut out = HashMap::new();
    for (room_id, sticky) in by_room {
        let mut seen = HashSet::new();
        let mut senders = Vec::new();
        for sticky_event in sticky {
            // 置顶可能指向本地没有的事件（远端 EDU 先到、或事件已被清理）：没有 sender 可放行。
            let Some(event) = events.get(&sticky_event.event_id) else {
                continue;
            };
            if seen.insert(event.user_id.as_str()) {
                senders.push(event.user_id.clone());
            }
        }
        if !senders.is_empty() {
            out.insert(room_id.clone(), senders);
        }
    }
    out
}

/// 把一个房间的置顶写进 `room_sync.sticky_events`。
pub(super) fn insert_sticky_events(room_sync: &mut Value, events: &[StickyEvent]) {
    let Some(obj) = room_sync.as_object_mut() else {
        return;
    };
    let sticky_json: Vec<Value> = events
        .iter()
        .map(|event| {
            json!({
                "event_type": event.event_type,
                "event_id": event.event_id,
                "is_sticky": event.is_sticky,
            })
        })
        .collect();
    obj.insert("sticky_events".to_string(), json!(sticky_json));
}
