//! CAS (Central Authentication Service) protocol surface.
//!
//! The handlers are grouped by protocol stage:
//! - [`login`]: browser redirect / login page / ticket-issuing callback helpers
//! - [`protocol`]: ticket-validation endpoints (`serviceValidate`, `proxy*`, `logout`)
//! - [`admin`]: service registry and user-attribute administration

use crate::routes::context::SsoContext;
use crate::routes::MatrixJson;
use crate::routes::{AdminUser, AppState};
use axum::{
    extract::{Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use synapse_common::ApiError;
use synapse_services::cas_service::{CasRegisteredService, CasValidationResponse, RegisterServiceRequest};

mod admin;
mod login;
mod protocol;

use admin::*;
use login::*;
use protocol::*;

/// CAS 配置检查中间件
async fn cas_config_check_middleware(
    State(ctx): State<SsoContext>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    // 检查 CAS 服务是否已配置
    if !ctx.cas_service.is_configured().await {
        tracing::error!("CAS service is not properly configured - database tables may not exist");
        return Err(ApiError::internal(
            "CAS service is not available. Please ensure database migrations have been run.".to_string(),
        ));
    }
    Ok(next.run(request).await)
}

#[derive(Debug, Deserialize)]
struct ServiceTicketQuery {
    service: String,
    #[serde(rename = "renew")]
    _renew: Option<bool>,
    #[serde(rename = "gateway")]
    _gateway: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct LogoutQuery {
    service: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ValidateQuery {
    service: String,
    ticket: String,
    #[serde(rename = "pgt_url")]
    _pgt_url: Option<String>,
    #[serde(rename = "renew")]
    _renew: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct ProxyQuery {
    target_service: String,
    pgt: String,
}

#[derive(Debug, Deserialize)]
struct ProxyValidateQuery {
    service: String,
    ticket: String,
    #[serde(rename = "pgt_url")]
    _pgt_url: Option<String>,
    /// B-30: CAS `proxyValidate` accepts `renew` alongside `service`/`ticket`.
    /// Declared so the parameter is part of the contract instead of being
    /// silently dropped by the query extractor.
    #[serde(rename = "renew")]
    _renew: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct P3ServiceValidateQuery {
    service: String,
    ticket: String,
    pgt_url: Option<String>,
    renew: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisterServiceBody {
    service_id: String,
    name: String,
    description: Option<String>,
    service_url_pattern: String,
    allowed_attributes: Option<Vec<String>>,
    allowed_proxy_callbacks: Option<Vec<String>>,
    require_secure: Option<bool>,
    single_logout: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SetAttributeBody {
    attribute_name: String,
    attribute_value: String,
}

#[derive(Debug, Serialize)]
struct ServiceResponse {
    service_id: String,
    name: String,
    description: Option<String>,
    service_url_pattern: String,
    is_enabled: bool,
}

impl From<CasRegisteredService> for ServiceResponse {
    fn from(s: CasRegisteredService) -> Self {
        Self {
            service_id: s.service_id,
            name: s.name,
            description: s.description,
            service_url_pattern: s.service_url_pattern,
            is_enabled: s.is_enabled,
        }
    }
}

/// 服务列表响应：**不再**返回裸数组。
///
/// SDK `listServices` 按 `{services, total?}` 解析，裸数组会让 `.services` 恒为
/// `undefined`（ROUTE_CONTRACT 附录 B M-02）。
#[derive(Debug, Serialize)]
struct ServiceListResponse {
    services: Vec<ServiceResponse>,
    total: usize,
}

/// See [`cas_routes`].
pub fn cas_routes(state: AppState) -> Router<AppState> {
    // CAS 协议端点（模拟 CAS server 的协议面）统一收敛到 /_synapse/cas 命名空间下，
    // 避免占用根级路径（/login、/logout 等易与 Matrix 标准端点冲突）。
    let cas_protocol_routes = Router::new()
        .route("/login", get(cas_login_page).post(cas_login_submit))
        .route("/serviceValidate", get(service_validate))
        .route("/proxyValidate", get(proxy_validate))
        .route("/proxy", get(proxy))
        .route("/p3/serviceValidate", get(p3_service_validate))
        .route("/logout", get(logout))
        .route_layer(middleware::from_fn_with_state(state.clone(), cas_config_check_middleware));

    // Matrix 标准 SSO 重定向端点保持完整路径（不参与 /_synapse/cas 嵌套），
    // 但沿用 cas_config_check_middleware（与历史行为一致）。
    let sso_redirect_routes = Router::new()
        .route("/_matrix/client/v3/login/sso/redirect/cas", get(cas_sso_redirect))
        .route("/_matrix/client/v3/login/sso/redirect/cas/callback", get(cas_sso_callback))
        .route_layer(middleware::from_fn_with_state(state.clone(), cas_config_check_middleware));

    let public_routes = Router::new().nest("/_synapse/cas", cas_protocol_routes).merge(sso_redirect_routes);

    let standard_admin_routes = Router::new()
        .route("/_synapse/admin/v1/cas/services", post(register_service))
        .route("/_synapse/admin/v1/cas/services", get(list_services))
        .route("/_synapse/admin/v1/cas/services/{service_id}", delete(delete_service))
        .route("/_synapse/admin/v1/cas/users/{user_id}/attributes", post(set_user_attribute))
        .route("/_synapse/admin/v1/cas/users/{user_id}/attributes", get(get_user_attributes))
        // G11：`.route_layer` 后加的外层先生效，因此这里必须把鉴权放在
        // `cas_config_check_middleware` 之外——否则未认证请求会先撞上配置检查，
        // 拿到 500 而不是 401。
        .route_layer(middleware::from_fn_with_state(state.clone(), cas_config_check_middleware))
        .route_layer(axum::middleware::from_fn_with_state(
            <crate::routes::context::AdminContext as axum::extract::FromRef<crate::routes::AppState>>::from_ref(&state),
            crate::middleware::admin_auth_middleware,
        ));

    public_routes.merge(standard_admin_routes).with_state(state)
}

// -------------------------------------------------------------------------
// Tests
// -------------------------------------------------------------------------

#[cfg(test)]
mod tests;
