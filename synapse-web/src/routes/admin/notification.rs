#[cfg(feature = "server-notifications")]
use crate::routes::context::AdminContext;
#[cfg(feature = "server-notifications")]
use crate::routes::extractors::MatrixPath;
#[cfg(feature = "server-notifications")]
use crate::routes::extractors::MatrixQuery;
#[cfg(feature = "server-notifications")]
use crate::routes::AdminUser;
#[cfg(feature = "server-notifications")]
use crate::routes::MatrixJson;
#[cfg(feature = "server-notifications")]
use axum::routing::post;
use axum::Router;
#[cfg(feature = "server-notifications")]
use axum::{
    extract::State,
    routing::{delete, get, put},
    Json,
};
use serde::Deserialize;
#[cfg(feature = "server-notifications")]
use serde_json::{json, Value};
#[cfg(feature = "server-notifications")]
use synapse_common::types::UserId;
#[cfg(feature = "server-notifications")]
use synapse_common::ApiError;
#[cfg(feature = "server-notifications")]
use synapse_services::server_notification_service::{decode_server_notification_cursor, CreateNotificationRequest};

#[cfg(feature = "server-notifications")]
fn decode_notice_cursor(cursor: Option<&str>) -> Option<(i64, i64)> {
    let cursor = cursor?;
    let (sent_ts, id) = cursor.split_once('|')?;
    let sent_ts = sent_ts.parse::<i64>().ok()?;
    let id = id.parse::<i64>().ok()?;
    Some((sent_ts, id))
}

#[cfg(all(test, feature = "server-notifications"))]
fn encode_notice_cursor(sent_ts: i64, id: i64) -> String {
    format!("{sent_ts}|{id}")
}

#[cfg(all(test, feature = "server-notifications"))]
mod cursor_tests {
    use super::{decode_notice_cursor, encode_notice_cursor};
    use synapse_services::server_notification_service::{
        decode_server_notification_cursor, encode_server_notification_cursor, ServerNotificationCursor,
    };

    #[test]
    fn test_notice_cursor_round_trip() {
        let cursor = encode_notice_cursor(1_700_000_000_000, 42);
        assert_eq!(decode_notice_cursor(Some(&cursor)), Some((1_700_000_000_000, 42)));
    }

    #[test]
    fn test_notice_cursor_rejects_invalid_value() {
        assert_eq!(decode_notice_cursor(Some("bad-cursor")), None);
        assert_eq!(decode_notice_cursor(Some("123|")), None);
    }

    #[test]
    fn test_notification_cursor_round_trip() {
        let cursor =
            encode_server_notification_cursor(&ServerNotificationCursor { created_ts: 1_700_000_000_000, id: 7 });
        assert_eq!(
            decode_server_notification_cursor(Some(&cursor)),
            Some(ServerNotificationCursor { created_ts: 1_700_000_000_000, id: 7 })
        );
    }

    #[test]
    fn test_notification_cursor_rejects_invalid_value() {
        assert_eq!(decode_server_notification_cursor(Some("bad-cursor")), None);
        assert_eq!(decode_server_notification_cursor(Some("123|")), None);
    }
}

/// See [`create_notification_router`].
pub fn create_notification_router() -> Router<crate::routes::AppState> {
    #[allow(unused_mut)] // `mut` needed when the `server-notifications` feature is enabled; unused otherwise.
    let mut router = Router::new();

    #[cfg(feature = "server-notifications")]
    {
        router = router
            .route("/_synapse/admin/v1/users/{user_id}/notification", get(get_user_notification))
            .route("/_synapse/admin/v1/users/{user_id}/notification", put(update_user_notification))
            .route("/_synapse/admin/v1/users/{user_id}/pushers", get(get_user_pushers))
            .route("/_synapse/admin/v1/users/{user_id}/pushers/{pushkey}", delete(delete_user_pusher));
    }

    #[cfg(feature = "server-notifications")]
    {
        router = router
            .route("/_synapse/admin/v1/notifications", post(create_notification))
            .route("/_synapse/admin/v1/notifications", get(list_notifications))
            .route("/_synapse/admin/v1/notifications/{notification_id}", get(get_notification))
            .route("/_synapse/admin/v1/notifications/{notification_id}", put(update_notification))
            .route("/_synapse/admin/v1/notifications/{notification_id}", delete(delete_notification))
            .route("/_synapse/admin/v1/notifications/{notification_id}/deactivate", put(deactivate_notification))
            .route("/_synapse/admin/v1/notifications/active", get(list_active_notifications))
            .route("/_synapse/admin/v1/send_server_notice", post(send_server_notice))
            .route("/_synapse/admin/v1/server_notices", get(get_server_notices))
            .route("/_synapse/admin/v1/server_notices/{notice_id}", get(get_server_notice))
            .route("/_synapse/admin/v1/server_notices/{notice_id}", delete(delete_server_notice));
    }

    router
}

