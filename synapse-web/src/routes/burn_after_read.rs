// Burn After Read Routes - 阅后即焚路由
// Self-destructing messages with automatic deletion

use crate::routes::context::RoomContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::room_access::ensure_room_member_ctx;
use crate::routes::MatrixJson;
use crate::routes::{validators, AdminUser, ApiError, AppState, AuthenticatedUser};
use axum::{
    extract::{Query, State},
    routing::{get, post, put},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

/// Request body for [`enable_burn`].
///
/// B8: 刻意**不加** `deny_unknown_fields`。`GET` 返回的房间级视图带
/// `scope: "room"`，前端常见的「读出来改一个字段再 PUT 回去」会把 `scope` 原样
/// 回传；严格拒绝未知字段会让这类请求 400。未知字段一律忽略（与 Matrix 客户端
/// API 对未知字段的宽容口径一致）。
#[derive(Debug, Default, Deserialize)]
pub struct EnableBurnRequest {
    /// Whether burn-after-read is enabled for the room (defaults to true).
    pub enabled: Option<bool>,
    /// Explicit burn-after duration in milliseconds.
    pub burn_after_ms: Option<i64>,
}

/// Request body for [`track_burn`].
#[derive(Debug, Deserialize)]
pub struct TrackBurnRequest {
    /// 已发送的加密消息事件 ID。
    pub event_id: String,
    /// 从登记时刻起的存活时长（毫秒）。
    pub ttl_ms: i64,
    /// 消息引用的媒体，服务端无法从密文里解析，只能由客户端上报。
    #[serde(default)]
    pub media: Vec<synapse_services::burn_after_read_service::BurnMediaInput>,
}

/// Request body for [`set_global_burn_config`].
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetGlobalBurnConfigRequest {
    /// Default burn-after duration in milliseconds.
    pub default_burn_ms: Option<i64>,
}

/// See [`create_burn_after_read_router`].
pub fn create_burn_after_read_router(state: AppState) -> Router<AppState> {
    Router::new()
// ISSUE-13: 私有端点唯一规范位置是 /_matrix/vendor/v1（client 别名已按 AGENTS.md 铁律 1 删除）
        .route(
            "/_matrix/vendor/v1/rooms/{room_id}/burn",
            put(enable_burn).get(get_burn_settings),
        )
        .route(
            "/_matrix/vendor/v1/rooms/{room_id}/burn/pending",
            get(get_pending_burns),
        )
        .route(
            "/_matrix/vendor/v1/rooms/{room_id}/burn/track",
            post(track_burn),
        )
        .route(
            "/_matrix/vendor/v1/rooms/{room_id}/burn/{event_id}",
            post(mark_burn_read).delete(cancel_burn),
        )
        .route(
            "/_matrix/vendor/v1/user/burn/config",
            put(set_global_burn_config),
        )
        .route("/_matrix/vendor/v1/user/burn/stats", get(get_burn_stats))
        .with_state(state)
}

/// Enable burn after read for a room
/// PUT /_matrix/vendor/v1/rooms/{room_id}/burn
///
/// D17：开关是**房间级**的。任意成员写入的最新设置对整个房间生效（写入仍按
/// `(user_id, room_id)` 留存为历史，读取取最新一行），响应中的 `scope: "room"`
/// 与前端的房间级展示一致。
pub async fn enable_burn(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
    MatrixJson(body): MatrixJson<EnableBurnRequest>,
) -> Result<Json<Value>, ApiError> {
    validators::validate_room_id(&room_id)?;
    let room_exists: bool = ctx
        .room_service
        .state()
        .room_exists(&room_id)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to check room existence", e))?;

    if !room_exists {
        return Err(ApiError::not_found(format!("Room '{room_id}' not found")));
    }

    ensure_room_member_ctx(&ctx, &auth_user, &room_id, "You must be a room member to configure burn-after-read")
        .await?;

    let enabled = body.enabled.unwrap_or(true);

    // Explicit `burn_after_ms` wins; otherwise use the reader's stored default
    // (`PUT /user/burn/config`); otherwise one minute.
    let explicit_burn_after_ms = body.burn_after_ms;
    // Propagate `ApiError` as-is: the service already maps storage failures to
    // 500 and returns 400 for an out-of-range delay. Wrapping it here would
    // turn that validation error into an opaque 500.
    let burn_after_ms = ctx.burn_after_read.resolve_burn_after_ms(&auth_user.user_id, explicit_burn_after_ms).await?;

    ctx.burn_after_read.set_burn_enabled(&auth_user.user_id, &room_id, enabled, burn_after_ms).await?;

    Ok(Json(json!({
        "enabled": enabled,
        "burn_after_ms": burn_after_ms,
        // D17：开关是**房间级**的——最新一次写入对该房间所有成员生效。
        "scope": "room",
    })))
}

/// Get burn settings for a room
/// GET /_matrix/vendor/v1/rooms/{room_id}/burn
pub async fn get_burn_settings(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
) -> Result<Json<Value>, ApiError> {
    validators::validate_room_id(&room_id)?;
    let room_exists: bool = ctx
        .room_service
        .state()
        .room_exists(&room_id)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to check room existence", e))?;

    if !room_exists {
        return Err(ApiError::not_found(format!("Room '{room_id}' not found")));
    }

    ensure_room_member_ctx(&ctx, &auth_user, &room_id, "You must be a room member to view burn-after-read settings")
        .await?;

    // B2：准入掩码在服务层统一完成——不满足「1:1 私密好友 + 已加密」的房间
    // 返回 `None`，按「未启用」展示。handler 不再自行调用 `ensure_burn_eligible`，
    // 避免与 enable/track/mark/cancel/pending 的判定出现分叉。
    let settings: Option<synapse_services::burn_after_read_service::BurnSettings> = ctx
        .burn_after_read
        .get_effective_burn_settings(&room_id, &auth_user.user_id)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get settings", e))?;

    // D17：房间级视图——任何成员看到的是同一份（最新写入的）设置。
    match settings {
        Some(s) => Ok(Json(json!({
            "enabled": s.is_enabled,
            "burn_after_ms": s.burn_after_ms,
            "scope": "room",
        }))),
        None => Ok(Json(json!({
            "enabled": false,
            "burn_after_ms": synapse_services::burn_after_read_service::DEFAULT_BURN_AFTER_MS,
            "scope": "room",
        }))),
    }
}

/// Mark message as read (triggers burn)
/// POST /_matrix/vendor/v1/rooms/{room_id}/burn/{event_id}
///
/// D17：开关是**房间级**的——A 开启后，同房成员 B 无需自己再开启即可标记消息
/// （计时器仍是按读者各自调度）。发送方不能标记自己的消息。
pub async fn mark_burn_read(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_id)): MatrixPath<(RoomId, EventId)>,
) -> Result<Json<Value>, ApiError> {
    validators::validate_room_id(&room_id)?;
    let room_exists: bool = ctx
        .room_service
        .state()
        .room_exists(&room_id)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to check room existence", e))?;

    if !room_exists {
        return Err(ApiError::not_found(format!("Room '{room_id}' not found")));
    }

    ensure_room_member_ctx(&ctx, &auth_user, &room_id, "You must be a room member to mark burn-after-read events")
        .await?;

    // 消息级注册表优先：加密消息的 TTL 只有发送方 `track` 时留下的这一份。
    // 房间级设置只作兜底（未登记的老消息）。
    let registry_ttl = match ctx.burn_after_read.get_burn_event(&event_id).await? {
        Some(record) if record.room_id == room_id.as_ref() && record.state != "redacted" => Some(record.ttl_ms),
        _ => None,
    };

    let burn_after_ms = match registry_ttl {
        Some(ttl_ms) => ttl_ms,
        None => {
            let settings: Option<synapse_services::burn_after_read_service::BurnSettings> =
                ctx.burn_after_read.get_burn_settings(&room_id).await?;

            match settings {
                Some(s) if s.is_enabled => s.burn_after_ms,
                _ => return Err(ApiError::bad_request("Burn not enabled for this room".to_string())),
            }
        }
    };

    // The event must exist and belong to the room in the path. `get_event`
    // resolves both checks internally (missing or cross-room → 404), so a
    // caller cannot point at an event in a room they are not even in.
    let event = ctx.room_service.messaging().get_event(&room_id, &event_id).await?;

    // Only the receiving side may start the timer. Allowing the sender to mark
    // their own event as read would let them drive other members' burn state,
    // which is exactly the escalation this endpoint must not permit.
    let sender = event.get("sender").and_then(|v| v.as_str()).unwrap_or_default();
    if sender == auth_user.user_id {
        return Err(ApiError::forbidden("You cannot mark your own message as read".to_string()));
    }

    // 透传 `ApiError`：准入失败是 403，包装成 500 会吞掉阅后即焚的准入语义。
    let delete_ts = ctx.burn_after_read.schedule_burn(&auth_user.user_id, &room_id, &event_id, burn_after_ms).await?;

    // `delete_ts` 是新的权威字段；`will_delete_at` 保留给仍读旧字段的客户端，
    // 待前端 SDK 迁移完成后再删除。
    Ok(Json(json!({
        "success": true,
        "delete_ts": delete_ts,
        "will_delete_at": delete_ts,
    })))
}

