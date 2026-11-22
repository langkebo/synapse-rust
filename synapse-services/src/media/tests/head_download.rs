//! 下载路径的 content-type 解析与 `HEAD`/`GET` 一致性。
//!
//! 拆分自 `tests.rs`：`check_file_size_ratchet.py` 冻结了父文件上限，新增/相关用例
//! 按主题挂到子模块。

use super::*;

/// P3-1：`HEAD` 走元数据路径（`stat`，不 `open` 文件），因此它给出的头必须与
/// `GET` 一致；未知 media 也必须同样是 404，而不是把 `stat` 失败暴露成 500。
#[tokio::test]
async fn head_download_headers_match_get_without_opening_the_file() {
    let (media_domain_service, _media_service, user, _temp_dir) = setup_test_media_domain("head_probe_tester").await;

    let body = b"head probe body";
    let upload = media_domain_service
        .upload_media(&user.user_id, body, "text/plain", Some("probe.txt"))
        .await
        .expect("failed to upload media");
    let media_id = upload
        .get("content_uri")
        .and_then(|v| v.as_str())
        .and_then(|content_uri| content_uri.rsplit('/').next())
        .expect("upload response should contain media_id")
        .to_string();

    let get = media_domain_service
        .download_media_stream("test.server", &media_id, None)
        .await
        .expect("GET path should open and describe the media");
    let head = media_domain_service
        .download_media_headers("test.server", &media_id, None)
        .await
        .expect("HEAD path should describe the media from metadata");

    assert_eq!(head.content_type, get.headers.content_type);
    assert_eq!(head.content_length, get.headers.content_length);
    assert_eq!(head.content_disposition, get.headers.content_disposition);
    assert_eq!(head.content_length, body.len());

    let missing = media_domain_service
        .download_media_headers("test.server", "does-not-exist", None)
        .await
        .expect_err("unknown media must 404 on the metadata-only path too");
    assert_eq!(missing.http_status(), axum::http::StatusCode::NOT_FOUND);
}

#[test]
fn test_guess_content_type_prefers_detected_bytes_over_filename_extension() {
    let png_bytes = b"\x89PNG\r\n\x1a\nrest";

    assert_eq!(guess_content_type("document.txt", png_bytes), "image/png");
}

#[test]
fn test_guess_content_type_falls_back_to_filename_extension() {
    assert_eq!(guess_content_type("notes.json", b"plain text"), "application/json");
    assert_eq!(guess_content_type("archive.unknown", b"plain text"), "application/octet-stream");
}
