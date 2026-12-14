use crate::account::UserService;
use std::sync::Arc;
use synapse_common::time::current_timestamp_millis;
use synapse_common::ApiError;
pub use synapse_storage::QuarantinedMediaChange;
pub use synapse_storage::{
    decode_media_cursor, encode_media_cursor, AdminMediaInfo, AdminMediaPage, AdminMediaQuotaSummary, MediaCursor,
};
use synapse_storage::{AdminMediaStoreApi, QuarantinedMediaChangeStoreApi};
use tracing::instrument;

/// The `AdminMediaService` struct.
pub struct AdminMediaService {
    storage: Arc<dyn AdminMediaStoreApi>,
    quarantine_change_storage: Arc<dyn QuarantinedMediaChangeStoreApi>,
    user_service: Arc<UserService>,
    /// Local server name, used to attribute quarantine-change audit rows.
    server_name: String,
}

impl AdminMediaService {
    /// See [`new`].
    pub fn new(
        storage: Arc<dyn AdminMediaStoreApi>,
        quarantine_change_storage: Arc<dyn QuarantinedMediaChangeStoreApi>,
        user_service: Arc<UserService>,
        server_name: String,
    ) -> Self {
        Self { storage, quarantine_change_storage, user_service, server_name }
    }

    /// See [`get_all_media`].
    #[instrument(skip(self))]
    pub async fn get_all_media(&self, limit: i64, cursor: Option<MediaCursor>) -> Result<AdminMediaPage, ApiError> {
        self.storage.get_all_media(limit, cursor).await
    }

    /// See [`get_media_info`].
    #[instrument(skip(self))]
    pub async fn get_media_info(&self, media_id: &str) -> Result<Option<AdminMediaInfo>, ApiError> {
        self.storage.get_media_info(media_id).await
    }

    /// See [`delete_media`].
    #[instrument(skip(self))]
    pub async fn delete_media(&self, media_id: &str) -> Result<(), ApiError> {
        if !self.storage.delete_media(media_id).await? {
            return Err(ApiError::not_found("Media not found".to_string()));
        }

        Ok(())
    }

    /// See [`get_media_quota`].
    #[instrument(skip(self))]
    pub async fn get_media_quota(&self) -> Result<AdminMediaQuotaSummary, ApiError> {
        self.storage.get_media_quota().await
    }

    /// See [`get_user_media`].
    #[instrument(skip(self))]
    pub async fn get_user_media(
        &self,
        identifier: &str,
        limit: i64,
        cursor: Option<MediaCursor>,
    ) -> Result<(String, AdminMediaPage), ApiError> {
        let user = self.user_service.get_user_or_not_found(identifier).await?;
        let media = self.storage.get_user_media(&user.user_id, limit, cursor).await?;
        Ok((user.user_id, media))
    }

    /// See [`delete_user_media`].
    #[instrument(skip(self))]
    pub async fn delete_user_media(&self, identifier: &str) -> Result<u64, ApiError> {
        let user = self.user_service.get_user_or_not_found(identifier).await?;
        self.storage.delete_user_media(&user.user_id).await
    }

    /// List media in a room.
    ///
    /// Backs `GET /_synapse/admin/v1/rooms/{room_id}/media`.
    /// Returns paginated media list with cursor support.
    #[instrument(skip(self))]
    pub async fn get_room_media(
        &self,
        room_id: &str,
        limit: i64,
        cursor: Option<MediaCursor>,
    ) -> Result<AdminMediaPage, ApiError> {
        self.storage.get_room_media(room_id, limit, cursor).await
    }

    /// Delete media from a room.
    ///
    /// Backs `DELETE /_synapse/admin/v1/rooms/{room_id}/media/{media_id}`.
    /// Removes the media from the room index and deletes it entirely if no other rooms reference it.
    #[instrument(skip(self))]
    pub async fn delete_room_media(&self, room_id: &str, media_id: &str) -> Result<(), ApiError> {
        if !self.storage.delete_room_media(room_id, media_id).await? {
            return Err(ApiError::not_found("Media not found in room".to_string()));
        }
        Ok(())
    }