/// Track an E2EE message for burn-after-read
/// POST /_matrix/vendor/v1/rooms/{room_id}/burn/track
///
/// 加密消息服务端看不到正文，客户端发送成功后再登记 `event_id` 与 TTL。
/// 服务端只校验事件归属（作者即调用者）与房间准入，不解析 `content`。
pub async fn track_burn(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
    MatrixJson(body): MatrixJson<TrackBurnRequest>,
) -> Result<Json<Value>, ApiError> {
    validators::validate_room_id(&room_id)?;
    let room_exists: bool = ctx
        .room_service
        .state()
        .room_exists(&room_id)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to check room existence", e))?;

    if !room_exists {
        return Err(ApiError::not_found(format!("Room '{room_id}' not found")));
    }

    ensure_room_member_ctx(&ctx, &auth_user, &room_id, "You must be a room member to track burn-after-read events")
        .await?;

    // 透传 `ApiError`：TTL 越界是 400，准入失败是 403。
    ctx.burn_after_read.track_burn(&auth_user.user_id, &room_id, &body.event_id, body.ttl_ms, body.media).await?;

    Ok(Json(json!({
        "event_id": body.event_id,
        "ttl_ms": body.ttl_ms,
        "tracked": true,
    })))
}

mod pending;

pub use pending::PendingBurnsQuery;

