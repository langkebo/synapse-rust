//! Event redaction endpoint and its age-limit helpers.

use crate::routes::context::RoomContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::{EventId, RoomId};
use crate::routes::MatrixJson;
use crate::routes::{validate_event_id, validate_room_id, AuthenticatedUser};
use crate::utils::auth::resolve_request_id;
use axum::extract::{Json, State};
use axum::http::HeaderMap;
use serde_json::{json, Value};
use synapse_common::current_timestamp_millis;
use synapse_common::map_internal;
use synapse_common::ApiError;
use synapse_services::event::CreateEventParams;
use tracing::instrument;

/// Extract the parent event id of an edit (`m.replace` relation), if any.
///
/// Mirrors Synapse's `relation_from_event(...).rel_type == RelationTypes.REPLACE`
/// check: the id lives at `content["m.relates_to"]["event_id"]`.
pub(super) fn edit_parent_event_id(content: &Value) -> Option<&str> {
    let relates_to = content.get("m.relates_to")?;
    if relates_to.get("rel_type").and_then(Value::as_str) != Some("m.replace") {
        return None;
    }
    relates_to.get("event_id").and_then(Value::as_str)
}

/// Pure age decision for `redaction_allowed_period`: only `m.room.message`
/// events older than the period are blocked; every other type is always
/// redactable. Extracted so the boundary can be unit-tested without a context.
pub(super) fn redaction_exceeds_allowed_period(period_ms: i64, target_type: &str, target_ts: i64, now_ms: i64) -> bool {
    target_type == "m.room.message" && target_ts < now_ms - period_ms
}

/// Enforce Synapse's `redaction_allowed_period`: a local user may only redact an
/// `m.room.message` younger than the configured period. Redactions of other
/// event types, or when the period is unset, are always allowed.
///
/// When the target is an edit, the age is measured from the event it replaces,
/// matching Synapse's `MessageHandler.create_event` →
/// `_check_redaction_allowed_period`.
async fn check_redaction_allowed_period(
    ctx: &RoomContext,
    event_type: &str,
    origin_server_ts: i64,
    content: &Value,
) -> Result<(), ApiError> {
    let Some(period) = ctx.config.redaction_allowed_period else {
        return Ok(());
    };

    let mut target_type = event_type.to_string();
    let mut target_ts = origin_server_ts;

    if let Some(parent_id) = edit_parent_event_id(content) {
        if let Some(parent) = ctx
            .room_service
            .messaging()
            .get_event_record(parent_id)
            .await
            .map_err(map_internal!("Failed to get event"))?
        {
            target_type = parent.event_type;
            target_ts = parent.origin_server_ts;
        }
    }

    if redaction_exceeds_allowed_period(period, &target_type, target_ts, current_timestamp_millis()) {
        return Err(ApiError::forbidden(format!("Events older than {period}ms cannot be redacted.")));
    }

    Ok(())
}

