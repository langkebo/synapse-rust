//! 构造与身份：[`MediaService`] 的装配、服务端名与媒体链接签名。

use super::*;

impl MediaService {
    /// Reject media_id values that could escape the media directory or
    /// otherwise be embedded into a filesystem path. Matrix MXC IDs are
    /// `[A-Za-z0-9_-]+` per spec; we additionally accept `+`/`=` for the
    /// common base64-derived ids. Everything else (including '/', '\\',
    /// '..', NUL, control bytes) is rejected.
    pub(super) fn validate_media_id(media_id: &str) -> Result<(), ApiError> {
        if media_id.is_empty() || media_id.len() > 255 {
            return Err(ApiError::bad_request("media_id must be 1..=255 chars".to_string()));
        }
        let ok = media_id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+' | b'='));
        if !ok {
            return Err(ApiError::bad_request("media_id contains illegal characters".to_string()));
        }
        Ok(())
    }

    /// See [`new`].
    pub async fn new(media_path: &str, task_queue: Option<Arc<RedisTaskQueue>>, server_name: &str) -> Self {
        Self::with_pool(media_path, task_queue, server_name, None).await
    }

    /// See [`with_pool`].
    pub async fn with_pool(
        media_path: &str,
        task_queue: Option<Arc<RedisTaskQueue>>,
        server_name: &str,
        pool: Option<Arc<PgPool>>,
    ) -> Self {
        let path = PathBuf::from(media_path);
        let thumbnail_path = path.join("thumbnails");

        ::tracing::info!(media_path = %media_path, server_name = %server_name, "Initializing media service");
        let path_exists = tokio::fs::try_exists(&path).await.unwrap_or(false);
        ::tracing::info!(media_path = %path.display(), path_exists, "Checked media path");

        if !path_exists {
            ::tracing::info!(media_dir = %path.display(), "Attempting to create media directory");
            if let Err(e) = tokio::fs::create_dir_all(&path).await {
                ::tracing::error!(error = %e, media_dir = %path.display(), "Failed to create media directory");
            } else {
                ::tracing::info!(media_dir = %path.display(), "Created media directory");
            }
        }

        if !tokio::fs::try_exists(&thumbnail_path).await.unwrap_or(false) {
            if let Err(e) = tokio::fs::create_dir_all(&thumbnail_path).await {
                ::tracing::error!(error = %e, thumbnail_dir = %thumbnail_path.display(), "Failed to create thumbnail directory");
            }
        }

        let default_thumbnail_configs = vec![
            ThumbnailSettings { width: 32, height: 32, method: ThumbnailMethod::Crop, quality: 70 },
            ThumbnailSettings { width: 96, height: 96, method: ThumbnailMethod::Crop, quality: 70 },
            ThumbnailSettings { width: 320, height: 240, method: ThumbnailMethod::Scale, quality: 80 },
            ThumbnailSettings { width: 640, height: 480, method: ThumbnailMethod::Scale, quality: 80 },
            ThumbnailSettings { width: 800, height: 600, method: ThumbnailMethod::Scale, quality: 80 },
        ];

        Self {
            media_path: path,
            thumbnail_path,
            task_queue,
            default_thumbnail_configs,
            server_name: server_name.to_string(),
            admin_media_storage: pool.as_ref().map(AdminMediaStorage::new),
            room_access_storage: pool.as_ref().map(MediaRoomAccessStorage::new),
            link_signer: None,
            metrics: None,
            negative_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Attach the metrics sink used by the hash-level quarantine hit counter.
    pub fn set_metrics(&mut self, metrics: Arc<MetricsCollector>) {
        self.metrics = Some(metrics);
    }

    /// Get the local server name that this service is configured for.
    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    /// Sign a media download URL for the given server_name/media_id pair.
    /// Returns a query string like `signature=...&expires=...`.
    pub fn sign_media_download_url(&self, server_name: &str, media_id: &str) -> Option<String> {
        let signer = self.link_signer.as_ref()?;
        let path = format!("{server_name}/{media_id}");
        Some(signer.sign(&path))
    }

    /// Verify a signed media download URL.
    pub fn verify_media_download_url(&self, server_name: &str, media_id: &str, signature: &str, expires: u64) -> bool {
        let signer = match self.link_signer.as_ref() {
            Some(s) => s,
            None => return false,
        };
        let path = format!("{server_name}/{media_id}");
        signer.verify(&path, signature, expires)
    }
}
