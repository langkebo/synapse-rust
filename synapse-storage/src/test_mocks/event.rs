use super::*;
use sqlx::PgPool;

/// In-memory event store mirroring [`crate::event::EventStorage`].
#[derive(Clone)]
pub struct InMemoryEventStore {
    events: Arc<RwLock<HashMap<String, crate::event::RoomEvent>>>, // event_id → event
    // reason: 内存 fake 的状态容器：`Arc<RwLock<…>>` 的嵌套（复合键 HashMap / Vec 队列）就是该状态本身的形状，没有再抽类型别名的价值
    #[allow(clippy::type_complexity)]
    txn_dedup: Arc<RwLock<HashMap<(String, String, String), String>>>, // (user, room, txn) → event_id
    pool: Arc<PgPool>, // lazy pool for trait compat (never connected)
}

impl Default for InMemoryEventStore {
    fn default() -> Self {
        Self::new()
    }
}

/// 过滤出满足 `keep` 的状态事件，按 `state_key` 只留 `origin_server_ts` 最新的一条，
/// 转成 [`crate::event::StateEvent`] 并按时间倒序返回。
///
/// `get_state_events_by_type` / `get_state_events_at_or_before` 的固有方法与 trait 实现
/// 共四处逐行相同、只差一个过滤谓词，故收敛到此处。
fn latest_state_events(
    events: &HashMap<String, crate::event::RoomEvent>,
    keep: impl Fn(&crate::event::RoomEvent) -> bool,
) -> Vec<crate::event::StateEvent> {
    let mut by_state_key: HashMap<&str, &crate::event::RoomEvent> = HashMap::new();
    for event in events.values() {
        if !keep(event) {
            continue;
        }
        let Some(key) = event.state_key.as_deref() else {
            continue;
        };
        by_state_key
            .entry(key)
            .and_modify(|prev| {
                if event.origin_server_ts > prev.origin_server_ts {
                    *prev = event;
                }
            })
            .or_insert(event);
    }
    let mut results: Vec<crate::event::StateEvent> = by_state_key.into_values().map(to_state_event).collect();
    results.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
    results
}

/// 内存事件 → [`crate::event::StateEvent`]。
///
/// 这段 20 行结构体字面量此前在 7 处逐字重复（只差 clone / move），收敛到一处，
/// 避免新增字段时漏改。mock 场景下多一次 clone 的代价可忽略。
fn to_state_event(e: &crate::event::RoomEvent) -> crate::event::StateEvent {
    crate::event::StateEvent {
        event_id: e.event_id.clone(),
        room_id: e.room_id.clone(),
        sender: e.user_id.clone(),
        event_type: Some(e.event_type.clone()),
        content: e.content.clone(),
        state_key: e.state_key.clone(),
        unsigned: None,
        is_redacted: Some(false),
        origin_server_ts: e.origin_server_ts,
        depth: Some(e.depth),
        processed_ts: Some(e.processed_ts),
        not_before: Some(e.not_before),
        status: e.status.clone(),
        origin: Some(e.origin.clone()),
        user_id: Some(e.user_id.clone()),
        stream_ordering: e.stream_ordering,
        prev_events: None,
        auth_events: None,
        signatures: None,
        hashes: None,
    }
}

mod inherent;
mod reader_batches;
mod reader_impl;
mod writer_impl;

#[cfg(test)]
mod tests;
