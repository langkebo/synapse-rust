use crate::routes::context::MediaContext;
use crate::routes::extractors::MatrixPath;
use crate::AuthenticatedUser;
use axum::extract::{Json, State};
use serde_json::{json, Value};
use synapse_common::ApiError;

use super::upload::ensure_local_media_server_name;
use crate::routes::extractors::{MediaId, ServerName};

/// See [`check_quota`].
///
/// 返回的 `limit` / `used` / `remaining` 是**用户配额与服务端全站配额合成后的有效值**
/// （与上传时 `check_upload_quota` 的判定同源），并额外给出 `unlimited`、
/// `limit_source`、`max_file_size` 与两侧明细：
/// - `limit == 0` 且 `unlimited == true` 表示真正不限；此时 `remaining` 为 `null`，
///   客户端应读 `unlimited`，不要把 0 渲染成"配额不可用"；
/// - `limit_source` 说明生效的是 `user` / `server` / `none`（都不限）；
/// - `max_file_size == 0` 表示单文件不限。
pub(crate) async fn check_quota(
    State(ctx): State<MediaContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let quota = ctx.media_domain_service.get_effective_quota(&auth_user.user_id).await?;

    let remaining = if quota.limit == 0 { None } else { Some((quota.limit - quota.used).max(0)) };

    Ok(Json(json!({
        "limit": quota.limit,
        "used": quota.used,
        "remaining": remaining,
        "unlimited": quota.limit == 0,
        "limit_source": quota.limit_source,
        "max_file_size": quota.max_file_size,
        "rule": "global",
        "user": {
            "limit": quota.user_limit,
            "used": quota.user_used,
            "max_file_size": quota.user_max_file_size
        },
        "server": {
            "limit": quota.server_limit,
            "used": quota.server_used,
            "max_file_size": quota.server_max_file_size,
            "unlimited": quota.server_limit == 0
        }
    })))
}

/// See [`quota_stats`].
pub(crate) async fn quota_stats(
    State(ctx): State<MediaContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let quota = ctx.media_domain_service.get_effective_quota(&auth_user.user_id).await?;
    let stats = ctx.media_domain_service.get_usage_stats(&auth_user.user_id).await?;

    Ok(Json(json!({
        "user_id": auth_user.user_id,
        "storage_bytes": quota.user_used,
        "media_count": quota.user_files_count,
        // 用户级额度保持原键名；`effective_*` 是实际卡住上传的值（含服务端上限）。
        "limit_bytes": quota.user_limit,
        "unlimited": quota.limit == 0,
        "limit_source": quota.limit_source,
        "effective_limit_bytes": quota.limit,
        "max_file_size": quota.max_file_size,
        "statistics": stats,
        "server": {
            "limit": quota.server_limit,
            "used": quota.server_used,
            "max_file_size": quota.server_max_file_size
        }
    })))
}

/// See [`quota_alerts`].
pub(crate) async fn quota_alerts(
    State(ctx): State<MediaContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let alerts = ctx.media_domain_service.get_user_alerts(&auth_user.user_id, false).await?;

    let alerts_list: Vec<Value> = alerts
        .into_iter()
        .map(|alert| {
            json!({
                "alert_id": alert.id,
                "alert_type": alert.alert_type,
                "threshold_percent": alert.threshold_percent,
                "current_usage_bytes": alert.current_usage_bytes,
                "quota_limit_bytes": alert.quota_limit_bytes,
                "message": alert.message,
                "created_ts": alert.created_ts,
                "is_read": alert.is_read
            })
        })
        .collect();

    Ok(Json(json!({
        "alerts": alerts_list
    })))
}

/// See [`delete_media`].
pub(crate) async fn delete_media(
    State(ctx): State<MediaContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((server_name, media_id)): MatrixPath<(ServerName, MediaId)>,
) -> Result<Json<Value>, ApiError> {
    ensure_local_media_server_name(&ctx, &server_name)?;

    ctx.media_domain_service.delete_media_for_user(&server_name, &media_id, &auth_user.user_id).await?;

    Ok(Json(json!({
        "deleted": true,
        "media_id": media_id
    })))
}
