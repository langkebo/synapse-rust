//! 媒体查找与读取：负缓存、磁盘文件名解析、下载与元信息。

use super::*;

impl MediaService {
    /// 记录一次媒体文件查找指标；`metrics` 未装配时为空操作。
    pub(super) fn record_lookup_metric(&self, name: &str) {
        if let Some(metrics) = &self.metrics {
            metrics.inc_counter(name);
        }
    }

    /// 判断 `media_id` 是否命中负缓存；条目过期时顺手删除。
    pub(super) async fn negative_cache_hit(&self, media_id: &str) -> bool {
        let mut cache = self.negative_cache.write().await;
        match cache.get(media_id) {
            Some(expires_at) if *expires_at > std::time::Instant::now() => true,
            Some(_) => {
                cache.remove(media_id);
                false
            }
            None => false,
        }
    }

    /// 记住一次「文件不存在」的结论，容量满时淘汰任意一条。
    pub(super) async fn remember_negative(&self, media_id: &str) {
        let mut cache = self.negative_cache.write().await;
        if cache.len() >= MAX_NEGATIVE_CACHE_ENTRIES && !cache.contains_key(media_id) {
            if let Some(evicted) = cache.keys().next().cloned() {
                cache.remove(&evicted);
            }
        }
        cache.insert(media_id.to_string(), std::time::Instant::now() + NEGATIVE_CACHE_TTL);
    }

    /// 清除负缓存条目。落盘成功后必须调用，否则刚写入的文件会被自己的负缓存挡住。
    pub(super) async fn forget_negative(&self, media_id: &str) {
        self.negative_cache.write().await.remove(media_id);
    }

    /// 把 `media_id` 解析为磁盘文件名。
    ///
    /// BE-03：磁盘文件名就是 `media_id`（`validate_media_id` 已禁止路径分隔符），
    /// 所以查找只做一次 `stat`，不再像旧实现那样 `read_dir` 线性扫描整个媒体目录。
    pub(super) async fn find_media_file_name(&self, media_id: &str) -> ApiResult<Option<String>> {
        Self::validate_media_id(media_id)?;
        if self.negative_cache_hit(media_id).await {
            self.record_lookup_metric("media_file_lookup_negative_cache_hits_total");
            return Ok(None);
        }
        self.record_lookup_metric("media_file_lookup_total");
        // `try_exists` 把「不存在」与「stat 失败」都折叠成 false：两者都按 404 处理，
        // 不把权限 / IO 错误作为 500 泄漏给客户端。
        if tokio::fs::try_exists(self.media_path.join(media_id)).await.unwrap_or(false) {
            self.record_lookup_metric("media_file_lookup_hits_total");
            return Ok(Some(media_id.to_string()));
        }
        self.remember_negative(media_id).await;
        self.record_lookup_metric("media_file_lookup_misses_total");
        Ok(None)
    }

    /// Returns the file system path for a media item **without** reading the
    /// file content into memory.  This is the streaming-friendly alternative
    /// to [`get_media`]; the caller can open the returned path with
    /// `tokio::fs::File::open` and stream it via `ReaderStream`.
    ///
    /// Returns `None` if the media_id fails validation or no matching file is
    /// found on disk.
    pub async fn get_media_file_path(&self, _server_name: &str, media_id: &str) -> Option<std::path::PathBuf> {
        if Self::validate_media_id(media_id).is_err() {
            return None;
        }
        let file_name = self.find_media_file_name(media_id).await.ok().flatten()?;
        Some(self.media_path.join(file_name))
    }

    /// See [`download_media`].
    pub async fn download_media(&self, _server_name: &str, media_id: &str) -> Result<Vec<u8>, ApiError> {
        Self::validate_media_id(media_id)?;
        self.get_media(_server_name, media_id).await.ok_or(ApiError::not_found("Media not found".to_string()))
    }

    /// See [`get_media_metadata`].
    pub async fn get_media_metadata(&self, _server_name: &str, media_id: &str) -> Option<serde_json::Value> {
        if Self::validate_media_id(media_id).is_err() {
            return None;
        }

        if let Some(storage) = &self.admin_media_storage {
            match storage.get_media_info(media_id).await {
                Ok(Some(media)) => {
                    return Some(serde_json::json!({
                        "media_id": media_id,
                        "content_type": media.content_type,
                        "filename": media.file_name,
                        "size": media.size,
                        "uploader_user_id": media.uploader_user_id
                    }));
                }
                Ok(None) => {}
                Err(e) => {
                    ::tracing::warn!(
                        media_id = %media_id,
                        error = %e,
                        "Failed to load media metadata from database; falling back to filesystem lookup"
                    );
                }
            }
        }

        let file_name = self.find_media_file_name(media_id).await.ok().flatten()?;
        // Recover the user-supplied original filename from the on-disk name
        // which is stored as `<media_id>_<original>` (or `<media_id>.<ext>` for
        // extension-only files).  This makes the filesystem fallback
        // deterministic and avoids leaking the internal media_id into
        // `Content-Disposition`.
        let original =
            file_name.strip_prefix(media_id).and_then(|s| s.strip_prefix('_').or_else(|| s.strip_prefix('.')));
        Some(serde_json::json!({
            "media_id": media_id,
            "content_uri": format!("/_matrix/media/v3/download/{}", file_name),
            "filename": original.unwrap_or(&file_name)
        }))
    }
    /// See [`get_media_info`].
    pub async fn get_media_info(&self, server_name: &str, media_id: &str) -> ApiResult<serde_json::Value> {
        Self::validate_media_id(media_id)?;
        let file_name = self
            .find_media_file_name(media_id)
            .await?
            .ok_or_else(|| ApiError::not_found("Media not found".to_string()))?;
        let path = self.media_path.join(&file_name);

        let metadata = tokio::task::spawn_blocking(move || std::fs::metadata(path))
            .await
            .map_err(|e| ApiError::internal_with_cause("Task error", e))?
            .map_err(|e| ApiError::internal_with_cause("Failed to read media metadata", e))?;

        let parts: Vec<&str> = file_name.split('.').collect();
        let uploader = if parts.len() >= 3 {
            parts[1].replace("_at_", "@").replace("_col_", ":").replace("_dot_", ".")
        } else {
            String::new()
        };
        let created_at = metadata
            .created()
            .map_or(0, |t| t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64));

        Ok(serde_json::json!({
            "media_id": media_id,
            "server_name": server_name,
            "content_uri": synapse_common::media_locator::MediaLocator {
                server_name: server_name.to_string(),
                media_id: media_id.to_string(),
            }.to_mxc_url(),
            "filename": file_name,
            "size": metadata.len(),
            "uploader": uploader,
            "created_at": created_at
        }))
    }
}
