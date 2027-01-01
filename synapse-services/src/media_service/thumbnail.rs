//! 缩略图：生成（含动图）、缓存索引、过期清理与解码防护。

use super::*;

/// 允许的缩略图尺寸桶：请求值向上归一到固定档位，限制单图可生成的变体数量。
const THUMBNAIL_SIZE_BUCKETS: [u32; 13] = [32, 64, 96, 128, 192, 256, 320, 480, 640, 800, 1024, 1280, 2048];
const MAX_THUMBNAIL_VARIANTS_PER_MEDIA: usize = 64;
const MAX_TOTAL_THUMBNAIL_FILES: usize = 100_000;
const MAX_TOTAL_THUMBNAIL_BYTES: u64 = 5 * 1024 * 1024 * 1024;
const MAX_ANIMATED_FRAMES: usize = 256;
const MAX_ANIMATED_TOTAL_PIXELS: u64 = 64_000_000;

impl MediaService {
    /// 把请求尺寸向上归一到固定档位；超过上限的请求落在最大档位。
    pub(super) fn normalize_thumbnail_dimension(requested: u32) -> u32 {
        let clamped = requested.clamp(1, MAX_THUMB_OUTPUT_DIMENSION);
        THUMBNAIL_SIZE_BUCKETS.iter().copied().find(|bucket| *bucket >= clamped).unwrap_or(MAX_THUMB_OUTPUT_DIMENSION)
    }

