//! Read-only room event endpoints: single event, event keys, threads,
//! encrypted events, event fragments, reduced events, and event URLs.

use super::super::ensure_room_view_access;
use crate::routes::context::RoomContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::MatrixQuery;
use crate::routes::extractors::{EventId, RoomId, UserId};
use crate::routes::{validate_event_id, validate_room_id, AuthenticatedUser};
use axum::extract::{Json, State};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use synapse_common::map_internal;
use synapse_common::{ApiError, MAX_PAGINATION_LIMIT, MIN_PAGINATION_LIMIT};

/// See [`get_single_event`].
pub(crate) async fn get_single_event(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_id)): MatrixPath<(RoomId, EventId)>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;
    validate_event_id(&event_id)?;

    if !ctx.room_service.state().room_exists(&room_id).await? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    // `get_event_for_client` (not `get_event`): an event from before the caller was
    // involved in the room must not be readable, and must 404 rather than 403 so
    // the endpoint cannot be used to probe a room's timeline.
    let event = ctx.room_service.messaging().get_event_for_client(&room_id, &auth_user.user_id, &event_id).await?;

    Ok(Json(event))
}

/// See [`get_event_keys`].
///
/// C-1: this endpoint has no key storage behind it. It used to answer
/// `200 {"keys": []}`, which is indistinguishable from "this event has no keys"
/// — a caller would conclude the feature works and the event simply carries
/// nothing. Answer 404 `M_UNRECOGNIZED` instead (BE-02): a 5xx would be logged
/// at ERROR and told the client "the server is broken, retry", while the truth
/// is "this endpoint is not part of this server's surface". This matches the
/// existing by-design-unsupported style of `/_matrix/vendor/v1/voice/*`.
pub(crate) async fn get_event_keys(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_id)): MatrixPath<(RoomId, EventId)>,
) -> Result<Json<Value>, ApiError> {
    let room_id = room_id.replace("%21", "!").replace("%3A", ":");
    let event_id = event_id.replace("%24", "$");

    validate_room_id(&room_id)?;
    validate_event_id(&event_id)?;

    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    Err(ApiError::unrecognized("Event keys are not implemented by this server"))
}

/// See [`get_room_thread`].
pub(crate) async fn get_room_thread(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_id)): MatrixPath<(RoomId, EventId)>,
) -> Result<Json<Value>, ApiError> {
    let room_id = room_id.replace("%21", "!").replace("%3A", ":");
    let event_id = event_id.replace("%24", "$");

    validate_room_id(&room_id)?;
    validate_event_id(&event_id)?;

    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    let root_event = ctx.room_service.messaging().get_event(&room_id, &event_id).await?;

    let mut replies_json = Vec::new();
    let mut reply_count = 0;
    let mut participants_json = Vec::new();

    if let Some(thread_root) = ctx
        .thread_service
        .get_thread_root_by_event(&room_id, &event_id)
        .await
        .map_err(map_internal!("Failed to get thread root"))?
    {
        let thread_id = thread_root.thread_id.clone().unwrap_or_default();
        if !thread_id.is_empty() {
            let replies = ctx
                .thread_service
                .get_thread_replies(&room_id, &thread_id, Some(100), None)
                .await
                .map_err(map_internal!("Failed to get thread replies"))?;
            reply_count = replies.len();

            if reply_count > 0 {
                participants_json = ctx
                    .thread_service
                    .get_thread_participants(&room_id, &thread_id)
                    .await
                    .map_err(map_internal!("Failed to get participants"))?;

                replies_json = replies
                    .into_iter()
                    .map(|reply| {
                        json!({
                            "event_id": reply.event_id,
                            "thread_id": reply.thread_id,
                            "room_id": reply.room_id,
                            "sender": reply.sender,
                            "content": reply.content,
                            "origin_server_ts": reply.origin_server_ts,
                            "in_reply_to_event_id": reply.in_reply_to_event_id,
                            "is_edited": reply.is_edited,
                            "is_redacted": reply.is_redacted
                        })
                    })
                    .collect();
            }
        }
    }

    Ok(Json(json!({
        "root": {
            "event_id": root_event.get("event_id"),
            "room_id": root_event.get("room_id"),
            "sender": root_event.get("sender"),
            "type": root_event.get("type"),
            "content": root_event.get("content"),
            "origin_server_ts": root_event.get("origin_server_ts"),
            "state_key": root_event.get("state_key")
        },
        "replies": replies_json,
        "reply_count": reply_count,
        "participants": participants_json
    })))
}

