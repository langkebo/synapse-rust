//! Room state write endpoints.

use super::super::{
    apply_msc4354_sticky_ttl, ensure_room_state_write_access, msc4354_query_sticky_duration_ms,
    normalize_room_event_type, schedule_delayed_event_if_requested, DelayedEventTarget, RoomWriteQuery,
};
use super::is_beacon_info_event;
#[cfg(feature = "beacons")]
use super::parse_beacon_info_content;
use crate::routes::context::RoomContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::MatrixQuery;
use crate::routes::extractors::RoomId;
use crate::routes::MatrixJson;
use crate::routes::{validate_room_id, AuthenticatedUser};
use axum::extract::{Json, State};
use serde_json::{json, Value};
use synapse_common::current_timestamp_millis;
use synapse_common::map_internal;
use synapse_common::ApiError;
use synapse_services::event::CreateEventParams;

/// See [`send_state_event`].
pub(crate) async fn send_state_event(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_type)): MatrixPath<(RoomId, String)>,
    MatrixQuery(query): MatrixQuery<RoomWriteQuery>,
    MatrixJson(body): MatrixJson<Value>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;

    let now = current_timestamp_millis();

    let final_event_type = normalize_room_event_type(&event_type);

    // State events with empty state_key per Matrix spec (global room state)
    const EMPTY_STATE_KEY_TYPES: &[&str] = &[
        "m.room.encryption",
        "m.room.power_levels",
        "m.room.join_rules",
        "m.room.history_visibility",
        "m.room.guest_access",
        "m.room.name",
        "m.room.topic",
        "m.room.avatar",
        "m.room.canonical_alias",
        "m.room.server_acl",
    ];

    // Computed *before* the gate: `m.room.member` authorization is per-target,
    // so the gate needs the key this route will write under.
    let state_key = if EMPTY_STATE_KEY_TYPES.contains(&final_event_type.as_str()) {
        Some("".to_string())
    } else {
        Some(auth_user.user_id.clone())
    };

    ensure_room_state_write_access(&ctx, &auth_user, &room_id, &final_event_type, state_key.as_deref(), &body).await?;

    // IMP-01（MSC2228）：`m.self_destruct` 只适用于时间线事件。允许状态事件自带自毁，
    // 等于让房间状态在到期时被静默抹掉（`m.room.power_levels` 之类会被清成 `{}`），
    // 破坏状态解析 —— 所以在写入门禁之后、延迟投递分支之前直接 403。
    synapse_services::event::self_destruct::validate_content(
        &body,
        Some(state_key.as_deref().unwrap_or("")),
        now,
        &ctx.config.self_destruct,
    )?;

    // MSC4140: schedule as a delayed state event when the body carries a delay
    // hint, preserving the computed `state_key` for the dispatcher's state path.
    if let Some(response) = schedule_delayed_event_if_requested(
        &ctx,
        DelayedEventTarget {
            user_id: &auth_user.user_id,
            device_id: auth_user.device_id.as_deref().unwrap_or(""),
            room_id: &room_id,
            event_type: &final_event_type,
            state_key: state_key.clone(),
            txn_id: None,
        },
        &body,
        &query,
    )
    .await?
    {
        return Ok(response);
    }

    // MSC4354: a `?org.matrix.msc4354.sticky_duration_ms=` hint on `/state` is
    // honoured exactly as on `/send` — parsed *before* the write so a bad
    // duration fails before the event is persisted, then recorded on the sent
    // event's `unsigned` projection (a value outside the signed bytes, so the
    // post-write update cannot invalidate the event's signature).
    let sticky_duration_ms = msc4354_query_sticky_duration_ms(&query)?;

    let content = body;

    let state_event = ctx
        .room_service
        .messaging()
        .create_event(
            CreateEventParams {
                // The write path owns event identity: for v3+ rooms it replaces
                // this placeholder with the reference hash, so every value the
                // client (or an index below) sees is read back off `state_event`.
                event_id: synapse_common::crypto::generate_event_id(&ctx.server_name),
                room_id: room_id.to_string(),
                user_id: auth_user.user_id.clone(),
                event_type: final_event_type.clone(),
                content,
                state_key,
                origin_server_ts: now,
                redacts: None,
            },
            None,
        )
        .await
        .map_err(map_internal!("Failed to send state event"))?;

    if let Some(duration_ms) = sticky_duration_ms {
        apply_msc4354_sticky_ttl(&ctx, &state_event.event_id, duration_ms).await?;
    }

    // `m.beacon_info`'s state_key is required to equal the sender, so the
    // event's own user_id is the state_key for the beacon row.
    #[cfg(feature = "beacons")]
    if is_beacon_info_event(&state_event.event_type) {
        let params = parse_beacon_info_content(
            &state_event.content,
            state_event.room_id.clone(),
            state_event.event_id.clone(),
            state_event.user_id.clone(),
            state_event.user_id.clone(),
            now,
        )?;
        ctx.beacon_service
            .create_beacon(params)
            .await
            .map_err(|e| ApiError::internal_with_boxed_cause("Failed to index beacon_info", e))?;
    }

    Ok(Json(json!({
        "event_id": state_event.event_id,
        "type": state_event.event_type,
        "state_key": state_event.state_key
    })))
}

