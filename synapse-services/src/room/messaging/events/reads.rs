use crate::room::messaging::error::RoomMessagingError;
use crate::room::state::auth_events::{select_auth_events, AuthStateSnapshot};
use serde_json::json;
use synapse_common::error::{ApiError, ApiResult};

use crate::room::messaging::service::MessagingService;

impl MessagingService {
    /// See [`get_event_record`].
    pub async fn get_event_record(&self, event_id: &str) -> ApiResult<Option<synapse_storage::RoomEvent>> {
        self.event_reader.get_event(event_id).await.map_err(|e| ApiError::internal_with_cause("Failed to get event", e))
    }

    /// Resolve several events by ID in one query.
    ///
    /// The inbound federation authorisation path resolves every `auth_events`
    /// entry this way instead of calling [`Self::get_event_record`] per entry,
    /// so a PDU costs one query for its whole auth-event list rather than N.
    /// The statement is already static (`EventReader::get_events_map`).
    ///
    /// Event IDs that are not present are simply absent from the returned map;
    /// callers must treat that as "unresolvable" and fail closed.
    pub async fn get_event_records(
        &self,
        event_ids: &[String],
    ) -> ApiResult<std::collections::HashMap<String, synapse_storage::RoomEvent>> {
        self.event_reader
            .get_events_map(event_ids)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get events", e))
    }

    /// See [`get_event_record_in_room`].
    pub async fn get_event_record_in_room(
        &self,
        room_id: &str,
        event_id: &str,
    ) -> ApiResult<synapse_storage::RoomEvent> {
        let event = self
            .event_reader
            .get_event(event_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get event", e))?
            .ok_or_else(|| ApiError::not_found("Event not found".to_string()))?;

        if event.room_id != room_id {
            return Err(ApiError::bad_request("Event does not belong to this room".to_string()));
        }

        Ok(event)
    }

    /// See [`find_event_by_timestamp`].
    pub async fn find_event_by_timestamp(
        &self,
        room_id: &str,
        ts: i64,
        forward: bool,
    ) -> ApiResult<Option<(String, i64)>> {
        self.event_reader
            .find_event_id_by_timestamp(room_id, ts, forward)
            .await
            .map_err(|e| ApiError::internal_with_cause("Database error", e))
    }

    /// See [`report_event`].
    pub async fn report_event(
        &self,
        event_id: &str,
        room_id: &str,
        reporter_user_id: &str,
        reason: Option<&str>,
        score: i32,
    ) -> ApiResult<i64> {
        self.event_writer
            .report_event(event_id, room_id, "", reporter_user_id, reason, score)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to report event", e))
    }

    /// See [`get_state_events`].
    pub async fn get_state_events(&self, room_id: &str) -> ApiResult<Vec<serde_json::Value>> {
        let events = self
            .event_reader
            .get_state_events(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get state events", e))?;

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

    /// See [`get_state_event_records`].
    pub async fn get_state_event_records(
        &self,
        room_id: &str,
    ) -> Result<Vec<synapse_storage::StateEvent>, RoomMessagingError> {
        self.event_reader.get_state_events(room_id).await.map_err(RoomMessagingError::Database)
    }

    /// Compute the DAG graph fields (`prev_events`, `depth`, `auth_events`) for a
    /// prospective `m.room.member` join event, so `make_join` can embed them in
    /// the template it returns.
    ///
    /// The joining server signs these values verbatim, so they must match exactly
    /// what the local `create_event` path will persist — both derive from the same
    /// `event_reader` reads and `select_auth_events`.
    pub async fn get_join_graph_metadata(
        &self,
        room_id: &str,
        user_id: &str,
        room_version: &str,
    ) -> ApiResult<(Vec<String>, i64, Vec<String>)> {
        let state_events = self
            .event_reader
            .get_state_events(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room state", e))?;
        let auth_state = AuthStateSnapshot::from_state_events(&state_events);

        let prev_events = self
            .event_reader
            .get_forward_extremities_in_room(room_id, 10)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get forward extremities", e))?;

        let depth = self
            .event_reader
            .calculate_event_depth(room_id, &prev_events)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to calculate event depth", e))?;

        let auth_events = select_auth_events(
            room_version,
            &auth_state,
            "m.room.member",
            Some(user_id),
            user_id,
            &json!({ "membership": "join" }),
        );

        Ok((prev_events, depth, auth_events))
    }

    /// See [`get_state_events_at_or_before`].
    pub async fn get_state_events_at_or_before(
        &self,
        room_id: &str,
        origin_server_ts: i64,
    ) -> Result<Vec<synapse_storage::StateEvent>, RoomMessagingError> {
        self.event_reader
            .get_state_events_at_or_before(room_id, origin_server_ts)
            .await
            .map_err(RoomMessagingError::Database)
    }
}