#[cfg(feature = "server-notifications")]
/// U-2: admin notification/pusher maintenance is an *existence* lookup — the
/// admin operates on the target's stored rows even when the account is
/// deactivated (cleanup / audit), so this deliberately stays on the
/// row-existence predicate (`ensure_user_exists`), never the active one.
async fn ensure_user_exists(ctx: &AdminContext, user_id: &str) -> Result<(), ApiError> {
    ctx.user_service.ensure_user_exists(user_id).await
}

#[cfg(feature = "server-notifications")]
async fn ensure_target_users_exist(ctx: &AdminContext, user_ids: &[String]) -> Result<(), ApiError> {
    ctx.server_notification_service.ensure_target_users_exist(user_ids).await
}

/// The `ServerNoticeRequest` struct.
#[cfg(feature = "server-notifications")]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerNoticeRequest {
    /// The `user_id` field.
    pub user_id: String,
    /// The `content` field.
    pub content: NoticeContent,
}

/// The `NoticeContent` struct.
#[cfg(feature = "server-notifications")]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoticeContent {
    /// The `msgtype` field.
    pub msgtype: String,
    /// The `body` field.
    pub body: String,
}

/// The `UserNotificationRequest` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserNotificationRequest {
    /// The `is_enabled` field.
    pub is_enabled: bool,
}

/// The `UpdateNotificationRequest` struct.
#[cfg(feature = "server-notifications")]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateNotificationRequest {
    /// The `title` field.
    pub title: Option<String>,
    /// The `content` field.
    pub content: Option<String>,
    /// The `notification_type` field.
    pub notification_type: Option<String>,
    /// The `priority` field.
    pub priority: Option<i32>,
    /// The `target_audience` field.
    pub target_audience: Option<String>,
    /// The `target_user_ids` field.
    pub target_user_ids: Option<Vec<String>>,
    /// The `starts_at` field.
    pub starts_at: Option<i64>,
    /// The `expires_at` field.
    pub expires_at: Option<i64>,
    /// The `is_dismissable` field.
    pub is_dismissable: Option<bool>,
    /// The `action_url` field.
    pub action_url: Option<String>,
    /// The `action_text` field.
    pub action_text: Option<String>,
}

/// The `NotificationQuery` struct.
#[cfg(feature = "server-notifications")]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotificationQuery {
    /// The `audience` field.
    pub audience: Option<String>,
    /// The `limit` field.
    pub limit: Option<usize>,
    /// The `from` field.
    pub from: Option<String>,
}

/// See [`create_notification`].
#[cfg(feature = "server-notifications")]
#[axum::debug_handler]
pub async fn create_notification(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixJson(body): MatrixJson<CreateNotificationRequest>,
) -> Result<Json<Value>, ApiError> {
    let requested_target_user_ids = body.target_user_ids.clone().unwrap_or_default();
    ensure_target_users_exist(&ctx, &requested_target_user_ids).await?;

    let notification = ctx.server_notification_service.create_notification(body).await?;

    Ok(Json(json!(notification)))
}

/// See [`list_notifications`].
#[cfg(feature = "server-notifications")]
#[axum::debug_handler]
pub async fn list_notifications(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixQuery(query): MatrixQuery<NotificationQuery>,
) -> Result<Json<Value>, ApiError> {
    // S5 同族：只 `.min(100)` 会让 `?limit=-1` 下推成负 LIMIT（PostgreSQL 报错 ⇒ 500）。
    let limit = synapse_common::pagination::clamp_page_limit(query.limit.map(|v| v as i64), 50, 100);
    let cursor = decode_server_notification_cursor(query.from.as_deref());

    if query.from.is_some() && cursor.is_none() {
        return Err(ApiError::bad_request("Invalid from cursor".to_string()));
    }

    let (notifications, next_batch) =
        ctx.server_notification_service.list_all_notifications(query.audience.as_deref(), limit, cursor).await?;

    Ok(Json(json!({
        "notifications": notifications,
        "next_batch": next_batch
    })))
}

