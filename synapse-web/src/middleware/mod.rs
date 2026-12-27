/// The `auth` module.
pub mod auth;
/// 客户端接入控制（TJG-Client-Proof v1）。
pub mod client_access;
/// The `cors` module.
pub mod cors;
/// The `csrf` module.
pub mod csrf;
/// The `federation_auth` module.
pub mod federation_auth;
/// The `federation_rate_limit` module.
pub mod federation_rate_limit;
/// The `http_metrics` module.
pub mod http_metrics;
/// The `rate_limit` module.
pub mod rate_limit;
/// The `security` module.
pub mod security;
/// The worker HTTP surface gate (W-F).
pub mod worker_surface;
/// `worker.stream_writers` enforcement (W-I).
pub mod write_forwarding;

pub use auth::*;
pub use client_access::client_access_middleware;
pub use cors::*;
pub use csrf::*;
pub use federation_auth::*;
pub use federation_rate_limit::*;
pub use http_metrics::*;
pub use rate_limit::*;
pub use security::*;
pub use worker_surface::*;
pub use write_forwarding::*;

use axum::http::{HeaderMap, Method};
use regex::Regex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;
use url::Url;

/// WEB-10: compile the operator-supplied `CORS_ORIGIN_PATTERN` as a full-string
/// match.
///
/// A raw `Regex::new(pattern)` is only ever asked `is_match(origin)`, which is a
/// *substring* search: `https://example\.com` would happily match
/// `https://evil.com/https://example.com` and `https://example.com.evil.com`,
/// turning an allow-list into an allow-anything. Anchoring the whole pattern
/// (`^(?:…)$`) keeps the operator's syntax unchanged while making the result
/// behave like an equals check against the pattern semantics.
pub(crate) fn compile_origin_pattern(pattern: &str) -> Result<Regex, regex::Error> {
    Regex::new(&format!("^(?:{pattern})$"))
}

static CORS_ORIGINS_REGEX: LazyLock<Option<Regex>> = LazyLock::new(|| {
    std::env::var("CORS_ORIGIN_PATTERN").ok().and_then(|pattern| match compile_origin_pattern(&pattern) {
        Ok(regex) => Some(regex),
        Err(e) => {
            tracing::error!("Invalid CORS_ORIGIN_PATTERN regex '{}': {}", pattern, e);
            None
        }
    })
});

static CONFIG_ALLOWED_ORIGINS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
static BIND_ADDRESS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
static TRUST_FORWARDED_HEADERS: AtomicBool = AtomicBool::new(false);

/// See [`set_bind_address`].
pub fn set_bind_address(addr: String) {
    drop(BIND_ADDRESS.set(addr));
}

/// See [`set_trust_forwarded_headers`].
pub fn set_trust_forwarded_headers(trust: bool) {
    let was_trusted = TRUST_FORWARDED_HEADERS.swap(trust, Ordering::SeqCst);
    if trust && !was_trusted {
        tracing::warn!(
            "TRUST_FORWARDED_HEADERS is enabled. Only enable this when running behind a trusted \
             reverse proxy that strips incoming x-forwarded-* headers. \
             If clients can set these headers directly, CSRF same-origin checks can be bypassed."
        );
    }
}

/// See [`is_forwarded_headers_trusted`].
pub(crate) fn is_forwarded_headers_trusted() -> bool {
    TRUST_FORWARDED_HEADERS.load(Ordering::SeqCst)
}

/// See [`is_localhost_bind`].
pub(crate) fn is_localhost_bind() -> bool {
    BIND_ADDRESS.get().is_some_and(|addr| is_local_bind_address(addr))
}

/// WEB-03: 纯函数判定绑定地址是否为本机地址。
/// 0.0.0.0 / :: / [::] 是「所有接口」通配地址，**不是** localhost——
/// 此前被算作 localhost 时，dev 模式 CORS 全开放会暴露到整个网络。
pub(crate) fn is_local_bind_address(addr: &str) -> bool {
    let host = addr.to_lowercase();
    host == "127.0.0.1" || host == "localhost" || host == "::1" || host.starts_with("127.")
}

/// See [`is_dev_mode`].
pub(crate) fn is_dev_mode() -> bool {
    std::env::var("RUST_ENV").unwrap_or_else(|_| "production".to_string()).to_lowercase() == "development"
}

/// See [`get_allowed_origins`].
///
/// 配置单源：`homeserver.yaml` 的 `cors.allowed_origins`（经
/// [`set_config_allowed_origins_once`] 注入）是权威来源；`ALLOWED_ORIGINS`
/// 环境变量仅在 YAML 未注入时作回退（测试/未加载 YAML 的场景）。两者都存在
/// 且不一致时打一次 WARN 并忽略环境变量，避免第二份来源悄悄覆盖 YAML。
pub(crate) fn get_allowed_origins() -> Vec<String> {
    static ENV_IGNORED_WARNED: AtomicBool = AtomicBool::new(false);

    let env_origins: Vec<String> = std::env::var("ALLOWED_ORIGINS")
        .map(|env_value| env_value.split(',').map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).collect())
        .unwrap_or_default();
    let config_origins = CONFIG_ALLOWED_ORIGINS.get().cloned().unwrap_or_default();

    if !config_origins.is_empty() {
        if !env_origins.is_empty() && env_origins != config_origins && !ENV_IGNORED_WARNED.swap(true, Ordering::SeqCst)
        {
            tracing::warn!(
                env_count = env_origins.len(),
                config_count = config_origins.len(),
                "ALLOWED_ORIGINS 环境变量与 homeserver.yaml 的 cors.allowed_origins 不一致；以 YAML 为准，环境变量被忽略"
            );
        }
        return config_origins;
    }

    env_origins
}

