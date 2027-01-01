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
fn thumbnail_method_as_str_is_canonical_lowercase() {
    assert_eq!(ThumbnailMethod::Crop.as_str(), "crop");
    assert_eq!(ThumbnailMethod::Scale.as_str(), "scale");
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

    let config_large = ThumbnailSettings { width: 10000, height: 10000, method: ThumbnailMethod::Crop, quality: 80 };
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

#[tokio::test]
async fn find_media_file_name_rejects_path_traversal() {
    let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
    let media_path = temp_dir.path().to_str().unwrap();
    let service = MediaService::new(media_path, None, "test.server").await;

    assert!(service.find_media_file_name("../escape").await.is_err());
    assert!(service.find_media_file_name("a/b").await.is_err());
}

#[tokio::test]
async fn upload_does_not_overwrite_existing_media_id() {
    let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
    let media_path = temp_dir.path().to_str().unwrap();
    let service = MediaService::new(media_path, None, "test.server").await;
    let target = service.media_path.join("m_overwrite");

    service
        .upload_media_with_id("@u:test.server", "m_overwrite", b"original", "image/png", None)
        .await
        .expect("first upload");

    let buffered_err = service
        .upload_media_with_id("@u:test.server", "m_overwrite", b"overwrite", "image/png", None)
        .await
        .expect_err("duplicate media ID must be rejected");
    assert!(buffered_err.to_string().contains("already exists"), "unexpected error: {buffered_err}");
    assert_eq!(tokio::fs::read(&target).await.expect("read target"), b"original");

    let temp_upload = service.new_upload_temp_path().await.expect("temp path");
    tokio::fs::write(&temp_upload, b"spooled overwrite").await.expect("write temp");
    let spooled_err = service
        .upload_media_with_id_from_file("@u:test.server", "m_overwrite", temp_upload.clone(), 17, "image/png", None)
        .await
        .expect_err("duplicate spooled upload must be rejected");
    assert!(spooled_err.to_string().contains("already exists"), "unexpected error: {spooled_err}");
    assert_eq!(tokio::fs::read(&target).await.expect("read target"), b"original");
    assert!(!temp_upload.exists(), "rejected spooled upload must clean up its temp file");
}

#[tokio::test]
async fn spooled_upload_commits_without_leaving_temp_file() {
    let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
    let media_path = temp_dir.path().to_str().unwrap();
    let service = MediaService::new(media_path, None, "test.server").await;

    let temp_upload = service.new_upload_temp_path().await.expect("temp path");
    tokio::fs::write(&temp_upload, b"spooled payload").await.expect("write temp");
    service
        .upload_media_with_id_from_file(
            "@u:test.server",
            "m_spooled",
            temp_upload.clone(),
            15,
            "application/octet-stream",
            None,
        )
        .await
        .expect("spooled upload");

    let target = service.media_path.join("m_spooled");
    assert_eq!(tokio::fs::read(&target).await.expect("read target"), b"spooled payload");
    assert!(!temp_upload.exists(), "successful spooled upload must remove its temp file");
}

#[tokio::test]
async fn thumbnail_cache_filename_uses_canonical_method() {
    let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
    let media_path = temp_dir.path().to_str().unwrap();
    let service = MediaService::new(media_path, None, "test.server").await;

    let img = image::RgbImage::from_pixel(16, 16, image::Rgb([1u8, 2, 3]));
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
    service.upload_media_with_id("@u:test.server", "m_case", &png, "image/png", None).await.unwrap();

    let thumbnail = service.get_thumbnail("test.server", "m_case", 8, 8, "CROP", false).await.unwrap();
    assert!(!thumbnail.is_empty());
    assert!(
        service.thumbnail_path.join("m_case_32x32_crop.jpg").exists(),
        "uppercase request method must use the canonical lowercase cache filename"
    );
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
    let result =
        MediaService::generate_thumbnail(&buf, 9999, 9999, ThumbnailMethod::Scale, false).expect("缩略图生成应成功");
    assert!(!result.is_empty(), "应返回非空 JPEG 字节流");

    // 用 image crate 解码结果验证尺寸确实 ≤ 2048。
    let decoded = image::load_from_memory_with_format(&result, image::ImageFormat::Jpeg).expect("解码刚生成的缩略图");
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
