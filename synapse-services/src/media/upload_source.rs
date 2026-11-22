//! Streaming upload surface of the media domain service (P3-5).
//!
//! The HTTP layer spools a request body to a temp file and calls these entry
//! points; keeping them in one place makes it obvious that every streaming path
//! funnels into [`MediaDomainService::upload_media_with_id_accounted`], the only
//! place that stores bytes under a known id **and** bills the quota.

use serde_json::Value;
use synapse_common::ApiError;

use super::MediaDomainService;

impl MediaDomainService {
    /// Streaming counterpart of [`upload_media`]: `temp_path` is the file the
    /// HTTP layer already spooled the request body to (see
    /// [`MediaService::new_upload_temp_path`]), so this path never holds the
    /// whole body in memory. Quota accounting is identical.
    pub async fn upload_media_from_file(
        &self,
        user_id: &str,
        temp_path: std::path::PathBuf,
        size: usize,
        content_type: &str,
        filename: Option<&str>,
    ) -> Result<Value, ApiError> {
        let file_size = size as i64;
        self.ensure_upload_allowed(user_id, file_size, None).await?;

        let response =
            self.media_service.upload_media_from_file(user_id, temp_path, size, content_type, filename).await?;

        if let Some(media_id) = response
            .get("content_uri")
            .and_then(|value| value.as_str())
            .and_then(|content_uri| content_uri.rsplit('/').next())
        {
            self.record_upload_usage(user_id, media_id, file_size, content_type).await;
        }

        Ok(response)
    }

    /// Reserve a unique temp path for the HTTP layer to spool a request body to.
    ///
    /// Lives inside the media directory so committing the upload is a rename
    /// (atomic, same filesystem) rather than a second full-size copy.
    pub async fn new_upload_temp_path(&self) -> Result<std::path::PathBuf, ApiError> {
        self.media_service.new_upload_temp_path().await
    }

    /// Streaming counterpart of [`upload_media_with_id`]: `temp_path` is the
    /// file the HTTP layer already spooled the request body to.
    pub async fn upload_media_with_id_from_file(
        &self,
        user_id: &str,
        media_id: &str,
        temp_path: std::path::PathBuf,
        size: usize,
        content_type: &str,
        filename: Option<&str>,
    ) -> Result<Value, ApiError> {
        self.upload_media_with_id_accounted(
            user_id,
            media_id,
            UploadSource::Spooled { path: temp_path, size },
            content_type,
            filename,
            None,
        )
        .await
    }

    /// The only place that stores a file under a known id **and** bills it.
    ///
    /// FUNC-03: keeping the quota check and the usage record together means a new
    /// upload path cannot store bytes without being billed.
    pub(super) async fn upload_media_with_id_accounted(
        &self,
        user_id: &str,
        media_id: &str,
        source: UploadSource<'_>,
        content_type: &str,
        filename: Option<&str>,
        exclude_upload_id: Option<&str>,
    ) -> Result<Value, ApiError> {
        let file_size = source.size() as i64;
        self.ensure_upload_allowed(user_id, file_size, exclude_upload_id).await?;

        let response = match source {
            UploadSource::Buffered(content) => {
                self.media_service.upload_media_with_id(user_id, media_id, content, content_type, filename).await?
            }
            UploadSource::Spooled { path, size } => {
                self.media_service
                    .upload_media_with_id_from_file(user_id, media_id, path, size, content_type, filename)
                    .await?
            }
        };

        self.record_upload_usage(user_id, media_id, file_size, content_type).await;

        Ok(response)
    }
}

/// Where the bytes of an upload currently live.
///
/// Buffered → an in-memory slice (chunked-upload finalisation); Spooled → a temp
/// file the HTTP layer wrote while streaming the request body (P3-5).
pub(super) enum UploadSource<'a> {
    Buffered(&'a [u8]),
    Spooled { path: std::path::PathBuf, size: usize },
}

impl UploadSource<'_> {
    fn size(&self) -> usize {
        match self {
            Self::Buffered(content) => content.len(),
            Self::Spooled { size, .. } => *size,
        }
    }
}
