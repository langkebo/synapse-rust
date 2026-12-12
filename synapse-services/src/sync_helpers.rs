//! Shared response-assembly helpers used by both `/sync` and sliding sync.
//!
//! Event-to-JSON conversion is identical across both code paths (Client format).
//! Federation-format variants live in `sync_service::response` where the extra
//! depth/origin fields are needed.

use serde_json::{json, Value};
use std::collections::HashMap;
use synapse_common::current_timestamp_millis;
use synapse_storage::event::RoomEvent;
use synapse_storage::StateEvent;

use crate::room::messaging::history_visibility::HistoryCut;

/// Convert a [`RoomEvent`] to its Client-format JSON representation.
pub fn room_event_to_json(event: &RoomEvent) -> Value {
    let now = current_timestamp_millis();
    // `saturating_sub` only clamps at the i64 type bounds, so a future
    // `origin_server_ts` (clock skew) would yield a negative age. Matrix's
    // `unsigned.age` represents elapsed time and must be non-negative, so
    // clamp at 0 explicitly.
    let age = now.saturating_sub(event.origin_server_ts).max(0);
    let mut obj = json!({
        "type": event.event_type,
        "content": event.content,
        "sender": event.user_id,
        "origin_server_ts": event.origin_server_ts,
        "event_id": event.event_id,
        "room_id": event.room_id,
        "unsigned": merged_unsigned(event.unsigned.as_ref(), age)
    });
    if let Some(ref state_key) = event.state_key {
        obj["state_key"] = json!(state_key);
    }
    obj
}

/// Convert a [`StateEvent`] to its Client-format JSON representation.
pub fn state_event_to_json(event: &StateEvent) -> Value {
    let now = current_timestamp_millis();
    let age = now.saturating_sub(event.origin_server_ts).max(0);
    let sender = event.user_id.as_deref().unwrap_or(&event.sender);
    let event_type = event.event_type.as_deref().unwrap_or("m.room.message");
    let mut obj = json!({
        "type": event_type,
        "content": event.content,
        "sender": sender,
        "origin_server_ts": event.origin_server_ts,
        "event_id": event.event_id,
        "room_id": event.room_id,
        "unsigned": merged_unsigned(event.unsigned.as_ref(), age)
    });
    if let Some(ref state_key) = event.state_key {
        obj["state_key"] = json!(state_key);
    }
    obj
}

/// Build the client-visible `unsigned` block: the server-computed `age` plus
/// whatever the stored JSONB `unsigned` carried (e.g. the
/// `msc4354_sticky_duration_ttl_ms` sticky TTL written by the `/send` hint).
///
/// `age` is authoritative and always wins over a stale stored value.
pub(crate) fn merged_unsigned(stored: Option<&Value>, age: i64) -> Value {
    let mut map = match stored {
        Some(Value::Object(map)) => map.clone(),
        _ => serde_json::Map::new(),
    };
    map.insert("age".to_string(), json!(age));
    Value::Object(map)
}

/// 存储层给出的时间线顺序。
///
/// 这是 `/sync` 与滑动同步在时间线上**唯一的**真实差异，必须显式化：以前的写法是
/// 两个服务各自 `truncate` + 各自 `reverse`，谁少写一句就漂移。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineOrder {
    /// 按 `stream_ordering` **降序**给出（批量查询、分页查询 `direction=b`）。
    NewestFirst,
    /// 已按 `stream_ordering` **升序**给出（`get_room_events_after_stream_ordering`）。
    OldestFirst,
}

/// 一条协议时间线窗口。
pub struct TimelineWindow {
    /// 事件，**升序**（`stream_ordering` 单调不减），最多 `limit` 条。
    pub events: Vec<RoomEvent>,
    /// 是否因为上限而丢弃了事件（客户端据此决定回翻）。
    pub limited: bool,
}

/// 时间线窗口的**唯一**实现：保留**最新** `limit` 条，升序输出，并给出 `limited`。
///
/// 为什么要有它（ARCH-02）：「取哪 N 条、什么顺序、是否 limited」这三个语义原先在
/// `/sync` 与滑动同步里各写了一遍，结果漂移成 `/sync` 拿**最旧** N 条、滑动同步拿
/// **最新** N 条（由 `tests/integration/sync_path_equivalence_tests.rs` 抓到）。现在
/// 只有这一份实现，两条路径都从这里取。
///
/// `limit == 0` 表示「不返回任何事件」，此时 `limited` 反映「原本是否有事件」——
/// 这是 `/sync` 的既有语义（空窗口 + `limited=true` 让客户端回翻）。
pub fn timeline_window(mut events: Vec<RoomEvent>, limit: usize, incoming: TimelineOrder) -> TimelineWindow {
    let limited = events.len() > limit;
    if limited {
        match incoming {
            // 最新在前 ⇒ 保留前 `limit` 条（即最新的 N 条），再翻成升序。
            TimelineOrder::NewestFirst => {
                events.truncate(limit);
                events.reverse();
            }
            // 已经升序 ⇒ 丢掉最旧的头部，保留尾部 `limit` 条。
            TimelineOrder::OldestFirst => {
                events.drain(..events.len() - limit);
            }
        }
    } else if incoming == TimelineOrder::NewestFirst {
        events.reverse();
    }
    TimelineWindow { events, limited }
}

