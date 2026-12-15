//! ARCH-04 事件归档管理端点：只读状态/manifest 查询与受控手动触发。

use crate::routes::context::AdminContext;
use crate::routes::extractors::{MatrixPath, MatrixQuery};
use crate::routes::{AdminUser, AppState};
use axum::{
    extract::{FromRef, State},
    http::HeaderMap,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use synapse_common::ApiError;
use synapse_services::event_archive_service::{
    ArchiveError, ArchiveManifest, ArchiveManifestPage, ArchiveStatus, VALID_MANIFEST_STATUSES,
};

/// See [`create_archive_router`].
pub fn create_archive_router() -> Router<crate::routes::AppState> {
    Router::new()
        .route("/_synapse/admin/v1/archive/status", get(get_archive_status))
        .route("/_synapse/admin/v1/archive/manifests", get(list_archive_manifests))
        .route("/_synapse/admin/v1/archive/manifests/{id}", get(get_archive_manifest))
        .route("/_synapse/admin/v1/archive/run", post(run_archive_cycle))
}

/// manifest 列表查询参数。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListArchiveManifestsQuery {
    /// 可选房间过滤。
    pub room_id: Option<String>,
    /// 可选状态过滤（白名单见 [`VALID_MANIFEST_STATUSES`]）。
    pub status: Option<String>,
    /// 每页条数（默认 50，收敛在 1..=200）。
    pub limit: Option<i64>,
    /// keyset 游标：只返回 `id < from` 的记录。
    pub from: Option<i64>,
}

fn map_archive_error(error: ArchiveError) -> ApiError {
    match error {
        ArchiveError::Storage(error) => ApiError::from(error),
        ArchiveError::Busy => ApiError::conflict("Event archive cycle is already running"),
        ArchiveError::Config(message) => ApiError::internal_with_context("Event archive configuration error", &message),
        other => ApiError::internal_with_context("Event archive operation failed", &other),
    }
}

/// See [`get_archive_status`].
#[axum::debug_handler]
pub async fn get_archive_status(
    _admin: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<ArchiveStatus>, ApiError> {
    let service = &state.services.admin.modules.event_archive_service;
    let status = service.status(&state.services.core.config.retention.archive).await.map_err(map_archive_error)?;
    Ok(Json(status))
}

/// See [`list_archive_manifests`].
#[axum::debug_handler]
pub async fn list_archive_manifests(
    _admin: AdminUser,
    State(state): State<AppState>,
    MatrixQuery(query): MatrixQuery<ListArchiveManifestsQuery>,
) -> Result<Json<ArchiveManifestPage>, ApiError> {
    let room_id = query.room_id.as_deref().map(str::trim).filter(|value| !value.is_empty());
    let status = query.status.as_deref().map(str::trim).filter(|value| !value.is_empty());
    if let Some(status) = status {
        if !VALID_MANIFEST_STATUSES.contains(&status) {
            return Err(ApiError::bad_request(format!(
                "Invalid archive manifest status '{status}'; expected one of: {}",
                VALID_MANIFEST_STATUSES.join(", ")
            )));
        }
    }
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let page = state
        .services
        .admin
        .modules
        .event_archive_service
        .list_manifests(room_id, status, query.from, limit)
        .await
        .map_err(map_archive_error)?;
    Ok(Json(page))
}

/// See [`get_archive_manifest`].
#[axum::debug_handler]
pub async fn get_archive_manifest(
    _admin: AdminUser,
    State(state): State<AppState>,
    MatrixPath(id): MatrixPath<i64>,
) -> Result<Json<ArchiveManifest>, ApiError> {
    let manifest = state
        .services
        .admin
        .modules
        .event_archive_service
        .manifest(id)
        .await
        .map_err(map_archive_error)?
        .ok_or_else(|| ApiError::not_found("Archive manifest not found"))?;
    Ok(Json(manifest))
}

/// See [`run_archive_cycle`].
#[axum::debug_handler]
pub async fn run_archive_cycle(
    admin: AdminUser,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let archive_config = &state.services.core.config.retention.archive;
    if !archive_config.enabled {
        return Err(ApiError::conflict("Event archive is disabled (retention.archive.enabled=false)"));
    }
    if !archive_config.http_trigger_enabled {
        return Err(ApiError::conflict(
            "HTTP archive trigger is disabled (retention.archive.http_trigger_enabled=false)",
        ));
    }

    let summary = state
        .services
        .admin
        .modules
        .event_archive_service
        .run_archive_cycle(&state.services.core.config.retention)
        .await
        .map_err(map_archive_error)?;
    let ctx = AdminContext::from_ref(&state);

    let details = json!({
        "dry_run": summary.dry_run,
        "processed_rooms": summary.processed_rooms,
        "exported_rows": summary.exported_rows,
        "exported_bytes": summary.exported_bytes,
        "deleted_rows": summary.deleted_rows,
        "failed_rooms": summary.failed_rooms,
    });
    super::audit::record_audit_event(
        &ctx,
        &admin.user_id,
        "admin.archive.run",
        "archive",
        "events",
        super::audit::resolve_request_id(&headers),
        details,
    )
    .await?;

    Ok(Json(json!({
        "started": true,
        "dry_run": summary.dry_run,
        "processed_rooms": summary.processed_rooms,
        "exported_rows": summary.exported_rows,
        "exported_bytes": summary.exported_bytes,
        "deleted_rows": summary.deleted_rows,
        "failed_rooms": summary.failed_rooms,
    })))
}
