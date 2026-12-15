//! Rate-limit config file types and hot-reload manager (see `RateLimitConfigManager`).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use thiserror::Error;
use tokio::fs;

#[derive(Debug, Error)]
/// Errors emitted by rate-limit config loading and validation.
pub enum RateLimitConfigError {
    #[error("Failed to read config file: {0}")]
    /// `ReadError` variant.
    ReadError(#[source] std::io::Error),
    #[error("Failed to parse config file: {0}")]
    /// `ParseError` variant.
    ParseError(#[source] serde_norway::Error),
    #[error("Config validation error: {0}")]
    /// `ValidationError` variant.
    ValidationError(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
/// Token-bucket rule: sustained refill rate + peak burst capacity.
///
/// `deny_unknown_fields`: a misspelled key (e.g. `per_sec` for `per_second`)
/// must be a hard error. Silently dropping it removes a limit while the
/// operator believes it is enforced.
pub struct RateLimitRule {
    #[serde(default = "default_per_second")]
    /// Sustained refill rate (tokens per second).
    pub per_second: u32,
    #[serde(default = "default_burst_size")]
    /// Maximum tokens in the bucket (peak burst capacity).
    pub burst_size: u32,
}

fn default_per_second() -> u32 {
    10
}

fn default_burst_size() -> u32 {
    20
}

impl Default for RateLimitRule {
    fn default() -> Self {
        Self { per_second: default_per_second(), burst_size: default_burst_size() }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "lowercase")]
/// How an endpoint path is compared to a rule's `path` field.
pub enum RateLimitMatchType {
    #[default]
    /// `Exact` variant.
    Exact,
    /// `Prefix` variant.
    Prefix,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// Per-path rate-limit override.
///
/// `deny_unknown_fields`: see [`RateLimitRule`].
pub struct RateLimitEndpointRule {
    /// Endpoint path pattern.
    pub path: String,
    #[serde(default)]
    /// How `path` is matched: `exact` or `prefix`.
    pub match_type: RateLimitMatchType,
    /// Token-bucket rule applied to this endpoint.
    pub rule: RateLimitRule,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "lowercase")]
/// Which token-bucket implementation to use.
pub enum RateLimitBackend {
    /// Automatically use Redis when available, fall back to in-memory otherwise.
    #[default]
    /// `Auto` variant.
    Auto,
    /// Always use Redis; fail loudly if Redis is not available.
    Redis,
    /// Always use in-memory token bucket (single-worker mode only).
    Local,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// Top-level YAML config for rate limiting.
///
/// `deny_unknown_fields`: this file is the **live** rate-limit config (it
/// replaces the `rate_limit:` section of `homeserver.yaml`), so a misspelled
/// key must fail loudly instead of silently dropping a limit.
pub struct RateLimitConfigFile {
    #[serde(default = "default_enabled")]
    /// Global on/off switch for rate limiting.
    pub enabled: bool,
    /// Rate-limit token-bucket backend: "auto" (default), "redis", or "local".
    ///
    /// - `auto`: use Redis when available, fall back to in-memory.
    /// - `redis`: require Redis; log an error and refuse requests if Redis is down.
    /// - `local`: always use in-memory (single-worker deployments only).
    #[serde(default)]
    pub backend: RateLimitBackend,
    #[serde(default)]
    /// Default rate-limit rule applied to any endpoint not matched by `endpoints`.
    pub default: RateLimitRule,
    #[serde(default)]
    /// Per-path overrides; first match wins.
    pub endpoints: Vec<RateLimitEndpointRule>,
    #[serde(default = "default_ip_header_priority")]
    /// Ordered list of HTTP headers to consult when resolving the client IP.
    pub ip_header_priority: Vec<String>,
    #[serde(default = "default_include_headers")]
    /// Whether to emit rate-limit headers (`X-RateLimit-*`) on responses.
    pub include_headers: bool,
    #[serde(default)]
    /// Paths that bypass rate limiting entirely (exact match).
    pub exempt_paths: Vec<String>,
    #[serde(default)]
    /// Path prefixes that bypass rate limiting.
    pub exempt_path_prefixes: Vec<String>,
    #[serde(default)]
    /// Map of alias → canonical endpoint path (so aliased paths can match `endpoints` rules).
    pub endpoint_aliases: HashMap<String, String>,
    #[serde(default)]
    /// If `true`, allow requests when the backend is unavailable. Default `false` (fail closed).
    pub fail_open_on_error: bool,
    #[serde(default)]
    /// `/sync`-specific rate-limit overrides (initial + incremental bursts).
    pub sync: SyncRateLimitConfigFile,
    #[serde(default = "default_config_reload_interval")]
    /// How often to hot-reload the YAML config file from disk.
    pub reload_interval_seconds: u64,
    /// CIDR strings for trusted reverse proxies (e.g. "10.0.0.0/8", "127.0.0.1/32").
    /// X-Forwarded-For / X-Real-IP / Forwarded headers are only trusted when the
    /// direct TCP peer address matches one of these networks.
    #[serde(default, deserialize_with = "crate::config::deserialize_env_string_list")]
    /// `trusted_proxies` field.
    pub trusted_proxies: Vec<String>,
    /// Whether to trust forwarded headers at all. When false (default), the peer
    /// address is always used regardless of the trusted_proxies list.
    #[serde(default = "default_trust_forwarded")]
    /// `trust_forwarded` field.
    pub trust_forwarded: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
/// `/sync`-specific rate-limit overrides (initial + incremental bursts).
///
/// `deny_unknown_fields`: a misspelled key here silently disables the only
/// limiter `/sync` has (the route is exempt from the generic IP limiter), so
/// strictness matters more than usual.
pub struct SyncRateLimitConfigFile {
    #[serde(default)]
    /// Enables `/sync` rate limiting.
    pub enabled: bool,
    #[serde(default)]
    /// Token-bucket for the very first `/sync` after login (warming up).
    pub initial: RateLimitRule,
    #[serde(default)]
    /// Token-bucket for subsequent incremental `/sync` calls.
    pub incremental: RateLimitRule,
}

fn default_enabled() -> bool {
    true
}

fn default_include_headers() -> bool {
    true
}

fn default_trust_forwarded() -> bool {
    false
}

fn default_ip_header_priority() -> Vec<String> {
    vec!["x-forwarded-for".to_string(), "x-real-ip".to_string(), "forwarded".to_string()]
}

/// Default hot-reload interval (seconds) for the rate-limit config file.
///
/// Exposed so callers constructing a fallback [`RateLimitConfigFile`] from the
/// runtime `homeserver.yaml` view (which has no such field) can reuse the same
/// default as serde.
pub fn default_config_reload_interval() -> u64 {
    30
}

impl Default for RateLimitConfigFile {
    fn default() -> Self {
        Self {
            enabled: default_enabled(),
            backend: RateLimitBackend::default(),
            default: RateLimitRule::default(),
            endpoints: vec![
                RateLimitEndpointRule {
                    path: "/_matrix/client/v3/login".to_string(),
                    match_type: RateLimitMatchType::Prefix,
                    rule: RateLimitRule { per_second: 5, burst_size: 50 },
                },
                RateLimitEndpointRule {
                    path: "/_matrix/client/v3/register".to_string(),
                    match_type: RateLimitMatchType::Prefix,
                    rule: RateLimitRule { per_second: 1, burst_size: 10 },
                },
                RateLimitEndpointRule {
                    path: "/_matrix/client/v3/register/captcha".to_string(),
                    match_type: RateLimitMatchType::Prefix,
                    rule: RateLimitRule { per_second: 1, burst_size: 1 },
                },
            ],
            ip_header_priority: default_ip_header_priority(),
            include_headers: default_include_headers(),
            exempt_paths: vec!["/".to_string(), "/_matrix/client/versions".to_string()],
            exempt_path_prefixes: Vec::new(),
            endpoint_aliases: HashMap::new(),
            fail_open_on_error: false,
            sync: SyncRateLimitConfigFile::default(),
            reload_interval_seconds: default_config_reload_interval(),
            trusted_proxies: Vec::new(),
            trust_forwarded: default_trust_forwarded(),
        }
    }
}

impl RateLimitConfigFile {
    /// Validates this value.
    pub fn validate(&self) -> Result<(), RateLimitConfigError> {
        if self.default.per_second == 0 {
            return Err(RateLimitConfigError::ValidationError("default.per_second cannot be zero".to_string()));
        }
        if self.default.burst_size == 0 {
            return Err(RateLimitConfigError::ValidationError("default.burst_size cannot be zero".to_string()));
        }
        for (idx, endpoint) in self.endpoints.iter().enumerate() {
            if endpoint.path.is_empty() {
                return Err(RateLimitConfigError::ValidationError(format!("endpoints[{idx}].path cannot be empty")));
            }
            if endpoint.rule.per_second == 0 {
                return Err(RateLimitConfigError::ValidationError(format!(
                    "endpoints[{idx}].rule.per_second cannot be zero"
                )));
            }
            if endpoint.rule.burst_size == 0 {
                return Err(RateLimitConfigError::ValidationError(format!(
                    "endpoints[{idx}].rule.burst_size cannot be zero"
                )));
            }
        }
        Ok(())
    }

    /// Performs load.
    pub async fn load<P: AsRef<Path>>(path: P) -> Result<Self, RateLimitConfigError> {
        let content = fs::read_to_string(path.as_ref()).await.map_err(RateLimitConfigError::ReadError)?;
        let config: Self = serde_norway::from_str(&content).map_err(RateLimitConfigError::ParseError)?;
        config.validate()?;
        Ok(config)
    }

    /// Performs save.
    pub async fn save<P: AsRef<Path>>(&self, path: P) -> Result<(), RateLimitConfigError> {
        let content = serde_norway::to_string(self).map_err(RateLimitConfigError::ParseError)?;
        if let Some(parent) = path.as_ref().parent() {
            fs::create_dir_all(parent).await.map_err(RateLimitConfigError::ReadError)?;
        }
        fs::write(path.as_ref(), content).await.map_err(RateLimitConfigError::ReadError)?;
        Ok(())
    }
}