/// Query parameters accepted by [`get_room_encrypted_events`].
///
/// `from` is a plain offset into the newest-first encrypted timeline and
/// `limit` is clamped to the platform pagination bounds. A non-numeric value is
/// rejected by the typed extractor with `400`.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct EncryptedEventsQuery {
    pub from: Option<i64>,
    pub limit: Option<i64>,
}

/// See [`get_room_encrypted_events`].
pub(crate) async fn get_room_encrypted_events(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
    MatrixQuery(query): MatrixQuery<EncryptedEventsQuery>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;
    if !ctx.room_service.state().room_exists(&room_id).await.map_err(map_internal!("Failed to check room existence"))? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    let limit = query.limit.unwrap_or(100).clamp(MIN_PAGINATION_LIMIT, MAX_PAGINATION_LIMIT);
    let offset = query.from.unwrap_or(0);
    if offset < 0 {
        return Err(ApiError::invalid_param("from must be a non-negative offset"));
    }

    // Fetch one extra row so `next_batch` reflects whether more events remain
    // rather than whether this page happened to be exactly full. PERF-08: the
    // window is applied in SQL, so a deep page returns `limit + 1` rows instead of
    // transferring every skipped row and slicing it away in memory.
    let fetch_limit = limit.saturating_add(1);
    let encrypted_events = ctx
        .room_service
        .messaging()
        .get_room_events_by_type(&room_id, "m.room.encrypted", fetch_limit, offset)
        .await
        .map_err(map_internal!("Failed to get encrypted events"))?;

    let take = usize::try_from(limit).unwrap_or(0);
    let has_more = encrypted_events.len() > take;

    let events: Vec<serde_json::Value> = encrypted_events
        .into_iter()
        .take(take)
        .map(|e| {
            serde_json::json!({
                "event_id": e.event_id,
                "room_id": e.room_id,
                "sender": e.user_id,
                "type": e.event_type,
                "content": e.content,
                "origin_server_ts": e.origin_server_ts
            })
        })
        .collect();

    let next_batch = if has_more { Some(offset.saturating_add(limit).to_string()) } else { None };

    Ok(Json(serde_json::json!({
        "room_id": room_id,
        "events": events,
        "total": events.len(),
        "next_batch": next_batch
    })))
}

/// Query parameters for [`get_room_event_perspective`].
///
/// `event_id` is required: the endpoint reports the perspective **of an event**,
/// not of the room. It used to take only the room id, so both parameters were
/// silently ignored and every caller got the same room-level aggregate.
#[derive(Debug, Deserialize)]
pub(crate) struct EventPerspectiveQuery {
    pub event_id: String,
    pub room_version: Option<String>,
}

/// See [`get_room_event_perspective`].
pub(crate) async fn get_room_event_perspective(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
    MatrixQuery(query): MatrixQuery<EventPerspectiveQuery>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;
    validate_event_id(&query.event_id)?;
    if let Some(room_version) = query.room_version.as_deref() {
        if !synapse_common::is_supported_room_version(room_version) {
            return Err(ApiError::unsupported_room_version(format!(
                "Room version {room_version} is not supported by this server"
            )));
        }
    }

    if !ctx.room_service.state().room_exists(&room_id).await.map_err(map_internal!("Failed to check room existence"))? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    // History visibility applies to the anchor as well: an event from before the
    // caller was involved in the room must 404 instead of leaking into the window.
    let anchor =
        ctx.room_service.messaging().get_event_for_client(&room_id, &auth_user.user_id, &query.event_id).await?;

    let anchor_ts = anchor.get("origin_server_ts").and_then(Value::as_i64).unwrap_or_default();
    let events_before = ctx
        .room_service
        .messaging()
        .get_events_before_context(&room_id, anchor_ts, 99)
        .await
        .map_err(map_internal!("Failed to get events before context"))?;

    let mut senders: HashMap<String, usize> = HashMap::new();
    let mut event_types: HashMap<String, usize> = HashMap::new();
    let mut record = |event: &Value| {
        if let Some(sender) = event.get("sender").and_then(Value::as_str) {
            *senders.entry(sender.to_string()).or_insert(0) += 1;
        }
        if let Some(event_type) = event.get("type").and_then(Value::as_str) {
            *event_types.entry(event_type.to_string()).or_insert(0) += 1;
        }
    };
    for event in &events_before {
        record(event);
    }
    record(&anchor);

    let Value::Object(mut response) = anchor else {
        return Err(ApiError::internal("Unexpected event representation"));
    };
    let latest_event_id = response.get("event_id").cloned();
    response.insert(
        "perspective".to_string(),
        json!({
            "event_count": events_before.len() + 1,
            "latest_event_id": latest_event_id,
            "sender_activity": senders,
            "event_types": event_types
        }),
    );

    Ok(Json(Value::Object(response)))
}

