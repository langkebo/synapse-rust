//! Tuning constants and interval helpers for background maintenance scheduling.

use std::time::Duration;

pub(super) const MIN_DEHYDRATED_DEVICE_CLEANUP_INTERVAL_SECS: u64 = 300;

// --- Tuning constants ---

/// Fallback interval (seconds) for background maintenance task ticks.
///
/// Used only when the configured `server.background_tasks_interval` is zero
/// (e.g. unset or invalid). Default in `ServerConfig` is 60s.
pub(super) const BACKGROUND_TASK_INTERVAL_SECS: u64 = 60;

/// Minimum interval (seconds) between background task executions to prevent
/// tight loops when a task completes quickly.
pub(super) const MIN_BACKGROUND_INTERVAL_SECS: u64 = 10;

/// Capacity of the tokio broadcast channel used for graceful shutdown signaling.
pub(super) const SHUTDOWN_BROADCAST_CAPACITY: usize = 3;

/// Fallback for `ServerConfig::federation_retry_max_count` when config is 0.
pub(super) const FEDERATION_RETRY_MAX_COUNT: u64 = 5;

/// M-3: 缩略图缓存保留天数。缩略图是可再生的派生数据，超过该天数的变体只会
/// 占用磁盘；`cleanup_old_thumbnails` 会同时删除文件与索引行，下次请求时按需重建。
pub(super) const THUMBNAIL_RETENTION_DAYS: u64 = 30;

/// Fallback for `ServerConfig::drain_timeout_secs` when config is 0.
pub(super) const DRAIN_TIMEOUT_SECS: u64 = 30;

/// Fallback for `ServerConfig::megolm_cleanup_interval_secs` when config is 0.
pub(super) const MEGOLM_CLEANUP_INTERVAL_SECS: u64 = 6 * 3600;

/// 服务端 megolm 轮换执行器的**扫描周期**（秒）。
///
/// 与 [`MEGOLM_CLEANUP_INTERVAL_SECS`] 取同一个值纯属工程便利（两者都是"每隔多久看一眼
/// megolm 会话表"），但**语义不同、刻意分成两个常量**：清理删的是过期行，轮换动的是
/// 仍要用的行 —— 合并成一个常量会让二者将来无法分别调节。
///
/// **是否轮换**由 `key_rotation_config` 里的三个阈值决定（`olm_rotation_days` /
/// `megolm_rotation_messages` / 会话自身的 `expires_at`），本常量只决定"多久检查一次"。
pub(super) const MEGOLM_ROTATION_INTERVAL_SECS: u64 = 6 * 3600;

/// Fallback for `ServerConfig::pruning_interval_secs` when config is 0.
pub(super) const PRUNING_INTERVAL_SECS: u64 = 86400;

/// T03 MSC4140: default polling interval (seconds) for the delayed-event
/// dispatcher when `server.delayed_event_dispatch_interval_secs` is unset/zero.
pub(super) const DEFAULT_DELAYED_EVENT_DISPATCH_INTERVAL_SECS: u64 = 5;

/// T03 MSC4140: maximum number of due delayed events processed per dispatch cycle.
pub(super) const DELAYED_EVENT_DISPATCH_BATCH_SIZE: i64 = 100;

pub(super) fn global_maintenance_tasks_enabled() -> bool {
    !matches!(
        std::env::var("SYNAPSE_ENABLE_GLOBAL_MAINTENANCE_TASKS").ok().as_deref(),
        Some("0" | "false" | "FALSE" | "False" | "off" | "OFF" | "Off")
    )
}

pub(super) fn dehydrated_device_cleanup_interval(configured_interval_secs: u64) -> Duration {
    Duration::from_secs(configured_interval_secs.max(MIN_DEHYDRATED_DEVICE_CLEANUP_INTERVAL_SECS))
}
