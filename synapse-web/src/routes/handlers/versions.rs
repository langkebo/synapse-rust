//! 版本相关处理器
//!
//! HTTP handler functions for `/versions`, `/capabilities`, `.well-known`,
//! and server-version endpoints. Domain logic lives in
//! `CapabilityGovernance` (from `synapse_services::capability_governance`);
//! this module is a thin adapter that collects route-surface manifests and
//! delegates.

use crate::routes::context::AuthContext;
use crate::routes::extractors::auth::OptionalAuthenticatedUser;
use crate::routes::extractors::MatrixQuery;
use crate::routes::route_ledger::RouteEntry;
use axum::{
    extract::State,
    http::{
        header::{CACHE_CONTROL, VARY},
        HeaderMap, HeaderValue,
    },
    Json,
};
use serde::Deserialize;
use serde_json::json;
use synapse_common::config::Config;
use url::Url;

use synapse_services::capability_governance::CapabilityGovernance;
use synapse_services::capability_governance::RouteCheck;

/// Empty query params marker used as the last handler parameter so that
/// `OptionalAuthenticatedUser` (a `FromRequestParts` type) is not the final
/// param — axum requires the last param to implement `FromRequest`, and
/// rust-analyzer cannot follow the cross-crate blanket impl.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct EmptyQuery {}

// ---------------------------------------------------------------------------
// Route-surface collection
// ---------------------------------------------------------------------------

fn to_route_checks(entries: &[RouteEntry]) -> Vec<RouteCheck> {
    entries.iter().map(|e| RouteCheck::new(e.method.as_str().to_string(), e.path)).collect()
}

/// Collect every `(method, path)` tuple the server registers, so
/// [`CapabilityGovernance`] can gate capabilities on the real route surface.
///
/// Sourced from the generated `derived_routes` table — the same single source
/// of truth the ledger, the contract doc and the router assembly read — so a
/// capability can never disagree with the routes actually served.
/// [`declared_ledger_all`] lifts the runtime ceiling so no `#[cfg]`-visible row
/// is filtered out.
pub(crate) fn collect_route_surface() -> Vec<RouteCheck> {
    to_route_checks(crate::routes::assembly::declared_ledger_all().as_slice())
}

fn build_governance(config: &Config) -> CapabilityGovernance {
    CapabilityGovernance::new(config, collect_route_surface())
}

// ---------------------------------------------------------------------------
// HTTP headers (keep here — these are HTTP-layer concerns)
// ---------------------------------------------------------------------------

fn client_versions_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=600, s-maxage=3600, stale-while-revalidate=600"),
    );
    headers.insert(VARY, HeaderValue::from_static("Authorization"));
    // 客户端登录前主动时钟校准信号（TJG-Client-Proof v1 / F-07）：
    // 浏览器跨域可能读不到 Date，显式暴露服务端时间戳毫秒，配合 CORS expose。
    let now_ms =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |duration| duration.as_millis());
    match HeaderValue::from_str(&now_ms.to_string()) {
        Ok(value) => {
            headers.insert("x-tjg-server-time", value);
        }
        Err(error) => tracing::warn!(%error, "failed to encode x-tjg-server-time header"),
    }
    headers
}

// ---------------------------------------------------------------------------
// Public helpers (used by other handler modules)
// ---------------------------------------------------------------------------

