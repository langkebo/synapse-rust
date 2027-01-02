use serde::Deserialize;
#[cfg(test)]
use std::path::PathBuf;

mod loader;
mod loader_mapping;
mod validation;

pub(crate) use loader::loader_support::deserialize_env_string_list;

// ============================================================================
// Sub-module declarations
// ============================================================================

/// AI agent capability/provenance transport settings（`agent:`）。
pub mod agent;
/// 后端专用密钥引用（`auth_secrets:`）。
pub mod auth_secrets;
/// 客户端接入策略（`client_access:`）。
pub mod client_access;
/// Module `database`.
pub mod database;
/// Module `error`.
pub mod error;
/// Module `experimental`.
pub mod experimental;
/// Module `federation`.
pub mod federation;
/// Module `identity`.
pub mod identity;
pub mod key_transparency;
/// Module `logging`.
pub mod logging;
/// Module `smtp`.
pub mod matrix_rtc;
/// Module `password_config`（上游 `password_config.enabled` / `policy`，审计 #9）。
pub mod password_config;
/// Module `performance`.
pub mod performance;
/// Module `policy_server`.
pub mod policy_server;
/// Module `pq_hybrid`.
pub mod pq_hybrid;
/// Module `push`.
pub mod push;
/// Module `rate_limit`.
pub mod rate_limit;
/// Module `rendezvous`.
pub mod rendezvous;
/// Module `retention`.
pub mod retention;
/// Module `sealed_sender`.
pub mod sealed_sender;
/// Module `search`.
pub mod search;
/// Module `security`.
pub mod security;
/// Module `self_destruct`：MSC2228 自毁事件（IMP-01）的服务器侧上限。
pub mod self_destruct;
/// Module `server`.
pub mod server;
/// Module `sms`.
pub mod sms;
/// Module `smtp`.
///
/// 必须是 `pub mod`：根 crate 的 `src/common/config/mod.rs` 以
/// `pub use synapse_common::config::smtp::*;` 整体重导出本模块（与 `sms` / `voip`
/// 等同级模块一致）。此前这里是私有 `mod smtp;`，只导出 `SmtpConfig` 类型 ——
/// 这个不一致长期没暴露，是因为 `src/bin/admin_totp.rs` 原先不引用 `synapse_rust::`，
/// root crate 的 lib 从未因它被编译；该 bin 加上启动期 guard（CODE-01b）后才触发。
pub mod smtp;
/// Module `task_scheduler`.
pub mod task_scheduler;
/// Module `translate`.
pub mod translate;
/// Module `voip`.
pub mod voip;
/// Module `worker`.
pub mod worker;

// ============================================================================
// Re-exports for backward compatibility
// ============================================================================