    /// Query quarantine change history for a specific media item.
    ///
    /// Backs the `GET /_synapse/admin/v1/quarantine_media/{media_id}/changes`
    /// admin endpoint. Returns changes with `stream_id > since_stream_id`,
    /// ordered ascending, capped by `limit`.
    #[instrument(skip(self))]
    pub async fn get_media_quarantine_changes(
        &self,
        media_id: &str,
        since_stream_id: i64,
        limit: i64,
    ) -> Result<Vec<QuarantinedMediaChange>, ApiError> {
        self.quarantine_change_storage.get_changes_by_media(media_id, since_stream_id, limit).await
    }

    /// List quarantine changes across all media (global stream).
    ///
    /// Backs the `GET /_synapse/admin/v1/media/quarantine_changes` admin
    /// endpoint. Returns changes with `stream_id > since_stream_id`, ordered
    /// ascending, capped by `limit`.
    #[instrument(skip(self))]
    pub async fn get_global_media_quarantine_changes(
        &self,
        since_stream_id: i64,
        limit: i64,
    ) -> Result<Vec<QuarantinedMediaChange>, ApiError> {
        self.quarantine_change_storage.get_quarantined_media_changes(since_stream_id, limit).await
    }

    // ───────────────────────────────────────────────────────────────────────────
    // Admin quarantine management endpoints
    // ───────────────────────────────────────────────────────────────────────────

    /// Quarantine a media item for a specific server.
    ///
    /// Backs `POST /_synapse/admin/v1/media/quarantine/{server_name}/{media_id}`.
    /// Returns the stream_id of the quarantine change record.
    #[instrument(skip(self))]
    pub async fn quarantine_media(&self, server_name: &str, media_id: &str, changed_by: &str) -> Result<i64, ApiError> {
        let now_ts = current_timestamp_millis();

        // 先落状态再记审计：`set_media_quarantine_status` 的 bool 就是"这条媒体存在吗"。
        // 旧顺序会先写一条审计行，再对不存在的媒体 UPDATE 0 行并返回 200 —— 管理端
        // 得到一个"隔离成功"的假阳性，还留下指向不存在媒体的审计记录。
        let existed =
            self.quarantine_change_storage.set_media_quarantine_status(media_id, server_name, "quarantined").await?;
        if !existed {
            return Err(ApiError::not_found(format!("Media {media_id} not found on {server_name}")));
        }

        let stream_id = self
            .quarantine_change_storage
            .record_media_quarantine_change(media_id, server_name, "quarantine", changed_by, now_ts)
            .await?;

        Ok(stream_id)
    }

    /// Unquarantine a media item for a specific server.
    ///
    /// Backs `POST /_synapse/admin/v1/media/unquarantine/{server_name}/{media_id}`.
    /// Returns the stream_id of the unquarantine change record.
    #[instrument(skip(self))]
    pub async fn unquarantine_media(
        &self,
        server_name: &str,
        media_id: &str,
        changed_by: &str,
    ) -> Result<i64, ApiError> {
        let now_ts = current_timestamp_millis();

        // 同 `quarantine_media`：先落状态，`false` 表示媒体不存在（404），不留假审计行。
        let existed = self.quarantine_change_storage.set_media_quarantine_status(media_id, server_name, "").await?;
        if !existed {
            return Err(ApiError::not_found(format!("Media {media_id} not found on {server_name}")));
        }

        let stream_id = self
            .quarantine_change_storage
            .record_media_quarantine_change(media_id, server_name, "unquarantine", changed_by, now_ts)
            .await?;

        Ok(stream_id)
    }

