//! Active notification listing (split from `repository.rs`).

use synapse_common::{current_timestamp_millis, ApiError};

use super::super::models::*;
use super::ServerNotificationStorage;

impl ServerNotificationStorage {
    /// See [`list_active_notifications`].
    ///
    /// The response contract for the admin `/active` endpoint is a bare array
    /// (documented in `docs/sdk/admin.md`), so this list is capped rather than
    /// paginated: an unbounded `fetch_all` would materialise every active
    /// notice on each poll.
    pub async fn list_active_notifications(&self, limit: i64) -> Result<Vec<ServerNotification>, ApiError> {
        let now = current_timestamp_millis();

        let notifications = sqlx::query_as!(
            ServerNotification,
            r#"
            SELECT id, title, content, notification_type, priority, target_audience, target_user_ids, starts_at, expires_at, is_enabled, is_dismissable, action_url, action_text, created_by, created_ts, updated_ts
            FROM server_notifications
            WHERE is_enabled = TRUE
            AND (starts_at IS NULL OR starts_at <= $1)
            AND (expires_at IS NULL OR expires_at > $1)
            ORDER BY priority DESC, created_ts DESC, id DESC
            LIMIT $2
            "#,
            now,
            limit,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to list active notifications", e))?;

        Ok(notifications)
    }
}