/// AI agent capability/provenance transport config type.
pub use agent::AgentConfig;
/// 后端专用密钥引用配置类型。
pub use auth_secrets::{AuthSecretsConfig, PasswordPepperConfig, SecretKeyEntry, SecretRef, SecretRingConfig};
/// 客户端接入策略配置类型。
pub use client_access::{
    AttestationPlatformMode, AttestationVerifierMode, ClientAccessConfig, ClientAccessMode, MtlsMode,
};
/// Re-exported item.
pub use database::{CircuitBreakerConfig, DatabaseConfig, RedisConfig};
/// Re-exported item.
pub use error::ConfigError;
/// Re-exported item.
pub use experimental::{ExperimentalConfig, Msc4388Mode};
/// Re-exported item.
pub use federation::{FederationConfig, FederationRateLimitConfig, TrustedKeyServer};
/// Re-exported item.
pub use identity::IdentityConfig;
pub use key_transparency::KeyTransparencyConfig;
/// Re-exported item.
pub use logging::LoggingConfig;
/// Re-exported item.
pub use matrix_rtc::{MatrixRtcConfig, RtcTransport};
/// 上游兼容的本地密码开关与策略。
pub use password_config::{PasswordConfig, PasswordPolicyConfig};
/// Re-exported item.
pub use performance::PerformanceConfig;
/// Re-exported item.
pub use policy_server::PolicyServerConfig;
/// Re-exported item.
pub use pq_hybrid::PqHybridConfig;
/// Re-exported item.
pub use push::{ApnsConfig, FcmConfig, PushConfig, WebPushConfig};
/// Re-exported item.
pub use rate_limit::{RateLimitConfig, RateLimitEndpointRule, RateLimitMatchType, RateLimitRule, SyncRateLimitConfig};
/// Re-export of `rendezvous` config types.
pub use rendezvous::{RendezvousConfig, RendezvousRateLimit};
/// Re-exported item.
pub use retention::{ArchiveBackend, ArchiveConfig, RetentionConfig, S3ArchiveConfig, S3ServerSideEncryption};
/// Re-exported item.
pub use sealed_sender::SealedSenderConfig;
/// Re-exported item.
pub use search::{PostgresFtsConfig, PostgresFtsWeights, SearchConfig};
/// Re-exported item.
pub use security::{AdminRegistrationConfig, CorsConfig, SecurityConfig};
/// Re-export of `self_destruct` config types.
pub use self_destruct::SelfDestructConfig;
/// Re-exported item.
pub use server::ServerConfig;
/// Re-exported item.
pub use sms::SmsConfig;
/// Re-exported item.
pub use smtp::SmtpConfig;
/// Re-exported item.
pub use task_scheduler::{TaskSchedulerConfig, DEFAULT_MAX_CONCURRENT_TASKS};
/// Re-exported item.
pub use translate::TranslateConfig;
/// Re-exported item.
pub use voip::{UrlPreviewConfig, VoipConfig};
/// Re-exported item.
pub use worker::{InstanceLocationConfig, ReplicationConfig, ReplicationHttpConfig, StreamWriters, WorkerConfig};

// Re-export helper functions used in tests and serde defaults
/// Re-exported item.
pub use security::{
    default_admin_mfa_allowed_drift_steps, default_admin_rbac_enabled, default_allowed_headers,
    default_allowed_methods, default_cors_max_age, default_ui_auth_session_timeout,
};
/// Re-exported item.
pub use server::default_dehydrated_device_cleanup_interval_secs;

