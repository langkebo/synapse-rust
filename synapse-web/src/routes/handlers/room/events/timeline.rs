//! Room timeline endpoints: notifications, `/messages`, sending messages,
//! the message queue, the room timeline, and unread counts.

use super::super::{
    apply_msc4354_sticky_ttl, ensure_message_write_access, ensure_room_view_access, msc4354_query_sticky_duration_ms,
    parse_pagination_direction, parse_room_messages_from_token, schedule_delayed_event_if_requested,
    thread_root_event_id, DelayedEventTarget, RoomWriteQuery,
};
use crate::routes::context::RoomContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::MatrixQuery;
use crate::routes::extractors::RoomId;
use crate::routes::MatrixJson;
use crate::routes::{validate_room_id, AuthenticatedUser};
use axum::extract::{Json, State};
use serde::Deserialize;
use serde_json::{json, Value};
use synapse_common::map_internal;
use synapse_common::ApiError;
// 别名只为让 `clamp` 与 `query.limit` 落在**同一物理行**：分页门禁是逐行扫描
// （`tests/unit/test_pagination_limit_clamp_tests.rs`），而 `max_width = 120`
// 放不下完整路径。上限仍是 `client_push_service` 的那一个常量，不另立数字。
use synapse_services::client_push_service::MAX_NOTIFICATIONS_LIMIT as MAX_NOTIFICATIONS;
use tracing::instrument;

/// The `GET /rooms/{roomId}/notifications` query parameters.
///
/// `only` is **repeatable** (`?only=type:m.room.message&only=sender:@a:b`), and
/// the `serde_urlencoded` deserializer behind `axum::extract::Query` rejects a
/// repeated key in a derived struct with "duplicate field" — hence the
/// hand-written `Deserialize` (same pattern as `routes/push.rs`). Unknown
/// parameters are ignored, as Matrix requires for query strings.
#[derive(Debug, Default)]
pub(crate) struct RoomNotificationsQuery {
    pub(crate) from: Option<String>,
    pub(crate) limit: Option<String>,
    pub(crate) only: Vec<String>,
}

impl<'de> Deserialize<'de> for RoomNotificationsQuery {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct RoomNotificationsQueryVisitor;

        impl<'de> serde::de::Visitor<'de> for RoomNotificationsQueryVisitor {
            type Value = RoomNotificationsQuery;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("the query string of GET /rooms/{room_id}/notifications")
            }

            fn visit_map<A>(self, mut map: A) -> Result<RoomNotificationsQuery, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut query = RoomNotificationsQuery::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "from" => query.from = map.next_value()?,
                        "limit" => query.limit = map.next_value()?,
                        "only" => query.only.push(map.next_value()?),
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(query)
            }
        }

        deserializer.deserialize_map(RoomNotificationsQueryVisitor)
    }
}

/// The `GET /rooms/{roomId}/messages` query parameters.
///
/// `limit` / `filter` stay `Option<String>` because the handler used to read
/// them off a JSON query value (where every urlencoded value is a string) and
/// parsed them itself; a bad `limit` must keep falling back to the default
/// rather than turning into a 400.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct RoomMessagesQuery {
    pub(crate) from: Option<String>,
    pub(crate) limit: Option<String>,
    pub(crate) dir: Option<String>,
    pub(crate) filter: Option<String>,
}

/// The `GET /rooms/{roomId}/timeline` query parameters.
///
/// `to` closes the `[from, to]` pagination interval (exclusive bound); `filter`
/// is accepted by the spec shape but not implemented here, so the handler
/// rejects a non-empty value instead of silently returning unfiltered events.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct RoomTimelineQuery {
    pub(crate) from: Option<String>,
    pub(crate) to: Option<String>,
    pub(crate) limit: Option<String>,
    pub(crate) dir: Option<String>,
    pub(crate) filter: Option<String>,
}

