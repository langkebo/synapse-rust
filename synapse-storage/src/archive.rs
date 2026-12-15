//! ARCH-04 `events` cold-archive storage.
//!
//! The manifest table (`event_archive_manifests`) records one row per
//! export/verify/delete attempt. The service layer owns the state machine and
//! object storage; this module only executes the SQL and enforces valid
//! transitions fail-closed.

use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::sync::Arc;

/// One row of `event_archive_manifests`.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct ArchiveManifest {
    /// Manifest primary key.
    pub id: i64,
    /// Room whose events are archived.
    pub room_id: String,
    /// Events with `origin_server_ts < cutoff_ts` are candidates.
    pub cutoff_ts: i64,
    /// Object key in the archive backend.
    pub object_key: String,
    /// Object format; currently only `ndjson.zst`.
    pub format: String,
    /// Number of exported event rows.
    pub row_count: i64,
    /// Serialized object size in bytes.
    pub bytes: i64,
    /// SHA-256 checksum (hex) of the compressed object.
    pub checksum: String,
    /// Lifecycle state: exporting / exported / deleting / deleted / failed.
    pub status: String,
    /// Creation timestamp (milliseconds).
    pub started_ts: i64,
    /// Completion timestamp (milliseconds).
    pub completed_ts: Option<i64>,
    /// Failure reason for `failed` manifests.
    pub error_message: Option<String>,
}

/// Aggregate counts of `event_archive_manifests` grouped by lifecycle status.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct ArchiveManifestSummary {
    /// Manifests still exporting their object.
    pub exporting: i64,
    /// Exported and waiting for verified deletion.
    pub exported: i64,
    /// Currently deleting archived rows.
    pub deleting: i64,
    /// Fully archived and deleted.
    pub deleted: i64,
    /// Failed attempts that need operator attention.
    pub failed: i64,
    /// Oldest `started_ts` among non-terminal manifests (`NULL` when idle).
    pub oldest_active_started_ts: Option<i64>,
}

/// One event row selected for archiving.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct ArchiveEventRow {
    /// Event ID.
    pub event_id: String,
    /// Room ID.
    pub room_id: String,
    /// Sender MXID.
    pub sender: String,
    /// Event type.
    pub event_type: String,
    /// State key (always `None` for archived rows).
    pub state_key: Option<String>,
    /// Event content.
    pub content: serde_json::Value,
    /// Origin server timestamp (milliseconds).
    pub origin_server_ts: i64,
    /// Server-annotated unsigned block.
    pub unsigned: Option<serde_json::Value>,
    /// Redaction target event ID, when this event is a redaction.
    pub redacts: Option<String>,
    /// Whether the event was redacted.
    pub is_redacted: Option<bool>,
    /// Redaction timestamp.
    pub redacted_at: Option<i64>,
    /// Event ID of the redaction event.
    pub redacted_by: Option<String>,
}

/// Storage access for ARCH-04 event archive manifests and archived events.
#[derive(Clone)]
pub struct EventArchiveStorage {
    pool: Arc<PgPool>,
}

impl EventArchiveStorage {
    /// Creates a storage handle on the given pool.
    pub fn new(pool: &Arc<PgPool>) -> Self {
        Self { pool: pool.clone() }
    }

    /// Returns the active (`exporting` / `exported` / `deleting`) manifest for a room.
    pub async fn active_manifest_for_room(&self, room_id: &str) -> Result<Option<ArchiveManifest>, sqlx::Error> {
        let row = sqlx::query_as!(
            ArchiveManifest,
            r#"
            SELECT id, room_id, cutoff_ts, object_key, format, row_count, bytes, checksum,
                   status, started_ts, completed_ts, error_message
            FROM event_archive_manifests
            WHERE room_id = $1 AND status IN ('exporting', 'exported', 'deleting')
            ORDER BY started_ts DESC, id DESC
            LIMIT 1
            "#,
            room_id,
        )
        .fetch_optional(&*self.pool)
        .await?;
        Ok(row)
    }

    /// Creates a new `exporting` manifest. Conflicts with the partial unique
    /// active-room index surface as a database error.
    pub async fn start_manifest(
        &self,
        room_id: &str,
        cutoff_ts: i64,
        object_key: &str,
        format: &str,
        now_ts: i64,
    ) -> Result<ArchiveManifest, sqlx::Error> {
        let row = sqlx::query_as!(
            ArchiveManifest,
            r#"
            INSERT INTO event_archive_manifests (
                room_id, cutoff_ts, object_key, format, status, started_ts
            )
            VALUES ($1, $2, $3, $4, 'exporting', $5)
            RETURNING id, room_id, cutoff_ts, object_key, format, row_count, bytes, checksum,
                      status, started_ts, completed_ts, error_message
            "#,
            room_id,
            cutoff_ts,
            object_key,
            format,
            now_ts,
        )
        .fetch_one(&*self.pool)
        .await?;
        Ok(row)
    }