/// 客户端可消费的 user id 过滤（P2-4 / P4-3）。
///
/// 非合规（"historical"）user id 只允许出现在**事件**里；`device_lists` 这类事件之外的
/// 位置一律剔除。此前 `/sync` 与滑动同步各写了一遍过滤，滑动同步漏掉了这一步 ——
/// 同一次成员变化在两条同步路径上就会表现不一致，所以判据放在共享层。
pub(crate) fn visible_user_ids(users: Vec<String>) -> Vec<String> {
    users.into_iter().filter(|user_id| synapse_common::validation::is_compliant_user_id(user_id)).collect()
}

/// 共享房间 device list 增量的**唯一**读取实现（P4-3）。
///
/// `/sync`（`sync_service::data_fetch`）与滑动同步（`sliding_sync_service::extensions`）
/// 都从这里读：存储层返回的 `changed` 已按共享房间过滤，本函数再套用
/// [`visible_user_ids`] 的合规性判据。两条路径不再各自「读一次、过滤一次」。
pub(crate) async fn changed_device_lists_since(
    device_storage: &dyn synapse_storage::device::DeviceListStoreApi,
    user_id: &str,
    since_stream_id: i64,
) -> Result<Vec<String>, sqlx::Error> {
    let (changed, _) = device_storage.get_device_lists_since_with_shared_rooms(since_stream_id, user_id).await?;
    Ok(visible_user_ids(changed))
}

/// 房间未读数的**唯一**批量实现（RED-04）。
///
/// `/sync`（`sync_service::data_fetch`）与滑动同步（`sliding_sync_service::filters`）
/// 都从这里取。两条路径原先各自维护一份：`/sync` 按「已读游标 + 可见性下限」现算，
/// 滑动同步则读 `sliding_sync_rooms.highlight_count` / `notification_count` 这两个
/// **物化时写下的快照** —— 而它们没有生产写入方，客户端于是永远看到 0。
///
/// `history_cuts` 必须由调用方解析后传入，不能在这里重算：未读数的可见性下限必须与
/// 时间线的截断边界是**同一份**，否则同一次响应里「时间线隐藏的历史」仍会通过计数
/// 漏出去（PRF-04 的越权计数缺口就是这么来的）。
pub(crate) async fn unread_counts_for_rooms(
    reader: &dyn synapse_storage::event::EventReader,
    room_ids: &[String],
    user_id: &str,
    history_cuts: &HashMap<String, HistoryCut>,
) -> Result<HashMap<String, (i64, i64)>, sqlx::Error> {
    let mut result: HashMap<String, (i64, i64)> = room_ids.iter().cloned().map(|room_id| (room_id, (0, 0))).collect();
    if room_ids.is_empty() {
        return Ok(result);
    }

    // 缺项只出现在「用户正在离开」的房间：`Unrestricted`（下限 0）是中性值，
    // 那里仍由已读游标决定。
    let room_floors: Vec<(String, i64)> = room_ids
        .iter()
        .map(|room_id| {
            let cut = history_cuts.get(room_id).copied().unwrap_or(HistoryCut::Unrestricted);
            (room_id.clone(), cut.unread_floor_ts())
        })
        .collect();

    for row in reader.get_unread_counts_batch(&room_floors, user_id).await? {
        result.insert(row.room_id, (row.highlight_count, row.notification_count));
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(stream_ordering: i64) -> RoomEvent {
        RoomEvent {
            event_id: format!("$ev{stream_ordering}:ex.com"),
            room_id: "!room:ex.com".into(),
            user_id: "@alice:ex.com".into(),
            event_type: "m.room.message".into(),
            content: json!({"body": "hello"}),
            state_key: None,
            depth: 5,
            origin_server_ts: 1_700_000_000_000,
            processed_ts: 1_700_000_001_000,
            not_before: 0,
            status: None,
            origin: "ex.com".into(),
            stream_ordering: Some(stream_ordering),
            redacts: None,
            unsigned: None,
        }
    }

    /// 成员过滤：非合规 user id 被剔除，合规项保持原有顺序（事件列表里出现过什么顺序，
    /// `device_lists.changed` 就按什么顺序给，不去重、不排序，避免改变既有响应形态）。
    #[test]
    fn visible_user_ids_drops_non_compliant_and_preserves_order() {
        let users = vec![
            "@bob:ex.com".to_string(),
            "not-a-user".to_string(),
            "@alice:ex.com".to_string(),
            "@x".to_string(),
            "@carol".to_string(),
        ];
        assert_eq!(visible_user_ids(users), vec!["@bob:ex.com".to_string(), "@alice:ex.com".to_string()]);
    }

    /// 事件窗口边界：`limit == len` 恰好不触发 limited；`limit == 0` 返回空窗口但
    /// `limited` 仍反映「原本有事件」；超过上限时保留**最新** N 条并升序。
    #[test]
    fn timeline_window_boundaries_are_exact() {
        let exact = timeline_window(vec![event(3), event(2)], 2, TimelineOrder::NewestFirst);
        assert!(!exact.limited);
        assert_eq!(exact.events.iter().map(|e| e.stream_ordering.unwrap()).collect::<Vec<_>>(), vec![2, 3]);

        let empty = timeline_window(vec![event(1)], 0, TimelineOrder::OldestFirst);
        assert!(empty.limited);
        assert!(empty.events.is_empty());

        let truncated = timeline_window(vec![event(5), event(4), event(3)], 2, TimelineOrder::NewestFirst);
        assert!(truncated.limited);
        assert_eq!(truncated.events.iter().map(|e| e.stream_ordering.unwrap()).collect::<Vec<_>>(), vec![4, 5]);
    }
}
