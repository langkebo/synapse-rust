//! MSC4195 — `POST /_matrix/client/v1/rtc/livekit/get_token` 及其 unstable 路径。
//!
//! 客户端拿 `{ url, room_id, slot_id, member_id }` 换 `{ "jwt": ... }`。
//!
//! ## 校验顺序（每一项都有明确的错误码）
//!
//! 1. 用户必须是 `room_id` 的成员 → 否则 **403**；
//! 2. 不带 `server_name`（或等于本机）时，`url` 必须是**本机配置且能签发 token**
//!    的 SFU → 否则 **400 `M_INVALID_PARAM`**；
//! 3. 带别的 `server_name` → 本仓**尚未实现**联邦转发（属计划 5.2.7.4），
//!    返回 **400 `M_INVALID_PARAM`** 并说明，而不是静默当成本机处理
//!    （那会用本机 key 签一个指向别人 SFU 的 token，必然被对方拒绝）。
//!
//! ## 建房
//!
//! token 的 `video.roomCreate` 恒为 `false`，建房由本端调 LiveKit RoomService
//! 预建（带 1 分钟缓存）。详见 `synapse_services::rtc::livekit_sfu`。

use crate::routes::context::RoomContext;
use crate::routes::handlers::room::ensure_room_view_access;
use crate::routes::ApiError;
use crate::routes::AuthenticatedUser;
use axum::{extract::State, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use synapse_common::current_timestamp_millis;
use synapse_common::livekit_jwt::{livekit_participant_identity, livekit_room_name, sign_livekit_jwt, VideoGrant};

/// `get_token` 的请求体（MSC4195）。
#[derive(Debug, Deserialize)]
pub struct GetTokenRequest {
    /// SFU 的 WebSocket URL。
    url: String,
    /// 房间 ID。
    room_id: String,
    /// `m.rtc.member` 事件里的 slot id。
    slot_id: String,
    /// 本人 `m.rtc.member` 事件的 `member.id`。
    member_id: String,
    /// 目标服务器名。缺省或等于本机 ⇒ 本机 SFU。
    #[serde(default)]
    server_name: Option<String>,
}

/// MSC4195 — 签发 LiveKit 访问令牌。
pub async fn post_livekit_get_token(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    Json(req): Json<GetTokenRequest>,
) -> Result<Json<Value>, ApiError> {
    // ── 1. 必须是房间成员（403）──────────────────────────────────────
    // 复用既有的严格成员判定，错误码与信息与其它房间读接口一致。
    ensure_room_view_access(&ctx, &auth_user, &req.room_id).await?;

    // ── 2. 跨服务器：本仓尚未实现联邦转发 ──────────────────────────
    let is_local = match req.server_name.as_deref() {
        None | Some("") => true,
        Some(name) => name == ctx.server_name,
    };
    if !is_local {
        return Err(ApiError::bad_request(
            "MSC4195 federation get_token is not implemented on this homeserver yet; \
             omit `server_name` to obtain a token from this server's own SFU"
                .to_string(),
        ));
    }

    // ── 3. url 必须是本机配置且能签发 token 的 focus ────────────────
    let infra = &ctx.rtc_domain_service.infra;
    let transport = infra.issuing_transport_for_url(&req.url).ok_or_else(|| {
        ApiError::bad_request(format!(
            "`url` ({}) is not a configured LiveKit focus that can issue tokens on this server",
            req.url
        ))
    })?;

    let api_key = transport.livekit_api_key.as_deref().unwrap_or_default();
    let api_secret = transport.livekit_api_secret.as_deref().unwrap_or_default();

    // ── 4. 派生 LiveKit 的 room name 与 participant identity ────────
    // 规范要求：Base64(SHA256(Canonicalize([room_id, slot_id]))) 与
    //           Base64(SHA256(Canonicalize([sender, member_id])))，均无填充。
    let room_name = livekit_room_name(&req.room_id, &req.slot_id)
        .map_err(|e| ApiError::internal_with_cause("livekit room name derivation failed", e))?;
    let identity = livekit_participant_identity(&auth_user.user_id, &req.member_id)
        .map_err(|e| ApiError::internal_with_cause("livekit identity derivation failed", e))?;

    // ── 5. 预建房间（token 里 roomCreate 恒 false）──────────────────
    let api_base = synapse_services::rtc::livekit_sfu::resolve_api_base(transport);
    infra
        .sfu()
        .ensure_room(&api_base, api_key, api_secret, &room_name)
        .await
        .map_err(|e| ApiError::internal_with_cause("livekit room creation failed", e))?;

    // ── 6. 签发 JWT ────────────────────────────────────────────────
    let grant = VideoGrant { room: room_name, can_publish: true };
    // JWT 的 nbf/exp 是**秒**；current_timestamp_millis 返回毫秒。
    let now_secs = current_timestamp_millis() / 1000;
    let token = sign_livekit_jwt(api_key, api_secret, &identity, &grant, now_secs)
        .map_err(|e| ApiError::internal_with_cause("livekit token signing failed", e))?;

    Ok(Json(json!({ "jwt": token.jwt })))
}

#[cfg(test)]
mod tests {
    //! 请求体解析与校验顺序中**不依赖 DB** 的那部分。
    //!
    //! 成员校验与建房需要 `RoomContext` / 真实 SFU，属集成测试范围；
    //! 这里锁住的是「字段缺失/可选字段的语义」这类容易静默出错的地方。

    use super::GetTokenRequest;

    #[test]
    fn parses_full_request() {
        let v = serde_json::json!({
            "url": "wss://lk.example.com",
            "room_id": "!r:example.com",
            "slot_id": "slot1",
            "member_id": "m1"
        });
        let r: GetTokenRequest = serde_json::from_value(v).expect("parse");
        assert_eq!(r.url, "wss://lk.example.com");
        assert_eq!(r.room_id, "!r:example.com");
        assert_eq!(r.slot_id, "slot1");
        assert_eq!(r.member_id, "m1");
        assert!(r.server_name.is_none(), "server_name 缺省必须视为「本机」");
    }

    #[test]
    fn parses_with_server_name() {
        let v = serde_json::json!({
            "url": "wss://lk.example.com",
            "room_id": "!r:example.com",
            "slot_id": "s",
            "member_id": "m",
            "server_name": "other.example.com"
        });
        let r: GetTokenRequest = serde_json::from_value(v).expect("parse");
        assert_eq!(r.server_name.as_deref(), Some("other.example.com"));
    }

    /// 四个必填字段任一缺失都必须解析失败（不能静默用空串）。
    #[test]
    fn rejects_missing_required_fields() {
        for field in ["url", "room_id", "slot_id", "member_id"] {
            let mut v = serde_json::json!({
                "url": "wss://lk.example.com",
                "room_id": "!r:example.com",
                "slot_id": "s",
                "member_id": "m"
            });
            v.as_object_mut().expect("obj").remove(field);
            assert!(
                serde_json::from_value::<GetTokenRequest>(v).is_err(),
                "缺 `{field}` 必须解析失败，否则会用空串派生 room name / identity"
            );
        }
    }
}
