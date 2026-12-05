use synapse_common::current_timestamp_millis;
use synapse_common::media_link_signer::MediaLinkSigner;
use synapse_common::task_queue::RedisTaskQueue;
use synapse_common::*;

use image::DynamicImage;
use sqlx::PgPool;
use std::collections::HashMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use synapse_storage::admin_media::AdminMediaStorage;
use tokio::sync::RwLock;

mod streaming;
mod upload;

/// 负缓存（见 [`MediaService::negative_cache`]）容量上限。
///
/// 溢出时淘汰任意一条：淘汰只让下一次查找多做一次 `stat`，不影响正确性。
const MAX_NEGATIVE_CACHE_ENTRIES: usize = 4096;

/// 负缓存条目存活时间。
///
/// 上传成功后会主动清除对应条目，所以这里的 TTL 只兜底「文件不是经本实例写入」
/// 的场景（多实例共享媒体目录、运维手工投递），代价是有界的 404 延迟。
const NEGATIVE_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(30);

/// MEDIA-01 / M-3：缩略图输出单边上限。
///
/// 即使请求方传入 10000×10000，输出也收敛到 2048×2048（人眼可辨阈值 + 防 CPU /
/// 内存 / 磁盘耗尽）。缓存文件名同样必须用这个收敛后的值 —— 否则
/// `?width=1999999999` 这类请求会为每个不同数字生成一份独立的磁盘文件。
const MAX_THUMB_OUTPUT_DIMENSION: u32 = 2048;

/// MED-14：源图单边上限（解码前校验）。
const MAX_IMAGE_DIMENSION: u32 = 8192;

/// MED-14：源图总像素上限（对齐 Synapse `max_image_pixels` 的 32M 默认值）。
///
/// 仅限制单边无法防住 8192×8192 这类「两边都合法但总面积巨大」的图：RGBA 解码
/// 需要约 268 MiB 内存。总像素上限把最坏情况压到 32M px ≈ 128 MiB RGBA。
const MAX_IMAGE_PIXELS: u64 = 32_000_000;

/// MED-14：单次图片解码的内存分配上限（image crate `Limits::max_alloc`）。
const MAX_DECODE_ALLOC: u64 = 256 * 1024 * 1024;

/// The `ThumbnailMethod` enum.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ThumbnailMethod {
    /// The `Crop` variant.
    Crop,
    /// The `Scale` variant.
    Scale,
}

impl FromStr for ThumbnailMethod {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "crop" => Ok(Self::Crop),
            "scale" => Ok(Self::Scale),
            _ => Err(format!("Invalid thumbnail method: {s}")),
        }
    }
}

/// The `ThumbnailSettings` struct.
#[derive(Debug, Clone)]
pub struct ThumbnailSettings {
    /// The `width` field.
    pub width: u32,
    /// The `height` field.
    pub height: u32,
    /// The `method` field.
    pub method: ThumbnailMethod,
    /// The `quality` field.
    pub quality: u8,
}

impl Default for ThumbnailSettings {
    fn default() -> Self {
        Self { width: 800, height: 600, method: ThumbnailMethod::Scale, quality: 80 }
    }
}

/// The `MediaService` struct.
#[derive(Clone)]
pub struct MediaService {
    media_path: PathBuf,
    thumbnail_path: PathBuf,
    task_queue: Option<Arc<RedisTaskQueue>>,
    default_thumbnail_configs: Vec<ThumbnailSettings>,
    server_name: String,
    admin_media_storage: Option<AdminMediaStorage>,
    link_signer: Option<Arc<MediaLinkSigner>>,
    /// Optional metrics sink for the hash-level quarantine hit counter.
    /// `None` in unit tests and any construction path that does not wire it.
    metrics: Option<Arc<MetricsCollector>>,
    /// 已确认磁盘上不存在的 `media_id` 及其失效时刻（负缓存）。
    ///
    /// 磁盘文件名就是 `media_id` 本身（见 `store_media_payload`），查找只需一次
    /// `stat`；负缓存用于压掉重复 404（客户端重试、引用已过期媒体）的系统调用。
    /// 上传成功后写入路径会主动清除条目，TTL 兜底「文件随后出现」的场景。
    negative_cache: Arc<RwLock<HashMap<String, std::time::Instant>>>,
}

