//! `rendezvous:` —— MSC4388 跨设备 rendezvous 会话的可调参数。
//!
//! 上游 Synapse 把这几项散在 `experimental:` 里（`msc4388_session_ttl`、
//! `msc4388_max_unauthenticated_sessions` ……）。本仓集中到独立的 `rendezvous`
//! 段；**功能开关不在这里**，仍是唯一的一份 `experimental.msc4388_mode`
//! （三态 `off` / `open` / `authenticated`）——两个开关会互相打架，参考
//! `media.url_preview_enabled` 与 `experimental.msc4452_enabled` 那次教训。

use serde::{Deserialize, Serialize};

/// 会话默认存活 2 分钟：与上游默认的 `msc4388_session_ttl: "2m"` 一致，
/// 也足够完成一次二维码握手。
pub const DEFAULT_SESSION_TTL_MS: i64 = 2 * 60 * 1000;

/// MSC4388 允许的会话寿命上限：5 分钟。
pub const MAX_SESSION_TTL_MS: i64 = 5 * 60 * 1000;

/// 单个进程内**未认证**会话的默认上限。
pub const DEFAULT_MAX_UNAUTHENTICATED_SESSIONS: usize = 1000;

/// 单个进程内**全部**会话（含已认证）的默认上限。
pub const DEFAULT_MAX_TOTAL_SESSIONS: usize = 2000;

/// MSC4388 端点的默认限流速率（每 IP、每秒）。
pub const DEFAULT_RATE_LIMIT_PER_SECOND: u32 = 10;

/// MSC4388 端点的默认限流突发量。
pub const DEFAULT_RATE_LIMIT_BURST: u32 = 20;

/// `rendezvous:` 段。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
/// The `RendezvousConfig` struct.
pub struct RendezvousConfig {
    /// 会话存活时长（毫秒）。取值范围见 [`MAX_SESSION_TTL_MS`]。
    #[serde(default = "default_session_ttl_ms")]
    /// `session_ttl_ms` field.
    pub session_ttl_ms: i64,
    /// 未认证会话的进程内上限。
    #[serde(default = "default_max_unauthenticated_sessions")]
    /// `max_unauthenticated_sessions` field.
    pub max_unauthenticated_sessions: usize,
    /// 全部会话（含已认证）的进程内上限。
    #[serde(default = "default_max_total_sessions")]
    /// `max_total_sessions` field.
    pub max_total_sessions: usize,
    /// MSC4388 端点的按 IP 限流。
    #[serde(default)]
    /// `rate_limit` field.
    pub rate_limit: RendezvousRateLimit,
}

impl Default for RendezvousConfig {
    fn default() -> Self {
        Self {
            session_ttl_ms: DEFAULT_SESSION_TTL_MS,
            max_unauthenticated_sessions: DEFAULT_MAX_UNAUTHENTICATED_SESSIONS,
            max_total_sessions: DEFAULT_MAX_TOTAL_SESSIONS,
            rate_limit: RendezvousRateLimit::default(),
        }
    }
}

impl RendezvousConfig {
    /// 启动期校验。数值错误必须在这里失败，而不是等到第一次建会话才暴露：
    /// `session_ttl_ms: 0` 会让二维码会话立刻消失，超过 MSC 的 5 分钟上限则是
    /// 协议外行为，两者都只能从运行时现象反推配置，运维很难回溯。
    ///
    /// 放在本文件而不是 `validation.rs`：那里已经贴着 600 行的文件棘轮上限。
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.session_ttl_ms <= 0 || self.session_ttl_ms > MAX_SESSION_TTL_MS {
            return Err(format!(
                "rendezvous.session_ttl_ms must be in 1..={MAX_SESSION_TTL_MS} (MSC4388 caps a rendezvous session at 5 minutes), got {}",
                self.session_ttl_ms
            ));
        }
        if self.max_unauthenticated_sessions == 0 {
            return Err("rendezvous.max_unauthenticated_sessions must be at least 1".to_string());
        }
        if self.max_total_sessions == 0 {
            return Err("rendezvous.max_total_sessions must be at least 1".to_string());
        }
        if self.max_total_sessions < self.max_unauthenticated_sessions {
            return Err(format!(
                "rendezvous.max_total_sessions ({}) must be >= rendezvous.max_unauthenticated_sessions ({}): \
                 the anonymous sub-cap is counted inside the global ceiling",
                self.max_total_sessions, self.max_unauthenticated_sessions
            ));
        }
        // 关掉限流时不校验桶参数：它们本来就不生效。
        if self.rate_limit.enabled && (self.rate_limit.per_second == 0 || self.rate_limit.burst == 0) {
            return Err(format!(
                "rendezvous.rate_limit.per_second and rendezvous.rate_limit.burst must be at least 1 \
                 (per_second={}, burst={})",
                self.rate_limit.per_second, self.rate_limit.burst
            ));
        }
        Ok(())
    }
}

/// MSC4388 端点的按 IP 令牌桶。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
/// The `RendezvousRateLimit` struct.
pub struct RendezvousRateLimit {
    /// 是否对 MSC4388 端点启用限流。
    #[serde(default = "default_rate_limit_enabled")]
    /// `enabled` field.
    pub enabled: bool,
    /// 每秒补充的令牌数。
    #[serde(default = "default_rate_limit_per_second")]
    /// `per_second` field.
    pub per_second: u32,
    /// 桶容量（允许的突发请求数）。
    #[serde(default = "default_rate_limit_burst")]
    /// `burst` field.
    pub burst: u32,
}

