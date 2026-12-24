//! Burn-after-read time registry.
//!
//! Split by responsibility:
//! - [`settings`]: room switch and per-user default (the *configuration* half)
//! - [`consume`]: per-reader pending/processed rows and scheduling
//! - [`sweep`]: background expiry sweep, purge, and failure bookkeeping

use std::sync::Arc;
use synapse_common::current_timestamp_millis;
use synapse_common::ApiError;
use synapse_common::ApiResult;
use synapse_storage::burn_after_read::{BurnAfterReadStoreApi, BurnRedactionJobRow, BurnRedactionJobSpec};
use tokio::sync::RwLock;

mod adapters;
mod consume;
mod media;
mod pipeline;
mod ports;
mod redact;
mod settings;
mod sweep;
mod track;

// 准入适配器依赖好友关系（`FriendRoomService`），仅 `friends` feature 下编译。
#[cfg(feature = "friends")]
pub use adapters::RoomEligibilitySource;
// B3：未启用 `friends` 时用显式拒绝端口，保证缺端口也是 fail-closed。
#[cfg(not(feature = "friends"))]
pub use adapters::DenyAllEligibility;
pub use adapters::{RoomEventReader, RoomMediaDeleter, RoomRedactor, RoomStateEventPublisher};
pub use pipeline::BurnRedactionPipeline;
pub use ports::BurnStateEventPublisher;
pub use ports::{evaluate_eligibility, BurnEligibilitySource, BurnRolloutConfig, BurnRoomFacts};
pub use track::BurnMediaInput;

/// Burn delay used when neither the request nor the reader's stored default
/// specifies one.
pub const DEFAULT_BURN_AFTER_MS: i64 = 60_000;

/// Smallest accepted burn delay (1 second). Zero/negative delays would make a
/// message disappear before the client can even render it.
pub const MIN_BURN_AFTER_MS: i64 = 1_000;

/// Largest accepted burn delay (7 days). Bounds an absurd client value from
/// pinning a pending row effectively forever.
/// 30 分钟。产品口径：可选 1 / 5 / 30 分钟，不接受更长的存续期。
pub const MAX_BURN_AFTER_MS: i64 = 30 * 60 * 1_000;

/// How long a processed pending row stays visible to `/burn/pending` so an
/// offline client can still learn that the message burned.
pub const BURN_PENDING_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1_000;

/// How long burn audit-log rows are kept.
pub const BURN_LOG_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1_000;

/// How long terminal `burn_events` registry rows are kept after their burn.
///
/// B14: `burn_events` / `burn_redaction_jobs` used to grow forever because only
/// pending rows and the audit log had retention. Terminal rows are now purged
/// on the same 30-day window as the audit log.
pub const BURN_EVENT_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1_000;

/// How long finished / failed redaction jobs are kept.
pub const BURN_REDACTION_JOB_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1_000;

/// How often the processor purges expired history (one hour).
///
/// 默认值；运行时可被 `experimental.burn_purge_interval_secs` 覆盖（B26）。
pub(crate) const BURN_PURGE_INTERVAL_SECS: u64 = 3_600;

/// Tick of the expiry/redaction/media pipeline (5 seconds).
///
/// 默认值；运行时可被 `experimental.burn_sweep_interval_secs` 覆盖（B26）。
pub(crate) const BURN_SWEEP_INTERVAL_SECS: u64 = 5;

/// 单次到期扫描最多连续处理的批数（默认）。
///
/// 积压时在同一个 tick 内连续取批追赶；上限避免单次扫描长时间占用。
/// 运行时可被 `experimental.burn_sweep_max_rounds` 覆盖（B26）。
pub(crate) const BURN_SWEEP_MAX_ROUNDS: u32 = 20;

/// 媒体清理失败后的指数退避基数（毫秒）。
///
/// 与 storage 侧 sweep 行退避口径一致：失败一次后至少等 5s 再重试，避免
/// 「每 5s tick 撞一次同一个坏文件」把日志和对象存储打满。
/// 运行时可被 `experimental.burn_media_retry_base_ms` 覆盖（B26）。
pub(crate) const BURN_MEDIA_RETRY_BASE_MS: i64 = 5_000;

/// 媒体清理失败后的最大退避间隔（10 分钟）。
///
/// 运行时可被 `experimental.burn_media_retry_max_ms` 覆盖（B26）。
pub(crate) const BURN_MEDIA_RETRY_MAX_MS: i64 = 600_000;

