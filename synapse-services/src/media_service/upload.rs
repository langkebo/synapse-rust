//! Upload storage: buffered and spooled payloads, temp-file ownership, and the
//! single place that stores bytes under a known id.
//!
//! Split out of [`super`] so the streaming (P3-5) surface, the temp-file guard,
//! and `store_media_payload` stay together; the parent keeps the type definition
//! and every non-upload method.

use synapse_common::*;

use super::MediaService;

impl MediaService {
    /// See [`upload_media`], for content the HTTP layer has already spooled to
    /// `temp_path` inside the media directory.
    ///
    /// The spooled file is owned by this call: it is hard-linked into place on
    /// success (atomic, never overwrites an existing media ID) and deleted on
    /// every exit path.
    pub async fn upload_media_from_file(
        &self,
        user_id: &str,
        temp_path: std::path::PathBuf,
        size: usize,
        content_type: &str,
        filename: Option<&str>,
    ) -> ApiResult<serde_json::Value> {
        let media_id = random_string(32);
        self.store_media_payload(
            user_id,
            &media_id,
            UploadPayload::Spooled { path: temp_path, size },
            content_type,
            filename,
        )
        .await
    }

    /// See [`upload_media_with_id`], for content the HTTP layer has already
    /// spooled to `temp_path`.
    ///
    /// Same ownership contract as [`upload_media_from_file`]: the spooled file
    /// is hard-linked into place on success (never overwrites an existing media
    /// ID) and deleted on every exit path.
    pub async fn upload_media_with_id_from_file(
        &self,
        user_id: &str,
        media_id: &str,
        temp_path: std::path::PathBuf,
        size: usize,
        content_type: &str,
        filename: Option<&str>,
    ) -> ApiResult<serde_json::Value> {
        Self::validate_media_id(media_id)?;
        self.store_media_payload(
            user_id,
            media_id,
            UploadPayload::Spooled { path: temp_path, size },
            content_type,
            filename,
        )
        .await
    }

    /// Reserve a unique temp path *inside* the media directory, so the later
    /// rename into place stays on one filesystem (atomic, no second copy).
    pub async fn new_upload_temp_path(&self) -> ApiResult<std::path::PathBuf> {
        self.ensure_media_dir().await?;
        Ok(self.media_path.join(format!(".upload-{}.tmp", random_string(16))))
    }

    /// 按默认一小时阈值清理残留上传临时文件。
    pub async fn cleanup_stale_uploads(&self) -> ApiResult<u64> {
        self.cleanup_stale_upload_temp_files(std::time::Duration::from_secs(3600)).await
    }

