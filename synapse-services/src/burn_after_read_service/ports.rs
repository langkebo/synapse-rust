//! Narrow ports the burn service depends on.
//!
//! The service is deliberately ignorant of `RoomService`, `FriendRoomService`,
//! `MessagingService` and `MediaService`: it only sees the small traits defined
//! here. Production wiring lives in [`super::adapters`], unit tests use inline
//! fakes. Keeping the seam this narrow is what lets the redaction loop be
//! tested without a database.

use async_trait::async_trait;
use serde_json::Value;
use synapse_common::config::Config;
use synapse_common::{ApiError, ApiResult};

/// Everything the admission gate needs to know about a room, gathered once so
/// the five conditions can be evaluated as a pure function.
#[derive(Debug, Clone, Default)]
pub struct BurnRoomFacts {
    /// `m.direct` room (`is_direct` flag on the room summary).
    ///
    /// 方案 A：仅作为兼容信息保留，不参与准入判定；是否为合法目标由
    /// `joined_member_count` / `peer` / `is_private` / `is_mutual_friend` /
    /// `is_encrypted` 共同决定，见 [`evaluate_eligibility`]。
    pub is_direct: bool,
    /// Number of joined members. Must be exactly two.
    pub joined_member_count: i64,
    /// `com.hula.privacy` state event `content.is_private == true`.
    pub is_private: bool,
    /// The single other joined member, when there is exactly one.
    pub peer: Option<String>,
    /// The peer and the requesting user are friends in both directions.
    pub is_mutual_friend: bool,
    /// Room carries `m.room.encryption`.
    pub is_encrypted: bool,
}

/// Enforce the five burn-after-read admission conditions.
///
/// Burn-after-read is only meaningful for a private, encrypted 1:1 room between
/// two mutual friends, where the event's author is the only other party. Any
/// deviation returns `403` with a specific, log-friendly error code rather than
/// silently degrading the deletion promise.
///
/// 方案 A：以「私密 1:1 加密好友房」作为完整准入条件，`is_direct` 仅作为兼容
/// 信息保留、不参与判定（私密房可能没有 `m.direct` 标记）。判定顺序按
/// 成员数 → 唯一 peer → 私密标记 → 互为好友 → 已加密，保证错误码与实际失败
/// 原因一致。
pub fn evaluate_eligibility(facts: &BurnRoomFacts) -> ApiResult<()> {
    if facts.joined_member_count != 2 {
        return Err(ApiError::forbidden("burn_after_read_requires_two_members".to_string()));
    }
    if facts.peer.is_none() {
        return Err(ApiError::forbidden("burn_after_read_requires_unique_peer".to_string()));
    }
    if !facts.is_private {
        return Err(ApiError::forbidden("burn_after_read_requires_private_room".to_string()));
    }
    if !facts.is_mutual_friend {
        return Err(ApiError::forbidden("burn_after_read_requires_mutual_friend".to_string()));
    }
    if !facts.is_encrypted {
        return Err(ApiError::forbidden("burn_after_read_requires_encryption".to_string()));
    }
    Ok(())
}

/// Gathers [`BurnRoomFacts`] for a room/user pair.
#[async_trait]
pub trait BurnEligibilitySource: Send + Sync {
    /// Collect room facts. Implementations must not mutate room state.
    async fn gather(&self, room_id: &str, user_id: &str) -> ApiResult<BurnRoomFacts>;

    /// Whether `user_id` is currently joined to `room_id`.
    ///
    /// B25：到期撤回前以收件人为主体复核准入时，需要区分「房间里只剩收件人
    /// （作者已退房）」与「收件人自己也已退房」。默认返回 `false`，让未实现
    /// 该能力的端口保持 fail-closed。
    async fn is_joined(&self, _room_id: &str, _user_id: &str) -> ApiResult<bool> {
        Ok(false)
    }

    /// Whether `a` and `b` are mutual friends, independently of room membership.
    ///
    /// B25：作者退房后房间里只剩收件人，`peer` 无法再推出作者；此时用好友
    /// 关系本身判断「是否仍然互为好友」。默认 `false`（fail-closed）。
    async fn is_mutual_friend(&self, _a: &str, _b: &str) -> ApiResult<bool> {
        Ok(false)
    }
}

/// Reads a single event so the service can confirm its author and media URLs.
#[async_trait]
pub trait BurnEventReader: Send + Sync {
    /// Return the client-format event JSON, or `None` if it does not exist.
    async fn get_event(&self, room_id: &str, event_id: &str) -> ApiResult<Option<Value>>;
}

/// Redacts an event *as its original author*.
///
/// Redaction must never be performed by a system user or an administrator: the
/// room's event graph has to record the author removing their own message.
#[async_trait]
pub trait BurnRedactor: Send + Sync {
    /// Persist and broadcast an `m.room.redaction` authored by `author_user_id`.
    async fn redact_as_author(&self, room_id: &str, event_id: &str, author_user_id: &str) -> ApiResult<()>;
}