/// 退避指数上限，避免 `1 << exponent` 溢出。
///
/// 运行时可被 `experimental.burn_media_retry_max_exponent` 覆盖（B26）。
pub(crate) const BURN_MEDIA_RETRY_MAX_EXPONENT: u32 = 10;

/// 单个事件的媒体清理退避状态。
///
/// 只保存在进程内存里：媒体清理失败不影响登记行的正确性，重启后从
/// `burn_redaction_jobs` 的 `done`/`failed` 行重新扫描即可，因此不需要
/// （也按约束不允许）新增数据库列。
#[derive(Debug, Clone, Copy)]
struct MediaRetryState {
    /// 连续失败次数（成功后清零）。
    attempts: u32,
    /// 最早允许再次尝试的时间戳（毫秒）。
    next_attempt_ts: i64,
}

/// Whether `burn_after_ms` is within the accepted range.
fn is_valid_burn_after_ms(ms: i64) -> bool {
    (MIN_BURN_AFTER_MS..=MAX_BURN_AFTER_MS).contains(&ms)
}

/// Reject an out-of-range burn delay with `M_BAD_JSON`/400 instead of silently
/// storing it.
pub fn validate_burn_after_ms(ms: i64) -> ApiResult<()> {
    if is_valid_burn_after_ms(ms) {
        return Ok(());
    }

    Err(synapse_common::ApiError::bad_request(format!(
        "burn_after_ms must be between {MIN_BURN_AFTER_MS} and {MAX_BURN_AFTER_MS}"
    )))
}

/// Fall back to [`DEFAULT_BURN_AFTER_MS`] when a *stored* value is out of range
/// (legacy rows written before validation existed). Request-supplied values are
/// rejected via [`validate_burn_after_ms`] instead.
fn sanitize_stored_burn_after_ms(ms: i64) -> i64 {
    if is_valid_burn_after_ms(ms) {
        ms
    } else {
        DEFAULT_BURN_AFTER_MS
    }
}

/// The `BurnSettings` struct.
#[derive(Debug, Clone)]
pub struct BurnSettings {
    /// The `is_enabled` field.
    pub is_enabled: bool,
    /// The `burn_after_ms` field.
    pub burn_after_ms: i64,
}

/// The `BurnEvent` struct.
#[derive(Debug, Clone)]
pub struct BurnEvent {
    /// The `id` field.
    pub id: i64,
    /// The `event_id` field.
    pub event_id: String,
    /// The `room_id` field.
    pub room_id: String,
    /// The `user_id` field.
    pub user_id: String,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `delete_ts` field.
    pub delete_ts: i64,
    /// Whether the sweep has already marked this row processed. Processed rows
    /// are still returned for [`BURN_PENDING_RETENTION_MS`] so offline clients
    /// can learn about burns that completed while they were away.
    pub is_processed: bool,
    /// Whether repeated sweep failures parked this row as a dead letter.
    pub is_dead_letter: bool,
    /// 焚毁登记表终态；读 pending 时由登记表批量填充，登记行缺失时为 `None`。
    /// `cancelled` 表示 sweep 因房间失格放弃了撤回（B30）：客户端必须立即清理
    /// 本地副本，而不是等 `delete_ts`——服务端不会再删除这条消息。
    pub state: Option<String>,
}

/// 管理端可见的媒体清理死信行（B40）。
///
/// 旧实现只返回 `event_id`，运维无法判断死信属于哪个会话、何时登记，
/// 重放时只能盲选前 N 条。这里补上 `room_id`、`user_id` 与 `created_at`，
/// 保持「登记时间升序」的原始顺序，便于按会话/发送者定位。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BurnMediaDeadLetter {
    /// 焚毁事件 id。
    pub event_id: String,
    /// 事件所属房间 id。
    pub room_id: String,
    /// 事件发送者 user_id。
    pub user_id: String,
    /// 焚毁登记时间（毫秒时间戳）。
    pub created_at: i64,
}

/// The `BurnStats` struct.
#[derive(Debug, Clone, Default)]
pub struct BurnStats {
    /// The `total_burned` field.
    pub total_burned: i64,
    /// The `total_pending` field.
    pub total_pending: i64,
    /// The `rooms_enabled` field.
    pub rooms_enabled: i64,
}

struct BurnProcessorState {
    is_running: bool,
}