    /// 清理媒体目录中超过 `max_age` 的 `.upload-*.tmp` 残留文件。
    ///
    /// 进程崩溃、请求取消或早期版本缺少 Drop guard 时会留下这些文件；启动时
    /// 与周期性清理任务调用本方法，防止临时文件不计入配额却无限增长。
    pub async fn cleanup_stale_upload_temp_files(&self, max_age: std::time::Duration) -> ApiResult<u64> {
        let media_path = self.media_path.clone();
        tokio::task::spawn_blocking(move || {
            let mut removed = 0u64;
            let entries = match std::fs::read_dir(&media_path) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
                Err(error) => {
                    return Err(ApiError::internal_with_cause(
                        "Failed to read media directory while cleaning temp uploads",
                        error,
                    ));
                }
            };
            let now = std::time::SystemTime::now();
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if !(name.starts_with(".upload-") && name.ends_with(".tmp")) {
                    continue;
                }
                let metadata = match entry.metadata() {
                    Ok(metadata) => metadata,
                    Err(error) => {
                        ::tracing::warn!(path = %entry.path().display(), %error, "Failed to stat upload temp entry");
                        continue;
                    }
                };
                if !metadata.is_file() {
                    continue;
                }
                let modified = match metadata.modified() {
                    Ok(modified) => modified,
                    Err(error) => {
                        ::tracing::warn!(path = %entry.path().display(), %error, "Failed to read upload temp file mtime");
                        continue;
                    }
                };
                let age = match now.duration_since(modified) {
                    Ok(age) => age,
                    Err(error) => {
                        ::tracing::warn!(path = %entry.path().display(), %error, "Upload temp file mtime is in the future");
                        continue;
                    }
                };
                if age >= max_age {
                    match std::fs::remove_file(entry.path()) {
                        Ok(()) => removed += 1,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => {
                            ::tracing::warn!(
                                path = %entry.path().display(),
                                %error,
                                "Failed to remove stale upload temp file"
                            );
                        }
                    }
                }
            }
            Ok(removed)
        })
        .await
        .map_err(|error| ApiError::internal_with_cause("Stale upload cleanup task panicked", error))?
    }

    pub(super) async fn store_media_with_id(
        &self,
        user_id: &str,
        media_id: &str,
        content: &[u8],
        content_type: &str,
        filename: Option<&str>,
    ) -> ApiResult<serde_json::Value> {
        self.store_media_payload(user_id, media_id, UploadPayload::Buffered(content), content_type, filename).await
    }

    /// Create the media directory if it is missing.
    async fn ensure_media_dir(&self) -> ApiResult<()> {
        if tokio::fs::try_exists(&self.media_path).await.unwrap_or(false) {
            return Ok(());
        }
        ::tracing::warn!(
            media_path = %self.media_path.display(),
            "Media path does not exist, attempting to create"
        );
        if let Err(e) = tokio::fs::create_dir_all(&self.media_path).await {
            ::tracing::error!(
                media_path = %self.media_path.display(),
                error = %e,
                "Failed to create media directory"
            );
            return Err(ApiError::internal("An internal error occurred".to_string()));
        }
        Ok(())
    }

    async fn store_media_payload(
        &self,
        user_id: &str,
        media_id: &str,
        payload: UploadPayload<'_>,
        content_type: &str,
        filename: Option<&str>,
    ) -> ApiResult<serde_json::Value> {
        let size = payload.size();
        // Deletes the spooled temp file on every exit path; a successful commit
        // hard-links it into place so the temp name is still owned by the guard.
        let _spooled_guard = match &payload {
            UploadPayload::Spooled { path, .. } => Some(SpooledTempFileGuard(Some(path.clone()))),
            UploadPayload::Buffered(_) => None,
        };
        // BE-03：磁盘文件名固定为 `media_id`，下载路径因此可以 O(1) 定位，
        // 不必再 `read_dir` 反查 `{media_id}.{ext}` / `{media_id}_{original}`。
        // 原始文件名与 content-type 只保留在元数据表和响应头里。
        let file_name = media_id.to_string();
        let file_path = self.media_path.join(&file_name);
        let media_path_display = self.media_path.display().to_string();

        ::tracing::info!(
            media_id = %media_id,
            user_id = %user_id,
            file_name = %file_name,
            content_type = %content_type,
            size = size,
            file_path = %file_path.display(),
            "Uploading media"
        );

        self.ensure_media_dir().await?;

        // 冲突检查不能被负缓存短路：多实例共享媒体目录时，旧实例的 404 负缓存
        // 不能覆盖磁盘上已存在的文件；真正的并发写入由下方 create_new/hard_link 兜底。
        if tokio::fs::try_exists(&file_path).await.unwrap_or(false) {
            return Err(ApiError::conflict(format!("Media ID already exists: {media_id}")));
        }

        // Hash-level automatic quarantine (U-3 §6.2 item 2). Upstream Synapse
        // (`media_repository.py`, release-v1.161) computes this hash on the
        // write path and asks `store.get_is_hash_quarantined`; a hit means this
        // upload is written straight into the quarantined state, so byte-
        // identical content never needs a second scanner round-trip.
        let content_hash = match &payload {
            UploadPayload::Buffered(content) => synapse_common::content_hash(content),
            UploadPayload::Spooled { path, .. } => {
                let path = path.clone();
                tokio::task::spawn_blocking(move || synapse_common::content_hash_file(&path))
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Hash task panicked", e))?
                    .map_err(|e| ApiError::internal_with_cause("Failed to hash uploaded content", e))?
            }
        };
        let hash_quarantined = match &self.admin_media_storage {
            Some(storage) => storage.get_is_hash_quarantined(&content_hash).await.map_err(|e| {
                // Fail-closed: if the quarantine ruling cannot be read, store
                // nothing. Treating a DB error as "not quarantined" would turn
                // an outage into a quarantine bypass.
                ::tracing::error!(
                    media_id = %media_id,
                    user_id = %user_id,
                    content_hash = %content_hash,
                    error = %e,
                    "Hash-quarantine lookup failed; refusing upload (fail-closed)"
                );
                ApiError::internal("An internal error occurred".to_string())
            })?,
            // Metadata storage disabled ⇒ quarantine bookkeeping is disabled,
            // exactly as before this change.
            None => false,
        };

        // Clone the path into the blocking task so the original stays available
        // for the fail-closed cleanup below.
        let file_path_for_write = file_path.clone();
        let write_result: Result<(), std::io::Error> = match payload {
            UploadPayload::Buffered(content) => {
                let content_vec = content.to_vec();
                tokio::task::spawn_blocking(move || {
                    use std::io::Write as _;
                    let mut file =
                        std::fs::OpenOptions::new().write(true).create_new(true).open(&file_path_for_write)?;
                    let result = file.write_all(&content_vec).and_then(|_| file.flush());
                    drop(file);
                    if let Err(error) = result {
                        if let Err(cleanup_error) = std::fs::remove_file(&file_path_for_write) {
                            ::tracing::warn!(
                                path = %file_path_for_write.display(),
                                error = %cleanup_error,
                                "Failed to remove partially written media file"
                            );
                        }
                        return Err(error);
                    }
                    Ok(())
                })
                .await
                .map_err(|e| ApiError::internal_with_cause("Write task panicked", e))?
            }
            // 用 hard_link 原子提交且不覆盖已有文件；临时文件随后由 guard 删除。
            UploadPayload::Spooled { path, .. } => {
                tokio::task::spawn_blocking(move || std::fs::hard_link(&path, &file_path_for_write))
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Write task panicked", e))?
            }
        };

        if let Err(e) = write_result {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                return Err(ApiError::conflict(format!("Media ID already exists: {media_id}")));
            }
            ::tracing::error!(
                media_id = %media_id,
                user_id = %user_id,
                file_name = %file_name,
                content_type = %content_type,
                size = size,
                error = %e,
                "Failed to save media file"
            );

            let error_msg = match e.kind() {
                std::io::ErrorKind::PermissionDenied => {
                    format!(
                        "Permission denied writing to media directory. Please run: chmod 755 {media_path_display} && chown -R synapse:synapse {media_path_display}"
                    )
                }
                std::io::ErrorKind::NotFound => {
                    format!("Media directory not found: {media_path_display}")
                }
                std::io::ErrorKind::StorageFull => "Storage full. Please free up disk space.".to_string(),
                _ => format!("Failed to save media: {e}"),
            };

            return Err(ApiError::internal(error_msg));
        }

        // 若其他路径曾把这个 media_id 记为未命中负缓存，落盘成功后必须清除，
        // 否则刚写完的文件会在 TTL 内被旧的负缓存挡住。
        self.forget_negative(media_id).await;

        ::tracing::info!(
            media_id = %media_id,
            user_id = %user_id,
            file_name = %file_name,
            content_type = %content_type,
            size = size,
            "Saved media file"
        );

        if let Some(storage) = &self.admin_media_storage {
            let now = current_timestamp_millis();
            // Known-quarantined content is still stored (upstream semantics),
            // but the row is written directly in the quarantined state so the
            // download path blocks it.
            let quarantine_status = hash_quarantined.then_some("quarantined");
            let upsert_result = storage
                .upsert_media_metadata(
                    media_id,
                    &self.server_name,
                    content_type,
                    filename.unwrap_or(&file_name),
                    size as i64,
                    user_id,
                    now,
                    Some(&content_hash),
                    quarantine_status,
                )
                .await;

            if let Err(e) = upsert_result {
                if hash_quarantined {
                    // `download_media` reads the file straight off disk and the
                    // quarantine check returns `false` for a missing row, so an
                    // orphaned file here would be served to non-admin users.
                    // Remove it and refuse the upload instead of failing open.
                    if let Err(cleanup_error) = tokio::fs::remove_file(&file_path).await {
                        ::tracing::error!(
                            media_id = %media_id,
                            file_path = %file_path.display(),
                            error = %cleanup_error,
                            "Failed to remove quarantined media file after metadata write failure"
                        );
                    }
                    ::tracing::error!(
                        media_id = %media_id,
                        user_id = %user_id,
                        content_hash = %content_hash,
                        error = %e,
                        "Hash is quarantined but its metadata row could not be written; refusing upload"
                    );
                    return Err(ApiError::internal("An internal error occurred".to_string()));
                }

                ::tracing::warn!(
                    media_id = %media_id,
                    user_id = %user_id,
                    file_name = %file_name,
                    content_type = %content_type,
                    error = %e,
                    "Failed to store media metadata in DB"
                );
            }
        }

        if hash_quarantined {
            ::tracing::warn!(
                media_id = %media_id,
                user_id = %user_id,
                content_hash = %content_hash,
                "Upload matched an already-quarantined content hash; stored in quarantined state without scanning"
            );
            if let Some(metrics) = &self.metrics {
                metrics.inc_counter("media_hash_quarantine_uploads_total");
            }
        }

        if let Some(queue) = &self.task_queue {
            let job = BackgroundJob::ProcessMedia { file_id: file_name.clone() };
            if let Err(e) = queue.submit(job).await {
                ::tracing::warn!(
                    media_id = %media_id,
                    user_id = %user_id,
                    file_name = %file_name,
                    error = %e,
                    "Failed to submit media processing task"
                );
            } else {
                ::tracing::info!(media_id = %media_id, file_name = %file_name, "Submitted media processing task");
            }
        }

        let media_url = synapse_common::media_locator::MediaLocator {
            server_name: self.server_name.clone(),
            media_id: media_id.to_string(),
        }
        .to_mxc_url();

        Ok(serde_json::json!({
            "content_uri": media_url,
            "media_id": media_id
        }))
    }
}

/// Where the bytes of an incoming upload live when they reach the storage layer.
enum UploadPayload<'a> {
    /// Fully buffered content: the in-memory API (`upload_media`), voice
    /// messages, and tests.
    Buffered(&'a [u8]),
    /// Spooled to a temp file in the media directory by the HTTP layer, which is
    /// what keeps peak memory flat instead of `max_upload_size`-sized.
    Spooled { path: std::path::PathBuf, size: usize },
}

impl UploadPayload<'_> {
    fn size(&self) -> usize {
        match self {
            Self::Buffered(content) => content.len(),
            Self::Spooled { size, .. } => *size,
        }
    }
}

/// Deletes a spooled temp file on every exit path (including after a successful hard-link commit).
struct SpooledTempFileGuard(Option<std::path::PathBuf>);

impl Drop for SpooledTempFileGuard {
    fn drop(&mut self) {
        let Some(path) = self.0.take() else { return };
        if let Err(e) = std::fs::remove_file(&path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                ::tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "Failed to remove spooled upload temp file"
                );
            }
        }
    }
}