/// Publishes the room-level burn-after-read setting as a standard room state
/// event (`m.room.burn_after_read`, empty state key).
#[async_trait]
pub trait BurnStateEventPublisher: Send + Sync {
    /// Persist and broadcast `m.room.burn_after_read` reflecting the latest
    /// room-level setting.
    async fn publish_burn_state(
        &self,
        room_id: &str,
        user_id: &str,
        enabled: bool,
        burn_after_ms: i64,
    ) -> ApiResult<()>;
}

/// Deletes media that only this burn event referenced.
#[async_trait]
pub trait BurnMediaDeleter: Send + Sync {
    /// Resolve the uploader encoded in the media metadata for `mxc_url`.
    async fn media_uploader(&self, mxc_url: &str) -> ApiResult<Option<String>>;
    /// Delete `mxc_url` if the given uploader owns it and no other event still
    /// references it. Returns whether the media was actually removed.
    async fn delete_media_if_unreferenced(&self, mxc_url: &str, uploader: &str) -> ApiResult<bool>;
}

/// 阅后即焚的**单一**灰度配置。
///
/// 历史上「是否启动后处理器」在 `server.enable_burn_after_read_processor`，
/// 而「真正撤回 / 观察模式 / 媒体宽限期」在 `experimental.burn_*`，两个配置段
/// 各自为政，容易配出「处理器启动但永不做任何事」或「开关写了却没人读」的
/// 组合。这里把两段合并成一个值对象，装配与运行时只认这一份。
#[derive(Debug, Clone)]
pub struct BurnRolloutConfig {
    /// 后处理器是否随主进程启动（`server.enable_burn_after_read_processor`）。
    pub processor_enabled: bool,
    /// Master switch. When `false` the redactor never touches the event graph;
    /// expired events are still audited and enqueued as jobs, so enabling the
    /// switch later never leaves an already-processed event permanently undeleted.
    pub enabled: bool,
    /// Observation mode: log what would be redacted but leave events intact.
    /// Defaults to `true` so enabling the loop is an explicit decision.
    pub dry_run: bool,
    /// Extra grace period before media files are deleted, to let clients finish
    /// downloading an image around the redaction moment.
    pub media_grace_ms: i64,
    /// 每轮 redaction 最多认领的 job 数（B26，默认 20）。
    pub redaction_batch: i64,
    /// 认领后超过该时长仍未完成的 job 视为 worker 崩溃并回收（B26，默认 10 分钟）。
    pub redacting_stale_ms: i64,
    /// 每轮媒体清理最多处理的登记行数（B26，默认 50）。
    pub media_purge_batch: i64,
    /// 每轮到期扫描最多读取的 pending 行数（B26，默认 500）。
    ///
    /// 存储层不再硬编码该批大小；积压时由 5s 周期逐轮推进。
    pub sweep_batch: i64,
    /// 已处理 pending 行的保留期（B26，默认 7 天）。
    pub pending_retention_ms: i64,
    /// 焚毁审计日志的保留期（B26，默认 30 天）。
    pub log_retention_ms: i64,
    /// 终态 `burn_events` 登记行的保留期（B26，默认 30 天）。
    pub event_retention_ms: i64,
    /// 终态 redaction job 的保留期（B26，默认 30 天）。
    pub redaction_job_retention_ms: i64,
    /// 到期扫描间隔（B26，默认 5 秒）。
    pub sweep_interval_secs: u64,
    /// 历史清理间隔（B26，默认 3600 秒）。
    pub purge_interval_secs: u64,
    /// 单次扫描最多连续处理的批数（B26，默认 20）。
    pub sweep_max_rounds: u32,
    /// 媒体删除失败退避的基数（B26，默认 5 秒）。
    pub media_retry_base_ms: i64,
    /// 媒体删除失败退避的上限（B26，默认 10 分钟）。
    pub media_retry_max_ms: i64,
    /// 媒体删除失败退避的指数上限（B26，默认 10）。
    pub media_retry_max_exponent: u32,
    /// 回执触发调度失败时的瞬时重试次数（B26，默认 3）。
    pub schedule_max_attempts: u32,
    /// 历史清理每批删除行数（B26，默认 5000）。
    pub purge_batch: i64,
}

