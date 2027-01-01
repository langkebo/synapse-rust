use super::*;

impl MediaService {
    /// Best-effort index row for one generated thumbnail variant.
    ///
    /// The file on disk stays the source of truth for serving; this row is the
    /// queryable index of what has been generated, so failures are logged and
    /// swallowed — a request must never fail because the index is unwritable.
    ///
    /// `width` / `height` are the clamped request dimensions (identical to the
    /// cache key and the file name), not the decoded output size (which
    /// `Scale` may shrink to preserve aspect ratio); see
    /// [`AdminMediaStorage::upsert_thumbnail`].
    pub(super) async fn register_thumbnail(
        &self,
        media_id: &str,
        width: u32,
        height: u32,
        method: &str,
        animated: bool,
        size: i64,
    ) {
        let Some(storage) = &self.admin_media_storage else {
            return;
        };
        let (Ok(width), Ok(height)) = (i32::try_from(width), i32::try_from(height)) else {
            ::tracing::warn!(
                media_id = %media_id,
                width,
                height,
                "Thumbnail dimensions exceed INTEGER range; skipping index row"
            );
            return;
        };
        let content_type = if animated { "image/webp" } else { "image/jpeg" };
        if let Err(e) = storage
            .upsert_thumbnail(media_id, width, height, method, content_type, size, current_timestamp_millis(), animated)
            .await
        {
            ::tracing::error!(
                media_id = %media_id,
                width,
                height,
                method = %method,
                animated,
                error = %e,
                "Failed to record thumbnail index row"
            );
        }
    }
}
