//! `redirect_uri` 同源判定（WEB-13）。
//!
//! 从 `builtin_oidc_provider.rs` 拆出：该文件已到 600 行棘轮上限，新逻辑不再往里塞。

/// WEB-13: 同源判定（scheme+host+port）。单斜杠相对路径放行；`//host` 是协议相对 URL，必须走白名单。
pub(super) fn is_same_origin_redirect(redirect_uri: &str, issuer: &str) -> bool {
    if redirect_uri.starts_with('/') && !redirect_uri.starts_with("//") {
        return true;
    }
    let (Ok(t), Ok(i)) = (url::Url::parse(redirect_uri), url::Url::parse(issuer)) else { return false };
    t.scheme() == i.scheme() && t.host_str() == i.host_str() && t.port_or_known_default() == i.port_or_known_default()
}