/// See [`get_notification`].
#[cfg(feature = "server-notifications")]
#[axum::debug_handler]
pub async fn get_notification(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(notification_id): MatrixPath<i64>,
) -> Result<Json<Value>, ApiError> {
    let notification = ctx.server_notification_service.get_notification(notification_id).await?;

    match notification {
        Some(n) => Ok(Json(json!(n))),
        None => Err(ApiError::not_found("Notification not found".to_string())),
    }
}

/// See [`update_notification`].
#[cfg(feature = "server-notifications")]
#[axum::debug_handler]
pub async fn update_notification(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(notification_id): MatrixPath<i64>,
    MatrixJson(body): MatrixJson<UpdateNotificationRequest>,
) -> Result<Json<Value>, ApiError> {
    let existing = ctx.server_notification_service.get_notification(notification_id).await?;

    let existing = match existing {
        Some(n) => n,
        None => return Err(ApiError::not_found("Notification not found".to_string())),
    };

    let requested_target_user_ids = body.target_user_ids.clone().unwrap_or_default();
    ensure_target_users_exist(&ctx, &requested_target_user_ids).await?;

    let update_request = CreateNotificationRequest {
        title: body.title.unwrap_or(existing.title),
        content: body.content.unwrap_or(existing.content),
        notification_type: body.notification_type.or(Some(existing.notification_type)),
        priority: body.priority.or(Some(existing.priority)),
        target_audience: body.target_audience.or(Some(existing.target_audience)),
        target_user_ids: body.target_user_ids,
        starts_at: body.starts_at.or(existing.starts_at),
        expires_at: body.expires_at.or(existing.expires_at),
        is_dismissable: body.is_dismissable.or(Some(existing.is_dismissable)),
        action_url: body.action_url.or(existing.action_url),
        action_text: body.action_text.or(existing.action_text),
        created_by: existing.created_by,
    };

    let notification = ctx.server_notification_service.update_notification(notification_id, update_request).await?;

    Ok(Json(json!(notification)))
}

/// See [`delete_notification`].
#[cfg(feature = "server-notifications")]
#[axum::debug_handler]
pub async fn delete_notification(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(notification_id): MatrixPath<i64>,
) -> Result<Json<Value>, ApiError> {
    let deleted = ctx.server_notification_service.delete_notification(notification_id).await?;

    if !deleted {
        return Err(ApiError::not_found("Notification not found".to_string()));
    }

    Ok(Json(json!({})))
}

/// See [`deactivate_notification`].
#[cfg(feature = "server-notifications")]
#[axum::debug_handler]
pub async fn deactivate_notification(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(notification_id): MatrixPath<i64>,
) -> Result<Json<Value>, ApiError> {
    let deactivated = ctx.server_notification_service.deactivate_notification(notification_id).await?;

    if !deactivated {
        return Err(ApiError::not_found("Notification not found".to_string()));
    }

    Ok(Json(json!({ "is_enabled": false })))
}

/// Query parameters for [`list_active_notifications`].
#[cfg(feature = "server-notifications")]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActiveNotificationQuery {
    /// The `limit` field.
    pub limit: Option<usize>,
}

/// See [`list_active_notifications`].
#[cfg(feature = "server-notifications")]
#[axum::debug_handler]
pub async fn list_active_notifications(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixQuery(query): MatrixQuery<ActiveNotificationQuery>,
) -> Result<Json<Value>, ApiError> {
    // BE-24: 与兄弟列表端点一致的上下限；`?limit=-1` 不能下推成负 LIMIT。
    // 响应保持文档化的裸数组契约（`docs/sdk/admin.md`），因此不引入游标。
    let limit = synapse_common::pagination::clamp_page_limit(query.limit.map(|v| v as i64), 50, 100);
    let notifications = ctx.server_notification_service.list_active_notifications(limit).await?;

    Ok(Json(json!(notifications)))
}