/// The `BurnAfterReadService` struct.
///
/// ## Semantics
///
/// * The **switch** (`is_enabled` / `burn_after_ms`) is **room-level** (D17):
///   the newest settings row of any member applies to the whole room, so every
///   member observes the same state.
/// * The **timers** (`burn_after_read_pending`) stay per reader: each reader's
///   copy disappears independently, and only that reader can mark/cancel it.
///
/// ## Deletion semantics (v2)
///
/// The **timers** remain per reader, but for an eligible room (private,
/// encrypted, exactly two mutual friends) both members are the only parties
/// that can see the message, so expiry triggers a real redaction: the event is
/// removed from the shared event graph **as its original author** once a
/// reader's deadline passes. Redacting as the author — never as a system or
/// admin user — keeps the room's event graph honest.
///
/// The redaction loop is **off by default** ([`BurnRolloutConfig`]): until
/// `experimental.burn_redaction_enabled = true` the sweep only records the burn
/// (pending row + audit log) and each reader's client performs the local
/// deletion.
pub struct BurnAfterReadService {
    storage: Arc<dyn BurnAfterReadStoreApi>,
    processor_state: Arc<RwLock<BurnProcessorState>>,
    /// 1:1 私密好友准入来源（B0-3）。单测用 [`Self::new`] 构造时为 `None`，
    /// 生产由 [`super::wiring`] 注入，见 [`Self::with_eligibility`]。
    eligibility: Option<Arc<dyn ports::BurnEligibilitySource>>,
    /// 事件读取端口（B2 `track`）：校验被登记事件确实存在且作者是调用者。
    /// 单测构造时为 `None`，生产由装配注入，见 [`Self::with_event_reader`]。
    event_reader: Option<Arc<dyn ports::BurnEventReader>>,
    /// 到期 redaction 端口（B3）。单测构造为 `None`，生产装配注入，
    /// 见 [`Self::with_redactor`]。
    redactor: Option<Arc<dyn ports::BurnRedactor>>,
    /// 媒体清理端口（B4）：redaction 宽限期结束后删除不再被引用的媒体。
    /// 单测构造为 `None`，生产装配注入，见 [`Self::with_media_deleter`]。
    media_deleter: Option<Arc<dyn ports::BurnMediaDeleter>>,
    /// 房间级开关状态事件发布端口（`m.room.burn_after_read`）。单测构造为
    /// `None`，生产装配注入，见 [`Self::with_state_publisher`]。
    state_publisher: Option<Arc<dyn ports::BurnStateEventPublisher>>,
    /// 阅后即焚灰度配置（处理器开关 + redaction 开关）。默认关闭 redaction，
    /// 避免单测与未显式开启的环境改动事件图。
    rollout_config: ports::BurnRolloutConfig,
    /// 媒体清理失败的进程内退避表（event_id → 退避状态）。
    ///
    /// 没有它时失败事件每个 5s tick 都被重新取到：既打满失败日志，也会
    /// 因为 `list_media_purge_due` 按 `created_at` 排序而长期霸占 `LIMIT`
    /// 头部，饿死后面本来能清成功的事件。
    media_retry: std::sync::Mutex<std::collections::HashMap<String, MediaRetryState>>,
}