/// Public entry-point for external callers (e.g. federation discovery) that
/// need the `m.change_password` capability boolean without depending on the
/// private `CapabilityFlag` type.
pub(crate) fn change_password_capability_enabled(config: &Config) -> bool {
    build_governance(config).change_password_capability_enabled()
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// 获取客户端 API 版本
pub async fn get_client_versions(State(ctx): State<AuthContext>) -> impl axum::response::IntoResponse {
    let governance = build_governance(&ctx.config);
    (client_versions_headers(), Json(governance.build_client_versions()))
}

/// 获取服务端版本
pub async fn get_server_version(State(ctx): State<AuthContext>) -> impl axum::response::IntoResponse {
    Json(json!({
        "server_version": env!("CARGO_PKG_VERSION"),
        "python_version": "Rust",
        "server_name": ctx.server_name
    }))
}

/// 获取服务端能力
pub async fn get_capabilities(
    State(ctx): State<AuthContext>,
    auth: OptionalAuthenticatedUser,
    MatrixQuery(_): MatrixQuery<EmptyQuery>,
) -> Json<serde_json::Value> {
    let governance = build_governance(&ctx.config);
    // Room versions are advertised at the official spec location,
    // `capabilities.m.room_versions`, which CapabilityGovernance builds. There
    // is no `capabilities.rooms.room_versions` field in the Matrix spec; a
    // non-standard `rooms` block here would duplicate the information, and
    // clients do not read it. Removed to keep a single source of truth.
    let response = governance.build_capabilities_response(auth.user_id.is_some());
    // B-7：把部署形态的隐私事实一起返回（客户端靠它决定隐私说明怎么写）。
    let mut response = response;
    if let Some(caps) = response.get_mut("capabilities").and_then(|v| v.as_object_mut()) {
        caps.insert(SERVER_HOLDS_ROOM_KEYS_CAPABILITY.to_string(), privacy_capability(&ctx.config));
    }
    Json(response)
}

/// B-7：把「服务端是否持有房间密钥」放进 `/_matrix/client/v3/capabilities`。
///
/// 客户端不能只靠运维文档判断这条隐私边界：同一个前端可能连到自建部署
/// （服务端不持密钥）与 bridge 部署（服务端持有全部房间密钥）。
/// 放在 capabilities 里，客户端登录后就能读到并据此调整隐私说明。
pub(crate) const SERVER_HOLDS_ROOM_KEYS_CAPABILITY: &str = "m.hula.privacy";

/// 构造上面那条 capability 的内容。
pub(crate) fn privacy_capability(config: &synapse_common::config::Config) -> serde_json::Value {
    json!({ "server_holds_room_keys": config.server.server_holds_room_keys() })
}

// ---------------------------------------------------------------------------
// Server discovery helpers (unrelated to capability governance)
// ---------------------------------------------------------------------------

fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn derive_well_known_server(public_baseurl: &str, fallback_server_name: &str, federation_port: u16) -> String {
    let host = Url::parse(public_baseurl)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .filter(|host| !host.is_empty())
        .unwrap_or_else(|| fallback_server_name.to_string());

    format_host_port(&host, federation_port)
}

fn build_well_known_client(base_url: &str, map_style_url: Option<&str>) -> serde_json::Value {
    let mut body = json!({
        "m.homeserver": {
            "base_url": base_url
        }
    });
    if let Some(url) = map_style_url {
        if let Some(obj) = body.as_object_mut() {
            obj.insert("m.tile_server".to_string(), json!({ "map_style_url": url }));
        }
    }
    body
}

/// .well-known: Matrix 服务器发现
pub async fn get_well_known_server(State(ctx): State<AuthContext>) -> Json<serde_json::Value> {
    let server_name = ctx.config.server.get_server_name();
    let public_baseurl = ctx.config.server.get_public_baseurl();
    let federation_port = ctx.config.federation.federation_port;
    Json(json!({
        "m.server": derive_well_known_server(&public_baseurl, server_name, federation_port)
    }))
}

/// .well-known: Matrix 客户端发现
pub async fn get_well_known_client(State(ctx): State<AuthContext>) -> Json<serde_json::Value> {
    let base_url = ctx.config.server.get_public_baseurl();
    let map_style_url = ctx.config.server.map_style_url.as_deref();
    Json(build_well_known_client(&base_url, map_style_url))
}

/// Build the `.well-known/matrix/support` body per Matrix spec (MSC1929).
///
/// The standard field for a support page URL is `support_page`; the earlier
/// `"url"` key emitted here was non-standard and ignored by clients. When the
/// server has no `support_url` configured we return `{}` (all fields optional).
fn build_well_known_support(support_url: Option<&str>) -> serde_json::Value {
    match support_url {
        Some(url) => json!({ "support_page": url }),
        None => json!({}),
    }
}

/// .well-known: Matrix 支持
pub async fn get_well_known_support(State(ctx): State<AuthContext>) -> Json<serde_json::Value> {
    Json(build_well_known_support(ctx.config.server.support_url.as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::header::{CACHE_CONTROL, VARY};

    #[test]
    fn test_client_versions_headers_allow_public_cache_and_vary_on_auth() {
        let headers = client_versions_headers();

        assert_eq!(
            headers.get(CACHE_CONTROL).and_then(|value| value.to_str().ok()),
            Some("public, max-age=600, s-maxage=3600, stale-while-revalidate=600")
        );
        assert_eq!(headers.get(VARY).and_then(|value| value.to_str().ok()), Some("Authorization"));
    }

    #[test]
    fn test_derive_well_known_server_prefers_public_baseurl_host() {
        let server = derive_well_known_server("https://matrix.example.com", "example.com", 443);
        assert_eq!(server, "matrix.example.com:443");
    }

    #[test]
    fn test_derive_well_known_server_falls_back_to_server_name() {
        let server = derive_well_known_server("not a valid url", "example.com", 8448);
        assert_eq!(server, "example.com:8448");
    }

    #[test]
    fn test_build_well_known_client_omits_identity_server() {
        let body = build_well_known_client("https://matrix.example.com", None);
        assert_eq!(body["m.homeserver"]["base_url"], "https://matrix.example.com");
        assert!(body.get("m.identity_server").is_none());
    }

    #[test]
    fn test_build_well_known_client_includes_tile_server_when_map_style_url_configured() {
        let body = build_well_known_client("https://matrix.example.com", Some("https://tiles.example.com/style.json"));
        assert_eq!(body["m.homeserver"]["base_url"], "https://matrix.example.com");
        assert_eq!(body["m.tile_server"]["map_style_url"], "https://tiles.example.com/style.json");
    }

    #[test]
    fn test_build_well_known_client_omits_tile_server_when_map_style_url_unset() {
        let body = build_well_known_client("https://matrix.example.com", None);
        assert_eq!(body["m.homeserver"]["base_url"], "https://matrix.example.com");
        assert!(body.get("m.tile_server").is_none());
    }

    #[test]
    fn test_build_well_known_support_returns_configured_url() {
        let body = build_well_known_support(Some("https://support.example.com"));
        assert_eq!(body["support_page"], "https://support.example.com");
    }

    #[test]
    fn test_build_well_known_support_omits_url_when_unset() {
        let body = build_well_known_support(None);
        assert!(body.get("support_page").is_none());
    }
}