/// See [`is_origin_allowed`].
pub(crate) fn is_origin_allowed(origin: &str) -> bool {
    if is_dev_mode() && is_localhost_bind() {
        return true;
    }

    let allowed_origins = get_allowed_origins();
    if allowed_origins.iter().any(|o| o == "*") {
        return true;
    }

    let in_list = allowed_origins.iter().any(|o| normalize_origin(o) == normalize_origin(origin));
    if in_list {
        return true;
    }

    if let Some(ref pattern) = *CORS_ORIGINS_REGEX {
        if pattern.is_match(origin) {
            return true;
        }
    }

    false
}

/// See [`normalize_origin`].
pub(crate) fn normalize_origin(origin: &str) -> String {
    let normalized = origin.trim_end_matches('/').to_lowercase();
    let parts: Vec<&str> = normalized.split("://").collect();
    if parts.len() == 2 {
        format!("{}://{}", parts[0], parts[1])
    } else {
        normalized
    }
}

/// See [`extract_request_origin`].
pub(crate) fn extract_request_origin(headers: &HeaderMap) -> Option<String> {
    let host = if is_forwarded_headers_trusted() {
        headers.get("x-forwarded-host").or_else(|| headers.get("host")).and_then(|value| value.to_str().ok())?
    } else {
        headers.get("host").and_then(|value| value.to_str().ok())?
    };

    let scheme = if is_forwarded_headers_trusted() {
        headers.get("x-forwarded-proto").and_then(|value| value.to_str().ok()).unwrap_or("https")
    } else {
        "https"
    };

    Some(normalize_origin(&format!("{scheme}://{host}")))
}

/// See [`same_origin`].
pub(crate) fn same_origin(request_origin: &str, headers: &HeaderMap) -> bool {
    extract_request_origin(headers).is_some_and(|server_origin| normalize_origin(request_origin) == server_origin)
}

/// See [`is_safe_http_method`].
pub(crate) fn is_safe_http_method(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE)
}

/// See [`extract_origin_candidate`].
pub(crate) fn extract_origin_candidate(headers: &HeaderMap) -> Option<String> {
    headers.get("origin").and_then(|value| value.to_str().ok()).map(|value| value.to_string()).or_else(|| {
        headers
            .get("referer")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| Url::parse(value).ok())
            .map(|value| value.origin().ascii_serialization())
    })
}

/// See [`cors_origins_regex`].
pub(crate) fn cors_origins_regex() -> Option<&'static Regex> {
    CORS_ORIGINS_REGEX.as_ref()
}

/// See [`set_config_allowed_origins_once`].
pub(crate) fn set_config_allowed_origins_once(origins: Vec<String>) {
    drop(CONFIG_ALLOWED_ORIGINS.set(origins));
}

#[cfg(test)]
mod tests {
    use super::*;

    // WEB-03: is_local_bind_address 纯函数判定
    #[test]
    fn web03_local_bind_addresses_accepted() {
        for addr in ["127.0.0.1", "localhost", "LOCALHOST", "::1", "127.0.0.5", "127.1.2.3"] {
            assert!(is_local_bind_address(addr), "{addr} should be recognized as local");
        }
    }

    #[test]
    fn web03_wildcard_and_remote_addresses_rejected() {
        for addr in ["0.0.0.0", "::", "[::]", "192.168.1.1", "10.0.0.1", "example.com", "172.16.0.1"] {
            assert!(!is_local_bind_address(addr), "{addr} must NOT be recognized as local");
        }
    }

    // WEB-10: CORS_ORIGIN_PATTERN is matched against the whole origin, not a substring.
    #[test]
    fn web10_origin_pattern_is_anchored() {
        let re = compile_origin_pattern(r"https://example\.com").unwrap();
        assert!(re.is_match("https://example.com"));
        // Substring-matching bugs the raw regex would have allowed:
        assert!(!re.is_match("https://evil.com/https://example.com"));
        assert!(!re.is_match("https://example.com.evil.com"));
        assert!(!re.is_match("prefix-https://example.com"));
    }

    #[test]
    fn web10_origin_pattern_supports_subdomains_explicitly() {
        let re = compile_origin_pattern(r"https://([a-z0-9-]+\.)?example\.com").unwrap();
        assert!(re.is_match("https://example.com"));
        assert!(re.is_match("https://app.example.com"));
        assert!(!re.is_match("https://app.example.com.evil.com"));
    }
}