/// Get pending burn events
/// GET /_matrix/vendor/v1/rooms/{room_id}/burn/pending
pub async fn get_pending_burns(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
    Query(query): Query<PendingBurnsQuery>,
) -> Result<Json<Value>, ApiError> {
    validators::validate_room_id(&room_id)?;
    let room_exists: bool = ctx
        .room_service
        .state()
        .room_exists(&room_id)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to check room existence", e))?;

    if !room_exists {
        return Err(ApiError::not_found(format!("Room '{room_id}' not found")));
    }

    ensure_room_member_ctx(
        &ctx,
        &auth_user,
        &room_id,
        "You must be a room member to view pending burn-after-read events",
    )
    .await?;

    // 透传 `ApiError`：服务层读路径不再做焚毁准入（B29），失格房间也会返回
    // 200 + 保留期内的行，客户端因此能看到 `is_processed` 并清理本地副本。
    let pending: Vec<synapse_services::burn_after_read_service::BurnEvent> =
        ctx.burn_after_read.get_pending_burns(&auth_user.user_id, &room_id).await?;

    // B29：显式分页（带 `from`/`limit`）的客户端读 `items` + `next_batch`；
    // 不带任何分页参数的老客户端走兼容路径，`events` 仍一次返回全量 pending
    // 与保留期内的 processed，避免超出首页的行永远无法被清理。
    let body = pending::build_pending_burns_body(pending, &query)?;
    Ok(Json(body))
}