/// See [`put_state_event`].
pub(crate) async fn put_state_event(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_type, state_key)): MatrixPath<(RoomId, String, String)>,
    MatrixQuery(query): MatrixQuery<RoomWriteQuery>,
    MatrixJson(body): MatrixJson<Value>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;

    let new_event_id = synapse_common::crypto::generate_event_id(&ctx.server_name);
    let now = current_timestamp_millis();

    let final_event_type = normalize_room_event_type(&event_type);
    ensure_room_state_write_access(&ctx, &auth_user, &room_id, &final_event_type, Some(&state_key), &body).await?;

    // IMP-01（MSC2228）：状态事件不许带 `m.self_destruct`，理由见 [`send_state_event`]。
    synapse_services::event::self_destruct::validate_content(&body, Some(&state_key), now, &ctx.config.self_destruct)?;

    if is_beacon_info_event(&final_event_type) && state_key != auth_user.user_id {
        return Err(ApiError::forbidden("beacon_info stateKey must match sender".to_string()));
    }

    // MSC4140: schedule as a delayed state event when the body carries a delay
    // hint, passing the explicit path `state_key` through to the dispatcher.
    if let Some(response) = schedule_delayed_event_if_requested(
        &ctx,
        DelayedEventTarget {
            user_id: &auth_user.user_id,
            device_id: auth_user.device_id.as_deref().unwrap_or(""),
            room_id: &room_id,
            event_type: &final_event_type,
            state_key: Some(state_key.clone()),
            txn_id: None,
        },
        &body,
        &query,
    )
    .await?
    {
        return Ok(response);
    }

    // MSC4354: honour the `?org.matrix.msc4354.sticky_duration_ms=` hint on the
    // explicit-state-key `/state` write too (see [`send_state_event`]).
    let sticky_duration_ms = msc4354_query_sticky_duration_ms(&query)?;

    let event = ctx
        .room_service
        .messaging()
        .create_event(
            CreateEventParams {
                event_id: new_event_id,
                room_id: room_id.to_string(),
                user_id: auth_user.user_id.clone(),
                event_type: final_event_type.clone(),
                content: body,
                state_key: Some(state_key.clone()),
                origin_server_ts: now,
                redacts: None,
            },
            None,
        )
        .await
        .map_err(map_internal!("Failed to put state event"))?;

    if let Some(duration_ms) = sticky_duration_ms {
        apply_msc4354_sticky_ttl(&ctx, &event.event_id, duration_ms).await?;
    }

    #[cfg(feature = "beacons")]
    if is_beacon_info_event(&event.event_type) {
        let params = parse_beacon_info_content(
            &event.content,
            event.room_id.clone(),
            event.event_id.clone(),
            state_key,
            event.user_id.clone(),
            now,
        )?;
        ctx.beacon_service
            .create_beacon(params)
            .await
            .map_err(|e| ApiError::internal_with_boxed_cause("Failed to index beacon_info", e))?;
    }

    Ok(Json(json!({
        "event_id": event.event_id,
        "type": event.event_type,
        "state_key": event.state_key
    })))
}

/// P-041: Dedicated PUT handler for `/rooms/{room_id}/state/m.room.power_levels/`
/// (compat router only has `{room_id}` path param, not `{event_type}`).
pub(crate) async fn put_power_levels(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
    MatrixQuery(query): MatrixQuery<RoomWriteQuery>,
    MatrixJson(body): MatrixJson<Value>,
) -> Result<Json<Value>, ApiError> {
    // Delegate to put_state_event_empty_key with event_type hardcoded
    put_state_event_empty_key(
        State(ctx),
        auth_user,
        MatrixPath((room_id, "m.room.power_levels".to_string())),
        MatrixQuery(query),
        MatrixJson(body),
    )
    .await
}