impl MediaService {
    /// Reject media_id values that could escape the media directory or
    /// otherwise be embedded into a filesystem path. Matrix MXC IDs are
    /// `[A-Za-z0-9_-]+` per spec; we additionally accept `+`/`=` for the
    /// common base64-derived ids. Everything else (including '/', '\\',
    /// '..', NUL, control bytes) is rejected.
    fn validate_media_id(media_id: &str) -> Result<(), ApiError> {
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

    /// See [`upload_media`].
    pub async fn upload_media(
        &self,
        user_id: &str,
        content: &[u8],
        content_type: &str,
        filename: Option<&str>,
    ) -> ApiResult<serde_json::Value> {
        let media_id = random_string(32);
        self.store_media_with_id(user_id, &media_id, content, content_type, filename).await
    }

    /// See [`upload_media_with_id`].
    pub async fn upload_media_with_id(
        &self,
        user_id: &str,
        media_id: &str,
        content: &[u8],
        content_type: &str,
        filename: Option<&str>,
    ) -> ApiResult<serde_json::Value> {
        Self::validate_media_id(media_id)?;
        self.store_media_with_id(user_id, media_id, content, content_type, filename).await
    }

    /// 记录一次媒体文件查找指标；`metrics` 未装配时为空操作。
    fn record_lookup_metric(&self, name: &str) {
        if let Some(metrics) = &self.metrics {
            metrics.inc_counter(name);
        }
    }

    /// 判断 `media_id` 是否命中负缓存；条目过期时顺手删除。
    async fn negative_cache_hit(&self, media_id: &str) -> bool {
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
    async fn remember_negative(&self, media_id: &str) {
        let mut cache = self.negative_cache.write().await;
        if cache.len() >= MAX_NEGATIVE_CACHE_ENTRIES && !cache.contains_key(media_id) {
            if let Some(evicted) = cache.keys().next().cloned() {
                cache.remove(&evicted);
            }
        }
        cache.insert(media_id.to_string(), std::time::Instant::now() + NEGATIVE_CACHE_TTL);
    }

    /// 清除负缓存条目。落盘成功后必须调用，否则刚写入的文件会被自己的负缓存挡住。
    async fn forget_negative(&self, media_id: &str) {
        self.negative_cache.write().await.remove(media_id);
    }

    /// 把 `media_id` 解析为磁盘文件名。
    ///
    /// BE-03：磁盘文件名就是 `media_id`（`validate_media_id` 已禁止路径分隔符），
    /// 所以查找只做一次 `stat`，不再像旧实现那样 `read_dir` 线性扫描整个媒体目录。
    async fn find_media_file_name(&self, media_id: &str) -> ApiResult<Option<String>> {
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

    /// See [`get_thumbnail`].
    pub async fn get_thumbnail(
        &self,
        server_name: &str,
        media_id: &str,
        width: u32,
        height: u32,
        method: &str,
        animated: bool,
    ) -> Result<Vec<u8>, ApiError> {
        Self::validate_media_id(media_id)?;
        let thumbnail_method = ThumbnailMethod::from_str(method).map_err(ApiError::bad_request)?;
        // M-3: 先收敛尺寸再拼缓存键。生成阶段本来就会 clamp，但文件名曾用未收敛的
        // 原始请求值 ⇒ 每个不同的超大 width/height 都会留下一个独立文件（磁盘耗尽）。
        // 下界 1 防止 `width=0` 产生退化尺寸的文件名与解码路径。
        let width = width.clamp(1, MAX_THUMB_OUTPUT_DIMENSION);
        let height = height.clamp(1, MAX_THUMB_OUTPUT_DIMENSION);
        // Cache key includes animated flag to distinguish animated vs static thumbnails
        // Animated thumbnails use .webp extension, static use .jpg
        let (animated_suffix, output_ext) = if animated { ("_animated", "webp") } else { ("", "jpg") };
        let thumbnail_filename = format!("{media_id}_{width}x{height}_{method}{animated_suffix}.{output_ext}");
        let thumbnail_path = self.thumbnail_path.join(&thumbnail_filename);

        if let Ok(content) = tokio::fs::read(&thumbnail_path).await {
            ::tracing::info!(
                media_id = %media_id,
                width,
                height,
                method = %method,
                animated = %animated,
                thumbnail_filename = %thumbnail_filename,
                "Serving cached thumbnail"
            );
            return Ok(content);
        }

        let original_content = self.download_media(server_name, media_id).await?;

        // Review #1: Decode + scale is CPU intensive, move to spawn_blocking.
        let thumbnail = match tokio::task::spawn_blocking(move || {
            Self::generate_thumbnail(&original_content, width, height, thumbnail_method, animated)
        })
        .await
        {
            Ok(Ok(t)) => t,
            // BE-25: 生成失败不再静默回退整份原图；保留原错误语义（400 不支持 / 500 失败）。
            Ok(Err(e)) => {
                ::tracing::warn!(media_id = %media_id, width = width, height = height, method = %method, error = %e, "Thumbnail generation failed");
                return Err(e);
            }
            Err(e) => return Err(ApiError::internal_with_cause("Thumbnail generation task panicked", e)),
        };

        if let Err(e) = tokio::fs::write(&thumbnail_path, &thumbnail).await {
            ::tracing::warn!(
                media_id = %media_id,
                width,
                height,
                method = %method,
                animated = %animated,
                thumbnail_filename = %thumbnail_filename,
                error = %e,
                "Failed to cache thumbnail"
            );
        } else {
            self.register_thumbnail(media_id, width, height, method, animated, thumbnail.len() as i64).await;
        }

        Ok(thumbnail)
    }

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
    async fn register_thumbnail(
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

    /// Remove every cached thumbnail file belonging to `media_id`.
    ///
    /// Returns the number of files removed. `media_id` can itself contain `_`,
    /// so names are matched structurally by [`thumbnail_file_matches_id`]
    /// rather than by a plain prefix test.
    async fn delete_thumbnail_files(&self, media_id: &str) -> u64 {
        let thumbnail_path = self.thumbnail_path.clone();
        let media_id_owned = media_id.to_string();
        let media_id_for_log = media_id.to_string();
        tokio::task::spawn_blocking(move || {
            let mut deleted = 0u64;
            if let Ok(entries) = std::fs::read_dir(&thumbnail_path) {
                for entry in entries.flatten() {
                    let file_name = entry.file_name().to_string_lossy().to_string();
                    if !thumbnail_file_matches_id(&file_name, &media_id_owned) {
                        continue;
                    }
                    if let Err(e) = std::fs::remove_file(entry.path()) {
                        ::tracing::warn!(
                            error = %e,
                            file_name = %file_name,
                            media_id = %media_id_owned,
                            "Failed to delete thumbnail file"
                        );
                    } else {
                        deleted += 1;
                    }
                }
            }
            deleted
        })
        .await
        .unwrap_or_else(|e| {
            ::tracing::warn!(error = %e, media_id = %media_id_for_log, "Thumbnail file cleanup task failed");
            0
        })
    }

    /// MED-14：校验源图总像素，避免「单边合法但总面积巨大」的解压炸弹。
    fn check_total_pixels(width: u32, height: u32) -> Result<(), ApiError> {
        let pixels = u64::from(width).saturating_mul(u64::from(height));
        if pixels > MAX_IMAGE_PIXELS {
            return Err(ApiError::bad_request(format!(
                "Image dimensions {width}x{height} ({pixels} pixels) exceed the {MAX_IMAGE_PIXELS}-pixel limit"
            )));
        }
        Ok(())
    }

    /// MED-14：统一的解码上限（单边 + 内存分配）。
    fn image_decode_limits(max_dimension: u32) -> image::Limits {
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(max_dimension);
        limits.max_image_height = Some(max_dimension);
        limits.max_alloc = Some(MAX_DECODE_ALLOC);
        limits
    }

    fn generate_thumbnail(
        image_data: &[u8],
        target_width: u32,
        target_height: u32,
        method: ThumbnailMethod,
        animated: bool,
    ) -> Result<Vec<u8>, ApiError> {
        use image::imageops::FilterType;
        use image::{ImageFormat, ImageReader};

        // Review #1 / MED-14: Decompression bomb protection. Validate the declared
        // dimensions (total pixels) before decoding and cap the decoder's internal
        // allocation, not just each side.
        // MEDIA-01: 输出尺寸收敛到 MAX_THUMB_OUTPUT_DIMENSION（2048² ≈ 4.2MP，
        // JPEG < 2MB）。缓存键在 `get_thumbnail` 已用同一常量收敛，两处必须一致。
        let target_width = target_width.clamp(1, MAX_THUMB_OUTPUT_DIMENSION);
        let target_height = target_height.clamp(1, MAX_THUMB_OUTPUT_DIMENSION);

        // Phase 1/2: Animated thumbnail support
        // When animated=true and source is animated (GIF/WebP):
        //   - Phase 1: Extract first frame → static JPEG (degradation)
        //   - Phase 2: Decode all frames → animated WebP (full implementation)
        if animated && Self::is_animated_image(image_data) {
            ::tracing::info!("Source image detected as animated; generating animated thumbnail");
            return Self::generate_animated_thumbnail(image_data, target_width, target_height, method);
        }

        // Read the header only to enforce the total-pixel budget before allocating
        // the decoded buffer. Re-create the reader afterwards for the actual decode.
        let probe = ImageReader::new(std::io::Cursor::new(image_data))
            .with_guessed_format()
            .map_err(|e| ApiError::bad_request(format!("Unsupported image format: {e}")))?;
        let (probe_width, probe_height) =
            probe.into_dimensions().map_err(|e| ApiError::bad_request(format!("Invalid image data: {e}")))?;
        Self::check_total_pixels(probe_width, probe_height)?;

        let mut reader = ImageReader::new(std::io::Cursor::new(image_data))
            .with_guessed_format()
            .map_err(|e| ApiError::bad_request(format!("Unsupported image format: {e}")))?;
        reader.limits(Self::image_decode_limits(MAX_IMAGE_DIMENSION));

        let mut img = reader.decode().map_err(|e| ApiError::bad_request(format!("Invalid image data: {e}")))?;

        let thumbnail = match method {
            ThumbnailMethod::Crop => {
                let (orig_width, orig_height) = (img.width(), img.height());
                let aspect_ratio =
                    (orig_width as f32 / target_width as f32).max(orig_height as f32 / target_height as f32);

                let crop_width = (target_width as f32 * aspect_ratio) as u32;
                let crop_height = (target_height as f32 * aspect_ratio) as u32;

                let x = (orig_width.saturating_sub(crop_width)) / 2;
                let y = (orig_height.saturating_sub(crop_height)) / 2;

                let cropped = img.crop(x, y, crop_width.min(orig_width), crop_height.min(orig_height));
                cropped.resize_exact(target_width, target_height, FilterType::Lanczos3)
            }
            ThumbnailMethod::Scale => img.resize(target_width, target_height, FilterType::Lanczos3),
        };

        let mut output = Vec::new();
        thumbnail
            .write_to(&mut std::io::Cursor::new(&mut output), ImageFormat::Jpeg)
            .map_err(|e| ApiError::internal_with_cause("Failed to encode thumbnail", e))?;

        Ok(output)
    }

    /// Phase 1: Animated image detection (conservative)
    /// Returns true if the image data appears to be animated (GIF or WebP)
    /// Note: We use file format detection rather than full frame counting for performance
    fn is_animated_image(data: &[u8]) -> bool {
        // GIF magic bytes: 0x47 0x49 0x46 0x38 0x39 0x61 (GIF89a) or GIF87a
        if data.starts_with(b"GIF89a") || data.starts_with(b"GIF87a") {
            return true;
        }
        // WebP magic: RIFF....WEBP (check at offset 0 and 8)
        if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
            return true;
        }
        false
    }

    /// Phase 2: Generate animated WebP thumbnail from all frames
    /// Decodes all frames, processes each frame (resize/crop), and encodes as animated WebP
    fn generate_animated_thumbnail(
        image_data: &[u8],
        target_width: u32,
        target_height: u32,
        method: ThumbnailMethod,
    ) -> Result<Vec<u8>, ApiError> {
        use webp_animation::Encoder;

        // Review #1: Decompression bomb protection
        const MAX_IMAGE_DIMENSION: u32 = 8192;

        // MEDIA-01: 与静态路径共用同一输出尺寸上限。
        let target_width = target_width.clamp(1, MAX_THUMB_OUTPUT_DIMENSION);
        let target_height = target_height.clamp(1, MAX_THUMB_OUTPUT_DIMENSION);

        // Decode all frames from source (GIF or WebP)
        let frames = Self::decode_all_frames(image_data, MAX_IMAGE_DIMENSION)?;

        if frames.is_empty() {
            return Err(ApiError::internal("No frames decoded from animated image"));
        }

        // Extract delays from original frames before consuming them
        let delays_ms: Vec<i32> = frames
            .iter()
            .map(|frame| {
                let delay = frame.delay();
                let (num, denom) = delay.numer_denom_ms();
                if denom == 0 {
                    100 // Default 100ms if delay is invalid
                } else {
                    ((num as u64 * 1000) / (denom as u64)).clamp(10, 5000) as i32
                }
            })
            .collect();

        // Determine output dimensions from the first frame (after transformation)
        let first_frame = &frames[0];
        let first_img = DynamicImage::ImageRgba8(first_frame.buffer().clone());
        let first_transformed = Self::process_thumbnail_image(first_img, target_width, target_height, method);
        let (out_w, out_h) = (first_transformed.width(), first_transformed.height());

        // Initialize WebP animation encoder
        let mut encoder = Encoder::new((out_w, out_h))
            .map_err(|e| ApiError::internal_with_cause("Failed to initialize WebP animation encoder", e))?;

        // Process each frame: resize/crop and add to encoder with cumulative timestamps
        let mut current_timestamp: i32 = 0;
        for (idx, frame) in frames.iter().enumerate() {
            let img = DynamicImage::ImageRgba8(frame.buffer().clone());
            let transformed = Self::process_thumbnail_image(img, target_width, target_height, method);

            // Ensure consistent dimensions (crop if slightly different)
            let final_img = if transformed.width() != out_w || transformed.height() != out_h {
                transformed.resize_exact(out_w, out_h, image::imageops::FilterType::Lanczos3)
            } else {
                transformed
            };

            let rgba_data = final_img
                .as_rgba8()
                .ok_or_else(|| ApiError::internal("Failed to convert frame to RGBA8 for WebP encoding"))?;
            let rgba_bytes = rgba_data.as_raw().to_vec();

            let duration_ms = delays_ms.get(idx).copied().unwrap_or(100);
            current_timestamp += duration_ms;

            encoder
                .add_frame(&rgba_bytes, current_timestamp)
                .map_err(|e| ApiError::internal_with_cause("Failed to add frame to WebP encoder", e))?;

            ::tracing::debug!(
                "Added frame {}/{} with timestamp {}ms to animated WebP encoder",
                idx + 1,
                frames.len(),
                current_timestamp
            );
        }

        // Finalize and get WebP data
        let final_timestamp = current_timestamp + 100; // Ensure last frame is displayed
        let webp_data = encoder
            .finalize(final_timestamp)
            .map_err(|e| ApiError::internal_with_cause("Failed to finalize animated WebP encoding", e))?;

        ::tracing::info!(
            "Successfully generated animated WebP thumbnail with {} frames, {} bytes output",
            frames.len(),
            webp_data.len()
        );

        Ok(webp_data.to_vec())
    }

    /// Helper function to decode all frames from animated image (GIF or WebP)
    fn decode_all_frames(image_data: &[u8], max_dimension: u32) -> Result<Vec<image::Frame>, ApiError> {
        use image::{AnimationDecoder, ImageDecoder, ImageReader};
        use std::io::Cursor;

        let limits = Self::image_decode_limits(max_dimension);

        // Try GIF first
        if let Ok(mut gif_decoder) = image::codecs::gif::GifDecoder::new(Cursor::new(image_data)) {
            gif_decoder
                .set_limits(limits)
                .map_err(|e| ApiError::bad_request(format!("Invalid animated image data: {e}")))?;
            let frames: Vec<image::Frame> = gif_decoder
                .into_frames()
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| ApiError::internal_with_cause("Failed to decode GIF frames", e))?;
            return Ok(frames);
        }

        // Try WebP
        if let Ok(mut webp_decoder) = image::codecs::webp::WebPDecoder::new(Cursor::new(image_data)) {
            webp_decoder
                .set_limits(limits)
                .map_err(|e| ApiError::bad_request(format!("Invalid animated image data: {e}")))?;
            let frames: Vec<image::Frame> = webp_decoder
                .into_frames()
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| ApiError::internal_with_cause("Failed to decode WebP frames", e))?;
            return Ok(frames);
        }

        // Fallback: treat as single-frame static image
        let mut reader = ImageReader::new(Cursor::new(image_data))
            .with_guessed_format()
            .map_err(|e| ApiError::bad_request(format!("Unsupported image format: {e}")))?;
        reader.limits(Self::image_decode_limits(max_dimension));

        let img = reader.decode().map_err(|e| ApiError::bad_request(format!("Invalid image data: {e}")))?;

        // Single frame (non-animated)
        Ok(vec![image::Frame::new(img.into_rgba8())])
    }

    /// Helper function to process a DynamicImage into a thumbnail
    fn process_thumbnail_image(
        mut img: DynamicImage,
        target_width: u32,
        target_height: u32,
        method: ThumbnailMethod,
    ) -> DynamicImage {
        use image::imageops::FilterType;
        match method {
            ThumbnailMethod::Crop => {
                let (orig_width, orig_height) = (img.width(), img.height());
                let aspect_ratio =
                    (orig_width as f32 / target_width as f32).max(orig_height as f32 / target_height as f32);

                let crop_width = (target_width as f32 * aspect_ratio) as u32;
                let crop_height = (target_height as f32 * aspect_ratio) as u32;

                let x = (orig_width.saturating_sub(crop_width)) / 2;
                let y = (orig_height.saturating_sub(crop_height)) / 2;

                let cropped = img.crop(x, y, crop_width.min(orig_width), crop_height.min(orig_height));
                cropped.resize_exact(target_width, target_height, FilterType::Lanczos3)
            }
            ThumbnailMethod::Scale => img.resize(target_width, target_height, FilterType::Lanczos3),
        }
    }

    /// See [`generate_all_thumbnails`].
    pub async fn generate_all_thumbnails(&self, media_id: &str) -> Result<Vec<String>, ApiError> {
        Self::validate_media_id(media_id)?;
        let original_content = self.download_media("", media_id).await?;
        let mut generated = Vec::new();

        for config in &self.default_thumbnail_configs {
            // Review #1: Heavy CPU decode/scale moves to spawn_blocking to avoid blocking tokio worker.
            // Copy out the fields first to avoid capturing &self in the closure causing 'static constraint failure.
            let (cfg_width, cfg_height, cfg_method) = (config.width, config.height, config.method);
            let content_for_thumb = original_content.clone();
            let thumbnail = tokio::task::spawn_blocking(move || {
                Self::generate_thumbnail(&content_for_thumb, cfg_width, cfg_height, cfg_method, false)
            })
            .await
            .map_err(|e| ApiError::internal_with_cause("Thumbnail generation task panicked", e))??;

            let method_str = match config.method {
                ThumbnailMethod::Crop => "crop",
                ThumbnailMethod::Scale => "scale",
            };
            let thumbnail_filename = format!("{}_{}x{}_{}.jpg", media_id, config.width, config.height, method_str);
            let thumbnail_path = self.thumbnail_path.join(&thumbnail_filename);

            if let Err(e) = tokio::fs::write(&thumbnail_path, &thumbnail).await {
                ::tracing::warn!(
                    media_id = %media_id,
                    width = config.width,
                    height = config.height,
                    method = %method_str,
                    thumbnail_filename = %thumbnail_filename,
                    error = %e,
                    "Failed to write thumbnail"
                );
            } else {
                self.register_thumbnail(
                    media_id,
                    config.width,
                    config.height,
                    method_str,
                    false,
                    thumbnail.len() as i64,
                )
                .await;
                generated.push(thumbnail_filename);
            }
        }

        Ok(generated)
    }

    /// See [`get_thumbnail_configurations`].
    pub fn get_thumbnail_configurations(&self) -> Vec<ThumbnailSettings> {
        self.default_thumbnail_configs.clone()
    }

    /// See [`cleanup_old_thumbnails`].
    pub async fn cleanup_old_thumbnails(&self, max_age_days: u64) -> Result<u64, ApiError> {
        let thumbnail_path = self.thumbnail_path.clone();
        let now = std::time::SystemTime::now();
        let max_age = std::time::Duration::from_secs(max_age_days * 24 * 60 * 60);
        let mut deleted_count = 0u64;

        let result = tokio::task::spawn_blocking(move || {
            if let Ok(entries) = std::fs::read_dir(&thumbnail_path) {
                for entry in entries.flatten() {
                    if let Ok(metadata) = entry.metadata() {
                        if let Ok(modified) = metadata.modified() {
                            if let Ok(age) = now.duration_since(modified) {
                                if age > max_age {
                                    let file_name = entry.file_name().to_string_lossy().to_string();
                                    if let Err(e) = std::fs::remove_file(entry.path()) {
                                        ::tracing::warn!(
                                            error = %e,
                                            file_name = %file_name,
                                            max_age_days,
                                            "Failed to delete old thumbnail"
                                        );
                                    } else {
                                        deleted_count += 1;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            deleted_count
        })
        .await
        .map_err(|e| ApiError::internal_with_cause("Task error", e))?;

        // 文件已按 mtime 删除，索引行不能继续宣称这些缩略图存在：用同一阈值清理索引。
        if let Some(storage) = &self.admin_media_storage {
            let max_age_ms = max_age_days.saturating_mul(24 * 60 * 60 * 1000);
            let cutoff_ts = current_timestamp_millis().saturating_sub(i64::try_from(max_age_ms).unwrap_or(i64::MAX));
            if let Err(e) = storage.delete_thumbnails_before(cutoff_ts).await {
                ::tracing::error!(error = %e, cutoff_ts, "Failed to delete stale thumbnail index rows");
            }
        }

        Ok(result)
    }

    /// See [`get_media_metadata`].
    pub async fn get_media_metadata(&self, _server_name: &str, media_id: &str) -> Option<serde_json::Value> {
        if Self::validate_media_id(media_id).is_err() {
            return None;
        }

        if let Some(storage) = &self.admin_media_storage {
            if let Ok(Some(media)) = storage.get_media_info(media_id).await {
                return Some(serde_json::json!({
                    "media_id": media_id,
                    "content_type": media.content_type,
                    "filename": media.file_name,
                    "size": media.size,
                    "uploader_user_id": media.uploader_user_id
                }));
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
            .map(|t| t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0))
            .unwrap_or(0);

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

/// `TRUE` iff `file_name` is a cached thumbnail of `media_id`.
///
/// Thumbnail names are `{media_id}_{width}x{height}_{method}[_animated].{ext}`.
/// `media_id` may itself contain `_`, so the variant segment cannot be found
/// with `rsplit_once('_')`; parsing is anchored at the `_<digits>x<digits>_`
/// tail instead, which no other part of the name can satisfy by accident.
fn thumbnail_file_matches_id(file_name: &str, media_id: &str) -> bool {
    let Some(rest) = file_name.strip_prefix(media_id).and_then(|rest| rest.strip_prefix('_')) else {
        return false;
    };
    let Some((width, rest)) = rest.split_once('x') else {
        return false;
    };
    if width.is_empty() || !width.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Some((height, tail)) = rest.split_once('_') else {
        return false;
    };
    !height.is_empty() && height.bytes().all(|b| b.is_ascii_digit()) && !tail.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_thumbnail_method_from_str() {
        assert_eq!(ThumbnailMethod::from_str("crop").unwrap(), ThumbnailMethod::Crop);
        assert_eq!(ThumbnailMethod::from_str("CROP").unwrap(), ThumbnailMethod::Crop);
        assert_eq!(ThumbnailMethod::from_str("scale").unwrap(), ThumbnailMethod::Scale);
        assert_eq!(ThumbnailMethod::from_str("SCALE").unwrap(), ThumbnailMethod::Scale);
        assert!(ThumbnailMethod::from_str("invalid").is_err());
    }

    #[test]
    fn test_check_total_pixels_rejects_decompression_bombs() {
        // MED-14: each side <= 8192 is not enough; total pixels must be bounded.
        assert!(MediaService::check_total_pixels(1, 1).is_ok());
        assert!(MediaService::check_total_pixels(4096, 4096).is_ok());
        assert!(MediaService::check_total_pixels(8192, 8192).is_err());
        assert!(MediaService::check_total_pixels(u32::MAX, u32::MAX).is_err());
    }

    #[test]
    fn test_thumbnail_config_default() {
        let config = ThumbnailSettings::default();
        assert_eq!(config.width, 800);
        assert_eq!(config.height, 600);
        assert_eq!(config.method, ThumbnailMethod::Scale);
        assert_eq!(config.quality, 80);
    }

    #[test]
    fn test_thumbnail_method_equality() {
        assert_eq!(ThumbnailMethod::Crop, ThumbnailMethod::Crop);
        assert_eq!(ThumbnailMethod::Scale, ThumbnailMethod::Scale);
        assert_ne!(ThumbnailMethod::Crop, ThumbnailMethod::Scale);
    }

    #[test]
    fn test_is_animated_image_short_input_does_not_panic() {
        // 少于 6 字节的输入不得触发越界 panic
        assert!(!MediaService::is_animated_image(&[]));
        assert!(!MediaService::is_animated_image(b"GIF8"));
        assert!(!MediaService::is_animated_image(b"GIF87"));
        assert!(MediaService::is_animated_image(b"GIF89a"));
        assert!(MediaService::is_animated_image(b"GIF87a"));
    }

    #[tokio::test]
    async fn test_media_service_creation() {
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let media_path = temp_dir.path().to_str().unwrap();

        let service = MediaService::new(media_path, None, "test.server").await;

        assert!(service.media_path.exists());
        assert!(service.thumbnail_path.exists());
        assert!(service.task_queue.is_none());
        assert_eq!(service.default_thumbnail_configs.len(), 5);
    }

    #[tokio::test]
    async fn test_media_service_task_queue_field() {
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let media_path = temp_dir.path().to_str().unwrap();

        let service = MediaService::new(media_path, None, "test.server").await;
        assert!(service.task_queue.is_none());
    }

    #[test]
    fn test_thumbnail_method_error_message() {
        let result = ThumbnailMethod::from_str("invalid_method");
        assert!(result.is_err());

        let error_msg = result.unwrap_err();
        assert!(error_msg.contains("Invalid thumbnail method"));
        assert!(error_msg.contains("invalid_method"));
    }

    #[test]
    fn test_thumbnail_config_custom() {
        let config = ThumbnailSettings { width: 1024, height: 768, method: ThumbnailMethod::Crop, quality: 90 };

        assert_eq!(config.width, 1024);
        assert_eq!(config.height, 768);
        assert_eq!(config.method, ThumbnailMethod::Crop);
        assert_eq!(config.quality, 90);
    }

    #[tokio::test]
    async fn test_media_service_default_thumbnail_configs() {
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let media_path = temp_dir.path().to_str().unwrap();
        let service = MediaService::new(media_path, None, "test.server").await;

        let configs = &service.default_thumbnail_configs;

        assert_eq!(configs.len(), 5);

        assert_eq!(configs[0].width, 32);
        assert_eq!(configs[0].height, 32);
        assert_eq!(configs[0].method, ThumbnailMethod::Crop);

        assert_eq!(configs[4].width, 800);
        assert_eq!(configs[4].height, 600);
        assert_eq!(configs[4].method, ThumbnailMethod::Scale);
    }

    #[test]
    fn test_thumbnail_method_case_insensitive() {
        assert!(ThumbnailMethod::from_str("crop").is_ok());
        assert!(ThumbnailMethod::from_str("CROP").is_ok());
        assert!(ThumbnailMethod::from_str("Crop").is_ok());
        assert!(ThumbnailMethod::from_str("CrOp").is_ok());

        assert!(ThumbnailMethod::from_str("scale").is_ok());
        assert!(ThumbnailMethod::from_str("SCALE").is_ok());
        assert!(ThumbnailMethod::from_str("Scale").is_ok());
        assert!(ThumbnailMethod::from_str("ScAlE").is_ok());
    }

    #[test]
    fn test_thumbnail_config_quality_range() {
        let valid_qualities: Vec<u8> = vec![1, 50, 80, 100];
        for quality in valid_qualities {
            let config = ThumbnailSettings { width: 100, height: 100, method: ThumbnailMethod::Scale, quality };
            assert!(config.quality > 0);
        }
    }

    #[test]
    fn test_thumbnail_config_dimension_boundaries() {
        let config = ThumbnailSettings { width: 1, height: 1, method: ThumbnailMethod::Scale, quality: 80 };
        assert_eq!(config.width, 1);
        assert_eq!(config.height, 1);

        let config_large =
            ThumbnailSettings { width: 10000, height: 10000, method: ThumbnailMethod::Crop, quality: 80 };
        assert_eq!(config_large.width, 10000);
        assert_eq!(config_large.height, 10000);
    }

    #[tokio::test]
    async fn test_get_thumbnail_configurations() {
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let media_path = temp_dir.path().to_str().unwrap();
        let service = MediaService::new(media_path, None, "test.server").await;

        let configs = service.get_thumbnail_configurations();
        assert_eq!(configs.len(), 5);
    }

    #[tokio::test]
    async fn test_async_upload_different_types() {
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let media_path = temp_dir.path().to_str().unwrap();
        let service = MediaService::new(media_path, None, "test.server").await;

        let content = b"test content";

        let result_jpeg = service.upload_media("@user:example.com", content, "image/jpeg", None).await;
        assert!(result_jpeg.is_ok());

        let result_png = service.upload_media("@user:example.com", content, "image/png", None).await;
        assert!(result_png.is_ok());

        let result_pdf = service.upload_media("@user:example.com", content, "application/pdf", None).await;
        assert!(result_pdf.is_ok());
    }

    #[tokio::test]
    async fn thumbnail_cache_key_uses_clamped_dimensions() {
        // M-3: `?width=999999&height=999999` 必须落到 2048×2048 的同一缓存文件，
        // 而不是每个不同的超大数字都新建一份（磁盘耗尽）。
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let media_path = temp_dir.path().to_str().unwrap();
        let service = MediaService::new(media_path, None, "test.server").await;

        let img = image::RgbImage::from_pixel(64, 64, image::Rgb([10u8, 20, 30]));
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        service.upload_media_with_id("@u:test.server", "m3clamp", &png, "image/png", None).await.unwrap();

        let first = service.get_thumbnail("test.server", "m3clamp", 999_999, 999_999, "scale", false).await.unwrap();
        assert!(!first.is_empty());

        let expected = service.thumbnail_path.join("m3clamp_2048x2048_scale.jpg");
        assert!(expected.exists(), "cache file must use clamped dimensions: {expected:?}");
        assert!(
            !service.thumbnail_path.join("m3clamp_999999x999999_scale.jpg").exists(),
            "unclamped dimensions must never appear in a file name"
        );

        // 同一收敛键的第二个请求必须命中缓存。
        let second = service.get_thumbnail("test.server", "m3clamp", 2048, 2048, "scale", false).await.unwrap();
        assert_eq!(first, second);
    }

    #[tokio::test]
    async fn test_async_cleanup_empty_directory() {
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let media_path = temp_dir.path().to_str().unwrap();
        let service = MediaService::new(media_path, None, "test.server").await;

        let result = service.cleanup_old_thumbnails(30).await;
        assert!(result.is_ok());
        let deleted = result.unwrap();
        assert_eq!(deleted, 0);
    }

    #[tokio::test]
    async fn preview_url_never_fabricates_metadata_when_it_cannot_fetch() {
        // This test used to assert the **stub's** shape (`{"url": <input>}`), and
        // before that the endpoint invented `og:title` / `og:image`. Neither is
        // acceptable: a preview must describe the page, and a page that cannot be
        // fetched yields **no** fields. Loopback is blacklisted, so no request is
        // made and the result is deterministic offline.
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let media_path = temp_dir.path().to_str().unwrap();
        let service = MediaService::new(media_path, None, "test.server").await;
        let blacklist = synapse_common::security::ssrf_blacklist();

        let json = service
            .preview_url("http://127.0.0.1:9/", None, &blacklist)
            .await
            .expect("an unfetchable preview is an empty preview, not an error");
        assert_eq!(json, serde_json::json!({}));
    }

    #[tokio::test]
    async fn preview_url_rejects_a_non_http_scheme() {
        // `file://` and friends are a policy violation answered with an error (the
        // route turns it into 403), not an empty preview.
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let media_path = temp_dir.path().to_str().unwrap();
        let service = MediaService::new(media_path, None, "test.server").await;
        let blacklist = synapse_common::security::ssrf_blacklist();

        assert!(service.preview_url("file:///etc/passwd", None, &blacklist).await.is_err());
    }

    // BE-03: 文件名即 media_id，查找只做一次 stat；未命中结论进入负缓存。
    #[tokio::test]
    async fn find_media_file_name_is_deterministic_and_caches_misses() {
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let media_path = temp_dir.path().to_str().unwrap();
        let service = MediaService::new(media_path, None, "test.server").await;

        let media_id = "m_cachetest";
        std::fs::write(service.media_path.join(media_id), b"hello").expect("write media file");

        let first = service.find_media_file_name(media_id).await.expect("lookup").expect("should find file");
        assert_eq!(first, media_id);

        // 文件消失后第一次查找回 None 并记入负缓存：随后即使文件重新出现，
        // 在负缓存存活期内仍返回 None（说明没有重新 stat），上传路径会主动清除条目。
        std::fs::remove_file(service.media_path.join(media_id)).expect("remove media file");
        assert!(service.find_media_file_name(media_id).await.expect("lookup").is_none());
        std::fs::write(service.media_path.join(media_id), b"again").expect("rewrite media file");
        assert!(service.find_media_file_name(media_id).await.expect("lookup").is_none(), "负缓存应挡住重复 stat");

        service.forget_negative(media_id).await;
        assert!(service.find_media_file_name(media_id).await.expect("lookup").is_some());
    }

    // BE-03: 删除媒体后，下一次查找必须看不到文件（而不是返回旧映射）。
    #[tokio::test]
    async fn delete_media_removes_deterministic_file() {
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let media_path = temp_dir.path().to_str().unwrap();
        let service = MediaService::new(media_path, None, "test.server").await;

        let media_id = "m_deletetest";
        std::fs::write(service.media_path.join(media_id), b"hello").expect("write media file");

        assert!(service.find_media_file_name(media_id).await.expect("lookup").is_some());

        service.delete_media("test.server", media_id).await.expect("delete media");

        assert!(!service.media_path.join(media_id).exists(), "file must be gone");
        assert!(service.find_media_file_name(media_id).await.expect("lookup").is_none());
    }

    // 审查 #1：解压炸弹防护——图片单边超过 MAX_IMAGE_DIMENSION 应被拒绝，
    // 而非全量解码撑爆内存。
    #[test]
    fn test_generate_thumbnail_rejects_oversized_image() {
        let img = image::RgbImage::from_pixel(8193, 1, image::Rgb([255u8, 0, 0]));
        let mut buf = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png).unwrap();

        let result = MediaService::generate_thumbnail(&buf, 100, 100, ThumbnailMethod::Scale, false);
        assert!(result.is_err(), "oversized image must be rejected");
    }

    // MEDIA-01: 即使请求方传入超大目标尺寸，generate_thumbnail 也必须将其
    // 收敛到 MAX_THUMB_OUTPUT_DIMENSION (2048)。否则请求 ?width=10000&height=10000
    // 会触发 CPU/内存/磁盘三重耗尽 DoS。
    #[test]
    fn test_generate_thumbnail_caps_output_dimensions() {
        let img = image::RgbImage::from_pixel(500, 500, image::Rgb([128u8, 128, 128]));
        let mut buf = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png).unwrap();

        // 请求 9999×9999 → 输出应被静默收敛到 2048×2048 而非 panic / 失败。
        let result = MediaService::generate_thumbnail(&buf, 9999, 9999, ThumbnailMethod::Scale, false)
            .expect("缩略图生成应成功");
        assert!(!result.is_empty(), "应返回非空 JPEG 字节流");

        // 用 image crate 解码结果验证尺寸确实 ≤ 2048。
        let decoded =
            image::load_from_memory_with_format(&result, image::ImageFormat::Jpeg).expect("解码刚生成的缩略图");
        assert!(decoded.width() <= 2048, "输出宽度应 ≤ 2048，实际 {}", decoded.width());
        assert!(decoded.height() <= 2048, "输出高度应 ≤ 2048，实际 {}", decoded.height());
    }

    #[test]
    fn test_generate_thumbnail_handles_normal_image() {
        let img = image::RgbImage::from_pixel(100, 100, image::Rgb([0u8, 255, 0]));
        let mut buf = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png).unwrap();

        let result = MediaService::generate_thumbnail(&buf, 32, 32, ThumbnailMethod::Scale, false);
        assert!(result.is_ok(), "normal image must succeed: {result:?}");
    }

    #[test]
    fn test_thumbnail_file_matches_id_parses_variant_segment() {
        assert!(thumbnail_file_matches_id("abc_32x32_crop.jpg", "abc"));
        assert!(thumbnail_file_matches_id("abc_800x600_scale_animated.webp", "abc"));
        // media_id 自身含 '_'：只能靠 `_<digits>x<digits>_` 尾巴区分，不能把前缀当成别人的
        assert!(thumbnail_file_matches_id("abc_1_32x32_crop.jpg", "abc_1"));
        assert!(!thumbnail_file_matches_id("abc_1_32x32_crop.jpg", "abc"));
        // 原文件与其它 media 的缩略图都不算
        assert!(!thumbnail_file_matches_id("abc.png", "abc"));
        assert!(!thumbnail_file_matches_id("abcd_32x32_crop.jpg", "abc"));
        assert!(!thumbnail_file_matches_id("abc_photo_32x32_crop.jpg", "abc"));
        assert!(!thumbnail_file_matches_id("abc_32xcrop_x.jpg", "abc"));
    }
}
