use std::collections::HashMap;

/// `get_room_events_batch_since` 的实现体。
///
/// `EventReader` 是 trait，Rust 不允许对同一 type 写多个 `impl Trait for T`
/// 块，所以只能把方法**体**外置到本模块，impl 中仅保留读锁与委托。
pub(super) fn room_events_batch_since(
    events: &HashMap<String, crate::event::RoomEvent>,
    room_ids: &[String],
    since: crate::event::SinceFilter,
    limit_per_room: i64,
) -> HashMap<String, Vec<crate::event::RoomEvent>> {
    let mut result: HashMap<String, Vec<crate::event::RoomEvent>> =
        room_ids.iter().map(|id| (id.clone(), Vec::new())).collect();
    for event in events.values() {
        match since {
            crate::event::SinceFilter::OriginServerTs(ts) => {
                if event.origin_server_ts <= ts {
                    continue;
                }
            }
            crate::event::SinceFilter::StreamOrdering(so) => {
                if event.stream_ordering.unwrap_or(0) <= so {
                    continue;
                }
            }
        }
        if let Some(bucket) = result.get_mut(&event.room_id) {
            if bucket.len() < limit_per_room as usize {
                bucket.push(event.clone());
            }
        }
    }
    match since {
        crate::event::SinceFilter::OriginServerTs(_) => {
            for bucket in result.values_mut() {
                bucket.sort_by_key(|e| e.origin_server_ts);
            }
        }
        crate::event::SinceFilter::StreamOrdering(_) => {
            for bucket in result.values_mut() {
                bucket.sort_by_key(|e| e.stream_ordering.unwrap_or(0));
            }
        }
    }
    result
}

/// `get_unread_counts_batch` 的实现体（内存 mock 恒为 0 未读）。
pub(super) fn unread_counts_batch(room_floors: &[(String, i64)]) -> Vec<crate::room::RoomUnreadCounts> {
    room_floors
        .iter()
        .map(|(room_id, _)| crate::room::RoomUnreadCounts {
            room_id: room_id.clone(),
            highlight_count: 0,
            notification_count: 0,
        })
        .collect()
}
