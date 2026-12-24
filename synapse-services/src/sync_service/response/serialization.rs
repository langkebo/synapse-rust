use serde_json::{json, Value};
use synapse_storage::event::{RoomEvent, StateEvent};

use crate::sync_service::types::SyncEventFormat;
use crate::sync_service::SyncService;

impl SyncService {
    /// See [`event_to_json`].
    pub(crate) fn event_to_json(event: &RoomEvent, event_format: SyncEventFormat) -> Value {
        let mut obj = crate::sync_helpers::room_event_to_json(event);
        if event_format == SyncEventFormat::Federation {
            obj["depth"] = json!(event.depth);
            obj["origin"] = json!(event.origin);
        }
        obj
    }

    /// See [`state_event_to_json`].
    pub(crate) fn state_event_to_json(event: &StateEvent, event_format: SyncEventFormat) -> Value {
        let mut obj = crate::sync_helpers::state_event_to_json(event);
        if event_format == SyncEventFormat::Federation {
            obj["depth"] = json!(event.depth);
            obj["origin"] = json!(event.origin);
        }
        obj
    }

    /// Convert a `StateEvent` to the stripped state event JSON format used
    /// in the `invite_state.events` / `knock_state.events` array of the sync response.
    pub(crate) fn state_event_to_stripped_value(event: &synapse_storage::event::StateEvent) -> Value {
        json!({
            "type": event.event_type,
            "state_key": event.state_key,
            "sender": event.sender,
            "content": event.content,
            "event_id": event.event_id,
            "origin_server_ts": event.origin_server_ts
        })
    }
}
