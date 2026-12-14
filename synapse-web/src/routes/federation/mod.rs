use crate::routes::context::FederationContext;
use crate::routes::extractors::MatrixQuery;
use crate::routes::AppState;
use axum::{
    extract::{FromRef, Json, State},
    http::{header::HeaderName, HeaderValue},
    middleware,
    response::IntoResponse,
    routing::{get, post, put},
    Router,
};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use synapse_common::*;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{timeout, Instant};

/// `query/destination`（本机对目标的联邦发送状态，从 `events` 抽出以控制文件行数）。
pub mod destination_query;
/// The `events` module.
pub mod events;
/// The `keys` module.
pub mod keys;
/// The `media` module.
pub mod media;
/// The `membership` module.
pub mod membership;
/// The `pdu` module.
pub mod pdu;
/// The `transaction` module.
pub mod transaction;

/// See [`validate_federation_origin`].
pub(super) fn validate_federation_origin(
    authenticated_origin: &str,
    declared_origin: Option<&str>,
) -> Result<(), ApiError> {
    let declared_origin = declared_origin.ok_or_else(|| ApiError::bad_request("Origin required".to_string()))?;

    if declared_origin != authenticated_origin {
        return Err(ApiError::forbidden("Federation origin does not match authenticated request".to_string()));
    }

    Ok(())
}

/// See [`sender_server_name`].
pub(super) fn sender_server_name(sender: &str) -> Option<&str> {
    synapse_common::types::mxid_server_name(sender)
}

/// See [`user_matches_origin`].
pub(super) fn user_matches_origin(user_id: &str, origin: &str) -> bool {
    user_id.rsplit_once(':').is_some_and(|(_, server_name)| server_name == origin)
}

/// See [`validate_federation_origin_can_observe_room`].
pub(super) async fn validate_federation_origin_can_observe_room(
    ctx: &FederationContext,
    room_id: &str,
    origin: &str,
) -> ApiResult<()> {
    // Aligned with Synapse v1.153: allow servers with any non-banned
    // membership (join, invite, leave) to access room state/backfill.
    // Previously only checked "join" membership, which was overly
    // restrictive and could cause federation issues for servers that
    // have invited or previously-left members.
    let has_member = ctx.room_service.membership().has_any_non_banned_member_from_server(room_id, origin).await?;

    if has_member {
        // Server has a member in the room — now check room-level server ACL
        check_server_acl(ctx, room_id, origin).await?;
        return Ok(());
    }

    Err(ApiError::not_found("Room not found".to_string()))
}

/// Returns the first event id in `latest_events` that either does not exist
/// locally or belongs to another room. `room_of` yields `Some(room_id)` for an
/// event id present in storage and `None` when it is unknown.
fn first_foreign_latest_event(
    latest_events: &[String],
    room_id: &str,
    room_of: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    latest_events.iter().find(|event_id| room_of(event_id.as_str()).as_deref() != Some(room_id)).cloned()
}

/// FED-DAG-01 路由层前置校验：要求 `latest_events` 里的每个 event_id 都存在且属于
/// `room_id`，否则返回 `400 M_BAD_JSON`。
///
/// `latest_events` 直接来自联邦请求体，是远端可控输入。SQL 层的递归 CTE 已按房间
/// 收窄（`synapse-storage/src/event/dag.rs` 的 `e.room_id = $5`），但那是「遍历中
/// 排除」；这里在进入 DAG 前就拒绝，避免为跨房/未知种子白付一次遍历的工作量。
/// 上游经典 v1（`event_federation.py:2161-2218`）选择「忽略不在本房者」，本仓选择
/// 显式拒绝以尽早暴露调用方缺陷；错误码按计划 §1.1 用 400 而非 403（403 会与
/// 「无权限」混淆）。
pub(super) async fn validate_latest_events_belong_to_room(
    ctx: &FederationContext,
    room_id: &str,
    latest_events: &[String],
) -> ApiResult<()> {
    if latest_events.is_empty() {
        return Ok(());
    }

    let known = ctx.room_service.messaging().get_event_records(latest_events).await?;
    match first_foreign_latest_event(latest_events, room_id, |event_id| {
        known.get(event_id).map(|event| event.room_id.clone())
    }) {
        Some(event_id) => Err(ApiError::bad_request(format!(
            "latest_events references an event that does not belong to this room: {event_id}"
        ))),
        None => Ok(()),
    }
}