/// See [`put_state_event_empty_key`].
pub(crate) async fn put_state_event_empty_key(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_type)): MatrixPath<(RoomId, String)>,
    MatrixQuery(query): MatrixQuery<RoomWriteQuery>,
    MatrixJson(body): MatrixJson<Value>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;

    let now = current_timestamp_millis();

    let final_event_type = normalize_room_event_type(&event_type);
    ensure_room_state_write_access(&ctx, &auth_user, &room_id, &final_event_type, Some(""), &body).await?;

    // IMP-01（MSC2228）：状态事件不许带 `m.self_destruct`，理由见 [`send_state_event`]。
    // `put_power_levels` 也走这里，所以那条平台路由一并被覆盖。
    synapse_services::event::self_destruct::validate_content(&body, Some(""), now, &ctx.config.self_destruct)?;

    // MSC4140: schedule as a delayed state event (empty `state_key`) when the
    // body carries a delay hint.
    if let Some(response) = schedule_delayed_event_if_requested(
        &ctx,
        DelayedEventTarget {
            user_id: &auth_user.user_id,
            device_id: auth_user.device_id.as_deref().unwrap_or(""),
            room_id: &room_id,
            event_type: &final_event_type,
            state_key: Some(String::new()),
            txn_id: None,
        },
        &body,
        &query,
    )
    .await?
    {
        return Ok(response);
    }

    // MSC4354: honour the `?org.matrix.msc4354.sticky_duration_ms=` hint on the
    // empty-state-key `/state` write too (see [`send_state_event`]).
    let sticky_duration_ms = msc4354_query_sticky_duration_ms(&query)?;

    let event = ctx
        .room_service
        .messaging()
        .create_event(
            CreateEventParams {
                // Placeholder for v1/v2 only; v3+ rooms get the reference hash
                // from the write path (see `send_state_event`).
                event_id: synapse_common::crypto::generate_event_id(&ctx.server_name),
                room_id: room_id.to_string(),
                user_id: auth_user.user_id.clone(),
                event_type: final_event_type.clone(),
                content: body,
                state_key: Some("".to_string()),
                origin_server_ts: now,
                redacts: None,
            },
            None,
        )
        .await
        .map_err(map_internal!("Failed to put state event"))?;

    if let Some(duration_ms) = sticky_duration_ms {
        apply_msc4354_sticky_ttl(&ctx, &event.event_id, duration_ms).await?;
    }

    Ok(Json(json!({
        "event_id": event.event_id,
        "type": event.event_type,
        "state_key": event.state_key
    })))
}

/// See [`put_state_event_no_key`].
pub(crate) async fn put_state_event_no_key(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_type)): MatrixPath<(RoomId, String)>,
    MatrixQuery(query): MatrixQuery<RoomWriteQuery>,
    MatrixJson(body): MatrixJson<Value>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;

    let now = current_timestamp_millis();

    let final_event_type = normalize_room_event_type(&event_type);
    ensure_room_state_write_access(&ctx, &auth_user, &room_id, &final_event_type, Some(""), &body).await?;

    // IMP-01（MSC2228）：状态事件不许带 `m.self_destruct`，理由见 [`send_state_event`]。
    // `put_power_levels` 也走这里，所以那条平台路由一并被覆盖。
    synapse_services::event::self_destruct::validate_content(&body, Some(""), now, &ctx.config.self_destruct)?;

    // MSC4140: schedule as a delayed state event (empty `state_key`) when the
    // body carries a delay hint.
    if let Some(response) = schedule_delayed_event_if_requested(
        &ctx,
        DelayedEventTarget {
            user_id: &auth_user.user_id,
            device_id: auth_user.device_id.as_deref().unwrap_or(""),
            room_id: &room_id,
            event_type: &final_event_type,
            state_key: Some(String::new()),
            txn_id: None,
        },
        &body,
        &query,
    )
    .await?
    {
        return Ok(response);
    }

    // MSC4354: honour the `?org.matrix.msc4354.sticky_duration_ms=` hint on the
    // no-state-key `/state` write too (see [`send_state_event`]).
    let sticky_duration_ms = msc4354_query_sticky_duration_ms(&query)?;

    let event = ctx
        .room_service
        .messaging()
        .create_event(
            CreateEventParams {
                // Placeholder for v1/v2 only; v3+ rooms get the reference hash
                // from the write path (see `send_state_event`).
                event_id: synapse_common::crypto::generate_event_id(&ctx.server_name),
                room_id: room_id.to_string(),
                user_id: auth_user.user_id.clone(),
                event_type: final_event_type,
                content: body,
                state_key: Some("".to_string()),
                origin_server_ts: now,
                redacts: None,
            },
            None,
        )
        .await
        .map_err(map_internal!("Failed to put state event"))?;

    if let Some(duration_ms) = sticky_duration_ms {
        apply_msc4354_sticky_ttl(&ctx, &event.event_id, duration_ms).await?;
    }

    Ok(Json(json!({
        "event_id": event.event_id,
        "type": event.event_type,
        "state_key": event.state_key
    })))
}
