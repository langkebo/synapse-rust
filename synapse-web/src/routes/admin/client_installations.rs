//! 官方客户端设备安装管理接口（`app_only` / `audit` 模式的运维入口）。
//!
//! - `GET /_synapse/admin/v1/client_installations`
//! - `DELETE /_synapse/admin/v1/client_installations/{install_id}`

use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::{delete, get};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use synapse_common::ApiError;
use synapse_services::client_access::ClientProofContext;

use crate::routes::client_access::{
    audit_install_id, log_security_audit, service as client_access_service, signing_kid_for_audit,
};
use crate::routes::context::AdminContext;
use crate::routes::extractors::{MatrixPath, MatrixQuery};
use crate::routes::{AdminUser, AppState};

use super::audit::{record_audit_event, resolve_request_id};

/// See [`create_client_installations_router`].
pub fn create_client_installations_router() -> Router<AppState> {
    Router::new()
        .route("/_synapse/admin/v1/client_installations", get(list_client_installations))
        .route("/_synapse/admin/v1/client_installations/{install_id}", delete(revoke_client_installation))
}

/// 列表查询参数。
#[derive(Debug, Deserialize)]
pub struct ListClientInstallationsQuery {
    /// 可选用户过滤。
    pub user_id: Option<String>,
    /// 每页数量（默认 100，最大 1000）。
    pub limit: Option<i64>,
    /// 偏移量（默认 0）。
    pub offset: Option<i64>,
}

/// See [`list_client_installations`].
#[axum::debug_handler(state = AppState)]
pub async fn list_client_installations(
    _admin: AdminUser,
    State(state): State<AppState>,
    MatrixQuery(query): MatrixQuery<ListClientInstallationsQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = query.limit.unwrap_or(100).clamp(1, 1000);
    let offset = query.offset.unwrap_or(0).max(0);
    let service = client_access_service(&state);
    let rows = service.list_installations(query.user_id.as_deref(), limit, offset).await.map_err(to_api_error)?;
    let total_count = service.count_installations(query.user_id.as_deref()).await.map_err(to_api_error)?;
    let installations: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            json!({
                "install_id": row.install_id,
                "user_id": row.user_id,
                "platform": row.platform,
                "app_version": row.app_version,
                "key_id": row.key_id,
                "algorithm": row.algorithm,
                "status": row.status,
                "created_at": row.created_at.to_rfc3339(),
                "last_seen_at": row.last_seen_at.map(|ts| ts.to_rfc3339()),
                "revoked_at": row.revoked_at.map(|ts| ts.to_rfc3339()),
                "revoke_reason": row.revoke_reason,
            })
        })
        .collect();
    Ok(Json(json!({
        "client_installations": installations,
        "total_count": total_count,
        "offset": offset,
        "limit": limit,
    })))
}

/// See [`revoke_client_installation`].
#[axum::debug_handler(state = AppState)]
pub async fn revoke_client_installation(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    State(state): State<AppState>,
    proof: Option<axum::Extension<ClientProofContext>>,
    MatrixPath(install_id): MatrixPath<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let service = client_access_service(&state);
    let Some(installation) = service.revoke_installation(&install_id, "admin_revoked").await.map_err(to_api_error)?
    else {
        return Err(ApiError::not_found(format!("Client installation not found: {install_id}")));
    };
    let proof = proof.map(|axum::Extension(context)| context);
    let request_id = resolve_request_id(&headers);
    record_audit_event(
        &ctx,
        &admin.user_id,
        "admin.client_installation.revoke",
        "client_installation",
        &install_id,
        request_id.clone(),
        json!({
            "install_id": install_id,
            "target_user_id": installation.user_id,
            "key_id": installation.key_id,
            "revoked": true,
        }),
    )
    .await?;
    log_security_audit(
        "admin.client_installation.revoke",
        &request_id,
        &installation.user_id,
        &install_id,
        &signing_kid_for_audit(),
        &format!(
            "actor={} actor_install_id={} key_id={}",
            admin.user_id,
            audit_install_id(proof.as_ref(), &headers),
            installation.key_id
        ),
    );
    Ok(Json(json!({ "install_id": install_id, "revoked": true })))
}

fn to_api_error(error: synapse_services::client_access::ClientAccessError) -> ApiError {
    crate::middleware::client_access::client_access_api_error(error)
}
