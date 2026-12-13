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
//! ## 判定顺序
//!
//! 先按 `server_name` 分流，两条分支的口径不同：
//!
//! **本机**（`server_name` 缺省、空串或等于本机）—— 本仓自有分支，上游默认
//! 实现没有自带 SFU、直接 400（[`NO_LOCAL_SFU_MESSAGE`]）：先做成员校验（403），
//! 再要求 `url` 匹配本机已配置且能签发的 focus（400），最后建房 + 签 JWT。
//!
//! **对端**（`server_name` 是别的服务器）—— 逐条对齐上游
//! `MatrixRtcLiveKitHandler.get_token`（`synapse/handlers/matrixrtc_livekit.py:86-185`）：
//!
//! 1. `server_name` 结构非法 → **400 `M_INVALID_PARAM`** ``Invalid `server_name` ``；
//! 2. 用户不是 `room_id` 的成员 → **403 `M_FORBIDDEN`**；
//! 3. 目标服务器在房间里没有已加入的成员 → **403 `M_FORBIDDEN`**
//!    —— 与上一条**同一句**通用文案，不透露是哪一侧失败；
//! 4. 把 `{user_id, url, room_id, slot_id, member_id}`（**不含** `server_name`）
//!    转发到对端 `/_matrix/federation/v1/rtc/livekit/get_token`；对端不识别该
//!    端点时回退 unstable 路径，并把 `m.call#room` 映射回 `m.call#ROOM`；
//! 5. 对端结果映射：403 `M_FORBIDDEN` → 403；400 `M_INVALID_PARAM` → 400；
//!    其余（含连接失败/超时/对端没给 `jwt`）→ **502 `M_UNKNOWN`**。
//!
//! 对端分支**绝不能**回落到本机签发：那会用本机 key 签一个指向别人 SFU 的
//! token，必然被对方拒绝，问题被推到播放端。
//!
//! ## 建房
//!
//! token 的 `video.roomCreate` 恒为 `false`，建房由本端调 LiveKit RoomService
//! 预建（带 1 分钟缓存）。详见 `synapse_services::rtc::livekit_sfu`。