/// Main configuration class for the Matrix Homeserver, containing all configuration sub-items.
/// Loaded via environment variables or configuration file.
///
/// `deny_unknown_fields` 使未知顶层配置键在加载时直接报错，而非被 serde
/// 静默丢弃，避免运维配置了不存在的字段（如历史遗留的 `registration:`、
/// `identity_server_url:`、`app_service:`）却误以为生效（审查 #11）。
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
/// Represents Config.
pub struct Config {
    /// Server configuration
    pub server: ServerConfig,
    /// Database configuration
    pub database: DatabaseConfig,
    /// Redis configuration
    pub redis: RedisConfig,
    /// Logging configuration
    pub logging: LoggingConfig,
    /// Federation configuration
    pub federation: FederationConfig,
    /// Security configuration
    pub security: SecurityConfig,
    /// 上游兼容的本地密码开关与策略（`password_config:`）
    #[serde(default)]
    pub password_config: PasswordConfig,
    /// 客户端接入策略（默认 `matrix_open`，不改变现有行为）。
    #[serde(default)]
    pub client_access: ClientAccessConfig,
    /// 后端专用密钥引用（`env:`/`file:`；默认不配置时沿用现有行为）。
    #[serde(default)]
    pub auth_secrets: AuthSecretsConfig,
    /// Search configuration
    pub search: SearchConfig,
    /// Rate limiting configuration
    #[serde(default)]
    /// `rate_limit` field.
    pub rate_limit: RateLimitConfig,
    /// MSC4388 rendezvous session configuration
    #[serde(default)]
    /// `rendezvous` field.
    pub rendezvous: RendezvousConfig,
    /// Admin registration configuration
    #[serde(default)]
    /// `admin_registration` field.
    pub admin_registration: AdminRegistrationConfig,
    /// Worker node configuration
    #[serde(default)]
    /// `worker` field.
    pub worker: WorkerConfig,
    /// CORS configuration
    #[serde(default)]
    /// `cors` field.
    pub cors: CorsConfig,
    /// SMTP email configuration
    #[serde(default)]
    /// `smtp` field.
    pub smtp: SmtpConfig,
    /// SMS provider configuration
    #[serde(default)]
    /// `sms` field.
    pub sms: SmsConfig,
    /// VoIP/TURN configuration
    #[serde(default)]
    /// `voip` field.
    pub voip: VoipConfig,
    /// MatrixRTC / LiveKit SFU transports.
    ///
    /// 与 `voip` **互不依赖**：两者分别供给 `/_matrix/client/v1/rtc/transports`
    /// 的 livekit 与 ice-server 两类 transport（计划 §5.2.7.0 的 I-1/I-2/I-3）。
    #[serde(default)]
    pub matrix_rtc: MatrixRtcConfig,
    /// Push notification configuration
    #[serde(default)]
    /// `push` field.
    pub push: PushConfig,
    /// URL preview configuration
    #[serde(default)]
    /// `url_preview` field.
    pub url_preview: UrlPreviewConfig,
    /// Media configuration — only the keys that change behaviour. Upstream keeps
    /// `url_preview_enabled` under `media_store` (and later `media`); P2-2 accepts
    /// the `media` spelling so an upstream homeserver.yaml does not fail to boot.
    #[serde(default)]
    /// `media` field.
    pub media: MediaConfig,
    /// Message retention policy configuration
    #[serde(default)]
    /// `retention` field.
    pub retention: RetentionConfig,
    /// MSC2228 self-destructing event policy (IMP-01).
    #[serde(default)]
    /// `self_destruct` field.
    pub self_destruct: SelfDestructConfig,
    /// MSC4284 — Policy server configuration for room/user/content moderation.
    #[serde(default)]
    /// `policy_server` field.
    pub policy_server: PolicyServerConfig,
    /// OpenTelemetry configuration
    #[serde(default)]
    /// `telemetry` field.
    pub telemetry: crate::telemetry_config::OpenTelemetryConfig,
    /// Prometheus configuration
    #[serde(default)]
    /// `prometheus` field.
    pub prometheus: crate::telemetry_config::PrometheusConfig,
    /// Performance optimization configuration
    #[serde(default)]
    /// `performance` field.
    pub performance: PerformanceConfig,
    /// 后台任务调度器配置（上游 `task_scheduler.max_concurrent_tasks`，默认 5）
    #[serde(default)]
    /// `task_scheduler` field.
    pub task_scheduler: TaskSchedulerConfig,
    /// 实验性功能配置
    #[serde(default)]
    /// `experimental` field.
    pub experimental: ExperimentalConfig,
    /// Identity Server 配置
    #[serde(default)]
    /// `identity` field.
    pub identity: IdentityConfig,
    /// Translation service configuration
    #[serde(default)]
    /// `translate` field.
    pub translate: TranslateConfig,
    /// Content Scanner configuration (MSC3806)
    #[serde(default)]
    /// `content_scanner` field.
    pub content_scanner: super::content_scanner::ContentScannerConfig,
    /// How long after an `m.room.message` was sent a **local** user may still
    /// redact it (Synapse `redaction_allowed_period`). Accepts a Synapse duration
    /// string (`7d`, `1h`, `30m`, `90s`, `2w`) or an integer number of
    /// milliseconds. Redacting an older `m.room.message` returns `403
    /// M_FORBIDDEN`. `None` (the default) disables the limit.
    #[serde(default, deserialize_with = "deserialize_optional_duration_ms")]
    /// `redaction_allowed_period` field.
    pub redaction_allowed_period: Option<i64>,
    /// 第三方事件准入规则（`third_party_rules`）。为空时准入钩子关闭。
    #[serde(default)]
    /// `third_party_rules` field.
    pub third_party_rules: ThirdPartyRulesConfig,
    /// Key Transparency 透明日志（默认关闭）。
    #[serde(default)]
    /// `key_transparency` field.
    pub key_transparency: KeyTransparencyConfig,
    /// PQ hybrid device key routes（默认关闭）.
    #[serde(default)]
    pub pq_hybrid: PqHybridConfig,
    /// Sealed sender delivery routes（默认关闭）.
    #[serde(default)]
    pub sealed_sender: SealedSenderConfig,
    /// AI agent capability/provenance routes（默认关闭）.
    #[serde(default)]
    pub agent: AgentConfig,
}