/// See [`get_room_notifications`].
pub(crate) async fn get_room_notifications(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
    MatrixQuery(query): MatrixQuery<RoomNotificationsQuery>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;

    // 边界层自己夹一次：服务层（`get_room_notifications_page`）也会夹，但 `?limit=-1`
    // 不该靠"下游还会管"来兜 —— 负 LIMIT 直接是 PostgreSQL 错误。
    let limit = synapse_common::pagination::clamp_page_limit(
        query.limit.as_deref().and_then(|v| v.parse::<i64>().ok()),
        20,
        MAX_NOTIFICATIONS,
    );
    let filters = synapse_services::client_push_service::NotificationFilters::from_only_params(&query.only)?;

    let page = ctx
        .client_push_service
        .get_room_notifications_page(&auth_user.user_id, &room_id, limit, query.from.as_deref(), filters)
        .await?;

    Ok(Json(json!({
        "notifications": page.notifications,
        "next_token": page.next_token
    })))
}

/// See [`get_messages`].
pub(crate) async fn get_messages(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
    MatrixQuery(query): MatrixQuery<RoomMessagesQuery>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;

    if !ctx.room_service.state().room_exists(&room_id).await? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    let from = parse_room_messages_from_token(query.from.as_deref())?;
    let limit = query.limit.as_deref().and_then(|s| s.parse::<u64>().ok()).unwrap_or(10).clamp(1, 1000) as i64;
    let direction = parse_pagination_direction(query.dir.as_deref())?;

    // A9: `/messages` `filter` is not implemented on this server. Reject it
    // explicitly instead of silently returning unfiltered events (a client
    // that relies on `filter` would otherwise receive too much data without
    // any signal that its constraint was dropped).
    if let Some(filter) = query.filter.as_deref() {
        if !filter.is_empty() {
            return Err(ApiError::invalid_param("The 'filter' parameter is not supported on this endpoint"));
        }
    }

    let response =
        ctx.room_service.messaging().get_room_messages(&room_id, &auth_user.user_id, from, limit, direction).await?;

    // Best-effort outbound backfill trigger: when paginating backwards
    // (`dir=b`) and the local DB returned fewer events than requested, the
    // room likely has federated history we haven't fetched yet.  Spawn an
    // async task to request historical events from federated peers without
    // blocking the current response — the client will pick up the new
    // events on its next `/messages` call.
    //
    // This mirrors Synapse's `FederationHandler.maybe_backfill` trigger
    // point in the `/messages` path, though we use a simpler "fewer than
    // requested" heuristic rather than Synapse's extremity-depth check.
    //
    // A per-room cooldown (60 s) prevents excessive federation requests
    // when a client retries backward pagination rapidly.
    if direction == "b" {
        let chunk_count = response.get("chunk").and_then(|c| c.as_array()).map_or(0, |a| a.len());
        if (chunk_count as i64) < limit {
            let room_id_clone = room_id.clone();
            let federation_client = ctx.federation_client.clone();
            let room_service = ctx.room_service.clone();
            tokio::spawn(async move {
                // Rate-limit: skip if this room was backfilled recently.
                if !synapse_services::room::backfill::check_backfill_cooldown(&room_id_clone) {
                    ::tracing::debug!(
                        room_id = %room_id_clone,
                        "Best-effort /messages backfill skipped: within cooldown window"
                    );
                    return;
                }
                if let Err(error) =
                    room_service.backfill_room_history(&federation_client, &room_id_clone, Some(50)).await
                {
                    ::tracing::warn!(
                        room_id = %room_id_clone,
                        error = %error,
                        "Best-effort /messages backfill failed"
                    );
                }
            });
        }
    }

    Ok(Json(response))
}

