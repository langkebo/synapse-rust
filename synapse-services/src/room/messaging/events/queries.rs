use crate::room::messaging::error::RoomMessagingError;
use serde_json::json;
use synapse_common::current_timestamp_millis;
use synapse_common::error::{ApiError, ApiResult};
use synapse_storage::CreateEventParams;

use crate::room::messaging::service::MessagingService;

impl MessagingService {
    /// The `event_id` of the room's `m.room.create` state event, if any.
    ///
    /// A **targeted** read (one `state-by-type` query) rather than projecting the
    /// whole room state or the create PDU: room v12's auth rule 2 needs the
    /// create event's *stored* id, and the projected PDU deliberately omits
    /// `event_id` for v3+ (U-13). Used by the inbound federation auth-rules path,
    /// where an extra full-state read per PDU would be wasteful.
    pub async fn get_room_create_event_id(&self, room_id: &str) -> ApiResult<Option<String>> {
        let events = self
            .event_reader
            .get_state_events_by_type(room_id, "m.room.create")
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to read the room's create event", e))?;
        Ok(events.first().map(|event| event.event_id.clone()))
    }

    /// See [`get_state_events_by_type`].
    pub async fn get_state_events_by_type(&self, room_id: &str, event_type: &str) -> ApiResult<Vec<serde_json::Value>> {
        let events = self
            .event_reader
            .get_state_events_by_type(room_id, event_type)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get state events by type", e))?;

        let event_list: Vec<serde_json::Value> = events
            .iter()
            .map(|e| {
                json!({
                    "event_id": e.event_id,
                    "sender": e.user_id,
                    "type": e.event_type,
                    "content": e.content,
                    "state_key": e.state_key
                })
            })
            .collect();

        Ok(event_list)
    }

    /// See [`get_pinned_event_ids`].
    pub async fn get_pinned_event_ids(&self, room_id: &str) -> ApiResult<Vec<String>> {
        let state_events: Vec<serde_json::Value> =
            self.get_state_events_by_type(room_id, "m.room.pinned_events").await?;
        let pinned = state_events
            .first()
            .and_then(|event| event.get("content"))
            .and_then(|content| content.get("pinned").or_else(|| content.get("pinned_events")))
            .and_then(|value| value.as_array())
            .map(|entries| entries.iter().filter_map(|value| value.as_str().map(ToString::to_string)).collect())
            .unwrap_or_default();
        Ok(pinned)
    }

    /// See [`set_pinned_event_ids`].
    pub async fn set_pinned_event_ids(
        &self,
        room_id: &str,
        user_id: &str,
        pinned_event_ids: &[String],
    ) -> ApiResult<()> {
        let now = current_timestamp_millis();
        // Placeholder event_id：与 `send_message` 同因 —— 形状必须满足
        // `events.ck_events_event_id_format`（legacy `$<millis>$<opaque>:<server>` 或 `$`+43 字符），
        // 原来的 `$<millis>$placeholder` 两种都不匹配 ⇒ 真库上设置 pinned events 必撞 23514。
        // 详见 `messages.rs` 里同一处修正的注释（C90）。
        let event_id = synapse_common::generate_event_id(&self.server_name);
        self.create_event(
            CreateEventParams {
                event_id,
                room_id: room_id.to_string(),
                user_id: user_id.to_string(),
                event_type: "m.room.pinned_events".to_string(),
                content: json!({ "pinned": pinned_event_ids }),
                state_key: Some(String::new()),
                origin_server_ts: now,
                redacts: None,
            },
            None,
        )
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to persist pinned events state", e))?;
        Ok(())
    }

    /// See [`get_event`].
    pub async fn get_event(&self, room_id: &str, event_id: &str) -> ApiResult<serde_json::Value> {
        let event = self.fetch_room_event(room_id, event_id).await?;
        Ok(Self::event_to_client_json(&event))
    }

    /// Load a stored event by id regardless of room (for cross-room checks).
    pub(crate) async fn get_event_by_id(&self, event_id: &str) -> ApiResult<Option<synapse_storage::RoomEvent>> {
        self.event_reader.get_event(event_id).await.map_err(|e| ApiError::internal_with_cause("Failed to get event", e))
    }

    /// Client-facing read of a single event that honours
    /// `m.room.history_visibility`.
    ///
    /// An event from before the caller was involved in the room is reported as
    /// **not found**, not forbidden: otherwise `GET /event/{eventId}` becomes an
    /// oracle for "this event exists but you may not see it", and lets anyone
    /// probe a room's timeline by event id.
    pub async fn get_event_for_client(
        &self,
        room_id: &str,
        user_id: &str,
        event_id: &str,
    ) -> ApiResult<serde_json::Value> {
        let event = self.fetch_room_event(room_id, event_id).await?;
        let cut = self.history_cut(room_id, user_id).await?;
        if !cut.allows(event.stream_ordering) {
            return Err(ApiError::not_found("Event not found".to_string()));
        }
        Ok(Self::event_to_client_json(&event))
    }

