use crate::middleware::FederationRequestAuth;
use crate::routes::context::FederationContext;
use crate::routes::extractors::MatrixPath;
use crate::utils::auth::resolve_request_id;
use axum::{
    extract::{Extension, Json, State},
    http::HeaderMap,
};
use serde_json::{json, Value};
use synapse_common::current_timestamp_millis;
use synapse_common::*;

use super::{
    dispatch_federation_member_event_to_appservice, federatable_room_version, project_and_sign_pdu_locally,
    validate_federation_member_event, validate_federation_user_origin, verify_inbound_membership_pdu_integrity,
};
use crate::routes::MatrixJson;

/// Build a join event template (pure, testable).
///
/// Constructs the event object that the requesting server must sign before
/// calling `send_join`. The graph fields (`prev_events`, `auth_events`,
/// `depth`) are the resident server's own DAG position and are signed verbatim
/// by the joining server, so they must match what the resident server will
/// persist via `create_event`.
// reason: `build_join_event_template` 是协议/存储字段的直传签名：参数逐个来自调用点，打包成结构体只会把同一份字段列表抄两遍
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_join_event_template(
    user_id: &str,
    room_id: &str,
    origin: &str,
    origin_server_ts: i64,
    prev_events: &[String],
    auth_events: &[String],
    depth: i64,
) -> serde_json::Value {
    json!({
        "type": "m.room.member",
        "room_id": room_id,
        "sender": user_id,
        "origin": origin,
        "origin_server_ts": origin_server_ts,
        "state_key": user_id,
        "content": {
            "membership": "join"
        },
        "prev_events": prev_events,
        "auth_events": auth_events,
        "depth": depth,
    })
}

/// See [`make_join`].
pub(crate) async fn make_join(
    State(ctx): State<FederationContext>,
    Extension(auth): Extension<FederationRequestAuth>,
    MatrixPath((room_id, user_id)): MatrixPath<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    super::increment_gauge(&ctx, "federation_join_in_flight");
    let (permit, wait_ms) = match super::acquire_with_timeout(
        ctx.federation_join_semaphore.clone(),
        ctx.config.federation.join_acquire_timeout_ms,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => {
            super::decrement_gauge(&ctx, "federation_join_in_flight");
            super::increment_counter(&ctx, "federation_join_429_total");
            return Err(error);
        }
    };
    super::observe_histogram(&ctx, "federation_join_wait_ms", wait_ms as f64);

    let result: Result<Json<Value>, ApiError> = async {
        validate_federation_user_origin(&auth.origin, &user_id)?;
        super::check_server_acl(&ctx, &room_id, &auth.origin).await?;

        let room_version = federatable_room_version(&ctx, &room_id).await?;

        // The resident server supplies the room's DAG position (prev_events,
        // depth, auth_events) so the joining server signs a complete PDU whose
        // reference-hash event_id matches what this server will persist.
        let (prev_events, depth, auth_events) =
            ctx.room_service.messaging().get_join_graph_metadata(&room_id, &user_id, &room_version).await?;

        let event = build_join_event_template(
            &user_id,
            &room_id,
            &ctx.server_name,
            current_timestamp_millis(),
            &prev_events,
            &auth_events,
            depth,
        );

        Ok(Json(json!({
            "room_version": room_version,
            "event": event
        })))
    }
    .await;

    drop(permit);
    super::decrement_gauge(&ctx, "federation_join_in_flight");
    match &result {
        Ok(_) => super::increment_counter(&ctx, "federation_join_ok_total"),
        Err(e) if e.is_rate_limited() => super::increment_counter(&ctx, "federation_join_429_total"),
        Err(_) => super::increment_counter(&ctx, "federation_join_error_total"),
    }

    result
}

