use crate::routes::context::AdminContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::MatrixQuery;
use crate::routes::AdminUser;
use crate::routes::MatrixJson;
use crate::utils::auth::resolve_request_id as resolve_request_id_from_headers;
use axum::{
    extract::State,
    http::HeaderMap,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use synapse_common::ApiError;
use synapse_services::admin_audit_service::{decode_audit_event_cursor, AuditEventFilters, CreateAuditEventRequest};

/// See [`create_audit_router`].
pub fn create_audit_router() -> Router<crate::routes::AppState> {
    Router::new()
        .route("/_synapse/admin/v1/audit/events", post(create_audit_event).get(list_audit_events))
        .route("/_synapse/admin/v1/audit/events/{event_id}", get(get_audit_event))
}

/// The `CreateAuditEventBody` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateAuditEventBody {
    /// The `actor_id` field.
    pub actor_id: String,
    /// The `action` field.
    pub action: String,
    /// The `resource_type` field.
    pub resource_type: String,
    /// The `resource_id` field.
    pub resource_id: String,
    /// The `result` field.
    pub result: String,
    /// The `request_id` field.
    pub request_id: String,
    /// The `details` field.
    pub details: Option<Value>,
}

/// The `AuditEventQueryParams` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditEventQueryParams {
    /// The `actor_id` field.
    pub actor_id: Option<String>,
    /// The `action` field.
    pub action: Option<String>,
    /// The `resource_type` field.
    pub resource_type: Option<String>,
    /// The `resource_id` field.
    pub resource_id: Option<String>,
    /// The `result` field.
    pub result: Option<String>,
    /// The `limit` field.
    pub limit: Option<i64>,
    /// The `from` field.
    pub from: Option<String>,
}

/// See [`create_audit_event`].
#[axum::debug_handler]
pub async fn create_audit_event(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixJson(body): MatrixJson<CreateAuditEventBody>,
) -> Result<Json<Value>, ApiError> {
    let event = ctx
        .admin_audit_service
        .create_event(CreateAuditEventRequest {
            actor_id: body.actor_id,
            action: body.action,
            resource_type: body.resource_type,
            resource_id: body.resource_id,
            result: body.result,
            request_id: body.request_id,
            details: body.details,
        })
        .await?;

    Ok(Json(json!(event)))
}

/// See [`list_audit_events`].
#[axum::debug_handler]
pub async fn list_audit_events(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixQuery(params): MatrixQuery<AuditEventQueryParams>,
) -> Result<Json<Value>, ApiError> {
    let limit = synapse_common::pagination::clamp_page_limit(params.limit, 100, 200);
    // Synapse-compatible fallback: some older callers use `from=0` to mean
    // "start from the first page" rather than providing our tuple cursor.
    let from = match params.from.as_deref() {
        None | Some("") | Some("0") => None,
        other => decode_audit_event_cursor(other),
    };

    if matches!(
        params.from.as_deref(),
        Some(value) if !value.is_empty() && value != "0"
    ) && from.is_none()
    {
        return Err(ApiError::bad_request("Invalid from cursor"));
    }

    let (events, total, next_batch) = ctx
        .admin_audit_service
        .list_events(AuditEventFilters {
            actor_id: params.actor_id,
            action: params.action,
            resource_type: params.resource_type,
            resource_id: params.resource_id,
            result: params.result,
            limit,
            from,
        })
        .await?;

    Ok(Json(json!({
        "events": events,
        "total": total,
        "next_batch": next_batch
    })))
}

/// See [`get_audit_event`].
#[axum::debug_handler]
pub async fn get_audit_event(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(event_id): MatrixPath<EventId>,
) -> Result<Json<Value>, ApiError> {
    let event = ctx
        .admin_audit_service
        .get_event(&event_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Audit event not found"))?;

    Ok(Json(json!(event)))
}

/// See [`resolve_request_id`].
pub(crate) fn resolve_request_id(headers: &HeaderMap) -> String {
    resolve_request_id_from_headers(headers)
}

/// See [`record_audit_event`].
pub(crate) async fn record_audit_event(
    ctx: &AdminContext,
    actor_id: &str,
    action: &str,
    resource_type: &str,
    resource_id: &str,
    request_id: String,
    details: Value,
) -> Result<(), ApiError> {
    let details_for_audit = details.clone();
    let result = ctx
        .admin_audit_service
        .create_event(CreateAuditEventRequest {
            actor_id: actor_id.to_string(),
            action: action.to_string(),
            resource_type: resource_type.to_string(),
            resource_id: resource_id.to_string(),
            result: "success".to_string(),
            request_id: request_id.clone(),
            details: Some(details),
        })
        .await;

    let install_id = details_for_audit.get("install_id").and_then(Value::as_str).unwrap_or("unknown");
    crate::routes::client_access::log_security_audit(
        action,
        &request_id,
        actor_id,
        install_id,
        &crate::routes::client_access::signing_kid_for_audit(),
        &json!({
            "resource_type": resource_type,
            "resource_id": resource_id,
            "details": details_for_audit,
            "audit_write_ok": result.is_ok(),
        })
        .to_string(),
    );

    if let Err(error) = result {
        ::tracing::warn!(
            target: "admin_audit",
            %error,
            "Failed to record admin audit event, but continuing to ensure API availability"
        );
    }

    Ok(())
}

use crate::routes::extractors::EventId;

/// 记录管理员用户管理写操作（建号/批量建号等）：DB 审计事件 + 结构化安全审计日志。
pub(crate) async fn audit_user_write(
    ctx: &AdminContext,
    actor_id: &str,
    action: &str,
    target_user_id: &str,
    headers: &HeaderMap,
    mut details: Value,
) -> Result<(), ApiError> {
    if let Some(object) = details.as_object_mut() {
        object
            .entry("install_id")
            .or_insert_with(|| Value::String(crate::routes::client_access::audit_install_id(None, headers)));
    }
    record_audit_event(ctx, actor_id, action, "user", target_user_id, resolve_request_id(headers), details).await
}