/// `media:` section — the upstream-compatible switchboard for media behaviour.
///
/// Only the upstream media keys that actually change what this server does are
/// modelled: `url_preview_enabled` (`m.preview_url` capability + the
/// `/_matrix/media/v3/preview_url` 403 gate) and `remote_thumbnail_max_bytes`
/// (the ceiling for thumbnails we proxy from other homeservers). Everything else
/// in upstream's `media_store:` / `media:` sections is deployment detail
/// (storage providers, thumbnailing) that has no counterpart here.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
/// Represents MediaConfig.
pub struct MediaConfig {
    /// Upstream `media.url_preview_enabled`. `None` falls back to the legacy
    /// `experimental.msc4452_enabled` switch (see [`Config::url_preview_enabled`]).
    pub url_preview_enabled: Option<bool>,
    /// Hard ceiling (bytes) for a thumbnail fetched from a remote homeserver on
    /// a local client's behalf. Without it a semi-trusted peer could answer a
    /// thumbnail request with an unbounded body and have us buffer it.
    pub remote_thumbnail_max_bytes: u64,
}

impl Default for MediaConfig {
    fn default() -> Self {
        Self { url_preview_enabled: None, remote_thumbnail_max_bytes: default_remote_thumbnail_max_bytes() }
    }
}

/// 10 MiB. Thumbnails are capped by the peer as well, so anything larger than
/// this is a misconfigured server or an amplification attempt.
fn default_remote_thumbnail_max_bytes() -> u64 {
    10 * 1024 * 1024
}

/// Deserialize an optional duration expressed either as a Synapse duration
/// string (`7d`) or as a plain integer number of milliseconds.
fn deserialize_optional_duration_ms<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error as _;

    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    match value {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Number(number)) => number.as_i64().map(Some).ok_or_else(|| {
            D::Error::custom("redaction_allowed_period must be an integer number of milliseconds or a duration string")
        }),
        Some(serde_json::Value::String(text)) => parse_duration_ms(&text)
            .map(Some)
            .ok_or_else(|| D::Error::custom(format!("invalid redaction_allowed_period duration: {text:?}"))),
        Some(_) => Err(D::Error::custom(
            "redaction_allowed_period must be a duration string or an integer number of milliseconds",
        )),
    }
}

/// Parse a Synapse-style duration (`7d`, `1h`, `30m`, `90s`, `2w`) into
/// milliseconds. A value with no recognised suffix is treated as milliseconds,
/// matching Synapse's `parse_duration`.
fn parse_duration_ms(value: &str) -> Option<i64> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }

    let (digits, factor) = match value.as_bytes().last().copied() {
        Some(b's') => (&value[..value.len() - 1], 1_000_i64),
        Some(b'm') => (&value[..value.len() - 1], 60_000_i64),
        Some(b'h') => (&value[..value.len() - 1], 3_600_000_i64),
        Some(b'd') => (&value[..value.len() - 1], 86_400_000_i64),
        Some(b'w') => (&value[..value.len() - 1], 604_800_000_i64),
        _ => (value, 1_i64),
    };

    digits.trim().parse::<i64>().ok().map(|n| n.saturating_mul(factor))
}

impl Config {
    /// Databases the url.
    pub fn database_url(&self) -> String {
        format!(
            "postgres://{}:{}@{}:{}/{}",
            self.database.username, self.database.password, self.database.host, self.database.port, self.database.name
        )
    }

    /// Rediss the url.
    pub fn redis_url(&self) -> String {
        self.redis.connection_url()
    }

    /// Whether URL previews are enabled — the **single** source for both the
    /// `m.preview_url` capability bit and the `/_matrix/media/v3/preview_url`
    /// 403 gate (P2-2: capability and endpoint must not disagree).
    ///
    /// Priority: `media.url_preview_enabled` (upstream spelling) wins when set;
    /// otherwise the legacy `experimental.msc4452_enabled`. A real disagreement
    /// is reported once by [`Config::validate`].
    pub fn url_preview_enabled(&self) -> bool {
        self.media.url_preview_enabled.unwrap_or(self.experimental.msc4452_enabled)
    }

