//! Token 绑定上下文构建与路由语义分类。

use axum::http::{HeaderMap, Method};
use synapse_services::client_access::{ClientAccessService, ClientAccessStorage, ProofRouteKind};

use crate::routes::AppState;

/// 构造客户端接入服务（中间件校验 / 绑定上下文使用）。
pub(crate) fn client_access_service(state: &AppState) -> ClientAccessService {
    let pool = (*state.services.database_pool()).clone();
    ClientAccessService::new(
        ClientAccessStorage::new(pool),
        state.cache.clone(),
        state.services.core.config.client_access.clone(),
    )
}

/// 提取请求携带的 access/refresh token，用于服务层比对 Token 绑定。
pub(super) fn request_token(headers: &HeaderMap, uri: &str) -> Option<String> {
    crate::middleware::extract_token(headers, uri)
}

/// 路由语义分类，决定期望的 `token_hash` 与 Token 绑定类型。
pub(super) fn proof_route_kind(method: &Method, path: &str) -> ProofRouteKind {
    if method == Method::POST && path.ends_with("/refresh") {
        return ProofRouteKind::Refresh;
    }
    let anonymous = matches!(
        path,
        "/_matrix/client/v3/login"
            | "/_matrix/client/r0/login"
            | "/_matrix/client/v3/register"
            | "/_matrix/client/r0/register"
            | "/_matrix/client/v3/register/available"
            | "/_matrix/client/r0/register/available"
            | "/_matrix/client/v3/register/email/requestToken"
            | "/_matrix/client/r0/register/email/requestToken"
            | "/_matrix/client/v3/register/email/submitToken"
            | "/_matrix/client/r0/register/email/submitToken"
            | "/_matrix/client/v3/account/password"
            | "/_matrix/client/r0/account/password"
            | "/_matrix/client/v3/account/password/email/requestToken"
            | "/_matrix/client/r0/account/password/email/requestToken"
            | "/_matrix/client/v3/account/password/email/submitToken"
            | "/_matrix/client/r0/account/password/email/submitToken"
            | "/_matrix/client/v3/account/guest"
            | "/_matrix/client/r0/account/guest"
            | "/_synapse/admin/v1/register"
            | "/_synapse/admin/v1/register/nonce"
    );
    if anonymous {
        ProofRouteKind::Anonymous
    } else {
        ProofRouteKind::Access
    }
}
