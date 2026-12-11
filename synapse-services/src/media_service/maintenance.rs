//! 维护面：链接预览、删除媒体与清理媒体缓存。

use super::*;

impl MediaService {
    /// See [`preview_url`].
    ///
    /// Fetches `url` and returns the OpenGraph fields that can be read without
    /// touching media storage (`og:title`, `og:description`); see
    /// [`crate::url_preview`] for the SSRF pinning, redirect and size rules.
    ///
    /// `first_hop` is the caller's own resolution of `url` (PERF-13): passing it in
    /// means the address that was checked is the address fetched, without a second
    /// DNS lookup. Redirect hops are always resolved here.
    ///
    /// **History worth keeping**: this used to be a stub that echoed the caller's
    /// own `url` back. Before that it fabricated `og:title` / `og:description` and
    /// an `og:image` of `format!("{url}/preview.png")` — a resource that does not
    /// exist — so clients rendered a **made-up link preview** for every URL. That
    /// is why the empty-preview case now answers `{}` instead of inventing fields:
    /// "no preview" is a legitimate answer, "wrong preview" is not.
    ///
    /// `og:image` is still not emitted, and deliberately so: producing it correctly
    /// means downloading the image, storing it as media, and **refusing to preview
    /// it when it hashes to quarantined content**. Until that pipeline exists,
    /// emitting a remote `http(s)` URL would violate the response shape (clients
    /// expect `mxc://`) and emitting a half-checked `mxc://` would be worse.
    pub async fn preview_url(
        &self,
        url: &str,
        first_hop: Option<&crate::url_preview::VerifiedFirstHop>,
        blacklist: &[String],
    ) -> ApiResult<serde_json::Value> {
        crate::url_preview::ensure_http_scheme(url)?;
        Ok(crate::url_preview::fetch_open_graph(
            url,
            first_hop,
            blacklist,
            crate::url_preview::PreviewLimits::default(),
        )
        .await)
    }

    /// See [`delete_media`].
    pub async fn delete_media(&self, server_name: &str, media_id: &str) -> ApiResult<()> {
        Self::validate_media_id(media_id)?;
        let file_name = self
            .find_media_file_name(media_id)
            .await?
            .ok_or_else(|| ApiError::not_found("Media not found".to_string()))?;
        let path = self.media_path.join(&file_name);

        let removal = tokio::task::spawn_blocking(move || std::fs::remove_file(&path))
            .await
            .map_err(|e| ApiError::internal_with_cause("Task error", e))?;

        removal.map_err(|e| ApiError::not_found(format!("Failed to delete media file: {e}")))?;

        // 原文件已删，缩略图既无来源也再不会被命中：文件和索引一并清掉。
        let removed_thumbnails = self.delete_thumbnail_files(media_id).await;
        if let Some(storage) = &self.admin_media_storage {
            if let Err(e) = storage.delete_thumbnails_for_media(media_id).await {
                ::tracing::error!(media_id = %media_id, error = %e, "Failed to delete thumbnail index rows");
            }
        }

        ::tracing::info!(
            media_id = %media_id,
            file_name = %file_name,
            server_name = %server_name,
            removed_thumbnails,
            "Deleted media"
        );
        Ok(())
    }

    /// See [`purge_media_cache`].
    pub async fn purge_media_cache(&self, before_ts: i64) -> Result<u64, ApiError> {
        let media_path = self.media_path.clone();
        let thumbnail_path = self.thumbnail_path.clone();
        let before_time = std::time::UNIX_EPOCH + std::time::Duration::from_millis(before_ts as u64);
        let mut deleted_count = 0u64;

        let media_deleted = tokio::task::spawn_blocking(move || {
            let mut count = 0u64;
            if let Ok(entries) = std::fs::read_dir(&media_path) {
                for entry in entries.flatten() {
                    if let Ok(metadata) = entry.metadata() {
                        if let Ok(modified) = metadata.modified() {
                            if modified < before_time {
                                let file_name = entry.file_name().to_string_lossy().to_string();
                                if let Err(e) = std::fs::remove_file(entry.path()) {
                                    ::tracing::warn!(
                                        error = %e,
                                        file_name = %file_name,
                                        before_ts,
                                        "Failed to delete cached media"
                                    );
                                } else {
                                    count += 1;
                                }
                            }
                        }
                    }
                }
            }
            count
        })
        .await
        .map_err(|e| ApiError::internal_with_cause("Task error", e))?;

        deleted_count += media_deleted;

        let thumb_deleted = tokio::task::spawn_blocking(move || {
            let mut count = 0u64;
            if let Ok(entries) = std::fs::read_dir(&thumbnail_path) {
                for entry in entries.flatten() {
                    if let Ok(metadata) = entry.metadata() {
                        if let Ok(modified) = metadata.modified() {
                            if modified < before_time {
                                let file_name = entry.file_name().to_string_lossy().to_string();
                                if let Err(e) = std::fs::remove_file(entry.path()) {
                                    ::tracing::warn!(
                                        error = %e,
                                        file_name = %file_name,
                                        before_ts,
                                        "Failed to delete cached thumbnail"
                                    );
                                } else {
                                    count += 1;
                                }
                            }
                        }
                    }
                }
            }
            count
        })
        .await
        .map_err(|e| ApiError::internal_with_cause("Task error", e))?;

        deleted_count += thumb_deleted;

        // 缩略图文件已按 mtime 删除，索引行同步按同一阈值清理，避免索引指向已不存在的文件。
        if let Some(storage) = &self.admin_media_storage {
            if let Err(e) = storage.delete_thumbnails_before(before_ts).await {
                ::tracing::error!(error = %e, before_ts, "Failed to purge thumbnail index rows");
            }
        }

        ::tracing::info!(deleted_count, before_ts, "Purged media cache");
        Ok(deleted_count)
    }
}
