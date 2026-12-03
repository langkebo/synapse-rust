//! 媒体下载路径：`GET` 的流式句柄与 `HEAD` 的元数据探测。
//!
//! 拆分自 `media/mod.rs`：`check_file_size_ratchet.py` 冻结了父文件上限（只许缩小），
//! 新增下载路径按域挂到子模块。两者共用父模块的响应头构造与类型嗅探。

use super::{
    build_media_response_headers, guess_content_type, MediaDomainService, MediaResponseHeaders, MediaStreamPayload,
};
use serde_json::Value;
use synapse_common::ApiError;

impl MediaDomainService {
    /// Stream-oriented variant of [`Self::download_media`].
    ///
    /// Instead of reading the entire file into a `Vec<u8>`, this method opens
    /// the file with `tokio::fs::File` and returns a [`MediaStreamPayload`]
    /// containing the file handle plus pre-built HTTP headers.  The web layer
    /// converts the handle to a streaming HTTP body, avoiding OOM on large
    /// media downloads.
    ///
    /// Content-type is resolved from stored metadata when available; otherwise
    /// a small prefix (first 1 KB) is read for magic-byte detection and the
    /// file is seeked back to position 0 before returning.
    pub async fn download_media_stream(
        &self,
        server_name: &str,
        media_id: &str,
        response_filename: Option<&str>,
    ) -> Result<MediaStreamPayload, ApiError> {
        let file_path = self
            .media_service
            .get_media_file_path(server_name, media_id)
            .await
            .ok_or_else(|| ApiError::not_found("Media not found".to_string()))?;

        let file = tokio::fs::File::open(&file_path).await.map_err(|e| {
            // A concurrent delete between path resolution and open is a
            // legitimate "gone" condition, not a server fault.
            if e.kind() == std::io::ErrorKind::NotFound {
                ApiError::not_found("Media not found".to_string())
            } else {
                ApiError::internal_with_cause("Failed to open media file", e)
            }
        })?;

        let content_length =
            file.metadata().await.map_err(|e| ApiError::internal_with_cause("Failed to stat media file", e))?.len();

        let metadata = self.media_service.get_media_metadata(server_name, media_id).await.unwrap_or(Value::Null);

        let stored_content_type =
            metadata.get("content_type").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(|s| s.to_string());

        let stored_filename =
            metadata.get("filename").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(|s| s.to_string());
        let response_filename = response_filename.or(stored_filename.as_deref());

        // Determine content type: prefer stored metadata, fall back to
        // magic-byte detection from a small prefix read.
        let content_type = if let Some(ct) = stored_content_type {
            ct
        } else {
            // Read up to 1 KB for type detection, then seek back to start.
            use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};

            let mut file_for_detection = file;
            let mut prefix = vec![0u8; 1024];
            let n = file_for_detection.read(&mut prefix).await.unwrap_or(0);
            prefix.truncate(n);
            if let Err(e) = file_for_detection.seek(SeekFrom::Start(0)).await {
                tracing::debug!(error = %e, "failed to seek media file after type detection; reopening anyway");
            }

            guess_content_type(stored_filename.as_deref().unwrap_or(media_id), &prefix).to_string()
        };

        let headers = build_media_response_headers(content_type, content_length as usize, response_filename);

        // Re-open the file to ensure a clean handle at position 0.
        // (The detection read may have consumed bytes even after seek.)
        let file = tokio::fs::File::open(&file_path).await.map_err(|e| {
            // The file may have been deleted between the detection read and
            // this re-open; treat as 404 rather than 500.
            if e.kind() == std::io::ErrorKind::NotFound {
                ApiError::not_found("Media not found".to_string())
            } else {
                ApiError::internal_with_cause("Failed to reopen media file for streaming", e)
            }
        })?;

        Ok(MediaStreamPayload { file, content_length, headers })
    }

    /// Metadata-only variant of [`Self::download_media_stream`] for `HEAD` requests.
    ///
    /// Resolves the path and its size with a `stat` and never opens the media
    /// file, so a `HEAD` probe costs one metadata query instead of a read of
    /// the object. With no file handle there is no magic-byte detection: a
    /// missing stored content type falls back to name-based guessing (unknown
    /// extensions yield `application/octet-stream`), which is the same answer a
    /// `GET` gives whenever the object has no recognised extension.
    pub async fn download_media_headers(
        &self,
        server_name: &str,
        media_id: &str,
        response_filename: Option<&str>,
    ) -> Result<MediaResponseHeaders, ApiError> {
        let file_path = self
            .media_service
            .get_media_file_path(server_name, media_id)
            .await
            .ok_or_else(|| ApiError::not_found("Media not found".to_string()))?;

        // `metadata()` is a stat, not an open — HEAD must not touch file contents.
        let content_length = tokio::fs::metadata(&file_path)
            .await
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    ApiError::not_found("Media not found".to_string())
                } else {
                    ApiError::internal_with_cause("Failed to stat media file", e)
                }
            })?
            .len() as usize;

        let metadata = self.media_service.get_media_metadata(server_name, media_id).await.unwrap_or(Value::Null);

        let stored_content_type =
            metadata.get("content_type").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(|s| s.to_string());

        let stored_filename =
            metadata.get("filename").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(|s| s.to_string());
        let response_filename = response_filename.or(stored_filename.as_deref());

        let content_type = stored_content_type
            .unwrap_or_else(|| guess_content_type(stored_filename.as_deref().unwrap_or(media_id), &[]).to_string());

        Ok(build_media_response_headers(content_type, content_length, response_filename))
    }
}
