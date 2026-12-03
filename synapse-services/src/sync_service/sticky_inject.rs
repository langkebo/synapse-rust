//! `/sync` 的 MSC4354 `sticky_events` 注入（BE-11 抽出，避免 `response.rs` 继续膨胀）。
//!
//! 与 `GET /rooms/{room_id}/sticky_events` 落到**同一个**
//! `get_all_is_sticky_events(room_id, user_id)`（过期过滤也在该读取内），因此两者集合恒等。
//! 该读取现为「本人行 ∪ 房级行」，新加入的成员也能看到远端置顶（UG-7）。
//! catch-up 走 `room/sticky_catch_up.rs` 的 per-destination 游标 + join 后定向补发（EDU/后台对账），
//! 不改变本处 `/sync` 读取的结论。

use serde_json::json;
use synapse_storage::sticky_event::StickyEventStorage;

/// 把一个房间的置顶事件注入 `room_sync`。
///
/// 读取失败时只记 `warn!` 并跳过该房间 —— 既不再静默丢弃整组置顶事件，
/// 也不让单个房间的 sticky 故障拖垮整次 `/sync`。
pub(super) async fn inject_room_sticky_events(
    room_sync: &mut serde_json::Value,
    storage: &StickyEventStorage,
    room_id: &str,
    user_id: &str,
) {
    match storage.get_all_is_sticky_events(room_id, user_id).await {
        Ok(events) if !events.is_empty() => {
            if let Some(obj) = room_sync.as_object_mut() {
                let sticky_json: Vec<serde_json::Value> = events
                    .iter()
                    .map(|e| {
                        json!({
                            "event_type": e.event_type,
                            "event_id": e.event_id,
                            "is_sticky": e.is_sticky,
                        })
                    })
                    .collect();
                obj.insert("sticky_events".to_string(), json!(sticky_json));
            }
        }
        Ok(_) => {}
        Err(e) => {
            ::tracing::warn!(
                room_id = %room_id,
                error = %e,
                "failed to load sticky events for /sync; omitting sticky_events"
            );
        }
    }
}