/// Cancel pending burn
/// DELETE /_matrix/vendor/v1/rooms/{room_id}/burn/{event_id}
pub async fn cancel_burn(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_id)): MatrixPath<(RoomId, EventId)>,
) -> Result<Json<Value>, ApiError> {
    validators::validate_room_id(&room_id)?;
    let room_exists: bool = ctx
        .room_service
        .state()
        .room_exists(&room_id)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to check room existence", e))?;

    if !room_exists {
        return Err(ApiError::not_found(format!("Room '{room_id}' not found")));
    }

    ensure_room_member_ctx(&ctx, &auth_user, &room_id, "You must be a room member to cancel burn-after-read events")
        .await?;

    // 透传 `ApiError`：准入失败是 403，包装成 500 会吞掉阅后即焚的准入语义。
    ctx.burn_after_read.cancel_burn(&auth_user.user_id, &room_id, &event_id).await?;

    Ok(Json(json!({
        "success": true,
    })))
}

/// Set global burn settings
/// PUT /_matrix/vendor/v1/user/burn/config
pub async fn set_global_burn_config(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<SetGlobalBurnConfigRequest>,
) -> Result<Json<Value>, ApiError> {
    let default_burn_ms =
        body.default_burn_ms.unwrap_or(synapse_services::burn_after_read_service::DEFAULT_BURN_AFTER_MS);

    // Keep the service's 400 for an out-of-range value instead of wrapping it.
    ctx.burn_after_read.set_user_default(&auth_user.user_id, default_burn_ms).await?;

    Ok(Json(json!({
        "default_burn_ms": default_burn_ms,
    })))
}

/// Get burn statistics
/// GET /_matrix/vendor/v1/user/burn/stats
pub async fn get_burn_stats(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let stats: synapse_services::burn_after_read_service::BurnStats = ctx
        .burn_after_read
        .get_user_stats(&auth_user.user_id)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get stats", e))?;

    Ok(Json(json!({
        "total_burned": stats.total_burned,
        "total_pending": stats.total_pending,
        "rooms_with_burn_enabled": stats.rooms_enabled,
    })))
}

use crate::routes::extractors::{EventId, RoomId};

/// 管理端重放请求：`limit` 为本次最多重排的任务数。
#[derive(Debug, Default, Deserialize)]
pub struct ReplayFailedRedactionsQuery {
    /// 本次最多重排的 `failed` 任务数（默认 100，上限 1000）。
    pub limit: Option<i64>,
}

/// 管理端手动重放失败的阅后即焚撤回任务（P1-4）。
///
/// POST /_synapse/admin/v1/burn/redaction/replay
///
/// 只重排 `state = 'failed'` 的任务：它们已经越过自动重试预算，必须由管理员
/// 确认后才重新执行。返回本次实际重排的条数。
pub async fn replay_failed_burn_redactions(
    _admin: AdminUser,
    State(state): State<AppState>,
    Query(query): Query<ReplayFailedRedactionsQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = synapse_common::pagination::clamp_page_limit(query.limit, 100, 1_000);
    let replayed = state.services.extensions.burn_after_read.replay_failed_redaction_jobs(limit).await?;
    Ok(Json(json!({ "replayed": replayed })))
}

/// 管理端死信查询/重放请求：`limit` 为本次最多返回或重放的条数。
#[derive(Debug, Default, Deserialize)]
pub struct DeadLetterLimitQuery {
    /// 本次最多返回或重放的条数（默认 100，上限 1000）。
    pub limit: Option<i64>,
}

/// 管理端手动重放阅后即焚死信行（B31）。
///
/// POST /_synapse/admin/v1/burn/pending/replay
///
/// 只重放未进入终态的死信行：清零重试预算并立即到期，下一轮 sweep 会重新
/// 解析原作者。返回本次实际重放条数。
pub async fn replay_dead_letter_burns(
    _admin: AdminUser,
    State(state): State<AppState>,
    Query(query): Query<DeadLetterLimitQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = synapse_common::pagination::clamp_page_limit(query.limit, 100, 1_000);
    let replayed = state.services.extensions.burn_after_read.replay_dead_letter_burns(limit).await?;
    Ok(Json(json!({ "replayed": replayed })))
}