/// See [`send_message`].
///
/// BE-18：写路径的请求级 span。消息发送与「编辑」是同一条 `PUT …/send/…`
/// （编辑只是带 `m.relates_to` 的 `m.room.message`），所以这里一并覆盖。
#[instrument(
    skip_all,
    fields(room_id = %room_id, event_type = %event_type, txn_id = %txn_id, user_id = %auth_user.user_id),
    level = "debug"
)]
pub(crate) async fn send_message(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_type, txn_id)): MatrixPath<(RoomId, String, String)>,
    MatrixQuery(query): MatrixQuery<RoomWriteQuery>,
    MatrixJson(body): MatrixJson<Value>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;

    if !ctx.room_service.state().room_exists(&room_id).await? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    let s = body.to_string();
    if s.len() > 65536 {
        return Err(ApiError::too_large("Message content too long (max 64KB)".to_string()));
    }

    if !txn_id.is_empty() {
        let cache_key = format!("txn:{}:{}:{}", auth_user.user_id, room_id, txn_id);
        if let Ok(Some(cached)) = ctx.cache.get::<String>(&cache_key).await {
            if let Ok(event_id) = serde_json::from_str::<serde_json::Value>(&cached) {
                return Ok(Json(event_id));
            }
        }
    }

    // The whole message write gate — power level, room encryption, the
    // power-levels change rules and the MSC3806 content scan — lives in one
    // place (`ensure_message_write_access`) so the dedicated MSC4140 scheduling
    // endpoint cannot become a second, weaker door into this same write.
    let mut body = body;
    ensure_message_write_access(&ctx, &auth_user, &room_id, &event_type, &mut body).await?;

    // IMP-01（MSC2228）：自毁声明在"认证之后、事件构造之前"判掉。刻意放在延迟投递分支
    // 之前 —— 否则 `?org.matrix.msc4140.delay=` 会成为绕过校验的旁路，等到真正投递时
    // 才暴露畸形。
    synapse_services::event::self_destruct::validate_content(
        &body,
        None,
        synapse_common::time::current_timestamp_millis(),
        &ctx.config.self_destruct,
    )?;

    // MSC4140: If the request (query parameter, or the legacy body field)
    // carries `org.matrix.msc4140.delay`, schedule the event as a delayed event
    // instead of sending immediately. The server returns a `delay_id` (numeric)
    // that clients use to cancel/restart/send via the management endpoint.
    if let Some(response) = schedule_delayed_event_if_requested(
        &ctx,
        DelayedEventTarget {
            user_id: &auth_user.user_id,
            device_id: auth_user.device_id.as_deref().unwrap_or(""),
            room_id: &room_id,
            event_type: &event_type,
            state_key: None,
            txn_id: Some(&txn_id),
        },
        &body,
        &query,
    )
    .await?
    {
        return Ok(response);
    }

    // MSC4354: a `?org.matrix.msc4354.sticky_duration_ms=` hint on `/send` is
    // honoured by recording the TTL on the sent event's `unsigned`. Parsed here —
    // after the delayed path above, which refuses the delay+sticky combination
    // outright — so an invalid duration fails before the event is written. The
    // dedicated `/delayed_event` surface and the private `sticky_events` pins
    // remain separate; see `apply_msc4354_sticky_ttl` for how the two models
    // coexist.
    let sticky_duration_ms = msc4354_query_sticky_duration_ms(&query)?;

    // ISSUE-03: txn 去重的唯一事实源是 DB 唯一约束（room_event_txn_dedup），
    // 上方缓存仅为快路径；缓存丢失/过期时重试仍返回同一 event_id。
    let result = ctx
        .room_service
        .messaging()
        .send_message_with_txn(&room_id, &auth_user.user_id, &event_type, &body, &txn_id)
        .await?;

    if let Some(duration_ms) = sticky_duration_ms {
        if let Some(event_id) = result.get("event_id").and_then(|v| v.as_str()) {
            // Propagate a failure here rather than swallow it: the event is
            // already persisted and the txn is *not* cached yet, so a retry
            // re-enters through `send_message_with_txn` (returning the same
            // event_id via DB dedup) and re-attempts the `unsigned` write.
            apply_msc4354_sticky_ttl(&ctx, event_id, duration_ms).await?;
        }
    }

    // NEW-13①：标准 `/send` 带 `m.relates_to.rel_type = m.thread` 时必须**补登记线程根** ——
    // 此前只有 vendor 的 `POST /_matrix/vendor/v1/threads` 会建 `thread_roots` 阴影行，
    // 所以用标准 `/send` 发线程回复的客户端"写得进事件、读不到线程"。
    // NEW-19：同一处补 `thread_replies` 索引（否则读得到根、`replies` 恒空）。
    // **best-effort**：事件已经落库，登记失败不能让整条发送失败（否则客户端会重试消息）；
    // 失败只记 warn，下一次回复会再试（`ensure_thread_root_for_reply` 本身就是幂等的）。
    if let Some(event_id) = result.get("event_id").and_then(|v| v.as_str()) {
        if let Some(root_event_id) = thread_root_event_id(&body) {
            if root_event_id != event_id {
                if let Err(e) = ctx
                    .thread_service
                    .ensure_thread_root_for_reply(&auth_user.user_id, &room_id, &root_event_id, event_id, &body)
                    .await
                {
                    ::tracing::warn!(
                        room_id = %room_id,
                        root_event_id = %root_event_id,
                        error = %e,
                        "Failed to register thread root for a threaded /send; the thread stays unlistable until a retry"
                    );
                }
            }
        }
    }

    if !txn_id.is_empty() {
        let cache_key = format!("txn:{}:{}:{}", auth_user.user_id, room_id, txn_id);
        if let Err(e) = ctx.cache.set(&cache_key, &result.to_string(), 3600).await {
            ::tracing::warn!("Failed to cache transaction ID dedup marker: {e}");
        }
    }

    Ok(Json(result))
}

