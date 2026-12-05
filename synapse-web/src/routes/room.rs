use crate::routes::context::RoomContext;
use crate::routes::extractors::auth::AuthenticatedUser;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::RoomId;
use crate::routes::handlers::room::management::query::get_mutual_rooms;
use crate::routes::handlers::room::{
    create_private_room, ensure_room_state_write_access, get_room_device, get_room_permissions,
    get_room_reduced_events, get_room_resolve,
};
use crate::routes::MatrixJson;
use crate::routes::{
    ban_user, claim_room_keys, convert_room_event, create_room, ensure_room_member_ctx, forget_room, forward_room_keys,
    get_event_keys, get_joined_members, get_membership_events, get_messages, get_power_levels, get_receipts,
    get_retention_policy, get_room_account_data, get_room_aliases, get_room_capabilities, get_room_encrypted_events,
    get_room_event_perspective, get_room_event_url, get_room_external_ids, get_room_info, get_room_invites,
    get_room_key_count, get_room_keys, get_room_keys_version, get_room_members, get_room_members_recent,
    get_room_membership, get_room_message_queue, get_room_metadata, get_room_notifications, get_room_rendered,
    get_room_service_types, get_room_spaces, get_room_state, get_room_sync, get_room_thread, get_room_thread_by_id,
    get_room_timeline, get_room_turn_server, get_room_unread_count, get_room_user_fragments, get_room_vault_data,
    get_room_version, get_single_event, get_state_by_type, get_state_event, get_state_event_empty_key, get_user_rooms,
    invite_user, join_room, join_room_by_id_or_alias, kick_user, knock_room, leave_room, pinned, put_power_levels,
    put_state_event, put_state_event_empty_key, put_state_event_no_key, redact_event, room_initial_sync,
    search_room_messages, send_message, send_receipt, send_state_event, set_read_markers, set_retention_policy,
    set_room_account_data, set_room_vault_data, sign_room_event, sticky_event, translate_room_event, translate_text,
    unban_user, verify_room_event, AppState,
};
use axum::{
    extract::State,
    routing::{delete, get, post, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use synapse_common::current_timestamp_millis;
use synapse_common::ApiError;

fn create_room_power_levels_compat_router() -> Router<AppState> {
    Router::new().route("/rooms/{room_id}/state/m.room.power_levels/", get(get_power_levels).put(put_power_levels))
}

fn create_room_shared_compat_router() -> Router<AppState> {
    Router::new()
        .route("/rooms/{room_id}", get(get_room_info))
        .route("/rooms/{room_id}/messages", get(get_messages))
        .route("/rooms/{room_id}/receipt/{receipt_type}/{event_id}", post(send_receipt))
        .route("/rooms/{room_id}/read_markers", post(set_read_markers).put(set_read_markers))
        .route("/rooms/{room_id}/aliases", get(get_room_aliases))
        .route("/rooms/{room_id}/join", post(join_room))
        .route("/rooms/{room_id}/leave", post(leave_room))
        .route("/rooms/{room_id}/upgrade", post(super::upgrade_room))
        .route("/rooms/{room_id}/forget", post(forget_room))
        .route("/rooms/{room_id}/initialSync", get(room_initial_sync))
        .route("/rooms/{room_id}/members", get(get_room_members))
        .route("/rooms/{room_id}/joined_members", get(get_joined_members))
        .route("/rooms/{room_id}/invite", post(invite_user))
        .route("/rooms/{room_id}/state/{event_type}/{state_key}", put(put_state_event).get(get_state_event))
        .route("/rooms/{room_id}/state/{event_type}/", put(put_state_event_empty_key).get(get_state_event_empty_key))
        .route(
            "/rooms/{room_id}/state/{event_type}",
            put(put_state_event_no_key).get(get_state_by_type).post(send_state_event),
        )
        .route("/rooms/{room_id}/state", get(get_room_state))
        .route("/rooms/{room_id}/redact/{event_id}/{txn_id}", put(redact_event).post(redact_event))
        .route("/rooms/{room_id}/kick", post(kick_user))
        .route("/rooms/{room_id}/ban", post(ban_user))
        .route("/rooms/{room_id}/unban", post(unban_user))
        .route("/rooms/{room_id}/send/{event_type}/{txn_id}", put(send_message).post(send_message))
        .route("/rooms/{room_id}/event/{event_id}", get(get_single_event))
}

fn create_room_v3_router() -> Router<AppState> {
    create_room_shared_compat_router()
        .merge(create_room_power_levels_compat_router())
        .route("/createRoom", post(create_room))
        .route("/rooms/{room_id}/account_data/{type}", get(get_room_account_data).put(set_room_account_data))
        .route("/rooms/{room_id}/threads/{thread_id}", get(get_room_thread_by_id))
        .route("/join/{room_id_or_alias}", post(join_room_by_id_or_alias))
        .route("/knock/{room_id_or_alias}", post(knock_room))
}

/// MSC4354 sticky events —— **归位到 unstable 前缀**，不再借稳定 `v3`。
///
/// 依据：同一提案的事件字段在 SDK 侧写作 `msc4354_sticky_key` /
/// `org.matrix.msc4354.sticky_duration_ms` ⇒ 号段是 `org.matrix.msc4354`；
/// sub-path 保持 `/rooms/{room_id}/...`（`sticky_event.rs:16` 自述
/// "MSC4354 paths are scoped under `/rooms/...`"）。
/// ⚠️ 未联网核对提案原文：路径形态按"unstable 前缀 + 保留原 sub-path"的通用约定推定。
fn create_room_msc4354_router() -> Router<AppState> {
    Router::new()
        .route(
            "/rooms/{room_id}/sticky_events",
            get(sticky_event::get_sticky_events).post(sticky_event::set_sticky_events),
        )
        .route("/rooms/{room_id}/sticky_events/{event_type}", axum::routing::delete(sticky_event::clear_sticky_event))
}

/// ISSUE-13：私有扩展的唯一规范位置是 `/_matrix/vendor/v1`。
///
/// 此前这 3 条挂在 `/_matrix/client/{v1,v3}` 下（`/user/mutual_rooms` 在 v1，
/// `/translate` 与 `/user/{user_id}/rooms` 在 v3），已按 AGENTS.md 铁律 1
/// 整批迁移，**不留 client 别名**（未发布项目无向后兼容义务）。
fn create_room_vendor_router() -> Router<AppState> {
    Router::new()
        .route("/user/mutual_rooms", get(get_mutual_rooms))
        .route("/translate", post(translate_text))
        .route("/user/{user_id}/rooms", get(get_user_rooms))
        // 非规范形状（单数 `thread`，MSC3440/3856 用的是 `/threads/{...}`）⇒ 归位 vendor
        .route("/rooms/{room_id}/thread/{event_id}", get(get_room_thread))
        // pinned_events：**不迁 unstable** —— `org.matrix.msc3946.room_predecessor`（SDK 的
        // 事件类型常量）表明 MSC3946 是「房间前驱」，与 pinning 无关；本仓无可用的 MSC
        // 归属，故按私有扩展归位 vendor。⚠️ 未联网核对提案原文。
        .route(
            "/rooms/{room_id}/pinned_events",
            get(pinned::get_pinned_events).post(pinned::pin_event),
        )
        .route("/rooms/{room_id}/pinned_events/{event_id}", delete(pinned::unpin_event))
        // ── M3：其余私有端点从 `/_matrix/client/v3` 整批归位（见
        // docs/audit/MIXED_MODULE_PRIVATE_ROUTES_PLAN_2026-10-08.md §3 M3）。
        // 不留 client 别名 —— 未发布项目无向后兼容义务（AGENTS.md 铁律 1）。
        .route("/rooms/{room_id}/search", post(search_room_messages))
        .route("/rooms/{room_id}/membership/{user_id}", get(get_room_membership))
        .route("/rooms/{room_id}/receipts/{receipt_type}/{event_id}", get(get_receipts))
        .route("/rooms/{room_id}/members/recent", get(get_room_members_recent))
        .route("/rooms/{room_id}/version", get(get_room_version))
        .route("/rooms/{room_id}/invites", get(get_room_invites))
        .route("/rooms/{room_id}/get_membership_events", post(get_membership_events))
        .route("/rooms/{room_id}/permissions", get(get_room_permissions))
        .route("/rooms/{room_id}/resolve", get(get_room_resolve))
        .route("/rooms/{room_id}/notifications", get(get_room_notifications))
        .route("/rooms/{room_id}/capabilities", get(get_room_capabilities))
        .route("/rooms/{room_id}/sync", get(get_room_sync))
        .route("/rooms/{room_id}/timeline", get(get_room_timeline))
        .route("/rooms/{room_id}/unread_count", get(get_room_unread_count))
        .route("/rooms/{room_id}/turn_server", get(get_room_turn_server))
        .route("/rooms/{room_id}/metadata", get(get_room_metadata))
        .route("/rooms/{room_id}/vault_data", get(get_room_vault_data).put(set_room_vault_data))
        .route("/rooms/{room_id}/retention", get(get_retention_policy).put(set_retention_policy))
        .route("/rooms/{room_id}/spaces", get(get_room_spaces))
        .route("/rooms/{room_id}/encrypted_events", get(get_room_encrypted_events))
        .route("/rooms/{room_id}/reduced_events", get(get_room_reduced_events))
        .route("/rooms/{room_id}/device/{device_id}", get(get_room_device))
        .route("/rooms/{room_id}/rendered/", get(get_room_rendered))
        .route("/rooms/{room_id}/external_ids", get(get_room_external_ids))
        .route("/rooms/{room_id}/event_perspective", get(get_room_event_perspective))
        .route("/rooms/{room_id}/fragments/{user_id}", get(get_room_user_fragments))
        .route("/rooms/{room_id}/service_types", get(get_room_service_types))
        .route("/rooms/{room_id}/event/{event_id}/url", get(get_room_event_url))
        .route("/rooms/{room_id}/translate/{event_id}", post(translate_room_event))
        .route("/rooms/{room_id}/convert/{event_id}", post(convert_room_event))
        .route("/rooms/{room_id}/sign/{event_id}", put(sign_room_event))
        .route("/rooms/{room_id}/verify/{event_id}", post(verify_room_event))
        .route("/rooms/{room_id}/keys", get(get_room_keys))
        .route("/rooms/{room_id}/keys/count", get(get_room_key_count))
        .route("/rooms/{room_id}/keys/version", get(get_room_keys_version))
        .route("/rooms/{room_id}/keys/claim", post(claim_room_keys))
        .route("/rooms/{room_id}/room_keys/keys", put(forward_room_keys))
        .route("/rooms/{room_id}/message_queue", get(get_room_message_queue))
        .route("/rooms/{room_id}/keys/{event_id}", get(get_event_keys))
        .route("/rooms/{room_id}/anti_screenshot", get(get_anti_screenshot).put(set_anti_screenshot))
        // 私密标记：与 anti_screenshot 共用 `com.hula.privacy`，两者必须合并写，
        // 否则任意一方覆盖都会抹掉另一方字段。
        .route("/rooms/{room_id}/private", get(get_private_room).put(set_private_room))
}

/// See [`create_room_router`].
pub fn create_room_router() -> Router<AppState> {
    Router::new()
        // A3：v1 双注册退役 —— v1 只有 power_levels compat，v3 已 merge 同一 router。
        .nest("/_matrix/client/v3", create_room_v3_router())
        .nest("/_matrix/vendor/v1", create_room_vendor_router())
        .nest("/_matrix/client/unstable/org.matrix.msc4354", create_room_msc4354_router())
        .route("/_matrix/vendor/v1/rooms/create_private", post(create_private_room))
        // MSC2666: Unstable prefix alias for mutual rooms
        .route("/_matrix/client/unstable/uk.half-shot.msc2666/user/mutual_rooms", get(get_mutual_rooms))
}

#[cfg(test)]
mod tests {
    use crate::routes::assembly::declared_ledger_all;
    use crate::routes::route_ledger::RouteEntry;

    /// Extract the room router's routes from the derived route ledger.
    ///
    /// Mirrors `reactions.rs`: instead of hardcoding expected paths as strings
    /// (which can silently drift from the real router and pass vacuously), we
    /// filter the actual derived route table by `registered_by == "room"`.
    fn room_route_manifest() -> Vec<RouteEntry> {
        declared_ledger_all().iter().filter(|e| e.registered_by == "room").cloned().collect()
    }

    /// The room router must expose the core client-v3 surface derived from the
    /// real router assembly.
    #[test]
    fn test_room_routes_structure() {
        let manifest = room_route_manifest();
        assert!(!manifest.is_empty(), "room manifest must not be empty");

        let has =
            |method: axum::http::Method, path: &str| manifest.iter().any(|e| e.method == method && e.path == path);
        assert!(has(axum::http::Method::POST, "/_matrix/client/v3/createRoom"));
        assert!(has(axum::http::Method::GET, "/_matrix/client/v3/rooms/{room_id}/messages"));
        assert!(has(axum::http::Method::POST, "/_matrix/client/v3/join/{room_id_or_alias}"));
    }

    /// Every room route must live under one of the sanctioned Matrix namespaces:
    /// the stable client v1/v3 prefixes, the MSC unstable prefix, or the vendor
    /// private prefix. This replaces the previous `starts_with("/_matrix/client/")`
    /// assertion, which passed vacuously and even encoded a stale path —
    /// `.../rooms/{room_id}/sticky_events` had already moved to the MSC4354
    /// unstable prefix (`/_matrix/client/unstable/org.matrix.msc4354/...`).
    #[test]
    fn test_room_routes_have_sanctioned_prefix() {
        const PREFIXES: [&str; 4] =
            ["/_matrix/client/v1/", "/_matrix/client/v3/", "/_matrix/client/unstable/", "/_matrix/vendor/v1/"];
        let manifest = room_route_manifest();
        for e in &manifest {
            assert!(
                PREFIXES.iter().any(|p| e.path.starts_with(p)),
                "room route {} {} is not under a sanctioned prefix",
                e.method,
                e.path
            );
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AntiScreenshotPayload {
    enabled: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrivateRoomPayload {
    is_private: bool,
}

/// 读取 `com.hula.privacy` 当前内容（空 state key 的规范事件）。
///
/// 该 state event 同时承载 `action`（防截屏）与 `is_private`（私密标记），
/// 两个写入口都必须**先读旧内容再合并**，否则会抹掉对方字段。
async fn current_privacy_content(
    ctx: &RoomContext,
    room_id: &RoomId,
) -> Result<serde_json::Map<String, serde_json::Value>, ApiError> {
    let events: Vec<serde_json::Value> =
        ctx.room_service.messaging().get_state_events_by_type(room_id, "com.hula.privacy").await?;

    Ok(events
        .into_iter()
        .find(|e| e.get("state_key").and_then(|v| v.as_str()).is_none_or(|s| s.is_empty()))
        .and_then(|e| e.get("content").and_then(|c| c.as_object()).cloned())
        .unwrap_or_default())
}

async fn write_privacy_content(
    ctx: &RoomContext,
    auth_user: &AuthenticatedUser,
    room_id: &RoomId,
    content: serde_json::Value,
) -> Result<(), ApiError> {
    // BUS-28: use the shared event-id generator instead of a hand-rolled
    // `$<uuid>:<server>` (which is not a valid Matrix event id and could collide
    // with or be confused for a federation-computed id).
    let event_id: String = synapse_common::crypto::generate_event_id(&ctx.server_name);
    let now_ts: i64 = current_timestamp_millis();

    ctx.room_service
        .messaging()
        .create_event(
            synapse_services::event::CreateEventParams {
                event_id,
                room_id: room_id.to_string(),
                user_id: auth_user.user_id.clone(),
                event_type: "com.hula.privacy".to_string(),
                content,
                state_key: Some("".to_string()),
                origin_server_ts: now_ts,
                redacts: None,
            },
            None,
        )
        .await?;

    Ok(())
}

async fn get_anti_screenshot(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    ensure_room_member_ctx(&ctx, &auth_user, &room_id, "You must be a room member to get anti-screenshot").await?;

    let content = current_privacy_content(&ctx, &room_id).await?;
    let enabled = content.get("action").and_then(|v| v.as_str()).is_some_and(|a| a == "block_screenshot");

    Ok(Json(serde_json::json!({"enabled": enabled})))
}

async fn set_anti_screenshot(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
    MatrixJson(payload): MatrixJson<AntiScreenshotPayload>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // This writes a room STATE event (`com.hula.privacy`, empty state key), so
    // membership alone is not enough: any joined user with power level 0 could
    // flip the room-wide anti-screenshot flag. `ensure_room_state_write_access`
    // is the same member + `verify_state_event_write` pair the canonical state
    // endpoints use (handlers/room/state.rs).
    ensure_room_state_write_access(&ctx, &auth_user, &room_id, "com.hula.privacy", Some(""), &serde_json::Value::Null)
        .await?;

    let action: &str = if payload.enabled { "block_screenshot" } else { "allow_screenshot" };

    // 合并写：保留同一事件上的 `is_private` 等字段，禁止整段覆盖。
    let mut content = current_privacy_content(&ctx, &room_id).await?;
    content.insert("action".to_string(), serde_json::Value::String(action.to_string()));

    write_privacy_content(&ctx, &auth_user, &room_id, serde_json::Value::Object(content)).await?;

    Ok(Json(serde_json::json!({"enabled": payload.enabled})))
}

async fn get_private_room(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    ensure_room_member_ctx(&ctx, &auth_user, &room_id, "You must be a room member to get privacy").await?;

    let content = current_privacy_content(&ctx, &room_id).await?;
    let is_private = content.get("is_private").and_then(|v| v.as_bool()).unwrap_or(false);

    Ok(Json(serde_json::json!({"is_private": is_private})))
}

async fn set_private_room(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
    MatrixJson(payload): MatrixJson<PrivateRoomPayload>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // 与 anti_screenshot 同一 state event，写权限校验必须一致。
    ensure_room_state_write_access(&ctx, &auth_user, &room_id, "com.hula.privacy", Some(""), &serde_json::Value::Null)
        .await?;

    // 合并写：保留 `action`（防截屏）等既有字段。
    let mut content = current_privacy_content(&ctx, &room_id).await?;
    content.insert("is_private".to_string(), serde_json::Value::Bool(payload.is_private));

    write_privacy_content(&ctx, &auth_user, &room_id, serde_json::Value::Object(content)).await?;

    Ok(Json(serde_json::json!({"is_private": payload.is_private})))
}