    /// Quarantine media in a room.
    ///
    /// First verifies that the media is in the room (by checking room_events),
    /// then records the quarantine change and updates the status.
    ///
    /// Backs `POST /_synapse/admin/v1/rooms/{roomId}/media/quarantine`.
    /// If `user_id` is provided, only that user's media in the room is affected.
    #[instrument(skip(self), fields(room_id, user_id))]
    pub async fn quarantine_room_media(
        &self,
        room_id: &str,
        user_id: Option<&str>,
        changed_by: &str,
    ) -> Result<i64, ApiError> {
        // Get all media in the room
        let page = self.storage.get_room_media(room_id, 1000, None).await?;

        let now_ts = current_timestamp_millis();
        let media_ids = Self::room_media_ids(&page, user_id);
        let server_name = self.server_name.as_str();

        let Some(last_stream_id) = self
            .quarantine_change_storage
            .record_media_quarantine_changes_batch(&media_ids, server_name, "quarantine", changed_by, now_ts)
            .await?
        else {
            return Err(ApiError::not_found("No media found in room".to_string()));
        };

        self.quarantine_change_storage
            .set_media_quarantine_status_batch(&media_ids, server_name, "quarantined")
            .await?;

        Ok(last_stream_id)
    }

    /// Unquarantine media in a room.
    ///
    /// First verifies that the media is in the room (by checking room_events),
    /// then records the unquarantine change and clears the quarantine status.
    ///
    /// Backs `POST /_synapse/admin/v1/rooms/{roomId}/media/unquarantine`.
    /// If `user_id` is provided, only that user's media in the room is affected.
    #[instrument(skip(self), fields(room_id, user_id))]
    pub async fn unquarantine_room_media(
        &self,
        room_id: &str,
        user_id: Option<&str>,
        changed_by: &str,
    ) -> Result<i64, ApiError> {
        // Get all media in the room
        let page = self.storage.get_room_media(room_id, 1000, None).await?;

        let now_ts = current_timestamp_millis();
        let media_ids = Self::room_media_ids(&page, user_id);
        let server_name = self.server_name.as_str();

        let Some(last_stream_id) = self
            .quarantine_change_storage
            .record_media_quarantine_changes_batch(&media_ids, server_name, "unquarantine", changed_by, now_ts)
            .await?
        else {
            return Err(ApiError::not_found("No media found in room".to_string()));
        };

        self.quarantine_change_storage.set_media_quarantine_status_batch(&media_ids, server_name, "").await?;

        Ok(last_stream_id)
    }

    /// Media ids from a room page, optionally narrowed to one uploader.
    fn room_media_ids(page: &AdminMediaPage, user_id: Option<&str>) -> Vec<String> {
        page.media
            .iter()
            .filter(|media| user_id.is_none_or(|uid| media.uploader_user_id.as_deref() == Some(uid)))
            .map(|media| media.media_id.clone())
            .collect()
    }

    /// Protect media from automatic quarantine.
    ///
    /// Sets the quarantine_status to "protected" which prevents automatic re-quarantine.
    ///
    /// Backs `POST /_synapse/admin/v1/media/protect/{serverName}/{mediaId}`.
    #[instrument(skip(self), fields(media_id))]
    pub async fn protect_media(&self, server_name: &str, media_id: &str, changed_by: &str) -> Result<i64, ApiError> {
        let now_ts = current_timestamp_millis();

        // 同 `quarantine_media`：不存在的媒体必须 404，而不是 200 + 孤儿审计行。
        let existed =
            self.quarantine_change_storage.set_media_quarantine_status(media_id, server_name, "protected").await?;
        if !existed {
            return Err(ApiError::not_found(format!("Media {media_id} not found on {server_name}")));
        }

        let stream_id = self
            .quarantine_change_storage
            .record_media_quarantine_change(media_id, server_name, "protect", changed_by, now_ts)
            .await?;

        Ok(stream_id)
    }

    // ───────────────────────────────────────────────────────────────────────────
    // U-5 missing endpoint implementations
    // ───────────────────────────────────────────────────────────────────────────

