//! MSC4140 scheduling helpers, extracted from `room/mod.rs` for the file-size ratchet.

use super::{
    msc4140_query_delay_ms, msc4354_query_sticky_duration_ms, RoomWriteQuery, MSC4140_DELAY_QUERY_PARAM,
    MSC4140_MAX_DELAY_MS, MSC4140_SEND_TXN_NAMESPACE,
};
use crate::routes::context::RoomContext;
use synapse_common::ApiError;
use synapse_services::delayed_event_service::CreateDelayedEventRequest;

/// The `(user, device, room, event_type, state_key, txn_id)` coordinates shared by
/// both MSC4140 scheduling surfaces.
///
/// They always travel together, so grouping them removes arity without hiding
/// anything: the two helpers below read like a sentence instead of a positional
/// parameter list.
pub(crate) struct DelayedEventTarget<'a> {
    pub(crate) user_id: &'a str,
    pub(crate) device_id: &'a str,
    pub(crate) room_id: &'a str,
    pub(crate) event_type: &'a str,
    pub(crate) state_key: Option<String>,
    pub(crate) txn_id: Option<&'a str>,
}

/// MSC4140: if the request carries an `org.matrix.msc4140.delay` hint, store the
/// event as a pending delayed event and return the client-facing `delay_id`;
/// otherwise return `None` so the caller sends the event immediately.
///
/// The hint is read from the **query string** first (the spec/upstream location,
/// see [`MSC4140_DELAY_QUERY_PARAM`]); the request body field of the same name is
/// still accepted as a fallback, because that is the only form this server
/// understood before and dropping it would silently re-time existing clients'
/// requests. The query string wins when both are present.
///
/// Shared by the message (`/send`) and state (`/state`) write paths so that a
/// delayed **state** event carries its real `state_key` into `delayed_events` and
/// is later replayed by the dispatcher through the state-event write path
/// (preserving state semantics) instead of the message path.
///
/// `txn_id` is the message path's idempotency key (used to cache the returned
/// `delay_id`); state endpoints have no transaction id and pass `None`.
///
/// Validation and the hint's location live here; storing the row and the
/// idempotency bookkeeping live in [`schedule_delayed_event_core`], which the
/// dedicated endpoint shares.
pub(crate) async fn schedule_delayed_event_if_requested(
    ctx: &RoomContext,
    target: DelayedEventTarget<'_>,
    body: &serde_json::Value,
    query: &RoomWriteQuery,
) -> Result<Option<axum::extract::Json<serde_json::Value>>, ApiError> {
    let query_delay_ms = msc4140_query_delay_ms(query)?;
    // Legacy body spelling, kept lenient (`as_i64()` ⇒ a non-integer means "no
    // delay") — exactly the behaviour that existed before the query form was
    // recognised. Only the spec location is strict.
    let body_delay_ms = body.get(MSC4140_DELAY_QUERY_PARAM).and_then(|v| v.as_i64());
    let Some(delay_ms) = query_delay_ms.or(body_delay_ms) else {
        return Ok(None);
    };

    // MSC4354: a sticky hint **may** accompany a scheduled send. The TTL cannot be
    // recorded at scheduling time (there is no event yet), so it is stored on the
    // `delayed_events` row and applied by the dispatcher immediately after the
    // send — which is exactly what upstream PR #19354 does
    // (`delayed_events_handler.add(..., sticky_duration_ms=...)` and, at send
    // time, `event_dict[StickyEvent.EVENT_FIELD_NAME] = StickyEventField(...)`).
    //
    // Only the **query** is read here: on `/send` the request body *is* the event
    // content, so a `sticky_duration_ms` key inside it is content, not a hint.
    // Upstream reads this parameter from the query string on `/send` and `/state`
    // for the same reason.
    //
    // A sticky **state** event is the one combination upstream forbids outright
    // ("Sticky state events are not allowed"), and the same refusal belongs here:
    // a state event's `unsigned` TTL has no client meaning.
    let sticky_duration_ms = msc4354_query_sticky_duration_ms(query)?;
    if sticky_duration_ms.is_some() && target.state_key.is_some() {
        return Err(ApiError::invalid_param(
            "Sticky state events are not allowed: cannot combine `state_key` with a sticky duration".to_string(),
        ));
    }

    // Validate delay is positive and bounded (max 24h, see MSC4140_MAX_DELAY_MS).
    if delay_ms <= 0 {
        return Err(ApiError::bad_request(
            "org.matrix.msc4140.delay must be a positive integer (milliseconds)".to_string(),
        ));
    }
    if delay_ms > MSC4140_MAX_DELAY_MS {
        return Err(ApiError::bad_request(format!(
            "org.matrix.msc4140.delay must not exceed 24 hours ({MSC4140_MAX_DELAY_MS}ms)"
        )));
    }

    // Remove the MSC4140 delay field from the content before storing — it is a
    // transport-level scheduling hint, not part of the event content. (A hint
    // sent as a query parameter is not in the content to begin with; the removal
    // only matters for the legacy body spelling.)
    let mut content = body.clone();
    if let Some(obj) = content.as_object_mut() {
        obj.remove(MSC4140_DELAY_QUERY_PARAM);
    }

    let response =
        schedule_delayed_event_core(ctx, target, content, delay_ms, sticky_duration_ms, MSC4140_SEND_TXN_NAMESPACE)
            .await?;

    Ok(Some(response))
}