/// See [`send_join`].
pub(crate) async fn send_join(
    State(ctx): State<FederationContext>,
    Extension(auth): Extension<FederationRequestAuth>,
    headers: HeaderMap,
    MatrixPath((room_id, event_id)): MatrixPath<(String, String)>,
    MatrixJson(body): MatrixJson<Value>,
) -> Result<Json<Value>, ApiError> {
    let request_id = resolve_request_id(&headers);
    super::increment_gauge(&ctx, "federation_join_in_flight");
    let (permit, wait_ms) = match super::acquire_with_timeout(
        ctx.federation_join_semaphore.clone(),
        ctx.config.federation.join_acquire_timeout_ms,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => {
            super::decrement_gauge(&ctx, "federation_join_in_flight");
            super::increment_counter(&ctx, "federation_join_429_total");
            return Err(error);
        }
    };
    super::observe_histogram(&ctx, "federation_join_wait_ms", wait_ms as f64);

    let result: Result<Json<Value>, ApiError> = async {
        super::validate_federation_origin(&auth.origin, body.get("origin").and_then(|v| v.as_str()))?;

        let event = body.get("event").ok_or_else(|| ApiError::bad_request("Event required".to_string()))?;
        let user_id = validate_federation_member_event(&auth.origin, &room_id, &event_id, event, "join")?;
        super::check_server_acl(&ctx, &room_id, &auth.origin).await?;
        // The joining user is remote; ensure a local placeholder row exists so
        // the later `room_memberships` insert does not violate its FK to `users`.
        ctx.user_service.ensure_remote_user(user_id).await?;
        // OPT-017: Check join access BEFORE room version to prevent existence leaking.
        // A non-existent room now gets 404 from inside validate_federation_join_access;
        // a private room now also returns 404 (same error, no leak).
        validate_federation_join_access(&ctx, &room_id, user_id).await.map_err(|e| {
            if e.is_forbidden() {
                ApiError::not_found("Room not found")
            } else {
                e
            }
        })?;
        let room_version = federatable_room_version(&ctx, &room_id).await?;
        verify_inbound_membership_pdu_integrity(&ctx, &room_version, event).await?;
        let content = event.get("content").cloned().unwrap_or(json!({}));
        let display_name = content.get("displayname").and_then(|v| v.as_str());

        let params = synapse_services::event::CreateEventParams {
            event_id: event_id.clone(),
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.member".to_string(),
            content: content.clone(),
            state_key: Some(user_id.to_string()),
            origin_server_ts: event.get("origin_server_ts").and_then(|v| v.as_i64()).unwrap_or(0),
            redacts: None,
        };
        let stored = ctx
            .room_service
            .messaging()
            .create_event(params, None)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to persist join event", e))?;

        // Decision §4.1: the write entry point owns event identity — v3+ rooms
        // (including 3–11) get the reference-hash ID while v1/v2 keep the
        // server-assigned one — so the handler may only consume the ID it
        // returns. Re-signing the request path's placeholder would look up a row
        // that does not exist and silently skip the local signature (F-03).
        let event_id = stored.event_id;

        // F-03 + FED-01: the event row is persisted above; sign the PDU it
        // projects to, so third-party origins can verify it via
        // verify_pdu_sender_signature — and return that signed PDU in the
        // response, which the spec requires as `event`. The helper reads the row
        // back itself — never hand it a partial dict of hand-picked fields: the
        // hash of such a dict can never be reproduced from the full PDU a peer
        // receives. A missing signature is a hard failure: answering without the
        // signed event would leave the joining server unable to verify the PDU.
        let Some(signed_pdu) = project_and_sign_pdu_locally(&ctx, &event_id).await else {
            return Err(ApiError::internal(
                "Failed to sign the persisted join event for the federation response".to_string(),
            ));
        };

        dispatch_federation_member_event_to_appservice(&ctx, &event_id, &room_id, user_id, &content, Some(user_id))
            .await;

        ctx.room_service
            .membership()
            .add_member(&room_id, user_id, "join", display_name, None, None)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to update membership", e))?;

        record_joiner_device_list_change(&ctx, &room_id, user_id).await;

        // UG-7 catch-up（#20233）：join 响应里没有房间已有的置顶，加入方只能靠这条补发
        // 才能看到它们。best-effort：补发失败不能让 join 失败。
        ctx.room_service.backfill_sticky_events_to_destination(&room_id, &auth.origin).await;

        ::tracing::info!(
            request_id = %request_id,
            origin = %auth.origin,
            room_id = %room_id,
            event_id = %event_id,
            "Processed join"
        );

        // One read serves both `state` and `auth_chain`: they are two views of
        // the same room-state rows. Previously these were two separate queries
        // whose results were emitted as hand-assembled 5–6 key objects rather
        // than PDUs (no `origin_server_ts`, `room_id`, `origin`, `depth`,
        // `prev_events`, `auth_events`, `hashes`, `signatures`).
        let state_records =
            ctx.room_service.messaging().get_state_event_records(&room_id).await.map_err(ApiError::from)?;

        // 先收集出具体的引用切片再交给 `build_pdus`：把带 `.filter(闭包)` 的泛型迭代器
        // 直接传进去会让 axum handler 的 future 不再 `Send`、也不再对生命周期泛化
        // （表现为路由处一堆 `FnOnce is not general enough`）。
        let all_records: Vec<&synapse_services::event::StateEvent> = state_records.iter().collect();
        let room_version = crate::routes::federation::pdu::room_version_from_state(&state_records);
        let auth_chain_records: Vec<&synapse_services::event::StateEvent> = state_records
            .iter()
            .filter(|record| crate::routes::federation::pdu::is_auth_chain_member(record, &room_version))
            .collect();

        let state = crate::routes::federation::pdu::build_pdus(&ctx, &all_records).await;
        let auth_chain = crate::routes::federation::pdu::build_pdus(&ctx, &auth_chain_records).await;

        // v1 keeps the historical `[200, {...}]` tuple required by the
        // `/send_join` v1 response format (v2 returns the bare object).
        Ok(Json(json!([200, {
            "origin": ctx.server_name,
            "room_id": room_id,
            "event_id": event_id,
            "event": signed_pdu,
            "state": state,
            "auth_chain": auth_chain
        }])))
    }
    .await;

    drop(permit);
    super::decrement_gauge(&ctx, "federation_join_in_flight");
    match &result {
        Ok(_) => super::increment_counter(&ctx, "federation_join_ok_total"),
        Err(e) if e.is_rate_limited() => super::increment_counter(&ctx, "federation_join_429_total"),
        Err(_) => super::increment_counter(&ctx, "federation_join_error_total"),
    }

    result
}