    /// Canonical access-token lifetime in seconds.
    ///
    /// `homeserver.yaml` historically exposes two settings that both look like
    /// they control this:
    ///   - `server.expire_access_token_lifetime` (Synapse-style, e.g. 86400)
    ///   - `security.expiry_time` (legacy short name, default 3600)
    ///
    /// Only `security.expiry_time` was actually wired into `AuthService`,
    /// causing tokens to expire in 1 hour even when operators configured
    /// 24 hours via the more obvious server-level field. This helper picks
    /// a single value with the priority:
    ///
    ///   1. `server.expire_access_token_lifetime` if it has been explicitly
    ///      set to something other than the legacy default of 3600.
    ///   2. `security.expiry_time` otherwise.
    ///   3. 3600 as a final fallback.
    pub fn access_token_lifetime_seconds(&self) -> i64 {
        let server_lifetime = self.server.expire_access_token_lifetime;
        let security_lifetime = self.security.expiry_time;
        if server_lifetime > 0 && server_lifetime != 3600 {
            if security_lifetime > 0 && security_lifetime != 3600 && security_lifetime != server_lifetime {
                tracing::warn!(
                    "Both server.expire_access_token_lifetime ({}) and security.expiry_time ({}) are set and differ. \
                     Using server.expire_access_token_lifetime as the canonical value.",
                    server_lifetime,
                    security_lifetime,
                );
            }
            server_lifetime
        } else if security_lifetime > 0 {
            security_lifetime
        } else {
            3600
        }
    }

    /// Canonical refresh-token lifetime in seconds.
    ///
    /// 历史上 refresh token 生命周期存在三处配置、默认值互相矛盾：
    ///   - `server.refresh_token_lifetime`（7 天，死字段，从未被消费）
    ///   - `server.refresh_token_ttl_secs`（30 天，仅喂给 RefreshTokenService）
    ///   - `security.refresh_token_expiry`（7 天，实际生效于 AuthService）
    ///
    /// 现已删除前两个冗余字段，`security.refresh_token_expiry` 成为单一权威
    /// 来源；为 0 时回退到 `DEFAULT_REFRESH_TOKEN_EXPIRY_SECS`（7 天）。
    pub fn refresh_token_lifetime_seconds(&self) -> i64 {
        if self.security.refresh_token_expiry > 0 {
            self.security.refresh_token_expiry
        } else {
            crate::DEFAULT_REFRESH_TOKEN_EXPIRY_SECS
        }
    }
}

#[cfg(test)]
mod tests;

/// 第三方事件准入规则配置（`third_party_rules`）。
///
/// 对应上游 Synapse `third_party_rules` 模块的 `check_event_allowed` 回调：事件在
/// 落库之前先咨询已注册的规则，规则可拒绝该事件（对外表现为 `403
/// M_FORBIDDEN`），也可返回改写后的 content（上游 `(True, dict)` 语义）。本仓
/// 以配置驱动的内置规则承载该回调——规则在服务装配时注册进 `ModuleService` 的
/// 规则注册表，随后被事件写路径上的准入踏板（`consult_event_admission`）咨询，
/// 客户端与联邦入站流量一并覆盖。
///
/// `rules` 为空（默认）即关闭：准入踏板走 `has_event_rules()` 快路径，不读取
/// 房间状态。
///
/// # 配置示例
/// ```yaml
/// third_party_rules:
///   rules:
///     - name: "block_redactions"
///       blocked_event_types:
///         - "m.room.redaction"
///     - name: "annotate_messages"
///       modification:
///         event_types:
///           - "m.room.message"
///         content:
///           msgtype: "m.notice"
///           body: "[rewritten by policy]"
/// ```
#[derive(Debug, Clone, Deserialize)]
/// Represents ThirdPartyRulesConfig.
pub struct ThirdPartyRulesConfig {
    /// 事件准入规则列表；为空（默认）即关闭准入钩子。
    #[serde(default)]
    /// `rules` field.
    pub rules: Vec<ThirdPartyRuleConfig>,
    /// 单条规则的**调用超时**（毫秒，默认 [`DEFAULT_THIRD_PARTY_RULE_TIMEOUT_MS`]）。
    ///
    /// 超时按 **fail-closed** 处理：视为规则拒绝，事件不落库（与规则返回 `Err`
    /// 同语义，对齐上游 v1.49.0 #11033 的 fail-closed 取向）。
    ///
    /// 为什么需要它：在这之前规则没有任何自己的时限，一条挂起的规则会吃掉
    /// **整个请求预算**（生产上限是 `request_timeout_middleware` 的 30s，长轮询更久），
    /// 客户端最后拿到的是与规则无关的 `408 M_REQUEST_TIMEOUT`；对入站联邦 `/send`
    /// 而言，来源服务器还会带着同一事件反复重试，每次再占满一个请求槽。
    #[serde(default = "default_third_party_rule_timeout_ms")]
    /// `rule_timeout_ms` field.
    pub rule_timeout_ms: u64,
}

