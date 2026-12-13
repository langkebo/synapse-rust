use crate::routes::context::RoomContext;
#[cfg(feature = "voip-tracking")]
use crate::routes::extractors::MatrixPath;
#[cfg(feature = "voip-tracking")]
use crate::routes::response_helpers::empty_json;
use crate::routes::AuthenticatedUser;
#[cfg(feature = "voip-tracking")]
use crate::routes::MatrixJson;
#[cfg(feature = "voip-tracking")]
use crate::routes::{ensure_room_member_ctx, validate_room_id};
use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};
use synapse_common::error::ApiError;

/// The `TurnServerResponse` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnServerResponse {
    /// The `username` field.
    pub username: String,
    /// The `password` field.
    pub password: String,
    /// The `uris` field.
    pub uris: Vec<String>,
    /// The `ttl` field.
    pub ttl: i64,
}

/// The `VoipConfigResponse` struct.
#[derive(Debug, Clone, Serialize)]
pub struct VoipConfigResponse {
    /// The `turn_servers` field.
    pub turn_servers: Option<Vec<TurnServerResponse>>,
    /// The `stun_servers` field.
    pub stun_servers: Option<Vec<String>>,
}

/// See [`get_turn_server`].
// reason: axum handler 必须保持 `async fn` 才能满足 `Handler`/路由约束，函数体无 `await` 不代表可以去掉 `async`
#[allow(clippy::unused_async)]
pub async fn get_turn_server(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<TurnServerResponse>, ApiError> {
    let voip_service = &ctx.rtc_domain_service.infra;

    if !voip_service.is_enabled() {
        return Ok(Json(TurnServerResponse {
            username: String::new(),
            password: String::new(),
            uris: Vec::new(),
            ttl: 0,
        }));
    }

    if auth_user.is_guest && !voip_service.can_guest_use_turn() {
        return Err(ApiError::forbidden("Guest access to TURN server is disabled"));
    }

    let creds = voip_service.generate_turn_credentials(&auth_user.user_id)?;

    Ok(Json(TurnServerResponse {
        username: creds.username,
        password: creds.password,
        uris: creds.uris,
        ttl: creds.ttl,
    }))
}

/// See [`get_voip_config`].
// reason: axum handler 必须保持 `async fn` 才能满足 `Handler`/路由约束，函数体无 `await` 不代表可以去掉 `async`
#[allow(clippy::unused_async)]
pub async fn get_voip_config(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<VoipConfigResponse>, ApiError> {
    let voip_service = &ctx.rtc_domain_service.infra;

    if !voip_service.is_enabled() {
        // Return an empty array instead of null so clients can always index into `turn_servers`.
        return Ok(Json(VoipConfigResponse { turn_servers: Some(Vec::new()), stun_servers: None }));
    }

    let settings = voip_service.get_settings();
    let stun_servers = if !settings.stun_uris.is_empty() { Some(settings.stun_uris) } else { None };

    let turn_servers = if settings.turn_uris.is_empty() {
        // No TURN URIs configured — return an empty array rather than null.
        Some(Vec::new())
    } else if let (Some(username), Some(password)) = (settings.turn_username, settings.turn_password) {
        // Static shared credentials.
        Some(vec![TurnServerResponse { username, password, uris: settings.turn_uris, ttl: 86400 }])
    } else {
        // HMAC / dynamic credentials: generate them the same way /voip/turnServer does.
        // If credential generation fails (e.g. shared secret not configured), fall back to an
        // empty array rather than null so the response shape stays stable for clients.
        match voip_service.generate_turn_credentials(&auth_user.user_id) {
            Ok(creds) => Some(vec![TurnServerResponse {
                username: creds.username,
                password: creds.password,
                uris: creds.uris,
                ttl: creds.ttl,
            }]),
            Err(_) => Some(Vec::new()),
        }
    };

    Ok(Json(VoipConfigResponse { turn_servers, stun_servers }))
}

/// See [`get_turn_credentials_guest`].
// reason: axum handler 必须保持 `async fn` 才能满足 `Handler`/路由约束，函数体无 `await` 不代表可以去掉 `async`
#[allow(clippy::unused_async)]
pub async fn get_turn_credentials_guest(
    State(ctx): State<RoomContext>,
    _auth_user: AuthenticatedUser,
) -> Result<Json<TurnServerResponse>, ApiError> {
    let voip_service = &ctx.rtc_domain_service.infra;

    if !voip_service.is_enabled() {
        return Err(ApiError::not_found("VoIP/TURN service is not configured"));
    }

    if !voip_service.can_guest_use_turn() {
        return Err(ApiError::forbidden("Guest access to TURN server is disabled"));
    }

    let creds = voip_service.generate_turn_credentials("@guest:anonymous")?;

    Ok(Json(TurnServerResponse {
        username: creds.username,
        password: creds.password,
        uris: creds.uris,
        ttl: creds.ttl,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_turn_server_response_serialization() {
        let response = TurnServerResponse {
            username: "test_user".to_string(),
            password: "test_password".to_string(),
            uris: vec!["turn:turn.example.com:3478".to_string()],
            ttl: 3600,
        };

        let json = serde_json::to_string(&response).unwrap();
        assert!(json.contains("test_user"));
        assert!(json.contains("test_password"));
        assert!(json.contains("3600"));
    }

    #[test]
    fn test_voip_config_response() {
        let response = VoipConfigResponse {
            turn_servers: Some(vec![TurnServerResponse {
                username: "user".to_string(),
                password: "pass".to_string(),
                uris: vec!["turn:example.com:3478".to_string()],
                ttl: 3600,
            }]),
            stun_servers: Some(vec!["stun:stun.example.com:3478".to_string()]),
        };

        let json = serde_json::to_string(&response).unwrap();
        assert!(json.contains("turn_servers"));
        assert!(json.contains("stun_servers"));
    }
}

// ============================================================================
// VOIP Call Event Handlers (MSC3079) — requires voip-tracking feature
// ============================================================================

#[cfg(feature = "voip-tracking")]
use synapse_services::rtc::call::{CallAnswerEvent, CallCandidatesEvent, CallHangupEvent, CallInviteEvent};

#[cfg(feature = "voip-tracking")]
async fn ensure_call_room_member(
    ctx: &RoomContext,
    auth_user: &AuthenticatedUser,
    room_id: &str,
) -> Result<(), ApiError> {
    validate_room_id(room_id)?;
    ensure_room_member_ctx(ctx, auth_user, room_id, "You must be a member of this room to access call ctx").await
}

/// Call invite event
///
/// `m.call.*` 挂在 `/send/{event_type}/{txn_id}` 上，幂等语义与普通消息一致：
/// 同一个 `txn_id` 重发必须返回首轮写入的 `event_id`，不能重复落事件。
#[cfg(feature = "voip-tracking")]
#[axum::debug_handler]
pub async fn call_invite(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, txn_id)): MatrixPath<(String, String)>,
    MatrixJson(content): MatrixJson<CallInviteEvent>,
) -> Result<Json<serde_json::Value>, ApiError> {
    ensure_call_room_member(&ctx, &auth_user, &room_id).await?;

    // 先查 txn 标记：重放要在任何副作用之前短路，否则 `handle_invite` 会先报会话已存在。
    let messaging = ctx.room_service.messaging();
    if let Some(existing) = messaging.begin_txn(&auth_user.user_id, &room_id, &txn_id).await? {
        return Ok(Json(serde_json::json!({ "event_id": existing })));
    }

    ctx.rtc_domain_service.call.handle_invite(&room_id, &auth_user.user_id, content.clone()).await?;

    let content_value = serde_json::to_value(content).unwrap_or_default();
    // 写事件与登记 txn 标记在同一事务里，并发重试也只会落一条事件（输家取回赢家的 event_id）。
    let stored =
        messaging.send_message_with_txn(&room_id, &auth_user.user_id, "m.call.invite", &content_value, &txn_id).await?;

    Ok(Json(stored))
}

/// Call candidates event
///
/// 不登记 txn 标记：本端点只写 `call_candidates`、不写房间事件，没有可以挂
/// dedup 的 `event_id`。重放安全由 `handle_candidates` 的候选去重保证。
#[cfg(feature = "voip-tracking")]
#[axum::debug_handler]
pub async fn call_candidates(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, _txn_id)): MatrixPath<(String, String)>,
    MatrixJson(content): MatrixJson<CallCandidatesEvent>,
) -> Result<Json<serde_json::Value>, ApiError> {
    ensure_call_room_member(&ctx, &auth_user, &room_id).await?;

    ctx.rtc_domain_service.call.handle_candidates(&room_id, &auth_user.user_id, content).await?;

    Ok(empty_json())
}

/// Call answer event
///
/// 与 `call_invite` 相同：`txn_id` 重发返回首轮的 `event_id`。
#[cfg(feature = "voip-tracking")]
#[axum::debug_handler]
pub async fn call_answer(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, txn_id)): MatrixPath<(String, String)>,
    MatrixJson(content): MatrixJson<CallAnswerEvent>,
) -> Result<Json<serde_json::Value>, ApiError> {
    ensure_call_room_member(&ctx, &auth_user, &room_id).await?;

    let messaging = ctx.room_service.messaging();
    if let Some(existing) = messaging.begin_txn(&auth_user.user_id, &room_id, &txn_id).await? {
        return Ok(Json(serde_json::json!({ "event_id": existing })));
    }

    ctx.rtc_domain_service.call.handle_answer(&room_id, &auth_user.user_id, content.clone()).await?;

    let content_value = serde_json::to_value(content).unwrap_or_default();
    let stored =
        messaging.send_message_with_txn(&room_id, &auth_user.user_id, "m.call.answer", &content_value, &txn_id).await?;

    Ok(Json(stored))
}

