//! Narrow ports the burn service depends on.
//!
//! The service is deliberately ignorant of `RoomService`, `FriendRoomService`,
//! `MessagingService` and `MediaService`: it only sees the small traits defined
//! here. Production wiring lives in [`super::adapters`], unit tests use inline
//! fakes. Keeping the seam this narrow is what lets the redaction loop be
//! tested without a database.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use synapse_common::config::Config;
use synapse_common::{ApiError, ApiResult};
use synapse_storage::burn_after_read::BurnAfterReadStoreApi;

/// Everything the admission gate needs to know about a room, gathered once so
/// the five conditions can be evaluated as a pure function.
#[derive(Debug, Clone, Default)]
pub struct BurnRoomFacts {
    /// `m.direct` room (`is_direct` flag on the room summary).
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
pub fn evaluate_eligibility(facts: &BurnRoomFacts) -> ApiResult<()> {
    if !facts.is_direct {
        return Err(ApiError::forbidden("burn_after_read_requires_direct_room".to_string()));
    }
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
    /// 回执触发调度失败时的瞬时重试次数（B26，默认 3）。
    pub schedule_max_attempts: u32,
    /// 历史清理每批删除行数（B26，默认 5000）。
    pub purge_batch: i64,
}

impl Default for BurnRolloutConfig {
    fn default() -> Self {
        // 与 `Config::default()` 对齐：`ServerConfig` 派生 `Default` 时该开关为 `false`
        // （配置文件加载时由 serde 的 `default_true` 置为 `true`）。其余字段与
        // `experimental.burn_*` 的默认值一致。
        Self {
            processor_enabled: false,
            enabled: false,
            dry_run: true,
            media_grace_ms: 24 * 60 * 60 * 1_000,
            redaction_batch: 20,
            redacting_stale_ms: 10 * 60 * 1_000,
            media_purge_batch: 50,
            sweep_batch: 500,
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
    ///
    /// `experimental` 字段都是 `Option`，`None` 回落到 [`Self::default()`]；
    /// 这样配置文件与环境变量覆盖（`SYNAPSE__SERVER__ENABLE_BURN_AFTER_READ_PROCESSOR`、
    /// `SYNAPSE__EXPERIMENTAL__BURN_REDACTION_ENABLED` 等）走同一入口。
    pub fn from_config(config: &Config) -> Self {
        let defaults = Self::default();
        let experimental = &config.experimental;
        Self {
            processor_enabled: config.server.enable_burn_after_read_processor,
            enabled: experimental.burn_redaction_enabled.unwrap_or(defaults.enabled),
            dry_run: experimental.burn_redaction_dry_run.unwrap_or(defaults.dry_run),
            media_grace_ms: experimental.burn_media_grace_ms.unwrap_or(defaults.media_grace_ms),
            redaction_batch: experimental.burn_redaction_batch.unwrap_or(defaults.redaction_batch),
            redacting_stale_ms: experimental.burn_redacting_stale_ms.unwrap_or(defaults.redacting_stale_ms),
            media_purge_batch: experimental.burn_media_purge_batch.unwrap_or(defaults.media_purge_batch),
            sweep_batch: experimental.burn_sweep_batch.unwrap_or(defaults.sweep_batch),
            schedule_max_attempts: experimental.burn_schedule_max_attempts.unwrap_or(defaults.schedule_max_attempts),
            purge_batch: experimental.burn_purge_batch.unwrap_or(defaults.purge_batch),
        }
    }
}

/// All collaborators the burn service needs, bundled so the constructor stays
/// readable and tests can swap in a single field.
pub struct BurnServiceDeps {
    /// Durable storage for settings, pending rows, registry, media and jobs.
    pub storage: Arc<dyn BurnAfterReadStoreApi>,
    /// Admission gate source.
    pub eligibility: Arc<dyn BurnEligibilitySource>,
    /// Event reader used by `track` and the redactor.
    pub events: Arc<dyn BurnEventReader>,
    /// Author-identity redactor.
    pub redactor: Arc<dyn BurnRedactor>,
    /// Media cleanup port.
    pub media: Arc<dyn BurnMediaDeleter>,
    /// 阅后即焚灰度配置（处理器开关 + redaction 开关的单一来源）。
    pub config: BurnRolloutConfig,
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

    type Case<'a> = (fn(&mut BurnRoomFacts), &'a str);

    #[test]
    fn rejects_each_missing_condition() {
        let cases: Vec<Case<'_>> = vec![
            (|f| f.is_direct = false, "burn_after_read_requires_direct_room"),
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
