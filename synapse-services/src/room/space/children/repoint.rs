//! BUS-10 room-upgrade re-pointing for space children.

use serde_json::json;
use synapse_common::ApiError;
use synapse_storage::space::{AddChildRequest, SpaceChild};
use tracing::warn;

use super::super::SpaceService;

impl SpaceService {
    /// BUS-10: after a room upgrade, re-point every parent space's
    /// `m.space.child` entry from the tombstoned room to its replacement.
    ///
    /// Parent spaces are discovered through their child rows, so a space that
    /// listed the old room gets the new room in the same slot. Best-effort per
    /// parent: the upgrade has already succeeded, so a parent the caller cannot
    /// write to (or a storage failure) is logged and skipped rather than
    /// failing the request. Returns the number of parents re-pointed.
    pub async fn repoint_child_references(&self, old_room_id: &str, new_room_id: &str, user_id: &str) -> usize {
        let parents = match self.space_storage.get_child_spaces(old_room_id).await {
            Ok(parents) => parents,
            Err(error) => {
                warn!(%old_room_id, %error, "Failed to list spaces containing the upgraded room");
                return 0;
            }
        };

        let new_server =
            new_room_id.rsplit_once(':').map_or(self.server_name.as_str(), |(_, server)| server).to_string();

        let mut repointed = 0;
        for parent in parents {
            match self.repoint_parent_child(&parent, old_room_id, new_room_id, user_id, &new_server).await {
                Ok(()) => repointed += 1,
                Err(error) => {
                    warn!(
                        space_id = %parent.space_id,
                        %old_room_id,
                        %new_room_id,
                        %error,
                        "Skipping space child re-point"
                    );
                }
            }
        }

        repointed
    }

    /// Re-point one parent space atomically: index, summary, legacy
    /// `space_events`, and the real `m.space.child` state events share one
    /// transaction, and post-write side effects run only after commit.
    async fn repoint_parent_child(
        &self,
        parent: &SpaceChild,
        old_room_id: &str,
        new_room_id: &str,
        user_id: &str,
        new_server: &str,
    ) -> Result<(), ApiError> {
        let space = self.ensure_space_creator_access(&parent.space_id, user_id).await?;
        let mut tx = self
            .space_storage
            .begin()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to start space child transaction", e))?;

        let request = AddChildRequest {
            space_id: parent.space_id.clone(),
            room_id: new_room_id.to_string(),
            sender: user_id.to_string(),
            is_suggested: parent.is_suggested,
            via_servers: vec![new_server.to_string()],
        };
        let child = self.space_storage.add_child_tx(&mut tx, request).await.map_err(|e| {
            warn!(
                space_id = %parent.space_id,
                %old_room_id,
                %new_room_id,
                %e,
                "Failed to bind the replacement room as a space child"
            );
            ApiError::internal_with_cause("Failed to bind replacement space child", e)
        })?;
        self.space_storage.remove_child_tx(&mut tx, &parent.space_id, old_room_id).await.map_err(|e| {
            warn!(space_id = %parent.space_id, %old_room_id, %e, "Failed to drop the stale space child row");
            ApiError::internal_with_cause("Failed to remove stale space child", e)
        })?;
        self.space_storage.update_space_summary_tx(&mut tx, &parent.space_id).await.map_err(|e| {
            warn!(space_id = %parent.space_id, %e, "Failed to update space summary after re-point");
            ApiError::internal_with_cause("Failed to update space summary", e)
        })?;

        // K-44: mirror the re-point into the real room's state events so the
        // `/state`, `/sync`, and hierarchy views agree with the index.
        let add_state_content = json!({
            "via": child.via_servers,
            "suggested": parent.is_suggested,
        });
        let add_state_event = self
            .write_space_child_state_event(&space.room_id, new_room_id, user_id, add_state_content, &mut tx)
            .await?;
        self.project_space_child_state_event(&mut tx, &space.room_id, new_room_id, &add_state_event).await?;

        let add_event_id = format!("${}:{}", uuid::Uuid::new_v4(), self.server_name);
        let add_content = json!({
            "room_id": new_room_id,
            "via": child.via_servers,
            "suggested": parent.is_suggested,
        });
        self.space_storage
            .add_space_event_tx(
                &mut tx,
                &add_event_id,
                &parent.space_id,
                "m.space.child",
                user_id,
                add_content,
                Some(new_room_id),
            )
            .await
            .map_err(|e| {
                warn!(space_id = %parent.space_id, %new_room_id, %e, "Failed to add replacement space child event");
                ApiError::internal_with_cause("Failed to add replacement space child event", e)
            })?;

        // Per the spec a child is removed by sending empty content under the
        // old room's state key.
        let remove_state_event =
            self.write_space_child_state_event(&space.room_id, old_room_id, user_id, json!({}), &mut tx).await?;
        self.project_space_child_state_event(&mut tx, &space.room_id, old_room_id, &remove_state_event).await?;

        let remove_event_id = format!("${}:{}", uuid::Uuid::new_v4(), self.server_name);
        self.space_storage
            .add_space_event_tx(
                &mut tx,
                &remove_event_id,
                &parent.space_id,
                "m.space.child",
                user_id,
                json!({}),
                Some(old_room_id),
            )
            .await
            .map_err(|e| {
                warn!(space_id = %parent.space_id, %old_room_id, %e, "Failed to remove old space child event");
                ApiError::internal_with_cause("Failed to add old space child removal event", e)
            })?;

        tx.commit().await.map_err(|e| ApiError::internal_with_cause("Failed to commit space child re-point", e))?;
        self.messaging
            .run_post_create_side_effects(&space.room_id, "m.space.child", Some(new_room_id), &add_state_event, true)
            .await;
        self.messaging
            .run_post_create_side_effects(&space.room_id, "m.space.child", Some(old_room_id), &remove_state_event, true)
            .await;
        Ok(())
    }
}