/// 第三方规则调用的默认超时（毫秒）。
///
/// 取 2s：本地规则（配置即注册的进程内回调）远快于此，而 2s 已经足够短到
/// 不会让一条挂起的规则拖垮请求；需要更长判定的部署可显式调大。
pub const DEFAULT_THIRD_PARTY_RULE_TIMEOUT_MS: u64 = 2_000;

fn default_third_party_rule_timeout_ms() -> u64 {
    DEFAULT_THIRD_PARTY_RULE_TIMEOUT_MS
}

impl Default for ThirdPartyRulesConfig {
    fn default() -> Self {
        Self { rules: Vec::new(), rule_timeout_ms: DEFAULT_THIRD_PARTY_RULE_TIMEOUT_MS }
    }
}

/// 单条第三方事件准入规则。
#[derive(Debug, Clone, Deserialize)]
/// Represents ThirdPartyRuleConfig.
pub struct ThirdPartyRuleConfig {
    /// 规则名称，用于日志与 `third_party_rule_results` 执行记录。
    /// `name` field.
    pub name: String,
    /// 被该规则拒绝的事件类型（精确匹配，如 `m.room.redaction`）。
    #[serde(default)]
    /// `blocked_event_types` field.
    pub blocked_event_types: Vec<String>,
    /// 可选的内容改写；缺省（`None`）时该规则只做拒绝判定。
    #[serde(default)]
    /// `modification` field.
    pub modification: Option<ThirdPartyRuleModification>,
}

/// 一条内容改写指令：命中 `event_types` 的事件，其 content 被**整体替换**为
/// `content`，对齐上游 `check_event_allowed` 返回 `(True, dict)` 的改写语义。
///
/// 改写只对本地事件生效——联邦入站 PDU 的字节已由来源服务器签名与哈希，改写
/// 无法被其签名兑现，故仅拒绝被采纳（见 `consult_event_admission` 的
/// `allow_modification`）。
#[derive(Debug, Clone, Deserialize)]
/// Represents ThirdPartyRuleModification.
pub struct ThirdPartyRuleModification {
    /// 触发改写的事件类型（精确匹配，如 `m.room.message`）。
    /// `event_types` field.
    pub event_types: Vec<String>,
    /// 改写后的完整 content。
    /// `content` field.
    pub content: serde_json::Value,
}

// ============================================================================
// 测试期环境变量读写（唯一允许出现 set_var/remove_var unsafe 的地方）
// ============================================================================
//
// Rust 2024 起 `std::env::set_var` / `remove_var` 是 unsafe：环境是进程级共享
// 状态，多线程并发读写即 UB。`ci_test_scope_tests::every_db_test_binary_registers_the_exit_drain`
// 把 `synapse-common/src` 里允许出现的非注释 `unsafe` 钉死在**本文件**，因此需要
// env 的测试一律经这里，而不是各自写一份 unsafe。
#[cfg(test)]
pub(crate) mod test_env {
    /// 设置环境变量。
    ///
    /// 调用者须保证同一进程内没有别的线程并发读写**同一个**键（测试各自用独立
    /// 键名，或串行执行）。
    pub(crate) fn set(key: &str, value: &str) {
        // SAFETY: 见函数文档 —— 键名不与并发测试共享。
        unsafe { std::env::set_var(key, value) };
    }

    /// 删除环境变量。安全性约定同 [`set`]。
    pub(crate) fn remove(key: &str) {
        // SAFETY: 见 [`set`]。
        unsafe { std::env::remove_var(key) };
    }
}
