//! Room state read endpoints.

use super::super::{ensure_room_view_access, normalize_room_event_type, state_event_content_response};
use crate::routes::context::RoomContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::MatrixQuery;
use crate::routes::extractors::RoomId;
use crate::routes::{validate_room_id, AuthenticatedUser};
use axum::extract::{Json, State};
use serde_json::{json, Value};
use synapse_common::ApiError;

/// The `GET /rooms/{roomId}/state` query parameters (MSC4497 `?type=`).
///
/// Deliberately **not** `deny_unknown_fields`: the handler used to take a bare
/// `Query<HashMap<..>>` and ignored unknown parameters.
#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct GetRoomStateQuery {
    #[serde(rename = "type")]
    pub(crate) event_type: Option<String>,
}

/// See [`get_room_state`].
pub(crate) async fn get_room_state(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
    MatrixQuery(query): MatrixQuery<GetRoomStateQuery>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;

    let room_exists = ctx.room_service.state().room_exists(&room_id).await?;

    if !room_exists {
        return Err(ApiError::not_found(format!("Room '{room_id}' not found")));
    }

    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    let state_events = ctx.room_service.messaging().get_state_events(&room_id).await?;

    // MSC4497: optional `type` query parameter filters state events by event type.
    let filtered_events = match query.event_type.as_deref() {
        Some(event_type) if !event_type.is_empty() => filter_state_events_by_type(&state_events, event_type),
        _ => state_events,
    };

    // CS-API `GET /rooms/{roomId}/state` answers with a **bare array** of state
    // events. An `{"events": [...]}` envelope is the shape of layered/sync
    // responses, not this endpoint — clients (matrix-js-sdk included) reject it.
    Ok(Json(Value::Array(filtered_events)))
}

/// Filters a list of state events by event type (MSC4497 `?type=` query parameter).
///
/// Performs an exact, case-sensitive match against each event's `type` field.
pub(crate) fn filter_state_events_by_type(events: &[Value], event_type: &str) -> Vec<Value> {
    events.iter().filter(|e| e.get("type").and_then(|v| v.as_str()) == Some(event_type)).cloned().collect()
}

/// See [`get_state_by_type`].
pub(crate) async fn get_state_by_type(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_type)): MatrixPath<(RoomId, String)>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;

    let room_exists = ctx.room_service.state().room_exists(&room_id).await?;

    if !room_exists {
        return Err(ApiError::not_found(format!("Room '{room_id}' not found")));
    }

    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    let final_event_type = normalize_room_event_type(&event_type);

    let events = ctx.room_service.messaging().get_state_events_by_type(&room_id, &final_event_type).await?;

    // `GET /rooms/{roomId}/state/{eventType}` is the empty-state-key endpoint:
    // it answers with the *content* of the event whose `state_key` is `""`, and
    // 404s when no such event exists. Events of the same type under a non-empty
    // key (`m.room.member`, `m.room.power_levels` per-user overrides, …) are not
    // an answer here — Synapse reads state_key `""` and raises NotFound
    // otherwise, and inventing an `{"events": …}` envelope breaks every client.
    let event_with_empty_key = events
        .iter()
        .find(|e| e.get("state_key").and_then(|v| v.as_str()).is_none_or(str::is_empty))
        .ok_or_else(|| ApiError::not_found("State event not found".to_string()))?;

    Ok(Json(state_event_content_response(event_with_empty_key.get("content").unwrap_or(&json!({})))))
}

/// See [`get_state_event`].
pub(crate) async fn get_state_event(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_type, state_key)): MatrixPath<(RoomId, String, String)>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;

    if !ctx.room_service.state().room_exists(&room_id).await? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    let final_event_type = normalize_room_event_type(&event_type);

    let events = ctx.room_service.messaging().get_state_events_by_type(&room_id, &final_event_type).await?;

    let event = events
        .iter()
        .find(|e| {
            e.get("state_key").and_then(|v| v.as_str()) == Some(state_key.as_str())
                || (e.get("state_key").and_then(|v| v.as_str()).map(|s| s.is_empty()) == Some(true)
                    && state_key.is_empty())
        })
        .ok_or_else(|| ApiError::not_found("State event not found".to_string()))?;

    Ok(Json(state_event_content_response(event.get("content").unwrap_or(&json!({})))))
}

/// See [`get_state_event_empty_key`].
pub(crate) async fn get_state_event_empty_key(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_type)): MatrixPath<(RoomId, String)>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;

    if !ctx.room_service.state().room_exists(&room_id).await? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    let final_event_type = normalize_room_event_type(&event_type);

    let events = ctx.room_service.messaging().get_state_events_by_type(&room_id, &final_event_type).await?;

    let event = events
        .iter()
        .find(|e| e.get("state_key").and_then(|v| v.as_str()).map(|s| s.is_empty()) == Some(true))
        .ok_or_else(|| ApiError::not_found("State event not found".to_string()))?;

    Ok(Json(state_event_content_response(event.get("content").unwrap_or(&json!({})))))
}

/// See [`get_power_levels`].
pub(crate) async fn get_power_levels(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;

    if !ctx.room_service.state().room_exists(&room_id).await? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    let events = ctx.room_service.messaging().get_state_events_by_type(&room_id, "m.room.power_levels").await?;

    let event = events
        .iter()
        .find(|e| e.get("state_key").and_then(|v| v.as_str()).map(|s| s.is_empty()) == Some(true))
        .ok_or_else(|| ApiError::not_found("Power levels not found".to_string()))?;

    let power_levels_content = event.get("content").cloned().unwrap_or_else(|| json!({}));

    Ok(Json(power_levels_content))
}

/// See [`get_room_permissions`].
pub(crate) async fn get_room_permissions(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;
    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    let power_levels_events =
        ctx.room_service.messaging().get_state_events_by_type(&room_id, "m.room.power_levels").await?;

    let pl_content = power_levels_events
        .iter()
        .find(|e| e.get("state_key").and_then(|v| v.as_str()).map(|s| s.is_empty()) == Some(true))
        .and_then(|e| e.get("content").cloned())
        .unwrap_or(json!({}));

    let join_rules_events =
        ctx.room_service.messaging().get_state_events_by_type(&room_id, "m.room.join_rules").await?;

    let join_rule = join_rules_events
        .iter()
        .find(|e| e.get("state_key").and_then(|v| v.as_str()).map(|s| s.is_empty()) == Some(true))
        .and_then(|e| e.get("content"))
        .and_then(|content| content.get("join_rule").cloned())
        .unwrap_or(json!("invite"));

    let user_pl = pl_content
        .get("users")
        .and_then(|u| u.get(&auth_user.user_id))
        .and_then(|v| v.as_i64())
        .unwrap_or_else(|| pl_content.get("users_default").and_then(|v| v.as_i64()).unwrap_or(0));

    Ok(Json(json!({
        "room_id": room_id,
        "user_id": auth_user.user_id,
        "user_power_level": user_pl,
        "join_rule": join_rule,
        "power_levels": pl_content
    })))
}
