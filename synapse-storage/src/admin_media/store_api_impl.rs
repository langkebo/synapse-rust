use super::*;

#[async_trait]
impl AdminMediaStoreApi for AdminMediaStorage {
    async fn get_all_media(&self, limit: i64, cursor: Option<MediaCursor>) -> Result<AdminMediaPage, ApiError> {
        self.get_all_media(limit, cursor).await
    }

    async fn get_media_info(&self, media_id: &str) -> Result<Option<AdminMediaInfo>, ApiError> {
        self.get_media_info(media_id).await
    }

    async fn delete_media(&self, media_id: &str) -> Result<bool, ApiError> {
        self.delete_media(media_id).await
    }

    async fn get_media_quota(&self) -> Result<AdminMediaQuotaSummary, ApiError> {
        self.get_media_quota().await
    }

    async fn get_user_media(
        &self,
        user_id: &str,
        limit: i64,
        cursor: Option<MediaCursor>,
    ) -> Result<AdminMediaPage, ApiError> {
        self.get_user_media(user_id, limit, cursor).await
    }

    async fn delete_user_media(&self, user_id: &str) -> Result<u64, ApiError> {
        self.delete_user_media(user_id).await
    }

    async fn get_room_media(
        &self,
        room_id: &str,
        limit: i64,
        cursor: Option<MediaCursor>,
    ) -> Result<AdminMediaPage, ApiError> {
        self.get_room_media(room_id, limit, cursor).await
    }

    async fn delete_room_media(&self, room_id: &str, media_id: &str) -> Result<bool, ApiError> {
        self.delete_room_media(room_id, media_id).await
    }

    // ───────────────────────────────────────────────────────────────────────────
    // U-5 missing endpoint trait delegations
    // ───────────────────────────────────────────────────────────────────────────

    async fn quarantine_user_media(&self, user_id: &str) -> Result<i64, ApiError> {
        self.quarantine_user_media(user_id).await
    }

    async fn delete_media_by_policy(&self, before_ts: i64, max_size: i64) -> Result<u64, ApiError> {
        self.delete_media_by_policy(before_ts, max_size).await
    }

    async fn purge_media_cache(&self, before_ts: i64) -> Result<u64, ApiError> {
        self.purge_media_cache(before_ts).await
    }

    async fn unprotect_media(&self, media_id: &str, changed_by: &str) -> Result<i64, ApiError> {
        self.unprotect_media(media_id, changed_by).await
    }
}
