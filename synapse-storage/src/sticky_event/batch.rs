//! 批量读取生效中的 sticky events（滑同步 `build_rooms_response` 预取用）。

use std::collections::HashMap;

use synapse_common::current_timestamp_millis;

use super::{StickyEvent, StickyEventStorage};

impl StickyEventStorage {
    /// 批量版 [`super::StickyEventStorage::get_all_is_sticky_events`]：一条查询取回
    /// 多个房间的生效置顶，按 `room_id` 分组。
    ///
    /// 去重 / 可见性 / 过期规则与逐房读完全一致：`DISTINCT ON (room_id, event_type)`、
    /// 本人行优先、房级行按 `updated_ts` 取最新、过期行过滤；只是把 `room_id = $1`
    /// 换成 `room_id = ANY($1)`。没有任何生效置顶的房间不出现在返回 map 中
    /// （等价于逐房读返回空 Vec）。
    pub async fn get_all_is_sticky_events_batch(
        &self,
        room_ids: &[String],
        user_id: &str,
    ) -> Result<HashMap<String, Vec<StickyEvent>>, sqlx::Error> {
        if room_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let now = current_timestamp_millis();
        let rows = sqlx::query_as!(
            StickyEvent,
            r"
            SELECT DISTINCT ON (room_id, event_type)
                   room_id, user_id, event_id, event_type, is_sticky,
                   sticky_duration_ms, expires_at, created_ts, updated_ts
            FROM room_sticky_events
            WHERE room_id = ANY($1) AND is_sticky = true
              AND (expires_at IS NULL OR expires_at > $3)
              AND (user_id = $2 OR user_id NOT LIKE '@%')
            ORDER BY room_id, event_type, (user_id = $2) DESC, updated_ts DESC, id DESC
            ",
            room_ids,
            user_id,
            now,
        )
        .fetch_all(&*self.pool)
        .await?;

        let mut by_room: HashMap<String, Vec<StickyEvent>> = HashMap::new();
        for event in rows {
            by_room.entry(event.room_id.clone()).or_default().push(event);
        }
        Ok(by_room)
    }
}
