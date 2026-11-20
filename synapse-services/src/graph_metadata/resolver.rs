//! Graph-field resolution for a single event.

use super::*;

/// Computes [`EventGraphMetadata`] for an event about to be written.
#[derive(Clone)]
pub struct GraphMetadataResolver {
    source: Arc<dyn GraphMetadataSource>,
}

impl GraphMetadataResolver {
    /// Builds a resolver over a committed-state source.
    pub fn new(source: Arc<dyn GraphMetadataSource>) -> Self {
        Self { source }
    }

    /// The room's version, as the resolver's source reports it.
    pub async fn room_version(&self, room_id: &str) -> Result<Option<String>, GraphMetadataError> {
        Ok(self.source.room_version(room_id).await?)
    }

    /// The room's version as visible **through the caller's transaction**.
    ///
    /// Used when a write happens inside a caller-managed transaction, so a
    /// transaction that created the room still sees its own row (see
    /// [`GraphMetadataSource::room_version_in_tx`]).
    pub async fn room_version_in_tx(
        &self,
        room_id: &str,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<Option<String>, GraphMetadataError> {
        Ok(self.source.room_version_in_tx(room_id, tx).await?)
    }

    /// Resolves the graph fields for `params`.
    pub async fn resolve(&self, params: &CreateEventParams) -> Result<EventGraphMetadata, GraphMetadataError> {
        // The create event is the DAG root by definition: it has no parents and
        // no auth events, and querying for them would demand exactly the state
        // the event itself establishes.
        if params.event_type == "m.room.create" {
            // A create event *establishes* the room version, so it comes from the
            // event content (falling back to this server's own default when the
            // caller did not state one — that is a local decision, not a guess
            // about a remote room).
            return Ok(EventGraphMetadata::root(&create_event_room_version(params)));
        }

        let room_version = self
            .source
            .room_version(&params.room_id)
            .await?
            .ok_or_else(|| GraphMetadataError::UnknownRoomVersion { room_id: params.room_id.clone() })?;

        // Forward extremities. The event may already be present on a retry of
        // the same write, in which case it must not be its own parent.
        let mut prev_events = self.source.forward_extremities(&params.room_id, FORWARD_EXTREMITY_LIMIT).await?;
        prev_events.retain(|event_id| event_id != &params.event_id);

        if prev_events.is_empty() {
            return Err(GraphMetadataError::NoForwardExtremities { room_id: params.room_id.clone() });
        }

        // depth = 1 + max(depth of prev_events). A parent we cannot read means
        // the DAG is not walkable; refuse rather than write a wrong depth.
        let depths = self.source.event_depths(&prev_events).await?;
        let mut max_depth: i64 = 0;
        for parent_id in &prev_events {
            let depth = depths
                .get(parent_id)
                .ok_or_else(|| GraphMetadataError::MissingPrevEvent { event_id: parent_id.clone() })?;
            max_depth = max_depth.max(*depth);
        }

        let state_events = self.source.state_events(&params.room_id).await?;
        let snapshot = AuthStateSnapshot::from_state_events(&state_events);
        let auth_events = select_auth_events(
            &room_version,
            &snapshot,
            &params.event_type,
            params.state_key.as_deref(),
            &params.user_id,
            &params.content,
        );

        Ok(EventGraphMetadata { room_version, prev_events, auth_events, depth: max_depth + 1 })
    }
}