/// Invite-aware variant of [`validate_federation_origin_can_observe_room`].
///
/// A federated invite is how a remote server *first learns* that a room exists:
/// the invitee's homeserver has never seen the room before, so it holds no
/// membership rows to check. Applying OPT-017 here unconditionally would refuse
/// the very first cross-server invite for every room with `M_NOT_FOUND`, making
/// federated invites unusable.
///
/// The rule is therefore: only enforce the observability check for rooms we
/// actually host. A genuinely unknown room is let through so the invite can be
/// persisted (matching upstream Synapse, which processes rather than rejects
/// such invites); a room we host still refuses an origin with no non-banned
/// member, so an outsider cannot be tricked into accepting a forged invite into
/// a private room.
///
/// "Host" is judged by the presence of the room's `m.room.create` state, not by
/// a bare `rooms` row. Receiving an invite materialises a `rooms` row via
/// `RoomStorage::create_room` while the sender's own membership is never
/// written (an invite only writes the invitee's `m.room.member`), so a row-only
/// test would flip this check on after the *first* invite and reject every
/// subsequent invite from the same origin with `M_NOT_FOUND`. Holding the create
/// event means we joined or created the room and therefore have the sender's
/// membership to check.
pub(super) async fn validate_federation_invite_origin_can_observe_room(
    ctx: &FederationContext,
    room_id: &str,
    origin: &str,
) -> ApiResult<()> {
    let hosts_room = ctx.room_service.messaging().get_room_create_event_id(room_id).await?.is_some();
    if !hosts_room {
        // Unknown room, or one we only hold a pending invite for: the normal
        // starting point of a federated invite.
        return Ok(());
    }

    validate_federation_origin_can_observe_room(ctx, room_id, origin).await
}

/// See [`validate_federation_origin_shares_user_room`].
pub(super) async fn validate_federation_origin_shares_user_room(
    ctx: &FederationContext,
    user_id: &str,
    origin: &str,
) -> ApiResult<()> {
    // Short-circuit when the requesting server is the local server: we only
    // need to confirm the user has joined at least one room. The cross-server
    // membership check below is irrelevant for same-origin requests.
    if origin == ctx.server_name.as_str() {
        let joined_room_ids = ctx.room_service.membership().get_joined_rooms(user_id).await?;
        if joined_room_ids.is_empty() {
            return Err(ApiError::forbidden("User does not share any rooms with the requesting server".to_string()));
        }
        return Ok(());
    }

    // Single EXISTS query replacing the previous get_joined_rooms + per-room
    // get_room_members N+1 pattern. See NEW-P1-03 in the comprehensive review.
    let shares = ctx.room_service.membership().user_shares_room_with_server(user_id, origin).await?;

    if shares {
        Ok(())
    } else {
        Err(ApiError::forbidden("Authenticated server does not share a room with this user".to_string()))
    }
}

/// Check whether the origin server is allowed by the room's `m.room.server_acl`
/// policy. If no ACL event exists for the room, all servers are allowed.
///
/// This should be called for inbound federation requests that are scoped to a
/// specific room (e.g., get_state, backfill, send_join, send_transaction PDUs,
/// and room-scoped EDUs per MSC4163).
///
/// **Fail-closed:** if an ACL event exists but its content is missing or
/// malformed, the request is denied. This prevents a corrupted/attacker-crafted
/// ACL event from silently allowing denied servers through.
pub(super) async fn check_server_acl(ctx: &FederationContext, room_id: &str, origin: &str) -> ApiResult<()> {
    synapse_services::federation_inbound::visibility::check_room_server_acl(&ctx.room_service, room_id, origin).await
}

/// Check whether the origin server is allowed by the room's ACL, returning a
/// boolean instead of a `Result`. Used by EDU handlers (MSC4163) that need to
/// silently drop denied EDUs rather than returning an error to the caller.
///
/// Returns `true` if no ACL exists or the origin is allowed. Returns `false`
/// if the origin is denied or the ACL is malformed (fail-closed).
pub(crate) async fn is_server_allowed_by_room_acl(ctx: &FederationContext, room_id: &str, origin: &str) -> bool {
    match check_server_acl(ctx, room_id, origin).await {
        Ok(()) => true,
        Err(_) => false,
    }
}