/// See [`send_join_v2`].
pub(crate) async fn send_join_v2(
    State(ctx): State<FederationContext>,
    Extension(auth): Extension<FederationRequestAuth>,
    headers: HeaderMap,
    MatrixPath((room_id, event_id)): MatrixPath<(String, String)>,
    MatrixJson(body): MatrixJson<Value>,
) -> Result<Json<Value>, ApiError> {
    let request_id = resolve_request_id(&headers);
    super::increment_gauge(&ctx, "federation_join_in_flight");
    let (permit, wait_ms) = match super::acquire_with_timeout(
        ctx.federation_join_semaphore.clone(),
        ctx.config.federation.join_acquire_timeout_ms,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => {
            super::decrement_gauge(&ctx, "federation_join_in_flight");
            super::increment_counter(&ctx, "federation_join_429_total");
            return Err(error);
        }
    };
    super::observe_histogram(&ctx, "federation_join_wait_ms", wait_ms as f64);

    let result = async {
        if !synapse_common::room_id::is_well_formed_room_id(&room_id) {
            return Err(ApiError::bad_request("Invalid room_id format"));
        }

        if let Some(origin) = body.get("origin").and_then(|v| v.as_str()) {
            super::validate_federation_origin(&auth.origin, Some(origin))?;
        }
        let sender = validate_federation_member_event(&auth.origin, &room_id, &event_id, &body, "join")?;
        super::check_server_acl(&ctx, &room_id, &auth.origin).await?;
        // The joining user is remote; ensure a local placeholder row exists so
        // the later `room_memberships` insert does not violate its FK to `users`.
        ctx.user_service.ensure_remote_user(sender).await?;
        // OPT-017: Check join access BEFORE room version to prevent existence leaking.
        // A non-existent room returns 404 from inside validate_federation_join_access;
        // a private room also returns 404 (forbidden mapped to not_found, no leak).
        validate_federation_join_access(&ctx, &room_id, sender).await.map_err(|e| {
            if e.is_forbidden() {
                ApiError::not_found("Room not found")
            } else {
                e
            }
        })?;
        let room_version = federatable_room_version(&ctx, &room_id).await?;
        verify_inbound_membership_pdu_integrity(&ctx, &room_version, &body).await?;
        let content = body.get("content").cloned().unwrap_or(json!({}));
        let display_name = content.get("displayname").and_then(|v| v.as_str());

        let params = synapse_services::event::CreateEventParams {
            event_id: event_id.clone(),
            room_id: room_id.clone(),
            user_id: sender.to_string(),
            event_type: "m.room.member".to_string(),
            content: content.clone(),
            state_key: Some(sender.to_string()),
            origin_server_ts: body
                .get("origin_server_ts")
                .and_then(|v| v.as_i64())
                .unwrap_or_else(current_timestamp_millis),
            redacts: None,
        };
        let stored = ctx
            .room_service
            .messaging()
            .create_event(params, None)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to persist join event", e))?;

        // The write entry point owns event identity (§4.1): consume the ID it
        // returns instead of the request path's placeholder (see `send_join`).
        let event_id = stored.event_id;

        // F-03 + FED-01: sign the projected persisted row (see the `send_join`
        // note); `origin` is part of the signed bytes and is owned by the
        // projector, not by a caller-supplied dict. Answering without the signed
        // event is a hard failure — the spec requires `event`, and a peer cannot
        // verify a PDU it never receives.
        let Some(signed_pdu) = project_and_sign_pdu_locally(&ctx, &event_id).await else {
            return Err(ApiError::internal(
                "Failed to sign the persisted join event for the federation response".to_string(),
            ));
        };

        dispatch_federation_member_event_to_appservice(&ctx, &event_id, &room_id, sender, &content, Some(sender)).await;

        ctx.room_service
            .membership()
            .add_member(&room_id, sender, "join", display_name, None, None)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to update membership", e))?;

        record_joiner_device_list_change(&ctx, &room_id, sender).await;

        // UG-7 catch-up（#20233）：同 `send_join`，加入方需要房间已有的置顶。
        ctx.room_service.backfill_sticky_events_to_destination(&room_id, &auth.origin).await;

        ::tracing::info!(
            target: "federation",
            request_id = %request_id,
            event = "federation_send_join_v2",
            origin = %auth.origin,
            sender = sender,
            room_id = room_id,
            "Federation send_join_v2 processed"
        );

        let state_records =
            ctx.room_service.messaging().get_state_event_records(&room_id).await.map_err(ApiError::from)?;

        // 先收集出具体的引用切片再交给 `build_pdus`：把带 `.filter(闭包)` 的泛型迭代器
        // 直接传进去会让 axum handler 的 future 不再 `Send`、也不再对生命周期泛化
        // （表现为路由处一堆 `FnOnce is not general enough`）。
        let all_records: Vec<&synapse_services::event::StateEvent> = state_records.iter().collect();
        let room_version = crate::routes::federation::pdu::room_version_from_state(&state_records);
        let auth_chain_records: Vec<&synapse_services::event::StateEvent> = state_records
            .iter()
            .filter(|record| crate::routes::federation::pdu::is_auth_chain_member(record, &room_version))
            .collect();

        let state = crate::routes::federation::pdu::build_pdus(&ctx, &all_records).await;
        let auth_chain = crate::routes::federation::pdu::build_pdus(&ctx, &auth_chain_records).await;

        Ok(Json(json!({
            "origin": ctx.server_name,
            "room_id": room_id,
            "event_id": event_id,
            "event": signed_pdu,
            "state": state,
            "auth_chain": auth_chain
        })))
    }
    .await;

    drop(permit);
    super::decrement_gauge(&ctx, "federation_join_in_flight");
    match &result {
        Ok(_) => super::increment_counter(&ctx, "federation_join_ok_total"),
        Err(e) if e.is_rate_limited() => super::increment_counter(&ctx, "federation_join_429_total"),
        Err(_) => super::increment_counter(&ctx, "federation_join_error_total"),
    }

    result
}