    /// Quarantine all local media uploaded by a given user.
    ///
    /// Backs `POST /_synapse/admin/v1/user/{user_id}/media/quarantine`.
    /// Records the quarantine action in the audit stream.
    #[instrument(skip(self), fields(user_id))]
    pub async fn quarantine_user_media(&self, user_id: &str, changed_by: &str) -> Result<i64, ApiError> {
        let now_ts = current_timestamp_millis();

        // Get canonical user ID first (validates user exists)
        let user = self.user_service.get_user_or_not_found(user_id).await?;

        // Quarantine all media for this user
        let count = self.storage.quarantine_user_media(&user.user_id).await?;

        if count == 0 {
            return Err(ApiError::not_found(format!("No media found for user {}", user_id)));
        }

        // Record the quarantine change in the audit stream
        let stream_id = self
            .quarantine_change_storage
            .record_media_quarantine_change(
                &format!("user:{}/*", user.user_id),
                self.server_name.as_str(),
                "quarantine_by_user",
                changed_by,
                now_ts,
            )
            .await?;

        Ok(stream_id)
    }

    /// Batch-delete local media by policy: created before `before_ts` OR larger than `max_size`.
    ///
    /// Backs `POST /_synapse/admin/v1/media/delete`.
    /// Both parameters are optional; a value of `0` disables that dimension, but **at least one
    /// of them must be positive**. With both disabled the storage predicate selects nothing, so
    /// the request would be a silent no-op — treated as a caller mistake and rejected with 400.
    /// Negative values are rejected for the same reason (`size > -1` matches every row).
    /// Protected and quarantined rows are skipped.
    #[instrument(skip(self))]
    pub async fn delete_media_by_policy(&self, before_ts: i64, max_size: i64) -> Result<u64, ApiError> {
        if before_ts < 0 || max_size < 0 {
            return Err(ApiError::bad_request("before_ts and max_size must not be negative"));
        }
        if before_ts == 0 && max_size == 0 {
            return Err(ApiError::bad_request(
                "at least one of before_ts or max_size must be set; refusing to delete every local media item",
            ));
        }

        let deleted = self.storage.delete_media_by_policy(before_ts, max_size).await?;
        Ok(deleted)
    }

    /// Purge cached remote media that has not been accessed since `before_ts`.
    ///
    /// Backs `POST /_synapse/admin/v1/purge_media_cache`.
    /// In this implementation only local media exists, so this degrades to
    /// deleting local media that matches the access-time policy.
    ///
    /// `before_ts` is mandatory and must be a positive Unix millisecond timestamp: the storage
    /// predicate also matches rows whose `last_accessed_at` is `NULL` (locally uploaded media
    /// that was never fetched back), so `before_ts = 0` would delete every never-accessed item.
    #[instrument(skip(self))]
    pub async fn purge_media_cache(&self, before_ts: i64) -> Result<u64, ApiError> {
        if before_ts <= 0 {
            return Err(ApiError::bad_request(
                "before_ts is required and must be a positive Unix millisecond timestamp",
            ));
        }

        let purged = self.storage.purge_media_cache(before_ts).await?;
        Ok(purged)
    }

    /// Clear the `protected` status on a media row so it can be quarantined
    /// or deleted by policy again.
    ///
    /// Backs `POST /_synapse/admin/v1/media/unprotect/{media_id}`.
    #[instrument(skip(self), fields(media_id))]
    pub async fn unprotect_media(&self, media_id: &str, changed_by: &str) -> Result<i64, ApiError> {
        let now_ts = current_timestamp_millis();

        // First verify the media exists
        let media = self.storage.get_media_info(media_id).await?;
        if media.is_none() {
            return Err(ApiError::not_found(format!("Media {} not found", media_id)));
        }

        // Unprotect the media
        let result = self.storage.unprotect_media(media_id, changed_by).await?;

        if result == 0 {
            return Err(ApiError::not_found(format!("Media {} was not protected", media_id)));
        }

        // Record the unprotect change in the audit stream
        let server_name = self.server_name.as_str();
        let stream_id = self
            .quarantine_change_storage
            .record_media_quarantine_change(media_id, server_name, "unprotect", changed_by, now_ts)
            .await?;

        Ok(stream_id)
    }
}

#[cfg(test)]
mod tests;