/// Call hangup event
///
/// 不登记 txn 标记（同 `call_candidates`）；`handle_hangup` 对已结束的会话是
/// 空操作，因此重放不会重复计数或改状态。
#[cfg(feature = "voip-tracking")]
#[axum::debug_handler]
pub async fn call_hangup(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, _txn_id)): MatrixPath<(String, String)>,
    MatrixJson(content): MatrixJson<CallHangupEvent>,
) -> Result<Json<serde_json::Value>, ApiError> {
    ensure_call_room_member(&ctx, &auth_user, &room_id).await?;

    ctx.rtc_domain_service.call.handle_hangup(&room_id, &auth_user.user_id, content).await?;

    Ok(empty_json())
}

/// Get call session
#[cfg(feature = "voip-tracking")]
#[axum::debug_handler]
pub async fn get_call_session(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, call_id)): MatrixPath<(String, String)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    ensure_call_room_member(&ctx, &auth_user, &room_id).await?;

    let session = ctx
        .rtc_domain_service
        .call
        .get_session(&call_id, &room_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Call session not found"))?;

    let candidates = ctx.rtc_domain_service.call.get_candidates(&call_id, &room_id).await?;

    Ok(Json(serde_json::json!({
        "call_id": session.call_id,
        "room_id": session.room_id,
        "caller_id": session.caller_id,
        "callee_id": session.callee_id,
        "state": session.state,
        "candidates": candidates
    })))
}