use crate::routes::context::RoomContext;
use crate::routes::{ensure_room_member_strict_ctx, require_room_view, ApiError, AuthenticatedUser, MatrixJson};
use axum::{extract::State, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::Ipv6Addr;
use synapse_common::current_timestamp_millis;
use synapse_common::livekit_jwt::{livekit_participant_identity, livekit_room_name, sign_livekit_jwt, VideoGrant};
use synapse_services::rtc::livekit_tracking::Participation;
use tracing::warn;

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
///
/// 请求指向**本机**（`server_name` 缺省、空串或等于本机）时用本机配置的 SFU
/// 签发（本仓自有，上游默认实现没有 SFU）；指向**别的服务器**时按上游语义
/// 转发过去，见 [`federated_get_token`]。
///
/// 用 [`MatrixJson`] 而非 axum 的 `Json`：缺字段/类型错必须回 400 `M_BAD_JSON`，
/// 而不是 axum 默认的 422（与本仓其它写端点一致；上游 Synapse 也是 400）。
pub async fn post_livekit_get_token(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixJson(req): MatrixJson<GetTokenRequest>,
) -> Result<Json<Value>, ApiError> {
    let remote = req.server_name.as_deref().filter(|name| !name.is_empty() && *name != ctx.server_name);

    let jwt = match remote {
        Some(destination) => federated_get_token(&ctx, &auth_user, &req, destination).await?,
        None => local_get_token(&ctx, &auth_user, &req).await?,
    };

    Ok(Json(json!({ "jwt": jwt })))
}

/// 本机 SFU 分支（**本仓自有**：上游默认实现没有自带 SFU，一律 400）。
async fn local_get_token(
    ctx: &RoomContext,
    auth_user: &AuthenticatedUser,
    req: &GetTokenRequest,
) -> Result<String, ApiError> {
    // ── 1. 必须是房间成员（403）──────────────────────────────────────
    // 复用既有的严格成员判定，错误码与信息与其它房间读接口一致。
    require_room_view(ctx, auth_user, &req.room_id).await?;

    // ── 2. url 必须是本机配置且能签发 token 的 focus ────────────────
    let infra = &ctx.rtc_domain_service.infra;
    let transport = infra.issuing_transport_for_url(&req.url).ok_or_else(|| {
        ApiError::bad_request(format!(
            "`url` ({}) is not a configured LiveKit focus that can issue tokens on this server",
            req.url
        ))
    })?;

    let api_key = transport.livekit_api_key.as_deref().unwrap_or_default();
    let api_secret = transport.livekit_api_secret.as_deref().unwrap_or_default();

    // ── 3. 派生 LiveKit 的 room name 与 participant identity ────────
    // 规范要求：Base64(SHA256(Canonicalize([room_id, slot_id]))) 与
    //           Base64(SHA256(Canonicalize([sender, member_id])))，均无填充。
    let room_name = livekit_room_name(&req.room_id, &req.slot_id)
        .map_err(|e| ApiError::internal_with_cause("livekit room name derivation failed", e))?;
    let identity = livekit_participant_identity(&auth_user.user_id, &req.member_id)
        .map_err(|e| ApiError::internal_with_cause("livekit identity derivation failed", e))?;

    // ── 4. 预建房间（token 里 roomCreate 恒 false）──────────────────
    let api_base = synapse_services::rtc::livekit_sfu::resolve_api_base(transport);
    infra
        .sfu()
        .ensure_room(&api_base, api_key, api_secret, &room_name)
        .await
        .map_err(|e| ApiError::internal_with_cause("livekit room creation failed", e))?;

    // ── 5. 签发 JWT ────────────────────────────────────────────────
    let grant = VideoGrant { room: room_name, can_publish: true };
    // JWT 的 nbf/exp 是**秒**；current_timestamp_millis 返回毫秒。
    let now_secs = current_timestamp_millis() / 1000;
    let token = sign_livekit_jwt(api_key, api_secret, &identity, &grant, now_secs)
        .map_err(|e| ApiError::internal_with_cause("livekit token signing failed", e))?;

    // ── 6. 登记这次签发 ────────────────────────────────────────────
    // 之后成员离开房间时，homeserver 只能靠这张表把连接从 SFU 上摘掉：
    // identity 与 room name 都是单向哈希，事件侧事后无法反查。
    // 见 `synapse_services::rtc::livekit_tracking`（MSC4195 §5.2.9）。
    infra
        .participations()
        .track(
            &req.room_id,
            &auth_user.user_id,
            Participation { api_base: api_base.clone(), room_name: grant.room, identity, exp: token.exp },
        )
        .await;

    Ok(token.jwt)
}

/// 跨服务器分支：逐条对齐上游 `MatrixRtcLiveKitHandler.get_token` 的前四步。
///
/// 顺序不能改：上游先查 `server_name` 语法（400）再查成员（403），因此在
/// 「语法非法 + 非成员」时客户端拿到的是 400。
async fn federated_get_token(
    ctx: &RoomContext,
    auth_user: &AuthenticatedUser,
    req: &GetTokenRequest,
    destination: &str,
) -> Result<String, ApiError> {
    // ── 1. server_name 结构校验（400 `M_INVALID_PARAM`）────────────
    if !is_valid_server_name(destination) {
        return Err(ApiError::validation(INVALID_SERVER_NAME_MESSAGE));
    }

    // ── 2. 调用者必须是房间成员（403）──────────────────────────────
    ensure_room_member_strict_ctx(ctx, auth_user, &req.room_id, ACCESS_DENIED_MESSAGE).await?;

    // ── 3. 目标服务器也必须还在房间里（403，同一句文案）────────────
    // 两侧共用一句通用文案是**有意的**：客户端不需要（也不应该）知道
    // 是自己不在房间，还是对端不在房间。
    if !ctx.room_service.membership.is_host_joined(&req.room_id, destination).await? {
        return Err(ApiError::forbidden(ACCESS_DENIED_MESSAGE));
    }

    // ── 4. 转发给对端，映射它的答复 ────────────────────────────────
    let body = json!({
        // 上游转发体**不含** `server_name`：对端知道自己是哪个服务器。
        "user_id": auth_user.user_id,
        "url": req.url,
        "room_id": req.room_id,
        "slot_id": req.slot_id,
        "member_id": req.member_id,
    });

    request_remote_token(ctx, destination, &body).await
}

// ── 跨服务器转发（MSC4195 `5.2.7.4b`）───────────────────────────────────

/// 上游 `FEDERATION_V1_PREFIX + GET_TOKEN_PATH`。
const FED_GET_TOKEN_PATH: &str = "/_matrix/federation/v1/rtc/livekit/get_token";
/// 上游 `FEDERATION_MSC4195_UNSTABLE_PREFIX + GET_TOKEN_PATH`。
const FED_GET_TOKEN_PATH_UNSTABLE: &str = "/_matrix/federation/unstable/io.element.msc4195/rtc/livekit/get_token";

/// 上游稳定的 room-wide slot id。
const M_CALL_ROOM_SLOT_ID: &str = "m.call#room";
/// unstable 时期（以及只实现 unstable 的对端）使用的拼法。
const M_CALL_ROOM_SLOT_ID_UNSTABLE: &str = "m.call#ROOM";

/// 上游 `_forbidden_error()` 的**逐字**文案：故意通用，不透露是哪一侧的
/// 成员校验失败（`matrixrtc_livekit.py:60-68`）。
const ACCESS_DENIED_MESSAGE: &str = "Access to this room is not permitted";

/// 上游 `_bad_gateway_error()` 的**逐字**文案（`matrixrtc_livekit.py:70-77`）。
const BAD_GATEWAY_MESSAGE: &str = "Unable to reach the specified homeserver";

/// 上游对端 400 `M_INVALID_PARAM` 时的固定文案（`matrixrtc_livekit.py:163-168`）。
const DESTINATION_REJECTED_URL_MESSAGE: &str = "The destination homeserver rejected the specified `url`";

/// 上游 `Invalid server_name` 的**逐字**文案（`matrixrtc_livekit.py:122-127`）。
const INVALID_SERVER_NAME_MESSAGE: &str = "Invalid `server_name`";

/// 请求对端签一个 token，返回 `jwt`。
///
/// stable 端点未被识别时回退 unstable：老服务器只实现了 unstable 路径，
/// 直接把 404 透传出去会让「同房间用别家 SFU」在混部集群里静默失效。
async fn request_remote_token(ctx: &RoomContext, destination: &str, body: &Value) -> Result<String, ApiError> {
    let (status, response) = send_token_request(ctx, destination, FED_GET_TOKEN_PATH, body).await?;

    let (status, response) = if is_unknown_endpoint(status, &response) {
        // `m.call#room` 是 stable 的拼法；只实现 unstable 的对端期望 `m.call#ROOM`。
        // 映射只作用于转发体副本 —— 对端按这个 slot 认房间，映射错了两端会
        // 各自连到 SFU 上**不同**的房间。
        let unstable_body = with_unstable_slot_id(body);
        send_token_request(ctx, destination, FED_GET_TOKEN_PATH_UNSTABLE, &unstable_body).await?
    } else {
        (status, response)
    };

    if (200..300).contains(&status) {
        return response.get("jwt").and_then(Value::as_str).map(str::to_string).ok_or_else(bad_gateway_error);
    }

    Err(map_remote_failure(status, &response))
}

/// 发一次签名的联邦 `get_token` 请求。
///
/// 传输层失败（无法解析、连接失败、超时、联邦被拒）统一折叠成 502：上游
/// 对 `RequestSendFailed` / `FederationDeniedError` 也是同一个 502。
async fn send_token_request(
    ctx: &RoomContext,
    destination: &str,
    path: &str,
    body: &Value,
) -> Result<(u16, Value), ApiError> {
    let body = body.to_string();
    ctx.federation_client.proxy_federation_request(destination, "POST", path, Some(&body)).await.map_err(|error| {
        warn!(%destination, %error, "MSC4195 get_token forwarding failed");
        bad_gateway_error()
    })
}

/// 上游 `is_unknown_endpoint`（`synapse/http/client.py:1360`）：对端是否
/// 根本不认识这个端点。
///
/// 注意 `proxy_federation_request` 把「空 body」和「`{}`」都折叠成空对象，
/// 所以这里无法区分二者 —— 按**空 body** 处理（上游显式容忍的老
/// Dendrite/Conduit 行为），宁可多回退一次 unstable，也不要把 404 透传给客户端。
fn is_unknown_endpoint(status: u16, body: &Value) -> bool {
    let unrecognized = body.get("errcode").and_then(Value::as_str) == Some("M_UNRECOGNIZED");
    let not_json = match body {
        Value::Object(map) => map.is_empty(),
        // 非 JSON body 被退化成字符串；上游按「不以 `{` 开头」判定。
        Value::String(text) => !text.starts_with('{'),
        _ => true,
    };
    match status {
        404 | 405 => not_json || unrecognized,
        400 => unrecognized,
        _ => false,
    }
}

/// 把 stable 的 `m.call#room` 映射成 unstable 的 `m.call#ROOM`，其余原样。
fn with_unstable_slot_id(body: &Value) -> Value {
    match body.get("slot_id").and_then(Value::as_str) {
        Some(M_CALL_ROOM_SLOT_ID) => {
            let mut body = body.clone();
            body["slot_id"] = json!(M_CALL_ROOM_SLOT_ID_UNSTABLE);
            body
        }
        _ => body.clone(),
    }
}

/// 把对端的非 2xx 答复映射成客户端可见的错误。
///
/// MSC4195 只允许两种「原样转述」：403 `M_FORBIDDEN` 与 400
/// `M_INVALID_PARAM`；其余一律 502 —— 包括对端 5xx、404、以及非 JSON 的
/// 错误页（对端可能根本不是 Synapse）。
fn map_remote_failure(status: u16, body: &Value) -> ApiError {
    let errcode = body.get("errcode").and_then(Value::as_str);
    match (status, errcode) {
        (403, Some("M_FORBIDDEN")) => ApiError::forbidden(ACCESS_DENIED_MESSAGE),
        (400, Some("M_INVALID_PARAM")) => ApiError::validation(DESTINATION_REJECTED_URL_MESSAGE),
        _ => bad_gateway_error(),
    }
}

/// 502 `M_UNKNOWN`，对应上游 `_bad_gateway_error()`。
fn bad_gateway_error() -> ApiError {
    ApiError::bad_gateway(BAD_GATEWAY_MESSAGE)
}

/// 上游 `parse_and_validate_server_name`（`synapse/util/stringutils.py:143-177`）
/// 的等价实现：可选 `:port` + IPv6 字面量 + RFC 1035 的宽松主机名。
///
/// 与上游的差异只有一处：端口按 `i64` 解析（上游 `int()` 还接受前后空白），
/// 越界端口在这里是 400、在上游是「转发后 502」。这类输入不构成互通场景。
fn is_valid_server_name(server_name: &str) -> bool {
    if server_name.is_empty() {
        return false;
    }
    // 上游：末尾是 `]` ⇒ 整串当 IPv6 字面量（不带端口）。
    if server_name.ends_with(']') {
        return valid_ipv6_literal(server_name);
    }
    let host = match server_name.rsplit_once(':') {
        Some((host, port)) => {
            if port.parse::<i64>().is_err() {
                return false;
            }
            host
        }
        None => server_name,
    };
    if host.starts_with('[') {
        return valid_ipv6_literal(host);
    }
    !host.is_empty()
        && host
            .split('.')
            .all(|label| !label.is_empty() && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

/// `[::1]` → `true`；括号缺失或内容不是合法 IPv6 → `false`。
fn valid_ipv6_literal(host: &str) -> bool {
    host.strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .is_some_and(|inner| !inner.is_empty() && inner.parse::<Ipv6Addr>().is_ok())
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
    use serde_json::Value;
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

    // ── 跨服务器转发（5.2.7.4b）─────────────────────────────────────────

    /// `server_name` 的语法必须与上游 `parse_and_validate_server_name` 同口径。
    ///
    /// 合法样本全部来自上游正则 `[0-9a-zA-Z-]+(\.[0-9a-zA-Z-]+)*`（含可选端口与
    /// IPv6 字面量），非法样本覆盖「本仓若用更宽松的 URL 解析就会放行」的输入。
    #[test]
    fn validates_server_name_like_upstream() {
        for valid in [
            "example.com",
            "EXAMPLE.com",
            "localhost",
            "-weird.label",
            "example.com:8448",
            "[::1]",
            "[::1]:8448",
            "192.168.1.1",
        ] {
            assert!(super::is_valid_server_name(valid), "`{valid}` 应合法");
        }
        for invalid in [
            "",
            "exa mple.com",
            "example..com",
            "example.com:",
            "example.com:abc",
            "_xmpp.example.com",
            "example.com/path",
            "[::1",
            "[not-v6]",
        ] {
            assert!(!super::is_valid_server_name(invalid), "`{invalid}` 应非法");
        }
    }

    /// `is_unknown_endpoint` 的三种「未知端点」形态 + 两种「已识别」形态。
    ///
    /// 这条判定决定要不要回退 unstable：判宽了会对明确拒绝的对端多打一次请求，
    /// 判窄了会让只实现 unstable 的老服务器把 404 直接透给客户端。
    #[test]
    fn classifies_unknown_endpoints() {
        let empty = serde_json::json!({});
        let unrecognized = serde_json::json!({ "errcode": "M_UNRECOGNIZED" });
        let forbidden = serde_json::json!({ "errcode": "M_FORBIDDEN" });
        let html = Value::String("<html>404</html>".to_string());

        assert!(super::is_unknown_endpoint(404, &empty), "404 + 空 body ⇒ 未知端点");
        assert!(super::is_unknown_endpoint(405, &html), "405 + 非 JSON ⇒ 未知端点");
        assert!(super::is_unknown_endpoint(404, &unrecognized), "404 + M_UNRECOGNIZED ⇒ 未知端点");
        assert!(super::is_unknown_endpoint(400, &unrecognized), "400 + M_UNRECOGNIZED ⇒ 未知端点");

        assert!(!super::is_unknown_endpoint(404, &forbidden), "404 + 明确 errcode ⇒ 已识别");
        assert!(!super::is_unknown_endpoint(400, &forbidden), "400 + M_FORBIDDEN ⇒ 已识别（不重试）");
        assert!(!super::is_unknown_endpoint(500, &empty), "5xx 不是「端点不存在」");
        assert!(!super::is_unknown_endpoint(200, &empty), "2xx 不需要回退");
    }

    /// 只有 stable 的 `m.call#room` 会被映射成 unstable 的 `m.call#ROOM`。
    #[test]
    fn maps_only_stable_room_slot_id() {
        let body = serde_json::json!({ "slot_id": "m.call#room", "member_id": "m" });
        let mapped = super::with_unstable_slot_id(&body);
        assert_eq!(mapped["slot_id"], "m.call#ROOM");
        assert_eq!(mapped["member_id"], "m", "其它字段必须原样保留");

        // 非 room-wide 的 slot（例如某台设备的 slot id）不得被改写。
        let other = serde_json::json!({ "slot_id": "m.call#device-1" });
        assert_eq!(super::with_unstable_slot_id(&other)["slot_id"], "m.call#device-1");

        // 原 body 不能被就地修改：失败重试路径还要用它。
        assert_eq!(body["slot_id"], "m.call#room");
    }

    /// 对端错误映射：只有 403 `M_FORBIDDEN` 与 400 `M_INVALID_PARAM` 原样转述，
    /// 其余一律 502 —— 与上游 `get_token` 的 `except` 分支逐条对应。
    #[test]
    fn maps_remote_failures_like_upstream() {
        let forbidden = serde_json::json!({ "errcode": "M_FORBIDDEN" });
        let err = super::map_remote_failure(403, &forbidden);
        assert_eq!(err.kind, ApiErrorKind::Forbidden);
        assert_eq!(err.code, MatrixErrorCode::Forbidden);
        assert_eq!(err.message, "Access to this room is not permitted");

        let invalid_param = serde_json::json!({ "errcode": "M_INVALID_PARAM" });
        let err = super::map_remote_failure(400, &invalid_param);
        assert_eq!(err.kind, ApiErrorKind::BadRequest);
        assert_eq!(err.code, MatrixErrorCode::InvalidParam);
        assert_eq!(err.message, "The destination homeserver rejected the specified `url`");

        // 状态码对但 errcode 不对（例如 403 M_UNKNOWN）⇒ 502，不能当成员问题转述。
        let unknown = serde_json::json!({ "errcode": "M_UNKNOWN" });
        for (status, body) in [(403, &unknown), (400, &unknown), (404, &serde_json::json!({})), (500, &invalid_param)] {
            let err = super::map_remote_failure(status, body);
            assert_eq!(err.kind, ApiErrorKind::BadGateway, "{status} 必须映射到 502");
            assert_eq!(err.code, MatrixErrorCode::Unknown);
            assert_eq!(err.message, "Unable to reach the specified homeserver");
        }
    }

    /// 502 的语义与文案是契约的一部分（客户端据 `M_UNKNOWN` + 502 判定「换一家 SFU」）。
    #[test]
    fn bad_gateway_error_matches_upstream_contract() {
        let err = super::bad_gateway_error();
        assert_eq!(err.kind, ApiErrorKind::BadGateway);
        assert_eq!(err.code, MatrixErrorCode::Unknown);
        assert_eq!(err.message, "Unable to reach the specified homeserver");
    }
}