    /// Sets the final object key for an `exporting` manifest.
    ///
    /// The key format `{room_id}/{cutoff_ts}-{manifest_id}.ndjson.zst` embeds
    /// the generated manifest id, so the service first inserts a placeholder
    /// and immediately stores the final key before writing any object.
    pub async fn set_object_key(&self, id: i64, object_key: &str) -> Result<(), sqlx::Error> {
        let result = sqlx::query!(
            r#"
            UPDATE event_archive_manifests
            SET object_key = $2
            WHERE id = $1 AND status = 'exporting'
            "#,
            id,
            object_key,
        )
        .execute(&*self.pool)
        .await?;
        if result.rows_affected() != 1 {
            return Err(transition_error("set_object_key", id));
        }
        Ok(())
    }

    /// Lists non-terminal manifests in FIFO order for resume.
    pub async fn pending_manifests(&self, limit: i64) -> Result<Vec<ArchiveManifest>, sqlx::Error> {
        let rows = sqlx::query_as!(
            ArchiveManifest,
            r#"
            SELECT id, room_id, cutoff_ts, object_key, format, row_count, bytes, checksum,
                   status, started_ts, completed_ts, error_message
            FROM event_archive_manifests
            WHERE status IN ('exporting', 'exported', 'deleting')
            ORDER BY started_ts ASC, id ASC
            LIMIT $1
            "#,
            limit,
        )
        .fetch_all(&*self.pool)
        .await?;
        Ok(rows)
    }

    /// Marks an `exporting` manifest as `exported` after object verification.
    pub async fn mark_exported(
        &self,
        id: i64,
        row_count: i64,
        bytes: i64,
        checksum: &str,
        now_ts: i64,
    ) -> Result<(), sqlx::Error> {
        let result = sqlx::query!(
            r#"
            UPDATE event_archive_manifests
            SET row_count = $2, bytes = $3, checksum = $4,
                status = 'exported', completed_ts = $5, error_message = NULL
            WHERE id = $1 AND status = 'exporting'
            "#,
            id,
            row_count,
            bytes,
            checksum,
            now_ts,
        )
        .execute(&*self.pool)
        .await?;
        if result.rows_affected() != 1 {
            return Err(transition_error("mark_exported", id));
        }
        Ok(())
    }

    /// Marks an `exported` manifest as `deleting`.
    pub async fn mark_deleting(&self, id: i64) -> Result<(), sqlx::Error> {
        let result = sqlx::query!(
            r#"
            UPDATE event_archive_manifests
            SET status = 'deleting'
            WHERE id = $1 AND status = 'exported'
            "#,
            id,
        )
        .execute(&*self.pool)
        .await?;
        if result.rows_affected() != 1 {
            return Err(transition_error("mark_deleting", id));
        }
        Ok(())
    }

    /// Marks a `deleting` manifest as `deleted`.
    pub async fn mark_deleted(&self, id: i64, now_ts: i64) -> Result<(), sqlx::Error> {
        let result = sqlx::query!(
            r#"
            UPDATE event_archive_manifests
            SET status = 'deleted', completed_ts = $2
            WHERE id = $1 AND status = 'deleting'
            "#,
            id,
            now_ts,
        )
        .execute(&*self.pool)
        .await?;
        if result.rows_affected() != 1 {
            return Err(transition_error("mark_deleted", id));
        }
        Ok(())
    }

    /// Marks an active manifest (`exporting` / `exported` / `deleting`) as `failed`.
    pub async fn mark_failed(&self, id: i64, error: &str) -> Result<(), sqlx::Error> {
        let result = sqlx::query!(
            r#"
            UPDATE event_archive_manifests
            SET status = 'failed', error_message = $2
            WHERE id = $1 AND status IN ('exporting', 'exported', 'deleting')
            "#,
            id,
            error,
        )
        .execute(&*self.pool)
        .await?;
        if result.rows_affected() != 1 {
            return Err(transition_error("mark_failed", id));
        }
        Ok(())
    }

