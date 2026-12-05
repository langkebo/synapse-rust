//! Room summary stats and queue operations.
//!
//! Extracted from `summary.rs` for file size reduction.

use crate::common::{ApiError, ApiResult};
use crate::storage::room_summary::*;
use tracing::{instrument, warn};

use super::service::RoomSummaryService;

/// Sentinel written to `room_summary_stats.storage_size` when no real measurement
/// exists. `-1` can never be a genuine size, so readers can tell "not measured"
/// apart from a stale-but-plausible number (`0` is also a real empty-room size,
/// so it is not a usable sentinel).
pub(crate) const STORAGE_SIZE_UNMEASURED: i64 = -1;

impl RoomSummaryService {
    /// See [`get_stats`].
    #[instrument(skip(self))]
    pub async fn get_stats(&self, room_id: &str) -> Result<Option<RoomSummaryStats>, ApiError> {
        let stats_res = self.storage.get_stats(room_id).await;

        match stats_res {
            Ok(s) => Ok(s),
            Err(e) => Err(ApiError::internal_with_cause("Failed to get stats", e)),
        }
    }

    /// See [`recalculate_stats`].
    #[instrument(skip(self))]
    pub async fn recalculate_stats(&self, room_id: &str) -> Result<RoomSummaryStats, ApiError> {
        // B.1：四个计数在 SQL 端聚合成一行，避免为统计把整房间事件历史读入内存。
        let stats = match self.event_reader.get_room_stats(room_id).await {
            Ok(s) => s,
            Err(e) => return Err(ApiError::internal_with_cause("Failed to get room stats", e)),
        };

        // BUS-26：`storage_size` 至今没有生产者，此前"保留既有值"会把第一次写下的
        // 陈旧数字永久留在行里，读端无法区分"真实测量"与"很久以前的值"。这里改为写入
        // 显式的"未测量"哨兵（[-1]），而不是继续复制旧值，也不编造一个 `0`。
        // 见 [`RoomSummaryStats::storage_size`](synapse_storage::room_summary::RoomSummaryStats) 的文档。
        let stats_res = self
            .storage
            .update_stats(
                room_id,
                stats.total_events,
                stats.total_state_events,
                stats.total_messages,
                stats.total_media,
                STORAGE_SIZE_UNMEASURED,
            )
            .await;

        match stats_res {
            Ok(s) => Ok(s),
            Err(e) => Err(ApiError::internal_with_cause("Failed to update stats", e)),
        }
    }

    /// See [`queue_update`].
    #[instrument(skip(self))]
    pub async fn queue_update(
        &self,
        room_id: &str,
        event_id: &str,
        event_type: &str,
        state_key: Option<&str>,
    ) -> Result<(), ApiError> {
        let priority = if event_type.starts_with("m.room.") { 10 } else { 0 };

        let result = self.storage.queue_update(room_id, event_id, event_type, state_key, priority).await;

        match result {
            Ok(_) => Ok(()),
            Err(e) => Err(ApiError::internal_with_cause("Failed to queue update", e)),
        }
    }

    /// See [`process_pending_updates`].
    pub async fn process_pending_updates(&self, limit: i64) -> ApiResult<usize> {
        let updates_res = self.storage.get_pending_updates(limit).await;

        let updates = match updates_res {
            Ok(u) => u,
            Err(e) => return Err(ApiError::internal_with_cause("Failed to get pending updates", e)),
        };

        let mut processed = 0;
        for update in updates {
            let process_res: ApiResult<()> = self.process_update(&update).await;
            match process_res {
                Ok(_) => {
                    if let Err(e) = self.storage.mark_update_processed(update.id).await {
                        warn!(error = %e, update_id = update.id, "Failed to mark update processed");
                    }
                    processed += 1;
                }
                Err(e) => {
                    let mark_failed_res = self.storage.mark_update_failed(update.id, &e.to_string()).await;
                    if let Err(err) = mark_failed_res {
                        warn!(error = %err, update_id = update.id, cause = %e, "Failed to mark update failed");
                    }
                }
            }
        }

        Ok(processed)
    }

    async fn process_update(&self, update: &RoomSummaryUpdateQueueItem) -> Result<(), ApiError> {
        let event_res = self.event_reader.get_event(&update.event_id).await;

        let event = match event_res {
            Ok(Some(e)) => e,
            Ok(None) => return Err(ApiError::not_found("Event not found")),
            Err(e) => return Err(ApiError::internal_with_cause("Failed to get event", e)),
        };

        if event.state_key.is_some() {
            self.update_state(
                &update.room_id,
                &event.event_type,
                event.state_key.as_deref().unwrap_or(""),
                Some(&event.event_id),
                event.content.clone(),
            )
            .await?;
        } else {
            let request = UpdateRoomSummaryRequest {
                last_event_id: Some(event.event_id.clone()),
                last_event_ts: Some(event.origin_server_ts),
                last_message_ts: if event.event_type == "m.room.message" { Some(event.origin_server_ts) } else { None },
                ..Default::default()
            };

            let update_res = self.storage.update_summary(&update.room_id, request).await;
            if let Err(e) = update_res {
                return Err(ApiError::internal_with_cause("Failed to update summary", e));
            }
        }

        Ok(())
    }

    /// See [`increment_unread`].
    #[instrument(skip(self))]
    pub async fn increment_unread(&self, room_id: &str, highlight: bool) -> Result<(), ApiError> {
        let result = self.storage.increment_unread_notifications(room_id, highlight).await;

        match result {
            Ok(_) => Ok(()),
            Err(e) => Err(ApiError::internal_with_cause("Failed to increment unread", e)),
        }
    }

    /// See [`clear_unread`].
    #[instrument(skip(self))]
    pub async fn clear_unread(&self, room_id: &str) -> Result<(), ApiError> {
        let result = self.storage.clear_unread_notifications(room_id).await;

        match result {
            Ok(_) => Ok(()),
            Err(e) => Err(ApiError::internal_with_cause("Failed to clear unread", e)),
        }
    }

    /// See [`recalculate_heroes`].
    #[instrument(skip(self))]
    pub async fn recalculate_heroes(&self, room_id: &str) -> Result<Vec<String>, ApiError> {
        let members_res = self.storage.get_hero_candidates(room_id, 5).await;

        let members = match members_res {
            Ok(m) => m,
            Err(e) => return Err(ApiError::internal_with_cause("Failed to get heroes", e)),
        };

        let hero_ids: Vec<String> = members.iter().map(|m| m.user_id.clone()).collect();

        let set_hero_res = self.storage.set_hero_members(room_id, &hero_ids).await;
        if let Err(e) = set_hero_res {
            return Err(ApiError::internal_with_cause("Failed to update hero flags", e));
        }

        let hero_users = match serde_json::to_value(&hero_ids) {
            Ok(v) => v,
            Err(e) => return Err(ApiError::internal_with_cause("Failed to serialize heroes", e)),
        };

        let request = UpdateRoomSummaryRequest { hero_users: Some(hero_users), ..Default::default() };

        let update_res = self.storage.update_summary(room_id, request).await;
        if let Err(e) = update_res {
            return Err(ApiError::internal_with_cause("Failed to update heroes", e));
        }

        Ok(hero_ids)
    }
}
