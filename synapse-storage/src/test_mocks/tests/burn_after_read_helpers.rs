//! `InMemoryBurnAfterReadStore` 的纯逻辑辅助函数。
//!
//! 行为与原先内联在 trait 实现里的代码完全一致；抽出来只为把
//! `burn_after_read.rs` 控制在 file-size 棘轮（≤600 行）以内。

#![cfg(feature = "burn-after-read")]

use crate::burn_after_read::{
    BurnEventRegistryRow, BurnLogRow, BurnMediaRow, BurnPendingRow, BurnRedactionJobRow, BurnSettingsRow, BurnStatsRow,
};
use std::collections::HashMap;

/// 与 PG 实现同口径的统计归约：
/// 先按 `room_id` 取「最新一行」（`updated_ts DESC NULLS LAST, created_ts DESC`），
/// 否则同一房间里每个成员各有一行时会把 `rooms_enabled` 放大（B8）。
pub(super) fn user_stats(
    user_id: &str,
    pending: &[BurnPendingRow],
    logs: &[BurnLogRow],
    settings: &HashMap<(String, String), BurnSettingsRow>,
) -> BurnStatsRow {
    let rank = |row: &BurnSettingsRow| (row.updated_ts.is_some(), row.updated_ts.unwrap_or(i64::MIN), row.created_ts);
    let mut latest_by_room: HashMap<&str, &BurnSettingsRow> = HashMap::new();
    for ((uid, room_id), row) in settings.iter().filter(|((uid, _), _)| uid == user_id) {
        if latest_by_room.get(room_id.as_str()).is_none_or(|current| rank(current) < rank(row)) {
            latest_by_room.insert(room_id.as_str(), row);
        }
    }
    BurnStatsRow {
        total_burned: logs.iter().filter(|l| l.user_id == user_id).count() as i64,
        total_pending: pending.iter().filter(|p| p.user_id == user_id && !p.is_processed).count() as i64,
        rooms_enabled: latest_by_room.values().filter(|row| row.is_enabled).count() as i64,
    }
}

/// 从登记表里挑出一次 `purge_burn_events` 要删除的事件。
pub(super) fn purge_event_victims(
    registry: &HashMap<String, BurnEventRegistryRow>,
    media: &[BurnMediaRow],
    cutoff_ts: i64,
    limit: i64,
) -> Vec<String> {
    let keep = |s: &str| matches!(s, "sent" | "redacted" | "media_purged" | "media_purge_failed" | "cancelled");
    registry
        .values()
        .filter(|row| row.created_at < cutoff_ts && keep(&row.state))
        .filter(|row| row.state != "redacted" || !media.iter().any(|m| m.event_id == row.event_id))
        .take(limit as usize)
        .map(|row| row.event_id.clone())
        .collect()
}

/// 选出一次 `purge_redaction_jobs` 要删除的 job id（保留仍处于 `redacted` 的事件）。
pub(super) fn purge_job_ids_to_remove(
    registry: &HashMap<String, BurnEventRegistryRow>,
    jobs: &[BurnRedactionJobRow],
    cutoff_ts: i64,
    limit: i64,
) -> Vec<i64> {
    jobs.iter()
        .filter(|job| {
            let terminal = matches!(job.state.as_str(), "done" | "failed");
            let still_awaiting_media = registry.get(&job.event_id).is_some_and(|row| row.state == "redacted");
            terminal && job.created_at < cutoff_ts && !still_awaiting_media
        })
        .take(limit as usize)
        .map(|job| job.id)
        .collect()
}

/// 列出宽限期已过、且登记表已 `redacted` 的媒体清理事件。
pub(super) fn media_purge_due(
    jobs: &[BurnRedactionJobRow],
    registry: &HashMap<String, BurnEventRegistryRow>,
    grace_ms: i64,
    now_ms: i64,
    limit: i64,
    exclude: &[String],
) -> Vec<String> {
    jobs.iter()
        .filter(|job| {
            let redacted = registry.get(&job.event_id).is_some_and(|row| row.state == "redacted");
            matches!(job.state.as_str(), "done" | "failed")
                && redacted
                && job.created_at + grace_ms <= now_ms
                && !exclude.contains(&job.event_id)
        })
        .take(limit as usize)
        .map(|job| job.event_id.clone())
        .collect()
}