    /// Fetches one batch of expired non-state events using the exact retention
    /// predicate and a stable `(origin_server_ts, event_id)` cursor.
    pub async fn fetch_archive_batch(
        &self,
        room_id: &str,
        cutoff_ts: i64,
        after_ts: i64,
        after_event_id: &str,
        limit: i64,
    ) -> Result<Vec<ArchiveEventRow>, sqlx::Error> {
        let rows = sqlx::query_as!(
            ArchiveEventRow,
            r#"
            SELECT event_id, room_id, sender, event_type, state_key, content,
                   origin_server_ts, unsigned, redacts, is_redacted, redacted_at, redacted_by
            FROM events
            WHERE room_id = $1
              AND origin_server_ts < $2
              AND event_type NOT IN ('m.room.create', 'm.room.power_levels', 'm.room.join_rules', 'm.room.history_visibility')
              AND state_key IS NULL
              AND (origin_server_ts > $3 OR (origin_server_ts = $3 AND event_id > $4))
            ORDER BY origin_server_ts ASC, event_id ASC
            LIMIT $5
            "#,
            room_id,
            cutoff_ts,
            after_ts,
            after_event_id,
            limit,
        )
        .fetch_all(&*self.pool)
        .await?;
        Ok(rows)
    }

    /// Deletes expired non-state events via the shared retention predicate and
    /// marks self-destruct schedule rows as vanished.
    pub async fn delete_archived_events_before(&self, room_id: &str, cutoff_ts: i64) -> Result<i64, sqlx::Error> {
        crate::event::delete_local_messages_before_with_pool(self.pool.as_ref(), room_id, cutoff_ts).await
    }

    /// Returns manifest counts grouped by lifecycle status.
    pub async fn manifest_summary(&self) -> Result<ArchiveManifestSummary, sqlx::Error> {
        sqlx::query_as!(
            ArchiveManifestSummary,
            r#"
            SELECT
                COUNT(*) FILTER (WHERE status = 'exporting') AS "exporting!",
                COUNT(*) FILTER (WHERE status = 'exported') AS "exported!",
                COUNT(*) FILTER (WHERE status = 'deleting') AS "deleting!",
                COUNT(*) FILTER (WHERE status = 'deleted') AS "deleted!",
                COUNT(*) FILTER (WHERE status = 'failed') AS "failed!",
                MIN(started_ts) FILTER (WHERE status IN ('exporting', 'exported', 'deleting'))
                    AS "oldest_active_started_ts"
            FROM event_archive_manifests
            "#,
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// Fetches one manifest by primary key.
    pub async fn manifest_by_id(&self, id: i64) -> Result<Option<ArchiveManifest>, sqlx::Error> {
        sqlx::query_as!(
            ArchiveManifest,
            r#"
            SELECT id, room_id, cutoff_ts, object_key, format, row_count, bytes, checksum,
                   status, started_ts, completed_ts, error_message
            FROM event_archive_manifests
            WHERE id = $1
            "#,
            id,
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// Lists manifests in descending id order with an optional keyset cursor.
    pub async fn list_manifests(
        &self,
        room_id: Option<&str>,
        status: Option<&str>,
        before_id: Option<i64>,
        limit: i64,
    ) -> Result<Vec<ArchiveManifest>, sqlx::Error> {
        sqlx::query_as!(
            ArchiveManifest,
            r#"
            SELECT id, room_id, cutoff_ts, object_key, format, row_count, bytes, checksum,
                   status, started_ts, completed_ts, error_message
            FROM event_archive_manifests
            WHERE ($1::TEXT IS NULL OR room_id = $1)
              AND ($2::TEXT IS NULL OR status = $2)
              AND ($3::BIGINT IS NULL OR id < $3)
            ORDER BY id DESC
            LIMIT $4
            "#,
            room_id,
            status,
            before_id,
            limit,
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// Counts manifests matching the optional room/status filters (cursor ignored).
    pub async fn count_manifests(&self, room_id: Option<&str>, status: Option<&str>) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar!(
            r#"
            SELECT COUNT(*) AS "count!"
            FROM event_archive_manifests
            WHERE ($1::TEXT IS NULL OR room_id = $1)
              AND ($2::TEXT IS NULL OR status = $2)
            "#,
            room_id,
            status,
        )
        .fetch_one(&*self.pool)
        .await
    }
}

fn transition_error(action: &str, id: i64) -> sqlx::Error {
    sqlx::Error::Protocol(format!("ARCH-04 illegal manifest transition in {action} for id={id}"))
}

#[cfg(test)]
mod db_tests;
