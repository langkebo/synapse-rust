//! 缩略图：生成（含动图）、缓存索引、过期清理与解码防护。

use super::*;

impl MediaService {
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