/// See [`get_room_user_fragments`].
pub(crate) async fn get_room_user_fragments(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, user_id)): MatrixPath<(RoomId, UserId)>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;
    crate::routes::validate_user_id(&user_id)?;
    if !ctx.room_service.state().room_exists(&room_id).await.map_err(map_internal!("Failed to check room existence"))? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    let events = ctx
        .room_service
        .messaging()
        .get_room_events(&room_id, 200)
        .await
        .map_err(map_internal!("Failed to get room events"))?;

    let fragments: Vec<Value> = events
        .into_iter()
        .filter(|event| event.user_id == user_id.as_str())
        .map(|event| {
            json!({
                "event_id": event.event_id,
                "type": event.event_type,
                "snippet": event.content.get("body").and_then(|value: &serde_json::Value| value.as_str()),
                "origin_server_ts": event.origin_server_ts
            })
        })
        .collect();

    Ok(Json(json!({
        "room_id": room_id,
        "user_id": user_id,
        "fragments": fragments,
        "total": fragments.len()
    })))
}

/// See [`get_room_reduced_events`].
pub(crate) async fn get_room_reduced_events(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;
    if !ctx.room_service.state().room_exists(&room_id).await.map_err(map_internal!("Failed to check room existence"))? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    let events = ctx
        .room_service
        .messaging()
        .get_room_events(&room_id, 100)
        .await
        .map_err(map_internal!("Failed to get room events"))?;

    let mut seen_types = HashSet::new();
    let reduced_events: Vec<Value> = events
        .into_iter()
        .filter(|event| seen_types.insert(event.event_type.clone()))
        .map(|event| {
            json!({
                "event_id": event.event_id,
                "room_id": event.room_id,
                "sender": event.user_id,
                "type": event.event_type,
                "content": event.content,
                "origin_server_ts": event.origin_server_ts
            })
        })
        .collect();

    Ok(Json(json!({
        "room_id": room_id,
        "events": reduced_events,
        "total": reduced_events.len()
    })))
}

/// See [`get_room_event_url`].
pub(crate) async fn get_room_event_url(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_id)): MatrixPath<(RoomId, EventId)>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;
    validate_event_id(&event_id)?;
    if !ctx.room_service.state().room_exists(&room_id).await.map_err(map_internal!("Failed to check room existence"))? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    let event = ctx
        .room_service
        .messaging()
        .get_event_record(&event_id)
        .await
        .map_err(map_internal!("Failed to get event"))?
        .ok_or_else(|| ApiError::not_found("Event not found".to_string()))?;

    if event.room_id != room_id.as_ref() {
        return Err(ApiError::bad_request("Event does not belong to this room".to_string()));
    }

    let content = event.content.as_object().cloned().unwrap_or_default();
    let mut urls: Vec<serde_json::Value> = Vec::new();

    if let Some(url) = content.get("url").and_then(|v: &serde_json::Value| v.as_str()) {
        urls.push(serde_json::json!({
            "type": "mxc",
            "url": url,
            "field": "url"
        }));
    }

    if let Some(info) = content.get("info").and_then(|v: &serde_json::Value| v.as_object()) {
        if let Some(thumbnail_url) = info.get("thumbnail_url").and_then(|v: &serde_json::Value| v.as_str()) {
            urls.push(serde_json::json!({
                "type": "mxc",
                "url": thumbnail_url,
                "field": "info.thumbnail_url"
            }));
        }
    }

    Ok(Json(serde_json::json!({
        "event_id": event_id,
        "room_id": room_id,
        "urls": urls,
        "total": urls.len()
    })))
}
