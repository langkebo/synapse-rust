//! 请求来源（`Origin`）白名单校验。

use axum::http::HeaderMap;

/// 校验请求 `Origin` 是否在 `client_access.allowed_client_origins` 内。
///
/// `Origin` 仅作为浏览器来源辅助约束，不能替代 Proof。`require_origin=false` 时兼容不发送
/// `Origin` 的原生客户端；`require_origin=true` 时缺失或非法 `Origin` 一律拒绝。
pub(super) fn origin_allowed(allowed_origins: &[String], headers: &HeaderMap, require_origin: bool) -> bool {
    let origin = match headers.get(axum::http::header::ORIGIN).map(|v| v.to_str()) {
        Some(Ok(value)) => value,
        _ => return !require_origin,
    };
    let normalized = normalize_origin(origin);
    !normalized.is_empty() && allowed_origins.iter().any(|allowed| normalize_origin(allowed) == normalized)
}

fn normalize_origin(origin: &str) -> String {
    origin.trim().trim_end_matches('/').to_ascii_lowercase()
}