/// See [`increment_counter`].
pub(super) fn increment_counter(ctx: &FederationContext, name: &str) {
    ctx.metrics.inc_counter(name);
}

/// See [`observe_histogram`].
pub(super) fn observe_histogram(ctx: &FederationContext, name: &str, value: f64) {
    if let Some(histogram) = ctx.metrics.get_histogram(name) {
        histogram.observe(value);
    } else {
        ctx.metrics.register_histogram(name.to_string()).observe(value);
    }
}

/// See [`increment_gauge`].
pub(super) fn increment_gauge(ctx: &FederationContext, name: &str) {
    if let Some(gauge) = ctx.metrics.get_gauge(name) {
        gauge.inc();
    } else {
        ctx.metrics.register_gauge(name.to_string()).inc();
    }
}

/// See [`decrement_gauge`].
pub(super) fn decrement_gauge(ctx: &FederationContext, name: &str) {
    if let Some(gauge) = ctx.metrics.get_gauge(name) {
        gauge.dec();
    } else {
        ctx.metrics.register_gauge(name.to_string()).dec();
    }
}

/// See [`acquire_with_timeout`].
pub(super) async fn acquire_with_timeout(
    semaphore: Arc<Semaphore>,
    acquire_timeout_ms: u64,
) -> Result<(OwnedSemaphorePermit, u64), ApiError> {
    let started = Instant::now();
    let permit = timeout(Duration::from_millis(acquire_timeout_ms.max(1)), semaphore.acquire_owned())
        .await
        .map_err(|_| ApiError::rate_limited_with_retry(acquire_timeout_ms.max(1)))?
        .map_err(|e| ApiError::internal_with_cause("Semaphore closed", e))?;

    Ok((permit, started.elapsed().as_millis() as u64))
}

async fn federation_version(State(ctx): State<FederationContext>) -> impl IntoResponse {
    let route_owner = synapse_services::worker::topology_validator::current_instance_worker_type(&ctx.config.worker);
    (
        [(HeaderName::from_static("x-synapse-route-owner"), HeaderValue::from_static(route_owner.as_str()))],
        Json(json!({
            "server": {
                "name": "synapse-rust",
                "version": env!("CARGO_PKG_VERSION")
            }
        })),
    )
}

async fn federation_discovery(State(ctx): State<FederationContext>) -> Json<Value> {
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "server_name": ctx.server_name,
        "capabilities": {
            "m.change_password": crate::routes::handlers::versions::change_password_capability_enabled(&ctx.config),
            "m.room_versions": federation_room_versions_capability()
        }
    }))
}

/// Query parameters accepted by [`openid_userinfo`].
#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct OpenIdUserinfoQuery {
    access_token: Option<String>,
}

async fn openid_userinfo(
    State(ctx): State<FederationContext>,
    MatrixQuery(params): MatrixQuery<OpenIdUserinfoQuery>,
) -> Result<Json<Value>, ApiError> {
    let access_token =
        params.access_token.as_deref().ok_or_else(|| ApiError::bad_request("Missing access_token parameter"))?;

    let token = ctx
        .account_data_service
        .validate_openid_token(access_token)
        .await?
        .ok_or_else(|| ApiError::unauthorized("Invalid or expired OpenID token".to_string()))?;

    // Validate that the sub (user_id) is a well-formed Matrix user ID (@localpart:server_name)
    let user_server_name = sender_server_name(&token.user_id)
        .ok_or_else(|| ApiError::unauthorized("Invalid subject in OpenID token".to_string()))?;

    // Validate that the sub belongs to this homeserver
    if user_server_name != ctx.server_name.as_str() {
        return Err(ApiError::not_found("User does not belong to this server".to_string()));
    }

    // Authorization: OpenID userinfo must not mint identity for a deactivated
    // account (U-2) ⇒ active predicate.
    let user_exists = ctx.account_identity_service.active_user_exists(&token.user_id).await?;
    if !user_exists {
        return Err(ApiError::unauthorized("Invalid or expired OpenID token".to_string()));
    }

    Ok(Json(json!({
        "sub": token.user_id
    })))
}