/// Store a delayed event and build the client-facing `{"delay_id": N}` response.
///
/// The shared tail of both scheduling surfaces: the `delay` hint on `/send` and
/// `/state` ([`schedule_delayed_event_if_requested`]) and the dedicated endpoint
/// (`routes::delayed_events::schedule_delayed_event`). Callers own *validation
/// and authorization*; this owns *storage + idempotency*.
///
/// Deliberately does **not** authorize. Every caller is required to run the
/// matching write gate first, because the dispatcher replays the stored row
/// without any further check.
///
/// The `txn_id` replay lookup lives here rather than in each caller so both
/// surfaces dedupe identically; `txn_cache_namespace` is what keeps their cached
/// values from colliding.
pub(crate) async fn schedule_delayed_event_core(
    ctx: &RoomContext,
    target: DelayedEventTarget<'_>,
    content: serde_json::Value,
    delay_ms: i64,
    sticky_duration_ms: Option<i64>,
    txn_cache_namespace: &str,
) -> Result<axum::extract::Json<serde_json::Value>, ApiError> {
    let txn_id = target.txn_id.filter(|t| !t.is_empty());
    let cache_key = txn_id.map(|t| format!("{txn_cache_namespace}:{}:{}:{t}", target.user_id, target.room_id));

    if let Some(cache_key) = cache_key.as_deref() {
        if let Ok(Some(cached)) = ctx.cache.get::<String>(cache_key).await {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&cached) {
                return Ok(axum::extract::Json(value));
            }
        }
    }

    let request = CreateDelayedEventRequest {
        room_id: target.room_id.to_string(),
        user_id: target.user_id.to_string(),
        device_id: target.device_id.to_string(),
        event_type: target.event_type.to_string(),
        state_key: target.state_key,
        content,
        delay_ms,
        sticky_duration_ms,
    };

    let delayed = ctx.delayed_event_service.schedule(request).await?;

    ::tracing::info!(
        room_id = %target.room_id,
        user_id = %target.user_id,
        delay_id = delayed.id,
        delay_ms,
        event_type = %target.event_type,
        "MSC4140 delayed event scheduled"
    );

    let response = serde_json::json!({ "delay_id": delayed.id });
    if let Some(cache_key) = cache_key.as_deref() {
        if let Err(e) = ctx.cache.set(cache_key, &response.to_string(), 3600).await {
            ::tracing::warn!("Failed to cache delayed event txn_id dedup marker: {e}");
        }
    }

    Ok(axum::extract::Json(response))
}
