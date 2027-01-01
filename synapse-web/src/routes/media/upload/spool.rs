use super::*;

/// Bytes kept from the head of the body so `infer` can sniff the MIME type.
const SNIFF_PREFIX_BYTES: usize = 8192;

/// A request body spooled to a temp file inside the media directory.
pub(super) struct SpooledUpload {
    pub(super) path: std::path::PathBuf,
    pub(super) size: usize,
    /// Leading bytes of the body, for MIME sniffing only.
    pub(super) prefix: Vec<u8>,
}

impl Drop for SpooledUpload {
    fn drop(&mut self) {
        // 扫描失败、提前返回或请求被取消时也必须清理临时文件。
        if let Err(error) = std::fs::remove_file(&self.path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    path = %self.path.display(),
                    %error,
                    "Failed to remove spooled upload temp file on drop"
                );
            }
        }
    }
}

/// Spool `body` to a temp file while counting bytes (P3-5).
///
/// The handlers used to extract `Bytes`, so a single upload held
/// `max_upload_size` of heap and the peak scaled with concurrent uploads.
/// Streaming keeps peak memory at one body chunk; the temp file lives in the
/// media directory so committing it is a rename, not a second copy.
///
/// `max_upload_size` is enforced here because axum's `DefaultBodyLimit` only
/// applies to body-collecting extractors.
pub(super) async fn spool_upload_body(ctx: &MediaContext, body: axum::body::Body) -> Result<SpooledUpload, ApiError> {
    use futures::StreamExt as _;
    use tokio::io::AsyncWriteExt as _;

    let limit = ctx.config.server.max_upload_size as usize;
    let path = ctx.media_domain_service.new_upload_temp_path().await?;

    let result = async {
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create upload temp file", e))?;
        let mut stream = body.into_data_stream();
        let mut size = 0usize;
        let mut prefix: Vec<u8> = Vec::new();

        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| ApiError::bad_request(format!("Failed to read upload body: {e}")))?;
            size = size.saturating_add(chunk.len());
            if size > limit {
                return Err(ApiError::too_large(format!(
                    "Uploaded content exceeds the maximum allowed size of {limit} bytes"
                )));
            }
            if prefix.len() < SNIFF_PREFIX_BYTES {
                let take = (SNIFF_PREFIX_BYTES - prefix.len()).min(chunk.len());
                prefix.extend_from_slice(&chunk[..take]);
            }
            file.write_all(&chunk)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to write upload temp file", e))?;
        }
        file.flush().await.map_err(|e| ApiError::internal_with_cause("Failed to flush upload temp file", e))?;
        drop(file);

        if size == 0 {
            return Err(ApiError::bad_request("No file content provided".to_string()));
        }
        Ok(SpooledUpload { path: path.clone(), size, prefix })
    }
    .await;

    if result.is_err() {
        drop(tokio::fs::remove_file(&path).await);
    }
    result
}

/// Delete a spooled temp file after the store call failed (best effort).
pub(super) async fn discard_spooled(path: &std::path::Path) {
    drop(tokio::fs::remove_file(path).await);
}