impl Default for BurnRolloutConfig {
    fn default() -> Self {
        // 与 `Config::default()` 对齐：`ServerConfig` 派生 `Default` 时该开关为 `false`
        // （配置文件加载时由 serde 的 `default_true` 置为 `true`）。其余字段与
        // `experimental.burn_*` 的默认值一致；保留期/间隔/退避的默认值取自
        // `super` 模块常量，保持「默认值单一来源」。
        Self {
            processor_enabled: false,
            enabled: false,
            dry_run: true,
            media_grace_ms: 24 * 60 * 60 * 1_000,
            redaction_batch: 20,
            redacting_stale_ms: 10 * 60 * 1_000,
            media_purge_batch: 50,
            sweep_batch: 500,
            pending_retention_ms: super::BURN_PENDING_RETENTION_MS,
            log_retention_ms: super::BURN_LOG_RETENTION_MS,
            event_retention_ms: super::BURN_EVENT_RETENTION_MS,
            redaction_job_retention_ms: super::BURN_REDACTION_JOB_RETENTION_MS,
            sweep_interval_secs: super::BURN_SWEEP_INTERVAL_SECS,
            purge_interval_secs: super::BURN_PURGE_INTERVAL_SECS,
            sweep_max_rounds: super::BURN_SWEEP_MAX_ROUNDS,
            media_retry_base_ms: super::BURN_MEDIA_RETRY_BASE_MS,
            media_retry_max_ms: super::BURN_MEDIA_RETRY_MAX_MS,
            media_retry_max_exponent: super::BURN_MEDIA_RETRY_MAX_EXPONENT,
            schedule_max_attempts: 3,
            purge_batch: 5_000,
        }
    }
}

impl BurnRolloutConfig {
    /// 从完整配置一次性读取阅后即焚灰度参数。
    ///
    /// * `server.enable_burn_after_read_processor` → [`Self::processor_enabled`]
    /// * `experimental.burn_redaction_enabled`（未配置时 `false`）
    /// * `experimental.burn_redaction_dry_run`（未配置时 `true`）
    /// * `experimental.burn_media_grace_ms`（未配置时 24 小时）
    /// * `experimental.burn_redaction_batch` / `burn_redacting_stale_ms` /
    ///   `burn_media_purge_batch` / `burn_sweep_batch` /
    ///   `burn_schedule_max_attempts` / `burn_purge_batch`（批量与重试阈值，见 B26）
    /// * `experimental.burn_*_retention_ms` / `burn_sweep_interval_secs` /
    ///   `burn_purge_interval_secs` / `burn_sweep_max_rounds` /
    ///   `burn_media_retry_*`（保留期、调度间隔与媒体退避，见 B26）
    ///
    /// `experimental` 字段都是 `Option`，`None` 回落到 [`Self::default()`]；
    /// 这样配置文件与环境变量覆盖（`SYNAPSE__SERVER__ENABLE_BURN_AFTER_READ_PROCESSOR`、
    /// `SYNAPSE__EXPERIMENTAL__BURN_REDACTION_ENABLED` 等）走同一入口。
    /// 显式但越界的值也回落默认并告警，避免 0 间隔造成忙循环。
    pub fn from_config(config: &Config) -> Self {
        let defaults = Self::default();
        let experimental = &config.experimental;
        let (media_retry_base_ms, media_retry_max_ms) = retry_bounds(
            experimental.burn_media_retry_base_ms,
            experimental.burn_media_retry_max_ms,
            defaults.media_retry_base_ms,
            defaults.media_retry_max_ms,
        );
        Self {
            processor_enabled: config.server.enable_burn_after_read_processor,
            enabled: experimental.burn_redaction_enabled.unwrap_or(defaults.enabled),
            dry_run: experimental.burn_redaction_dry_run.unwrap_or(defaults.dry_run),
            media_grace_ms: experimental.burn_media_grace_ms.unwrap_or(defaults.media_grace_ms),
            redaction_batch: experimental.burn_redaction_batch.unwrap_or(defaults.redaction_batch),
            redacting_stale_ms: experimental.burn_redacting_stale_ms.unwrap_or(defaults.redacting_stale_ms),
            media_purge_batch: experimental.burn_media_purge_batch.unwrap_or(defaults.media_purge_batch),
            sweep_batch: experimental.burn_sweep_batch.unwrap_or(defaults.sweep_batch),
            pending_retention_ms: retention_or_default(
                experimental.burn_pending_retention_ms,
                defaults.pending_retention_ms,
                "experimental.burn_pending_retention_ms",
            ),
            log_retention_ms: retention_or_default(
                experimental.burn_log_retention_ms,
                defaults.log_retention_ms,
                "experimental.burn_log_retention_ms",
            ),
            event_retention_ms: retention_or_default(
                experimental.burn_event_retention_ms,
                defaults.event_retention_ms,
                "experimental.burn_event_retention_ms",
            ),
            redaction_job_retention_ms: retention_or_default(
                experimental.burn_redaction_job_retention_ms,
                defaults.redaction_job_retention_ms,
                "experimental.burn_redaction_job_retention_ms",
            ),
            sweep_interval_secs: interval_or_default(
                experimental.burn_sweep_interval_secs,
                defaults.sweep_interval_secs,
                "experimental.burn_sweep_interval_secs",
            ),
            purge_interval_secs: interval_or_default(
                experimental.burn_purge_interval_secs,
                defaults.purge_interval_secs,
                "experimental.burn_purge_interval_secs",
            ),
            sweep_max_rounds: rounds_or_default(
                experimental.burn_sweep_max_rounds,
                defaults.sweep_max_rounds,
                "experimental.burn_sweep_max_rounds",
            ),
            media_retry_base_ms,
            media_retry_max_ms,
            media_retry_max_exponent: exponent_or_default(
                experimental.burn_media_retry_max_exponent,
                defaults.media_retry_max_exponent,
                "experimental.burn_media_retry_max_exponent",
            ),
            schedule_max_attempts: experimental.burn_schedule_max_attempts.unwrap_or(defaults.schedule_max_attempts),
            purge_batch: experimental.burn_purge_batch.unwrap_or(defaults.purge_batch),
        }
    }
}

