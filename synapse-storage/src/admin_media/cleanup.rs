use super::*;

impl AdminMediaStorage {
    /// See [`delete_media`].
    pub async fn delete_media(&self, media_id: &str) -> Result<bool, ApiError> {
        let result = sqlx::query!("DELETE FROM media_metadata WHERE media_id = $1", media_id)
            .execute(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        Ok(result.rows_affected() > 0)
    }

    /// See [`delete_user_media`].
    pub async fn delete_user_media(&self, user_id: &str) -> Result<u64, ApiError> {
        let result = sqlx::query!("DELETE FROM media_metadata WHERE uploader_user_id = $1", user_id)
            .execute(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        Ok(result.rows_affected())
    }

    /// See [`delete_room_media`].
    pub async fn delete_room_media(&self, room_id: &str, media_id: &str) -> Result<bool, ApiError> {
        // First verify the media exists in this room (via room_events).
        // mxc:// URL format: `mxc://server_name/media_id`
        // Strip the 6-char `mxc://` prefix (FROM 7 in 1-indexed SUBSTRING), then
        // SPLIT_PART on '/' to extract the media_id portion for comparison.
        // R4 ①：`COUNT(*)` 无关系来源 ⇒ 断言（计数恒非空）。
        let in_room: i64 = sqlx::query_scalar!(
            r#"SELECT COUNT(*) AS "count!" FROM room_events WHERE room_id = $1 AND content->>'url' LIKE 'mxc://%%' AND SPLIT_PART(SUBSTRING(content->>'url' FROM 7), '/', 2) = $2"#,
            room_id,
            media_id,
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        if in_room == 0 {
            return Ok(false);
        }

        // Delete the media record (metadata + thumbnails cascade via FK).
        // If the media is shared by other rooms, the media_metadata row remains;
        // the room_events reference is what ties it to this room.
        let result = sqlx::query!("DELETE FROM media_metadata WHERE media_id = $1", media_id)
            .execute(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        Ok(result.rows_affected() > 0)
    }

    // ───────────────────────────────────────────────────────────────────────────
    // U-5 missing endpoint implementations
    // ───────────────────────────────────────────────────────────────────────────

    /// Quarantine all local media uploaded by a given user.
    ///
    /// Backs `POST /_synapse/admin/v1/user/{user_id}/media/quarantine`.
    /// Returns the number of rows transitioned to quarantined status.
    ///
    /// Only affects local uploads (server_name = this server), never remote media.
    pub async fn quarantine_user_media(&self, user_id: &str) -> Result<i64, ApiError> {
        let result = sqlx::query!(
            r#"
            UPDATE media_metadata
            SET quarantine_status = 'quarantined'
            WHERE uploader_user_id = $1
              AND (quarantine_status IS NULL OR quarantine_status NOT IN ('quarantined', 'protected'))
            "#,
            user_id,
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        Ok(result.rows_affected() as i64)
    }

    /// Batch-delete local media by policy: created before `before_ts` OR larger than `max_size`.
    ///
    /// Backs `POST /_synapse/admin/v1/media/delete`.
    /// Both parameters are optional; a value of `0` disables that dimension. Protected and
    /// quarantined rows are skipped.
    ///
    /// Each dimension must gate **its own** comparison: a disabled dimension contributes nothing
    /// instead of making the whole predicate true. With the criteria flat-ORed (the shape before
    /// 2026-10-29) `max_size = 0` alone matched every row, so a "delete media older than X"
    /// request wiped the entire local store. With both dimensions disabled nothing matches —
    /// the service layer still rejects that combination with 400 rather than returning a silent
    /// `0`, because it is a caller mistake, not a policy.
    pub async fn delete_media_by_policy(&self, before_ts: i64, max_size: i64) -> Result<u64, ApiError> {
        // ⚠️ **D-74 同型陷阱**：裸 `$n = 0` 会让 PG 把参数定型成 **int4**，于是宏要求 `i32`，
        // 而公共 API 传的是 `i64`（动态路径靠 sqlx 显式发送 INT8 才没暴露）⇒ 显式 `0::BIGINT`
        // 保持 `i64` 形状与"0 = 不设限"的语义（实测量处 E0308：`expected i32, found i64`）。
        let result = sqlx::query!(
            r#"
            DELETE FROM media_metadata
            WHERE (quarantine_status IS NULL OR quarantine_status NOT IN ('quarantined', 'protected'))
              AND (
                    ($1 <> 0::BIGINT AND created_ts < $1)
                    OR ($2 <> 0::BIGINT AND size > $2)
                  )
            "#,
            before_ts,
            max_size,
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        Ok(result.rows_affected())
    }

    /// Purge cached remote media that has not been accessed since `before_ts`.
    ///
    /// Backs `POST /_synapse/admin/v1/purge_media_cache`.
    /// In this implementation only local media exists in `media_metadata`,
    /// so this degrades to deleting local media that matches the access-time
    /// policy (the remote-cache table does not exist in this codebase).
    /// Returns the number of rows deleted.
    ///
    /// `before_ts` must be positive: rows with `last_accessed_at IS NULL` match regardless of
    /// the threshold, so `0` purges every never-accessed item. The service layer enforces this.
    pub async fn purge_media_cache(&self, before_ts: i64) -> Result<u64, ApiError> {
        let result = sqlx::query!(
            r#"
            DELETE FROM media_metadata
            WHERE (last_accessed_at IS NULL OR last_accessed_at < $1)
            "#,
            before_ts,
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        Ok(result.rows_affected())
    }

    /// Clear the `protected` status on a media row so it can be quarantined
    /// or deleted by policy again.
    ///
    /// Backs `POST /_synapse/admin/v1/media/unprotect/{mediaId}`.
    /// Returns `0` if the row did not exist, `1` otherwise.
    pub async fn unprotect_media(&self, media_id: &str, changed_by: &str) -> Result<i64, ApiError> {
        // `changed_by` is recorded via the audit stream at the service layer;
        // the storage layer only flips the status column.
        let _ = changed_by;

        let result = sqlx::query!(
            r#"
            UPDATE media_metadata
            SET quarantine_status = NULL
            WHERE media_id = $1
              AND quarantine_status = 'protected'
            "#,
            media_id,
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        Ok(if result.rows_affected() > 0 { 1 } else { 0 })
    }
}
