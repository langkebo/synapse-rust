//! MSC4195 — LiveKit 端点（6 条路由共用 3 个 handler）。
//!
//! | 路径 | 方法 | handler |
//! |---|---|---|
//! | `/_matrix/client/{v1,unstable/io.element.msc4195}/rtc/livekit/get_token` | POST | [`post_livekit_get_token`] |
//! | `/_matrix/client/{v1,unstable/io.element.msc4195}/rtc/livekit/delegate_delayed_leave` | POST | [`post_livekit_delegate_delayed_leave`] |
//! | `/_matrix/federation/{v1,unstable/io.element.msc4195}/rtc/livekit/get_token` | POST | [`fed_livekit_get_token`] |
//!
//! 后两个 handler 与上游默认实现逐字对齐：本仓/上游默认都**没有**自带 SFU，
//! 「延迟离开的代理」与「联邦签发」都无从谈起，故**恒返回 400 `M_INVALID_PARAM`**。
//! 上游源码：`synapse/rest/client/matrixrtc.py:154-158`、
//! `synapse/federation/transport/server/federation.py:926-929`。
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

// ── 无本机 SFU 的默认实现 ───────────────────────────────────────────────

/// 上游 `no_local_sfu_error()` 的**逐字**文案
/// （源码：`synapse/handlers/matrixrtc_livekit.py:51-57`）。
///
/// 不要在实现里改写这句话：同一句同时表达「本机没有 SFU」与「`url` 不属于本机任何 SFU」，
/// 客户端按 `errcode` 分支，运维按文案排障。
const NO_LOCAL_SFU_MESSAGE: &str = "The request `url` does not match a LiveKit SFU of this server";

/// 400 `M_INVALID_PARAM`，对应上游 `no_local_sfu_error()`。
///
/// 注意**不是** `M_BAD_JSON`（[`ApiError::bad_request`]）：请求体可能是完全合法的，
/// 只是本机无 SFU 可代理/可签发。
fn no_local_sfu_error() -> ApiError {
    ApiError::validation(NO_LOCAL_SFU_MESSAGE)
}

/// MSC4195 — 代理延迟离开（stable + unstable 共用）。
///
/// 上游默认实现只做「鉴权 + 限流 + 恒 400」（源码：`synapse/rest/client/matrixrtc.py:154-158`），
/// **完全不解析请求体** —— 因此空 body、畸形 body 都得到同一个 400，而不是解析错误。
/// 本仓与之对齐：不取 `Json` extractor。鉴权由 [`AuthenticatedUser`] 提供，
/// 客户端限流由全局 `rate_limit_middleware` 提供（不在 handler 内自定配额）。
pub async fn post_livekit_delegate_delayed_leave(_auth_user: AuthenticatedUser) -> Result<Json<Value>, ApiError> {
    Err(no_local_sfu_error())
}

/// MSC4195 — 联邦 `get_token`（stable + unstable 共用）。
///
/// 上游默认实现只有一句 `raise no_local_sfu_error()`
/// （源码：`synapse/federation/transport/server/federation.py:926-929`），
/// **没有** ACL / 成员 / `user_id` 归属 / `url` 是否已配置这些校验 —— 本仓同样不加，
/// 否则会出现「上游放行、本仓拒绝」的可观测差异。
/// 联邦签名校验与联邦限流由 `create_federation_router` 的中间件统一提供。
pub async fn fed_livekit_get_token() -> Result<Json<Value>, ApiError> {
    Err(no_local_sfu_error())
}

#[cfg(test)]
mod tests {
    //! 请求体解析与校验顺序中**不依赖 DB** 的那部分。
    //!
    //! 成员校验与建房需要 `RoomContext` / 真实 SFU，属集成测试范围；
    //! 这里锁住的是「字段缺失/可选字段的语义」这类容易静默出错的地方。

    use super::GetTokenRequest;
    use synapse_common::error::{ApiErrorKind, MatrixErrorCode};

    /// 3 个 handler 的错误必须与上游 `no_local_sfu_error()` 逐字一致：
    /// 400 + `M_INVALID_PARAM` + 固定文案。任一处漂移（例如被改成 `M_BAD_JSON`，
    /// 或文案被「润色」）都会让客户端对「服务器不支持延迟离开」的判定失效。
    #[test]
    fn no_local_sfu_error_matches_upstream_contract() {
        let err = super::no_local_sfu_error();
        assert_eq!(err.kind, ApiErrorKind::BadRequest, "上游是 HTTP 400");
        assert_eq!(err.code, MatrixErrorCode::InvalidParam, "上游 errcode 是 M_INVALID_PARAM");
        assert_eq!(
            err.message, "The request `url` does not match a LiveKit SFU of this server",
            "文案须与 synapse/handlers/matrixrtc_livekit.py:55 逐字一致"
        );
    }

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