    /// 生成新变体前检查单媒体与全局缩略图数量/容量配额。
    async fn ensure_thumbnail_quota(&self, media_id: &str) -> Result<(), ApiError> {
        let path = self.thumbnail_path.clone();
        let media_id = media_id.to_string();
        tokio::task::spawn_blocking(move || {
            let mut media_variants = 0usize;
            let mut total_files = 0usize;
            let mut total_bytes = 0u64;
            let entries = match std::fs::read_dir(&path) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(());
                }
                Err(error) => {
                    return Err(ApiError::internal_with_cause(
                        "Failed to read thumbnail directory while checking quota",
                        error,
                    ));
                }
            };
            for entry in entries.flatten() {
                total_files += 1;
                let meta = match entry.metadata() {
                    Ok(meta) => meta,
                    Err(error) => {
                        ::tracing::warn!(%error, path = %entry.path().display(), "Failed to stat thumbnail file");
                        continue;
                    }
                };
                total_bytes = total_bytes.saturating_add(meta.len());
                let name = entry.file_name().to_string_lossy().to_string();
                if thumbnail_file_matches_id(&name, &media_id) {
                    media_variants += 1;
                }
            }
            if media_variants >= MAX_THUMBNAIL_VARIANTS_PER_MEDIA {
                return Err(ApiError::bad_request("Thumbnail variant quota exceeded for this media".to_string()));
            }
            if total_files >= MAX_TOTAL_THUMBNAIL_FILES || total_bytes >= MAX_TOTAL_THUMBNAIL_BYTES {
                return Err(ApiError::bad_request("Thumbnail storage quota exceeded".to_string()));
            }
            Ok(())
        })
        .await
        .map_err(|e| ApiError::internal_with_cause("Thumbnail quota check task panicked", e))?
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
        // M-3: 先归一尺寸再拼缓存键。生成阶段本来就会 clamp，但文件名曾用未收敛的
        // 原始请求值 ⇒ 每个不同的超大 width/height 都会留下一个独立文件（磁盘耗尽）。
        // 现已归一到固定档位，阻止任意宽高组合生成海量缓存变体。
        let width = Self::normalize_thumbnail_dimension(width);
        let height = Self::normalize_thumbnail_dimension(height);
        // Cache key includes animated flag to distinguish animated vs static thumbnails
        // Animated thumbnails use .webp extension, static use .jpg
        let method_key = thumbnail_method.as_str();
        let (animated_suffix, output_ext) = if animated { ("_animated", "webp") } else { ("", "jpg") };
        let thumbnail_filename = format!("{media_id}_{width}x{height}_{method_key}{animated_suffix}.{output_ext}");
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

        self.ensure_thumbnail_quota(media_id).await?;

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
            self.register_thumbnail(media_id, width, height, method_key, animated, thumbnail.len() as i64).await;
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
    pub(super) async fn delete_thumbnail_files(&self, media_id: &str) -> u64 {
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
    pub(super) fn check_total_pixels(width: u32, height: u32) -> Result<(), ApiError> {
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

    pub(super) fn generate_thumbnail(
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
    pub(super) fn is_animated_image(data: &[u8]) -> bool {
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

    /// Phase 2: Generate animated WebP thumbnail by streaming frames.
    ///
    /// Frames are consumed one at a time (never collected into a `Vec<Frame>`),
    /// bounded by frame count and a cumulative decoded-pixel budget.
    fn encode_animated_frames<I>(
        frames: I,
        target_width: u32,
        target_height: u32,
        method: ThumbnailMethod,
    ) -> Result<Vec<u8>, ApiError>
    where
        I: Iterator<Item = image::ImageResult<image::Frame>>,
    {
        use webp_animation::Encoder;

        let mut encoder: Option<Encoder> = None;
        let mut out_w = 0u32;
        let mut out_h = 0u32;
        let mut frame_count = 0usize;
        let mut total_pixels = 0u64;
        let mut current_timestamp: i32 = 0;

        for frame_result in frames {
            let frame =
                frame_result.map_err(|e| ApiError::internal_with_cause("Failed to decode animated frame", e))?;
            frame_count += 1;
            if frame_count > MAX_ANIMATED_FRAMES {
                return Err(ApiError::bad_request(format!(
                    "Animated image exceeds the {MAX_ANIMATED_FRAMES}-frame limit"
                )));
            }
            let (frame_w, frame_h) = (frame.buffer().width(), frame.buffer().height());
            total_pixels = total_pixels.saturating_add(u64::from(frame_w) * u64::from(frame_h));
            if total_pixels > MAX_ANIMATED_TOTAL_PIXELS {
                return Err(ApiError::bad_request(format!(
                    "Animated image exceeds the {MAX_ANIMATED_TOTAL_PIXELS}-pixel cumulative limit"
                )));
            }

            let delay = frame.delay();
            let (num, denom) = delay.numer_denom_ms();
            let duration_ms = if denom == 0 {
                100
            } else {
                ((u128::from(num) * 1000 / u128::from(denom)) as u64).clamp(10, 5000) as i32
            };

            let img = DynamicImage::ImageRgba8(frame.into_buffer());
            let transformed = Self::process_thumbnail_image(img, target_width, target_height, method);

            if encoder.is_none() {
                out_w = transformed.width();
                out_h = transformed.height();
                encoder =
                    Some(Encoder::new((out_w, out_h)).map_err(|e| {
                        ApiError::internal_with_cause("Failed to initialize WebP animation encoder", e)
                    })?);
            }
            let final_img = if transformed.width() != out_w || transformed.height() != out_h {
                transformed.resize_exact(out_w, out_h, image::imageops::FilterType::Lanczos3)
            } else {
                transformed
            };
            let rgba_data = final_img
                .as_rgba8()
                .ok_or_else(|| ApiError::internal("Failed to convert frame to RGBA8 for WebP encoding"))?;
            current_timestamp = current_timestamp.saturating_add(duration_ms);
            if let Some(encoder) = encoder.as_mut() {
                encoder
                    .add_frame(rgba_data.as_raw().as_slice(), current_timestamp)
                    .map_err(|e| ApiError::internal_with_cause("Failed to add frame to WebP encoder", e))?;
            }
        }

        let Some(encoder) = encoder else {
            return Err(ApiError::bad_request("No frames decoded from animated image".to_string()));
        };
        let final_timestamp = current_timestamp + 100;
        let webp_data = encoder
            .finalize(final_timestamp)
            .map_err(|e| ApiError::internal_with_cause("Failed to finalize animated WebP encoding", e))?;

        ::tracing::info!(
            "Successfully generated animated WebP thumbnail with {} frames, {} bytes output",
            frame_count,
            webp_data.len()
        );

        Ok(webp_data.to_vec())
    }

    /// Phase 2 entry: dispatch animated GIF/WebP decoder and stream its frames.
    fn generate_animated_thumbnail(
        image_data: &[u8],
        target_width: u32,
        target_height: u32,
        method: ThumbnailMethod,
    ) -> Result<Vec<u8>, ApiError> {
        use image::{AnimationDecoder, ImageDecoder, ImageReader};
        use std::io::Cursor;

        const MAX_ANIMATED_SOURCE_DIMENSION: u32 = 8192;
        let target_width = target_width.clamp(1, MAX_THUMB_OUTPUT_DIMENSION);
        let target_height = target_height.clamp(1, MAX_THUMB_OUTPUT_DIMENSION);

        let gif_limits = Self::image_decode_limits(MAX_ANIMATED_SOURCE_DIMENSION);
        if let Ok(mut gif_decoder) = image::codecs::gif::GifDecoder::new(Cursor::new(image_data)) {
            gif_decoder
                .set_limits(gif_limits)
                .map_err(|e| ApiError::bad_request(format!("Invalid animated image data: {e}")))?;
            let (width, height) = gif_decoder.dimensions();
            Self::check_total_pixels(width, height)?;
            return Self::encode_animated_frames(gif_decoder.into_frames(), target_width, target_height, method);
        }

        let webp_limits = Self::image_decode_limits(MAX_ANIMATED_SOURCE_DIMENSION);
        if let Ok(mut webp_decoder) = image::codecs::webp::WebPDecoder::new(Cursor::new(image_data)) {
            webp_decoder
                .set_limits(webp_limits)
                .map_err(|e| ApiError::bad_request(format!("Invalid animated image data: {e}")))?;
            let (width, height) = webp_decoder.dimensions();
            Self::check_total_pixels(width, height)?;
            return Self::encode_animated_frames(webp_decoder.into_frames(), target_width, target_height, method);
        }

        // Fallback: treat as single-frame static image
        let mut reader = ImageReader::new(Cursor::new(image_data))
            .with_guessed_format()
            .map_err(|e| ApiError::bad_request(format!("Unsupported image format: {e}")))?;
        reader.limits(Self::image_decode_limits(MAX_ANIMATED_SOURCE_DIMENSION));
        let (width, height) =
            reader.into_dimensions().map_err(|e| ApiError::bad_request(format!("Invalid image data: {e}")))?;
        Self::check_total_pixels(width, height)?;
        let mut reader = ImageReader::new(Cursor::new(image_data))
            .with_guessed_format()
            .map_err(|e| ApiError::bad_request(format!("Unsupported image format: {e}")))?;
        reader.limits(Self::image_decode_limits(MAX_ANIMATED_SOURCE_DIMENSION));
        let img = reader.decode().map_err(|e| ApiError::bad_request(format!("Invalid image data: {e}")))?;
        Self::encode_animated_frames(
            std::iter::once(Ok::<_, image::ImageError>(image::Frame::new(img.into_rgba8()))),
            target_width,
            target_height,
            method,
        )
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_dimensions_normalize_to_buckets() {
        assert_eq!(MediaService::normalize_thumbnail_dimension(1), 32);
        assert_eq!(MediaService::normalize_thumbnail_dimension(33), 64);
        assert_eq!(MediaService::normalize_thumbnail_dimension(96), 96);
        assert_eq!(MediaService::normalize_thumbnail_dimension(100), 128);
        assert_eq!(MediaService::normalize_thumbnail_dimension(100_000), MAX_THUMB_OUTPUT_DIMENSION);
    }

    #[test]
    fn animated_thumbnail_rejects_excessive_frame_count() {
        let frames = (0..=MAX_ANIMATED_FRAMES)
            .map(|_| Ok(image::Frame::new(image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 0, 0, 255])))));
        let error = MediaService::encode_animated_frames(frames, 32, 32, ThumbnailMethod::Scale)
            .expect_err("frame count above MAX_ANIMATED_FRAMES must be rejected");
        assert!(error.message.contains("frame"), "unexpected error: {error:?}");
    }

    #[test]
    fn animated_thumbnail_rejects_cumulative_pixel_budget() {
        // 1024x1024 * 64 帧 = 64Mi pixels；第 65 帧超预算。
        let frames = (0..65)
            .map(|_| Ok(image::Frame::new(image::RgbaImage::from_pixel(1024, 1024, image::Rgba([0, 0, 0, 255])))));
        let error = MediaService::encode_animated_frames(frames, 32, 32, ThumbnailMethod::Scale)
            .expect_err("cumulative pixel budget must be enforced");
        assert!(error.message.contains("pixel"), "unexpected error: {error:?}");
    }
}
