//! 请求来源（`Origin`）白名单校验。

use axum::http::HeaderMap;

/// 校验请求 `Origin` 是否在 `client_access.allowed_client_origins` 内。
///
/// 无 `Origin` 头的原生客户端请求默认放行；匹配时忽略首尾空白、末尾 `/` 与大小写差异。
pub(super) fn origin_allowed(allowed_origins: &[String], headers: &HeaderMap) -> bool {
    let origin = match headers.get(axum::http::header::ORIGIN).map(|v| v.to_str()) {
        Some(Ok(value)) => value,
        _ => return true,
    };
    let normalized = normalize_origin(origin);
    allowed_origins.iter().any(|allowed| normalize_origin(allowed) == normalized)
}

fn normalize_origin(origin: &str) -> String {
    origin.trim().trim_end_matches('/').to_ascii_lowercase()
}