/// See [`redact_event`].
///
/// BE-18：写路径的请求级 span，带上房间与目标事件，便于把一个 `PUT …/redact/…`
/// 的全部下游日志串起来。
#[instrument(skip_all, fields(room_id = %room_id, event_id = %event_id, user_id = %auth_user.user_id), level = "debug")]
pub(crate) async fn redact_event(
    State(ctx): State<RoomContext>,
    headers: HeaderMap,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_id, _txn_id)): MatrixPath<(RoomId, EventId, String)>,
    MatrixJson(mut body): MatrixJson<Value>,
) -> Result<Json<Value>, ApiError> {
    let request_id = resolve_request_id(&headers);
    validate_room_id(&room_id)?;
    if !event_id.starts_with('$') {
        return Ok(Json(json!({
            "event_id": event_id
        })));
    }
    validate_event_id(&event_id)?;

    if !ctx.room_service.state().room_exists(&room_id).await? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    let original_event = ctx
        .room_service
        .messaging()
        .get_event_record(&event_id)
        .await
        .map_err(map_internal!("Failed to get event"))?
        .ok_or_else(|| ApiError::not_found("Event not found".to_string()))?;

    if original_event.room_id != room_id.as_ref() {
        return Err(ApiError::bad_request("Event does not belong to this room".to_string()));
    }

    ctx.room_auth.can_redact_event(&room_id, &auth_user.user_id, &original_event.user_id).await?;

    check_redaction_allowed_period(
        &ctx,
        &original_event.event_type,
        original_event.origin_server_ts,
        &original_event.content,
    )
    .await?;

    // MSC3912: Parse with_rel_types (stable) and org.matrix.msc3912.with_relations (unstable)
    let requested_rel_types: Option<Vec<String>> = body
        .get("with_rel_types")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .or_else(|| {
            body.get("org.matrix.msc3912.with_relations")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        });

    // Strip the MSC3912 parameters from body (per spec: they must not be stored
    // in event content), whether or not they end up driving a cascade.
    if let Some(obj) = body.as_object_mut() {
        obj.remove("with_rel_types");
        obj.remove("org.matrix.msc3912.with_relations");
    }

    // MSC3912: an empty list is equivalent to *not* cascading — it is explicitly
    // not an error (it previously returned `400 M_BAD_JSON`). The target event is
    // still redacted, only the related-event cascade is skipped.
    let with_rel_types: Option<Vec<String>> = requested_rel_types.filter(|rel_types| !rel_types.is_empty());

    let reason = body.get("reason").and_then(|v| v.as_str());

    let now = current_timestamp_millis();

    // The target event_id is always passed as `redacts`; the room-version
    // dependent placement (v1-v10 top-level field vs v11+ `content.redacts`)
    // is decided centrally in `RoomMessagingService::create_event`.
    let content = json!({
        "reason": reason
    });
    let user_id_for_as = auth_user.user_id.clone();
    let content_for_as = content.clone();
    // Captured before `auth_user.user_id` is moved into `CreateEventParams`; the
    // cascade authorizes every related event as this user.
    let cascade_actor_user_id = auth_user.user_id.clone();

    let redaction_event = ctx
        .room_service
        .messaging()
        .create_event(
            CreateEventParams {
                // Placeholder for v1/v2 only: the write path replaces it with
                // the reference hash for v3+ rooms. Everything below therefore
                // reads the ID back off `redaction_event`.
                event_id: synapse_common::crypto::generate_event_id(&ctx.server_name),
                room_id: room_id.to_string(),
                user_id: auth_user.user_id,
                event_type: "m.room.redaction".to_string(),
                content,
                state_key: None,
                origin_server_ts: now,
                redacts: Some(event_id.to_string()),
            },
            None,
        )
        .await
        .map_err(map_internal!("Failed to redact event"))?;
    ctx.room_service
        .dispatch_appservice_event(
            &redaction_event.event_id,
            &room_id,
            "m.room.redaction",
            &user_id_for_as,
            &content_for_as,
            None,
        )
        .await;

    // `events.redacted_by` is a self-referential foreign key to
    // `events.event_id` (`fk_events_redacted_by`), so it records the redaction
    // EVENT — not the acting user id. Passing the user id violated the
    // constraint and made every client redaction fail with a 500.
    ctx.room_service
        .messaging()
        .redact_event_content(&event_id, &room_id, Some(&redaction_event.event_id))
        .await
        .map_err(|e| {
            ::tracing::warn!(
                target: "security_audit",
                request_id = %request_id,
                event = "redaction_content_failed",
                room_id = %room_id,
                event_id = %event_id,
                error = %e,
                "Redaction event created but content redaction failed"
            );
            ApiError::internal_with_cause("Failed to redact event content", e)
        })?;

    // MSC3912: Single-layer cascade redaction for related events (never parents,
    // never recursive). Only runs when `with_rel_types` is a non-empty list.
    //
    // Best-effort background task, like upstream's `run_as_background_process`:
    // the client already has the redaction event_id, and a cascade failure must
    // not turn a successful target redaction into an error. Failures are
    // nevertheless logged with structured fields rather than swallowed.
    // Per-event authorization happens inside the service.
    if let Some(rel_types) = with_rel_types {
        // Clone the redaction event ID for the background task
        let redaction_event_id = redaction_event.event_id.clone();
        let redaction_service = ctx.event_redaction_service.clone();
        tokio::spawn(async move {
            if let Err(error) = redaction_service
                .cascade_redact_related_events(
                    &room_id,
                    &event_id,
                    &rel_types,
                    &cascade_actor_user_id,
                    &redaction_event_id,
                )
                .await
            {
                ::tracing::warn!(
                    target: "security_audit",
                    request_id = %request_id,
                    event = "cascade_redaction_failed",
                    room_id = %room_id,
                    event_id = %event_id,
                    actor_user_id = %cascade_actor_user_id,
                    error = %error,
                    "MSC3912 cascade redaction failed"
                );
            }
        });
    }

    Ok(Json(json!({
        "event_id": redaction_event.event_id
    })))
}