/// SYNC-DL-01 / 上游 #20487：联邦加入也要补写加入者的 device-list 变更行。
///
/// `/sync` 的 `device_lists.changed` 由 `sync_helpers::changed_device_lists_since`
/// 过滤 `device_lists_stream` 得到，而该表只在设备增删改时写入。本地加入会在
/// `membership::actions::join_room` 补一行（P2-3），**联邦加入不经过那条路径**：
/// 远端成员加入后，本地成员既有的 `since` 位点永远等不到他的任何设备行，
/// 于是不会重新拉取他的密钥，加密房间里对方发的消息直接解不开。
///
/// 成员行此时已提交，这里失败不得让 join 失败；用 `error` 级别记录，因为静默漏写
/// 就是这个 bug 本身。
async fn record_joiner_device_list_change(ctx: &FederationContext, room_id: &str, user_id: &str) {
    if let Err(e) = ctx.account_device_list_service.record_device_list_change(user_id, None, "changed").await {
        ::tracing::error!(
            room_id = %room_id,
            user_id = %user_id,
            error = %e,
            "Failed to record device-list change for federated join; \
             local members may not re-fetch this user's keys"
        );
    }
}

async fn validate_federation_join_access(ctx: &FederationContext, room_id: &str, user_id: &str) -> ApiResult<()> {
    let join_rule = super::get_effective_room_join_rule(ctx, room_id).await?;
    let existing_member = ctx.room_service.membership().get_room_member_record(room_id, user_id).await?;

    if let Some(member) = existing_member.as_ref() {
        if member.membership == "join" {
            return Ok(());
        }

        if member.membership == "ban"
            || member.is_banned.unwrap_or_else(|| {
                ::tracing::warn!(
                    room_id = room_id,
                    user_id = user_id,
                    "is_banned field is NULL for non-ban member; assuming not banned"
                );
                false
            })
        {
            return Err(ApiError::forbidden("User is not allowed to join this room"));
        }
    }

    if join_rule != "public" && existing_member.as_ref().is_none_or(|member| member.membership != "invite") {
        return Err(ApiError::forbidden("User is not allowed to join this room"));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::routes::assembly::declared_ledger_all;
    use crate::routes::route_ledger::RouteEntry;

    /// Verify that the federation join routes exist in the derived route ledger.
    fn federation_join_routes_manifest() -> Vec<RouteEntry> {
        declared_ledger_all()
            .iter()
            .filter(|r| {
                r.path.starts_with("/_matrix/federation/v1/send_join")
                    || r.path.starts_with("/_matrix/federation/v2/send_join")
                    || r.path.starts_with("/_matrix/federation/v1/make_join")
            })
            .cloned()
            .collect()
    }

    #[test]
    fn test_federation_join_routes_exist_in_derived_ledger() {
        let manifest = federation_join_routes_manifest();
        assert!(!manifest.is_empty(), "federation join routes must exist in derived route ledger");

        // Verify send_join routes exist
        let send_join_v1_paths: Vec<&str> = manifest
            .iter()
            .filter(|r| r.path.starts_with("/_matrix/federation/v1/send_join"))
            .map(|r| r.path)
            .collect();

        let send_join_v2_paths: Vec<&str> = manifest
            .iter()
            .filter(|r| r.path.starts_with("/_matrix/federation/v2/send_join"))
            .map(|r| r.path)
            .collect();

        assert!(!send_join_v1_paths.is_empty(), "send_join v1 route missing");
        assert!(!send_join_v2_paths.is_empty(), "send_join v2 route missing");
    }
}