impl Default for RendezvousRateLimit {
    fn default() -> Self {
        Self { enabled: true, per_second: DEFAULT_RATE_LIMIT_PER_SECOND, burst: DEFAULT_RATE_LIMIT_BURST }
    }
}

fn default_session_ttl_ms() -> i64 {
    DEFAULT_SESSION_TTL_MS
}

fn default_max_unauthenticated_sessions() -> usize {
    DEFAULT_MAX_UNAUTHENTICATED_SESSIONS
}

fn default_max_total_sessions() -> usize {
    DEFAULT_MAX_TOTAL_SESSIONS
}

fn default_rate_limit_enabled() -> bool {
    true
}

fn default_rate_limit_per_second() -> u32 {
    DEFAULT_RATE_LIMIT_PER_SECOND
}

fn default_rate_limit_burst() -> u32 {
    DEFAULT_RATE_LIMIT_BURST
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_section_uses_the_documented_defaults() {
        let config: RendezvousConfig = serde_json::from_str("{}").expect("empty section must parse");
        assert_eq!(config, RendezvousConfig::default());
        assert_eq!(config.session_ttl_ms, DEFAULT_SESSION_TTL_MS);
        assert_eq!(config.max_unauthenticated_sessions, DEFAULT_MAX_UNAUTHENTICATED_SESSIONS);
        assert_eq!(config.max_total_sessions, DEFAULT_MAX_TOTAL_SESSIONS);
        assert!(config.rate_limit.enabled);
        assert_eq!(config.rate_limit.per_second, DEFAULT_RATE_LIMIT_PER_SECOND);
        assert_eq!(config.rate_limit.burst, DEFAULT_RATE_LIMIT_BURST);
    }

    #[test]
    fn explicit_values_override_only_the_fields_present() {
        let config: RendezvousConfig =
            serde_json::from_str(r#"{"session_ttl_ms": 300000, "rate_limit": {"per_second": 1, "burst": 5}}"#)
                .expect("partial section must parse");

        assert_eq!(config.session_ttl_ms, MAX_SESSION_TTL_MS);
        // 未写出的字段回落到默认值，而不是 0。
        assert_eq!(config.max_unauthenticated_sessions, DEFAULT_MAX_UNAUTHENTICATED_SESSIONS);
        assert_eq!(config.rate_limit.per_second, 1);
        assert_eq!(config.rate_limit.burst, 5);
        assert!(config.rate_limit.enabled);
    }

    #[test]
    fn unknown_keys_are_rejected_instead_of_silently_dropped() {
        let err = serde_json::from_str::<RendezvousConfig>(r#"{"session_ttl": 120000}"#)
            .expect_err("a misspelt key must fail loudly");
        assert!(err.to_string().contains("unknown field"), "got: {err}");

        let err = serde_json::from_str::<RendezvousConfig>(r#"{"rate_limit": {"bursts": 5}}"}"#)
            .expect_err("a misspelt nested key must fail loudly");
        assert!(err.to_string().contains("unknown field"), "got: {err}");
    }

    // IMP-04：每个数值都要在启动期挡住明显错误，否则错误配置的后果是"二维码会话
    // 立刻过期"或"内存无上限"这类运行时现象，运维很难回溯到配置。
    #[test]
    fn validate_rejects_out_of_range_session_ttl() {
        let mut config = RendezvousConfig { session_ttl_ms: 0, ..RendezvousConfig::default() };
        let err = config.validate().unwrap_err();
        assert!(err.contains("rendezvous.session_ttl_ms"), "{err}");

        config.session_ttl_ms = MAX_SESSION_TTL_MS + 1;
        let err = config.validate().unwrap_err();
        assert!(err.contains("rendezvous.session_ttl_ms"), "{err}");

        config.session_ttl_ms = MAX_SESSION_TTL_MS;
        assert!(config.validate().is_ok(), "5 分钟上限本身是合法值");
    }

    #[test]
    fn validate_rejects_zero_caps_and_inverted_caps() {
        let mut config = RendezvousConfig { max_unauthenticated_sessions: 0, ..RendezvousConfig::default() };
        let err = config.validate().unwrap_err();
        assert!(err.contains("max_unauthenticated_sessions"), "{err}");

        config.max_unauthenticated_sessions = 10;
        config.max_total_sessions = 0;
        let err = config.validate().unwrap_err();
        assert!(err.contains("max_total_sessions"), "{err}");

        // 匿名子上限被算在全局上限之内，反过来配永远达不到。
        config.max_total_sessions = 5;
        let err = config.validate().unwrap_err();
        assert!(err.contains("max_total_sessions"), "{err}");
    }

    #[test]
    fn validate_rejects_zero_rate_limit_only_when_enabled() {
        let mut config = RendezvousConfig::default();
        config.rate_limit.per_second = 0;
        let err = config.validate().unwrap_err();
        assert!(err.contains("rendezvous.rate_limit"), "{err}");

        // 关掉限流时不再校验桶参数：它们本来就不生效。
        config.rate_limit.enabled = false;
        assert!(config.validate().is_ok(), "限流关闭时桶参数无效，不应阻塞启动");
    }
}