impl BurnAfterReadService {
    /// See [`new`].
    pub fn new(storage: Arc<dyn BurnAfterReadStoreApi>) -> Self {
        Self {
            storage,
            processor_state: Arc::new(RwLock::new(BurnProcessorState { is_running: false })),
            eligibility: None,
            event_reader: None,
            redactor: None,
            media_deleter: None,
            state_publisher: None,
            rollout_config: ports::BurnRolloutConfig::default(),
            media_retry: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// 注入 1:1 私密好友准入端口（生产装配使用）。
    pub fn with_eligibility(mut self, eligibility: Arc<dyn ports::BurnEligibilitySource>) -> Self {
        self.eligibility = Some(eligibility);
        self
    }

    /// 注入事件读取端口（生产装配使用，`track` 校验事件作者）。
    pub fn with_event_reader(mut self, event_reader: Arc<dyn ports::BurnEventReader>) -> Self {
        self.event_reader = Some(event_reader);
        self
    }

    /// 注入到期 redaction 端口（生产装配使用）。
    pub fn with_redactor(mut self, redactor: Arc<dyn ports::BurnRedactor>) -> Self {
        self.redactor = Some(redactor);
        self
    }

    /// 注入阅后即焚灰度配置（生产装配使用，默认关闭 redaction）。
    pub fn with_rollout_config(mut self, rollout_config: ports::BurnRolloutConfig) -> Self {
        self.rollout_config = rollout_config;
        self
    }

    /// 只读访问灰度配置，供装配层门控后处理器启动。
    pub fn rollout_config(&self) -> &ports::BurnRolloutConfig {
        &self.rollout_config
    }

    /// 注入媒体清理端口（生产装配使用）。
    pub fn with_media_deleter(mut self, media_deleter: Arc<dyn ports::BurnMediaDeleter>) -> Self {
        self.media_deleter = Some(media_deleter);
        self
    }

    /// 注入房间级开关状态事件发布端口（生产装配使用）。
    pub fn with_state_publisher(mut self, state_publisher: Arc<dyn ports::BurnStateEventPublisher>) -> Self {
        self.state_publisher = Some(state_publisher);
        self
    }

    /// 校验 `room_id` 满足「恰好两名成员 + 唯一 peer + 私密 + 互为好友 + 已加密」才允许阅后即焚（B0-3、方案 A）。
    ///
    /// 五条判定见 [`evaluate_eligibility`]。未注入端口属于装配错误，必须
    /// **fail-closed**（B11）：返回内部错误而不是放行，生产装配一定会注入端口。
    pub async fn ensure_burn_eligible(&self, room_id: &str, user_id: &str) -> ApiResult<()> {
        let Some(source) = self.eligibility.as_ref() else {
            tracing::error!(room_id, user_id, "阅后即焚准入端口未接线，拒绝请求（fail-closed）");
            return Err(ApiError::internal("burn_after_read_eligibility_not_wired"));
        };

        let facts = source.gather(room_id, user_id).await?;
        evaluate_eligibility(&facts)
    }

    /// 后台任务复核准入（B15）：房间是否**仍然**满足五条件。
    ///
    /// 与 [`Self::ensure_burn_eligible`] 的唯一差别是把「确定失格」折叠成
    /// `Ok(false)`，让 sweep / redaction 能据此取消任务；装配缺失、数据库
    /// 故障等瞬时错误仍以 `Err` 上抛，调用方保留下轮重试，避免把临时故障
    /// 误判为房间失格而永久取消焚毁。
    pub(crate) async fn burn_room_still_eligible(&self, room_id: &str, user_id: &str) -> ApiResult<bool> {
        match self.ensure_burn_eligible(room_id, user_id).await {
            Ok(()) => Ok(true),
            Err(e) if e.http_status().as_u16() == 403 => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// 到期撤回前的准入复核（B25）：以**收件人**为主体，并允许原作者已退房。
    ///
    /// 旧的复核用 `job.sender`（作者）当主体：作者一退房，房间只剩一个
    /// joined 成员，`evaluate_eligibility` 必然判定失格并永久取消任务，收件人
    /// 的副本因此永不清理。这里改为：
    /// * 收件人必须仍在房间且房间仍为私密、加密、1:1；
    /// * 作者仍在房间时，照旧要求双向好友；
    /// * 作者已退房（`peer == None` 且只剩收件人）时，用好友关系本身判断，
    ///   不再要求作者仍在房间；
    /// * 有第三人加入（`peer` 存在但不是作者）时取消，避免误删他人可见消息。
    pub(crate) async fn burn_redaction_still_allowed(
        &self,
        room_id: &str,
        reader: &str,
        author: &str,
    ) -> ApiResult<bool> {
        let Some(source) = self.eligibility.as_ref() else {
            tracing::error!(room_id, reader, "阅后即焚准入端口未接线，撤回前复核失败（fail-closed）");
            return Err(ApiError::internal("burn_after_read_eligibility_not_wired"));
        };

        if !source.is_joined(room_id, reader).await? {
            return Ok(false);
        }

        let facts = match source.gather(room_id, reader).await {
            Ok(facts) => facts,
            // `gather` 用 403 表达「确定失格」；只有瞬时错误才需要上抛重试。
            Err(e) if e.http_status().as_u16() == 403 => return Ok(false),
            Err(e) => return Err(e),
        };
        if !facts.is_private || !facts.is_encrypted {
            return Ok(false);
        }

        match facts.peer.as_deref() {
            Some(peer) if peer == author => Ok(facts.joined_member_count == 2 && facts.is_mutual_friend),
            Some(_) => Ok(false),
            None => Ok(facts.joined_member_count == 1 && source.is_mutual_friend(reader, author).await?),
        }
    }
}

#[cfg(test)]
mod tests;