    /// Load one event and check it really belongs to `room_id`.
    async fn fetch_room_event(&self, room_id: &str, event_id: &str) -> ApiResult<synapse_storage::RoomEvent> {
        let event = self
            .event_reader
            .get_event(event_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get event", e))?
            .ok_or_else(|| ApiError::not_found("Event not found".to_string()))?;

        if event.room_id != room_id {
            return Err(ApiError::not_found("Event not found in this room".to_string()));
        }

        Ok(event)
    }

    /// The client-server JSON shape of a single event.
    ///
    /// Shared by [`Self::get_event`] and [`Self::get_event_for_client`] so the two
    /// cannot drift apart — the only difference between them is the visibility
    /// check, never the payload.
    fn event_to_client_json(event: &synapse_storage::RoomEvent) -> serde_json::Value {
        let age = synapse_common::current_timestamp_millis().saturating_sub(event.origin_server_ts).max(0);
        json!({
            "event_id": event.event_id,
            "sender": event.user_id,
            "type": event.event_type,
            "content": event.content,
            "room_id": event.room_id,
            "origin_server_ts": event.origin_server_ts,
            "state_key": event.state_key,
            "unsigned": crate::sync_helpers::merged_unsigned(event.unsigned.as_ref(), age),
        })
    }

    /// See [`get_pending_events`].
    pub async fn get_pending_events(&self, room_id: &str, limit: i64) -> ApiResult<Vec<synapse_storage::RoomEvent>> {
        self.event_reader
            .get_pending_room_events(room_id, limit)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get pending events", e))
    }

    /// See [`get_room_events`].
    pub async fn get_room_events(&self, room_id: &str, limit: i64) -> ApiResult<Vec<synapse_storage::RoomEvent>> {
        self.event_reader
            .get_room_events(room_id, limit)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room events", e))
    }

    /// See [`get_room_events_by_type`].
    pub async fn get_room_events_by_type(
        &self,
        room_id: &str,
        event_type: &str,
        limit: i64,
        offset: i64,
    ) -> ApiResult<Vec<synapse_storage::RoomEvent>> {
        self.event_reader
            .get_room_events_by_type(room_id, event_type, limit, offset)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room events by type", e))
    }

    /// Admin / federation pagination with a composite `(ts, stream_ordering)`
    /// cursor, so events sharing one millisecond are neither skipped nor
    /// repeated across page boundaries (ISSUE-06 / P2-4).
    pub async fn get_room_events_paginated_admin(
        &self,
        room_id: &str,
        from: Option<(i64, Option<i64>)>,
        limit: i64,
        direction: &str,
    ) -> Result<Vec<synapse_storage::RoomEvent>, RoomMessagingError> {
        self.event_reader
            .get_room_events_paginated_cursor(room_id, from, limit, direction)
            .await
            .map_err(RoomMessagingError::Database)
    }

    /// The events immediately before `before_ts` in `room_id`, newest first.
    ///
    /// The anchor itself is excluded — the underlying query is a strict
    /// `origin_server_ts < before_ts` — so callers that want a window ending at
    /// the anchor must add it back themselves.
    pub async fn get_events_before_context(
        &self,
        room_id: &str,
        before_ts: i64,
        limit: i64,
    ) -> ApiResult<Vec<serde_json::Value>> {
        self.event_reader
            .get_events_before_context(room_id, before_ts, limit)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get events before context", e))
    }

    /// See [`get_event_context_admin`].
    pub async fn get_event_context_admin(
        &self,
        room_id: &str,
        event_id: &str,
        context_limit: i64,
    ) -> ApiResult<serde_json::Value> {
        let event = self
            .event_reader
            .get_event(event_id)
            .await
            .map_err(RoomMessagingError::Database)?
            .ok_or_else(|| RoomMessagingError::EventNotFound(event_id.to_string()))?;

        if event.room_id != room_id {
            return Err(ApiError::not_found("Event not found in this room".to_string()));
        }

        let events_before = self
            .event_reader
            .get_events_before_context(room_id, event.origin_server_ts, context_limit)
            .await
            .map_err(RoomMessagingError::Database)?;

        let events_after = self
            .event_reader
            .get_events_after_context(room_id, event.origin_server_ts, context_limit)
            .await
            .map_err(RoomMessagingError::Database)?;

        let result = json!({
            "event": {
                "event_id": event.event_id,
                "type": event.event_type,
                "sender": event.user_id,
                "state_key": event.state_key,
                "content": event.content,
                "room_id": event.room_id,
                "origin_server_ts": event.origin_server_ts
            },
            "events_before": events_before,
            "events_after": events_after,
            "state": []
        });
        Ok(serde_json::to_value(result).map_err(|e| RoomMessagingError::Internal(e.to_string()))?)
    }

    /// See [`search_room_messages_admin`].
    pub async fn search_room_messages_admin(
        &self,
        room_id: &str,
        search_pattern: &str,
        limit: i64,
        start_ts: Option<i64>,
        end_ts: Option<i64>,
    ) -> ApiResult<Vec<serde_json::Value>> {
        self.event_reader
            .search_room_messages_admin(room_id, search_pattern, limit, start_ts, end_ts)
            .await
            .map_err(|e| ApiError::internal_with_cause("Search failed", e))
    }

    /// See [`get_forward_extremities_count`].
    pub async fn get_forward_extremities_count(&self, room_id: &str) -> Result<i64, RoomMessagingError> {
        self.event_reader.get_forward_extremities_count(room_id).await.map_err(RoomMessagingError::Database)
    }

    /// The room's forward extremities as **event IDs** (DAG leaves), newest first.
    ///
    /// 管理端 DAG 排障要的是事件列表而不是计数：上游
    /// `GET /_synapse/admin/v1/rooms/{room_id}/forward_extremities` 返回
    /// `{count, results: [event_id…]}`，只给个整数既定位不到分叉点，也无法
    /// 判断某个 extremity 是否被正确引用。
    pub async fn get_forward_extremities(&self, room_id: &str, limit: i64) -> Result<Vec<String>, RoomMessagingError> {
        self.event_reader.get_forward_extremities_in_room(room_id, limit).await.map_err(RoomMessagingError::Database)
    }

    /// See [`count_events_by_status`].
    pub async fn count_events_by_status(&self, room_id: &str, status: &str) -> i64 {
        self.event_reader.count_room_events_by_status(room_id, status).await.unwrap_or(0)
    }

    /// See [`redact_event_content`].
    ///
    /// `redaction_event_id` is the id of the `m.room.redaction` event that
    /// caused this redaction — a self-referential FK to `events.event_id`
    /// (`fk_events_redacted_by`), **not** a user id. It is `None` when the
    /// redaction has no causing event (a server/operator action).
    ///
    /// `room_id` must be the room the redaction was authorized in; it scopes
    /// the write so an `event_id` from another room is never touched.
    pub async fn redact_event_content(
        &self,
        event_id: &str,
        room_id: &str,
        redaction_event_id: Option<&str>,
    ) -> ApiResult<()> {
        self.event_writer
            .redact_event_content(event_id, room_id, redaction_event_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to redact event content", e))
    }

    /// F-03: After a federation-derived event is persisted (invite / join / leave),
    /// the local server signs it and writes `signatures`/`hashes` back to the row.
    /// This method exposes that capability to the federation route handlers in
    /// the synapse-rust crate via `ctx.room_service.messaging().`.
    pub async fn update_event_signatures_and_hashes(
        &self,
        event_id: &str,
        signatures: &serde_json::Value,
        hashes: &serde_json::Value,
    ) -> ApiResult<()> {
        self.event_writer
            .update_event_signatures_and_hashes(event_id, signatures, hashes)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to update event signatures and hashes", e))
    }

    /// See [`update_event_unsigned`].
    ///
    /// Federation ingest keeps transport-level data on the persisted row's
    /// `unsigned` — e.g. the stripped state a sender supplied with an invite,
    /// which `/sync` renders as `rooms.invite[*].invite_state` (P-18). `unsigned`
    /// is outside the signed bytes and the content hash, so writing it after the
    /// event was persisted cannot invalidate the origin's signature.
    pub async fn update_event_unsigned(&self, event_id: &str, unsigned: &serde_json::Value) -> ApiResult<()> {
        self.event_writer
            .update_event_unsigned(event_id, unsigned)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to update event unsigned data", e))
    }

    /// See [`save_event_signature`].
    // reason: `save_event_signature` 是协议/存储字段的直传签名：参数逐个来自调用点，打包成结构体只会把同一份字段列表抄两遍
    #[allow(clippy::too_many_arguments)]
    pub async fn save_event_signature(
        &self,
        event_id: &str,
        user_id: &str,
        device_id: &str,
        signature: &str,
        key_id: &str,
        created_ts: i64,
    ) -> ApiResult<()> {
        self.event_writer
            .save_event_signature(event_id, user_id, device_id, signature, key_id, created_ts)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to save signature", e))
    }

    /// See [`get_event_signatures`].
    pub async fn get_event_signatures(&self, event_id: &str) -> ApiResult<Vec<synapse_storage::event::EventSignature>> {
        self.event_reader
            .get_event_signatures(event_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get signatures", e))
    }

    /// See [`get_daily_message_count`].
    #[tracing::instrument(skip(self))]
    pub async fn get_daily_message_count(&self) -> ApiResult<i64> {
        self.event_reader
            .get_daily_message_count()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get daily message count", e))
    }

    /// See [`find_missing_event_ids`].
    #[tracing::instrument(skip(self))]
    pub async fn find_missing_event_ids(&self, event_ids: &[String]) -> ApiResult<Vec<String>> {
        self.event_reader
            .find_missing_event_ids(event_ids)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to find missing event ids", e))
    }

    /// See [`get_missing_events_between`].
    #[tracing::instrument(skip(self))]
    pub async fn get_missing_events_between(
        &self,
        room_id: &str,
        earliest_events: &[String],
        latest_events: &[String],
        limit: i64,
    ) -> ApiResult<Vec<serde_json::Value>> {
        self.event_reader
            .get_missing_events_between(room_id, earliest_events, latest_events, limit)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to walk event DAG for missing events", e))
    }
}