/// See [`send_server_notice`].
#[cfg(feature = "server-notifications")]
#[axum::debug_handler]
pub async fn send_server_notice(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixJson(body): MatrixJson<ServerNoticeRequest>,
) -> Result<Json<Value>, ApiError> {
    let target_user = ctx.user_service.get_user_by_identifier(&body.user_id).await?;
    let Some(target_user) = target_user else {
        return Err(ApiError::not_found("User not found".to_string()));
    };

    let (room_id, event_id, notice_id) = ctx
        .server_notification_service
        .send_server_notice(&target_user.user_id, &target_user.displayname, &body.content.msgtype, &body.content.body)
        .await?;

    Ok(Json(json!({ "event_id": event_id, "room_id": room_id, "notice_id": notice_id })))
}

/// See [`get_server_notices`].
#[cfg(feature = "server-notifications")]
#[axum::debug_handler]
pub async fn get_server_notices(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixQuery(query): MatrixQuery<ServerNoticesQuery>,
) -> Result<Json<Value>, ApiError> {
    // S5 同族：负值必须夹到 1，否则 `LIMIT -1` 让查询报错（500）。
    let limit = synapse_common::pagination::clamp_page_limit(query.limit.map(|v| v as i64), 10, 50);
    let cursor = decode_notice_cursor(query.from.as_deref());

    let (notice_list, total, next_batch) =
        ctx.server_notification_service.get_server_notices_paginated(cursor, limit).await?;

    Ok(Json(json!({
        "notices": notice_list,
        "total": total,
        "next_batch": next_batch
    })))
}

/// The `ServerNoticesQuery` struct.
#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ServerNoticesQuery {
    /// The `limit` field.
    pub limit: Option<u32>,
    /// The `from` field.
    pub from: Option<String>,
}

/// See [`get_server_notice`].
#[cfg(feature = "server-notifications")]
#[axum::debug_handler]
pub async fn get_server_notice(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(notice_id): MatrixPath<i64>,
) -> Result<Json<Value>, ApiError> {
    let notice = ctx.server_notification_service.get_server_notice_by_id(notice_id).await?;

    match notice {
        Some(notice) => Ok(Json(notice)),
        None => Err(ApiError::not_found("Server notice not found".to_string())),
    }
}

/// See [`delete_server_notice`].
#[cfg(feature = "server-notifications")]
#[axum::debug_handler]
pub async fn delete_server_notice(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(notice_id): MatrixPath<i64>,
) -> Result<Json<Value>, ApiError> {
    ctx.server_notification_service.delete_server_notice(notice_id).await?;

    Ok(Json(json!({})))
}

/// See [`get_user_notification`].
#[cfg(feature = "server-notifications")]
#[axum::debug_handler]
pub async fn get_user_notification(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    ensure_user_exists(&ctx, &user_id).await?;

    let setting = ctx.server_notification_service.get_user_notification_setting(&user_id).await?;

    match setting {
        Some(enabled) => Ok(Json(json!({ "enabled": enabled }))),
        None => Ok(Json(json!({ "enabled": true }))),
    }
}

/// See [`update_user_notification`].
#[cfg(feature = "server-notifications")]
#[axum::debug_handler]
pub async fn update_user_notification(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(user_id): MatrixPath<UserId>,
    MatrixJson(body): MatrixJson<UserNotificationRequest>,
) -> Result<Json<Value>, ApiError> {
    ensure_user_exists(&ctx, &user_id).await?;

    ctx.server_notification_service.upsert_user_notification_setting(&user_id, body.is_enabled).await?;

    Ok(Json(json!({ "is_enabled": body.is_enabled })))
}

/// See [`get_user_pushers`].
#[cfg(feature = "server-notifications")]
#[axum::debug_handler]
pub async fn get_user_pushers(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    ensure_user_exists(&ctx, &user_id).await?;

    let pusher_list = ctx.server_notification_service.get_user_pushers(&user_id).await?;

    Ok(Json(json!({ "pushers": pusher_list, "total": pusher_list.len() })))
}

/// See [`delete_user_pusher`].
#[cfg(feature = "server-notifications")]
#[axum::debug_handler]
pub async fn delete_user_pusher(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath((user_id, pushkey)): MatrixPath<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    ensure_user_exists(&ctx, &user_id).await?;

    let deleted = ctx.server_notification_service.delete_user_pusher(&user_id, &pushkey).await?;

    if !deleted {
        return Err(ApiError::not_found("Pusher not found".to_string()));
    }

    Ok(Json(json!({})))
}