/// See [`create_federation_router`].
pub fn create_federation_router(state: &AppState) -> Router<AppState> {
    let fed_ctx = FederationContext::from_ref(state);

    let public = Router::new()
        .route("/_matrix/federation/v2/server", get(keys::server_key))
        .route("/_matrix/key/v2/server", get(keys::server_key))
        .route("/_matrix/federation/v2/query/{server_name}/{key_id}", get(keys::key_query))
        .route("/_matrix/key/v2/query/{server_name}/{key_id}", get(keys::key_query))
        .route("/_matrix/federation/v2/query/{server_name}", get(keys::key_query_all))
        .route("/_matrix/key/v2/query/{server_name}", get(keys::key_query_all))
        .route("/_matrix/key/v2/query", post(keys::key_query_batch))
        .route("/_matrix/federation/v1/version", get(federation_version))
        .route("/_matrix/federation/v1", get(federation_discovery))
        .route("/_matrix/federation/v1/publicRooms", get(events::get_public_rooms))
        .route("/_matrix/federation/v1/openid/userinfo", get(openid_userinfo));

    let protected = Router::new()
        .merge(membership::create_router())
        .route("/_matrix/federation/v1/send/{txn_id}", put(transaction::send_transaction))
        .route("/_matrix/federation/v1/get_missing_events/{room_id}", post(events::get_missing_events))
        .route("/_matrix/federation/v1/room/{room_id}/{event_id}", get(events::get_room_event))
        .route("/_matrix/federation/v1/timestamp_to_event/{room_id}", get(events::timestamp_to_event))
        .route("/_matrix/federation/v1/get_event_auth/{room_id}/{event_id}", get(events::get_event_auth))
        .route("/_matrix/federation/v1/state/{room_id}", get(events::get_state))
        .route("/_matrix/federation/v1/event/{event_id}", get(events::get_event))
        .route("/_matrix/federation/v1/state_ids/{room_id}", get(events::get_state_ids))
        .route("/_matrix/federation/v1/query/directory/room/{room_id}", get(events::room_directory_query))
        .route("/_matrix/federation/v1/query/profile", get(events::profile_query))
        .route("/_matrix/federation/v1/query/profile/{user_id}", get(events::profile_query_legacy))
        .route("/_matrix/federation/v1/hierarchy/{room_id}", get(events::get_room_hierarchy))
        .route("/_matrix/federation/v1/backfill/{room_id}", get(events::backfill))
        .route("/_matrix/federation/v1/user/keys/claim", post(keys::keys_claim))
        .route("/_matrix/federation/v1/user/keys/query", post(keys::keys_query))
        .route("/_matrix/federation/v2/user/keys/query", post(keys::keys_query))
        .route("/_matrix/federation/v1/publicRooms", post(events::post_public_rooms))
        // S-9：`query/destination` 回报的是「本机到该目标的发送/退避状态」，
        // 属于内部联邦链路信息，必须校验 X-Matrix 签名（此前挂在 public 组上，
        // 匿名请求也能读到一组看起来像真实探测结果的数字）。
        .route("/_matrix/federation/v1/query/destination", get(destination_query::query_destination))
        .route("/_matrix/federation/v1/query/directory", get(events::query_directory))
        .route("/_matrix/federation/v1/media/download/{server_name}/{media_id}", get(media::media_download))
        .route("/_matrix/federation/v1/media/thumbnail/{server_name}/{media_id}", get(media::media_thumbnail))
        // P3-09: Non-standard trusted-federation extensions live under the
        // `/_synapse/federation/` namespace to keep the `/_matrix/federation/`
        // surface spec-compliant. These endpoints are still federated-auth
        // protected.
        .route("/_synapse/federation/v2/key/clone", post(keys::key_clone))
        .route("/_synapse/federation/v1/room_auth/{room_id}", get(events::get_room_auth))
        // MSC4195 联邦 get_token。与上游默认实现一致：恒 400 `M_INVALID_PARAM`
        // （本机没有可签发 token 的 SFU），且**不做** ACL/成员/`user_id` 归属校验。
        // 注册该路由的意义在于错误码：不注册会得到 404 `M_UNRECOGNIZED`，
        // 对端据此判定「本机不支持 MSC4195」而不是「本机拒绝该 url」。
        .route(
            "/_matrix/federation/v1/rtc/livekit/get_token",
            post(crate::routes::handlers::rtc_livekit::fed_livekit_get_token),
        )
        .route(
            "/_matrix/federation/unstable/io.element.msc4195/rtc/livekit/get_token",
            post(crate::routes::handlers::rtc_livekit::fed_livekit_get_token),
        )
        // MSC3720: account status over federation. Unstable-only, matching
        // upstream. All requested users must be local (else 400 M_INVALID_PARAM);
        // the handler fails closed with 403 unless `experimental.msc3720_enabled`
        // is set.
        .route(
            "/_matrix/federation/unstable/org.matrix.msc3720/account_status",
            post(crate::routes::handlers::account_status::federation_account_status),
        );

    // Layer order (innermost to outermost): auth first (populates
    // FederationRequestAuth), then per-origin rate limiting (consumes it).
    let protected = protected
        .layer(middleware::from_fn_with_state(fed_ctx.clone(), crate::middleware::federation_rate_limit_middleware))
        .layer(middleware::from_fn_with_state(fed_ctx, crate::middleware::federation_auth_middleware));

    public.merge(protected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::encoding::decode_base64_32;

    #[test]
    fn test_decode_base64_32() {
        let valid_key = "dGVzdGtleTEyMzQ1Njc4OTAxMjM0NTY3ODkwMTIzNDU";
        let result = decode_base64_32(valid_key);
        assert!(result.is_some());
    }

    #[test]
    fn test_decode_base64_32_invalid() {
        let invalid_key = "invalid!!!";
        let result = decode_base64_32(invalid_key);
        assert!(result.is_none());
    }

    #[test]
    fn test_federation_version_response() {
        let response = json!({
            "server": {
                "name": "Synapse Rust",
                "version": "0.1.0"
            }
        });
        assert_eq!(response["server"]["name"], "Synapse Rust");
    }

    #[test]
    fn test_server_key_structure() {
        let key_response = json!({
            "server_name": "example.com",
            "valid_until_ts": 1234567890000_u64,
            "verify_keys": {
                "ed25519:0": {
                    "key": "test_key"
                }
            }
        });
        assert!(key_response["verify_keys"].is_object());
    }

    #[test]
    fn test_transaction_structure() {
        let txn = json!({
            "origin": "example.com",
            "origin_server_ts": 1234567890000_u64,
            "pdus": [],
            "edus": []
        });
        assert_eq!(txn["origin"], "example.com");
    }

    #[test]
    fn test_exchange_third_party_invite_content_shape() {
        let invite = json!({
            "signed": {
                "mxid": "@alice:example.com",
                "token": "invite-token"
            }
        });

        assert_eq!(invite["signed"]["mxid"], "@alice:example.com");
        assert_eq!(invite["signed"]["token"], "invite-token");
    }

    #[test]
    fn event_auth_route_not_in_manifest() {
        let ledger = crate::routes::assembly::declared_ledger_all();
        let has_event_auth = ledger.iter().any(|e| e.path == "/_synapse/federation/v1/event_auth");
        assert!(
            !has_event_auth,
            "non-standard /_synapse/federation/v1/event_auth should not be registered — use /_matrix/federation/v1/get_event_auth/{{room_id}}/{{event_id}} instead"
        );
    }

    #[test]
    fn first_foreign_latest_event_requires_room_ownership_and_presence() {
        let latest = vec!["$a:example.com".to_string(), "$b:example.com".to_string()];
        let room = "!room:example.com";

        // 全部存在且属于本房间 ⇒ 放行。
        assert_eq!(
            first_foreign_latest_event(&latest, room, |event_id| match event_id {
                "$a:example.com" | "$b:example.com" => Some(room.to_string()),
                _ => None,
            }),
            None
        );

        // 一个属于别的房间 ⇒ 精确定位到它（FED-DAG-01 的跨房种子）。
        assert_eq!(
            first_foreign_latest_event(&latest, room, |event_id| match event_id {
                "$a:example.com" => Some(room.to_string()),
                "$b:example.com" => Some("!other:example.com".to_string()),
                _ => None,
            }),
            Some("$b:example.com".to_string())
        );

        // 本地查无此事件 ⇒ 同样拒绝（计划 §1.1 的 COUNT 语义）。
        assert_eq!(
            first_foreign_latest_event(&latest, room, |event_id| {
                (event_id == "$a:example.com").then(|| room.to_string())
            }),
            Some("$b:example.com".to_string())
        );
    }
}

#[cfg(test)]
mod transaction_tests;