/// 保留期下限：小于 1 分钟视为误配，回落默认并告警。
fn retention_or_default(value: Option<i64>, default: i64, key: &str) -> i64 {
    match value {
        None => default,
        Some(v) if v >= 60_000 => v,
        Some(v) => {
            ::tracing::warn!(key, value = v, default, "焚毁保留期配置过小，回落默认值");
            default
        }
    }
}

/// 调度间隔下限：0 会导致忙循环，回落默认并告警。
fn interval_or_default(value: Option<u64>, default: u64, key: &str) -> u64 {
    match value {
        None => default,
        Some(v) if v >= 1 => v,
        Some(v) => {
            ::tracing::warn!(key, value = v, default, "焚毁调度间隔不能为 0，回落默认值");
            default
        }
    }
}

/// 单次扫描批数上下限：避免 0 轮不做事或过大轮次长时间占用。
fn rounds_or_default(value: Option<u32>, default: u32, key: &str) -> u32 {
    match value {
        None => default,
        Some(v) if (1..=1_000).contains(&v) => v,
        Some(v) => {
            ::tracing::warn!(key, value = v, default, "焚毁扫描批数越界，回落默认值");
            default
        }
    }
}

/// 退避指数上限：`1 << 20` 已接近毫秒级安全范围，超过则回落默认。
fn exponent_or_default(value: Option<u32>, default: u32, key: &str) -> u32 {
    match value {
        None => default,
        Some(v) if v <= 20 => v,
        Some(v) => {
            ::tracing::warn!(key, value = v, default, "媒体退避指数越界，回落默认值");
            default
        }
    }
}

/// 媒体退避区间：基数与上限需同时合法（`1 <= base <= max`），否则双双回落默认。
fn retry_bounds(base: Option<i64>, max: Option<i64>, default_base: i64, default_max: i64) -> (i64, i64) {
    let base = base.unwrap_or(default_base);
    let max = max.unwrap_or(default_max);
    if base >= 1 && base <= max {
        (base, max)
    } else {
        ::tracing::warn!(base, max, default_base, default_max, "媒体退避区间非法（需 1 <= base <= max），回落默认值");
        (default_base, default_max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eligible() -> BurnRoomFacts {
        BurnRoomFacts {
            is_direct: true,
            joined_member_count: 2,
            is_private: true,
            peer: Some("@bob:example.org".to_string()),
            is_mutual_friend: true,
            is_encrypted: true,
        }
    }

    #[test]
    fn accepts_the_full_condition_set() {
        assert!(evaluate_eligibility(&eligible()).is_ok());
    }

    #[test]
    fn accepts_private_room_without_direct_flag() {
        let mut facts = eligible();
        facts.is_direct = false;
        assert!(evaluate_eligibility(&facts).is_ok(), "方案 A：私密 1:1 加密好友房无需 m.direct 标记");
    }

    type Case<'a> = (fn(&mut BurnRoomFacts), &'a str);

    #[test]
    fn rejects_each_missing_condition() {
        let cases: Vec<Case<'_>> = vec![
            (|f| f.joined_member_count = 3, "burn_after_read_requires_two_members"),
            (|f| f.peer = None, "burn_after_read_requires_unique_peer"),
            (|f| f.is_private = false, "burn_after_read_requires_private_room"),
            (|f| f.is_mutual_friend = false, "burn_after_read_requires_mutual_friend"),
            (|f| f.is_encrypted = false, "burn_after_read_requires_encryption"),
        ];

        for (mutate, code) in cases {
            let mut facts = eligible();
            mutate(&mut facts);
            let err = evaluate_eligibility(&facts).expect_err("condition must be enforced");
            assert!(err.to_string().contains(code), "unexpected error: {err}");
        }
    }
}