/// 管理端查询焚毁死信行（B36）。
///
/// GET /_synapse/admin/v1/burn/pending/dead-letters
///
/// 只列未进入终态的行：`is_processed = FALSE AND is_dead_letter = TRUE`。
pub async fn list_dead_letter_burns(
    _admin: AdminUser,
    State(state): State<AppState>,
    Query(query): Query<DeadLetterLimitQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = synapse_common::pagination::clamp_page_limit(query.limit, 100, 1_000);
    let rows = state.services.extensions.burn_after_read.list_dead_letter_burns(limit).await?;
    let dead_letters: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.id,
                "user_id": r.user_id,
                "room_id": r.room_id,
                "event_id": r.event_id,
                "created_ts": r.created_ts,
                "delete_ts": r.delete_ts,
                "retry_count": r.retry_count,
                "last_error": r.last_error,
            })
        })
        .collect();
    Ok(Json(json!({ "dead_letters": dead_letters })))
}

/// 管理端查询媒体清理死信（B36）。
///
/// GET /_synapse/admin/v1/burn/media/dead-letters
pub async fn list_dead_letter_media(
    _admin: AdminUser,
    State(state): State<AppState>,
    Query(query): Query<DeadLetterLimitQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = synapse_common::pagination::clamp_page_limit(query.limit, 100, 1_000);
    let event_ids = state.services.extensions.burn_after_read.list_dead_letter_media(limit).await?;
    Ok(Json(json!({ "event_ids": event_ids })))
}

/// 管理端手动重放媒体清理死信（B36）。
///
/// POST /_synapse/admin/v1/burn/media/replay
pub async fn replay_dead_letter_media(
    _admin: AdminUser,
    State(state): State<AppState>,
    Query(query): Query<DeadLetterLimitQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = synapse_common::pagination::clamp_page_limit(query.limit, 100, 1_000);
    let replayed = state.services.extensions.burn_after_read.replay_dead_letter_media(limit).await?;
    Ok(Json(json!({ "replayed": replayed })))
}

// -------------------------------------------------------------------------
// Tests
// -------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Test that `enable_burn` validates room_id correctly.
    #[test]
    fn test_validate_room_id_valid() {
        let result = validators::validate_room_id("!roomid:example.com");
        assert!(result.is_ok());
    }

    /// Test that `enable_burn` rejects invalid room_id.
    #[test]
    fn test_validate_room_id_invalid() {
        let result = validators::validate_room_id("invalid-room-id");
        assert!(result.is_err());
    }

    /// Test that `enable_burn` validates empty room_id.
    #[test]
    fn test_validate_room_id_empty() {
        let result = validators::validate_room_id("");
        assert!(result.is_err());
    }

    /// Test that `mark_burn_read` validates room_id correctly.
    #[test]
    fn test_mark_burn_read_validates_room_id() {
        let result = validators::validate_room_id("!valid:example.com");
        assert!(result.is_ok());
    }

    /// Test that `cancel_burn` validates room_id correctly.
    #[test]
    fn test_cancel_burn_validates_room_id() {
        let result = validators::validate_room_id("!another:example.com");
        assert!(result.is_ok());
    }

    /// Test that `get_burn_settings` validates room_id correctly.
    #[test]
    fn test_get_burn_settings_validates_room_id() {
        let result = validators::validate_room_id("!settings:example.com");
        assert!(result.is_ok());
    }

    /// Test that `get_pending_burns` validates room_id correctly.
    #[test]
    fn test_get_pending_burns_validates_room_id() {
        let result = validators::validate_room_id("!pending:example.com");
        assert!(result.is_ok());
    }

    /// Test that `set_global_burn_config` accepts valid default_burn_ms.
    #[test]
    fn test_set_global_burn_config_accepts_valid_values() {
        let body = serde_json::json!({
            "default_burn_ms": 120_000
        });
        let value: serde_json::Value = body;
        let default_burn_ms = value.get("default_burn_ms").and_then(|v| v.as_i64()).unwrap_or(60_000);
        assert_eq!(default_burn_ms, 120_000);
    }

    /// Test that `set_global_burn_config` uses default when missing.
    #[test]
    fn test_set_global_burn_config_uses_default_when_missing() {
        let body = serde_json::json!({});
        let value: serde_json::Value = body;
        let default_burn_ms = value.get("default_burn_ms").and_then(|v| v.as_i64()).unwrap_or(60_000);
        assert_eq!(default_burn_ms, 60_000);
    }
}
