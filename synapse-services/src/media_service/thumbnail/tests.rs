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
    let frames =
        (0..65).map(|_| Ok(image::Frame::new(image::RgbaImage::from_pixel(1024, 1024, image::Rgba([0, 0, 0, 255])))));
    let error = MediaService::encode_animated_frames(frames, 32, 32, ThumbnailMethod::Scale)
        .expect_err("cumulative pixel budget must be enforced");
    assert!(error.message.contains("pixel"), "unexpected error: {error:?}");
}

#[test]
fn static_thumbnail_does_not_upscale_small_source() {
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(1, 1, image::Rgba([1, 2, 3, 255])))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("encode png");
    let thumbnail =
        MediaService::generate_thumbnail(&png, 2048, 2048, ThumbnailMethod::Scale, false).expect("generate thumbnail");
    let decoded = image::load_from_memory(&thumbnail).expect("decode thumbnail");
    assert_eq!((decoded.width(), decoded.height()), (1, 1), "1x1 source must not be upscaled to 2048x2048");
}

#[test]
fn animated_thumbnail_does_not_upscale_small_frames() {
    let frames = (0..4).map(|_| Ok(image::Frame::new(image::RgbaImage::from_pixel(1, 1, image::Rgba([9, 9, 9, 255])))));
    let encoded = MediaService::encode_animated_frames(frames, 2048, 2048, ThumbnailMethod::Scale)
        .expect("encode animated thumbnail");
    let decoded = image::load_from_memory(&encoded).expect("decode animated thumbnail");
    assert_eq!((decoded.width(), decoded.height()), (1, 1), "1x1 frames must not be upscaled to 2048x2048");
}

#[test]
fn animated_thumbnail_rejects_cumulative_output_pixel_budget() {
    let frames =
        (0..30).map(|_| Ok(image::Frame::new(image::RgbaImage::from_pixel(1500, 1500, image::Rgba([1, 1, 1, 255])))));
    let error = MediaService::encode_animated_frames(frames, 2048, 2048, ThumbnailMethod::Scale)
        .expect_err("cumulative output pixel budget must be enforced");
    assert!(error.message.contains("cumulative"), "unexpected error: {error:?}");
}