/// Query parameters for [`get_room_message_queue`].
///
/// The endpoint exposes a **snapshot** of the live send queue, not a paged
/// collection: the pending rows are the ones awaiting delivery right now, so
/// they are consumed as they are sent and a keyset cursor would skip or repeat
/// rows. Only `limit` is accepted; `from` is rejected rather than ignored.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MessageQueueQuery {
    /// Maximum number of pending events to include (1-500, default 100).
    pub limit: Option<i64>,
}

/// See [`get_room_message_queue`].
pub(crate) async fn get_room_message_queue(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
    MatrixQuery(query): MatrixQuery<MessageQueueQuery>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;
    if !ctx.room_service.state().room_exists(&room_id).await? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    let limit = synapse_common::pagination::clamp_page_limit(query.limit, 100, 500);
    let pending_events = ctx.room_service.messaging().get_pending_events(&room_id, limit).await?;

    let pending_events_json: Vec<serde_json::Value> = pending_events
        .into_iter()
        .map(|event| {
            serde_json::json!({
                "event_id": event.event_id,
                "room_id": event.room_id,
                "user_id": event.user_id,
                "event_type": event.event_type,
                "origin_server_ts": event.origin_server_ts,
                "status": event.status
            })
        })
        .collect();

    let processing_count = ctx.room_service.messaging().count_events_by_status(&room_id, "processing").await;

    let failed_count = ctx.room_service.messaging().count_events_by_status(&room_id, "failed").await;

    Ok(Json(serde_json::json!({
        "room_id": room_id,
        "queue": {
            "pending": pending_events_json,
            "pending_count": pending_events_json.len(),
            "processing_count": processing_count,
            "failed_count": failed_count
        },
        "status": {
            "healthy": failed_count < 100,
            "total_pending": pending_events_json.len() + processing_count as usize
        }
    })))
}

/// See [`get_room_timeline`].
pub(crate) async fn get_room_timeline(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
    MatrixQuery(query): MatrixQuery<RoomTimelineQuery>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;

    if !ctx.room_service.state().room_exists(&room_id).await? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    let from = parse_room_messages_from_token(query.from.as_deref())?;
    let to = parse_room_messages_from_token(query.to.as_deref())?;
    let limit = query.limit.as_deref().and_then(|s| s.parse::<u64>().ok()).unwrap_or(10).clamp(1, 1000) as i64;
    let direction = parse_pagination_direction(query.dir.as_deref())?;

    // Same stance as `/messages`: an unimplemented `filter` is rejected instead
    // of being accepted and dropped.
    if let Some(filter) = query.filter.as_deref() {
        if !filter.is_empty() {
            return Err(ApiError::invalid_param("The 'filter' parameter is not supported on this endpoint"));
        }
    }

    Ok(Json(
        ctx.room_service
            .messaging()
            .get_room_messages_bounded(&room_id, &auth_user.user_id, from, to, limit, direction)
            .await?,
    ))
}

/// See [`get_room_unread_count`].
pub(crate) async fn get_room_unread_count(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;

    if !ctx.room_service.state().room_exists(&room_id).await.map_err(map_internal!("Failed to check room existence"))? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    let (notification_count, highlight_count) =
        ctx.sync_service.room_unread_counts(&room_id, &auth_user.user_id).await?;

    Ok(Json(json!({
        "notification_count": notification_count,
        "highlight_count": highlight_count
    })))
}
