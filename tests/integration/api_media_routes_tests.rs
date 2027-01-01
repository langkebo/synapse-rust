use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn setup_test_app() -> axum::Router {
    super::setup_fresh_test_app().await
}

async fn register_user(app: &axum::Router, username: &str) -> String {
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/register")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "username": username,
                "password": "Password123!",
                "auth": { "type": "m.login.dummy" }
            })
            .to_string(),
        ))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    json["access_token"].as_str().unwrap().to_string()
}

fn parse_mxc_uri(content_uri: &str) -> (String, String) {
    let without_scheme = content_uri.strip_prefix("mxc://").unwrap();
    let (server_name, media_id) = without_scheme.split_once('/').unwrap();
    (server_name.to_string(), media_id.to_string())
}

fn tiny_png() -> Vec<u8> {
    use image::{ImageBuffer, ImageFormat, Rgb};

    let image = ImageBuffer::from_pixel(2, 2, Rgb([0_u8, 200_u8, 0_u8]));
    let dynamic = image::DynamicImage::ImageRgb8(image);
    let mut output = Vec::new();
    dynamic.write_to(&mut std::io::Cursor::new(&mut output), ImageFormat::Png).expect("encode test png");
    output
}

#[tokio::test]
async fn test_media_routes_share_content_across_versions() {
    let app = setup_test_app().await;
    let token = register_user(&app, &format!("media_routes_shared_{}", rand::random::<u32>())).await;

    let upload_request = Request::builder()
        .method("POST")
        .uri("/_matrix/media/v1/upload?filename=shared.png")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "image/png")
        .body(Body::from(vec![0x89, 0x50, 0x4E, 0x47, 0x0D]))
        .unwrap();

    let upload_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), upload_request).await.unwrap();
    assert_eq!(upload_response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(upload_response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let (server_name, media_id) = parse_mxc_uri(json["content_uri"].as_str().unwrap());

    let v3_download_request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/media/v3/download/{}/{}", server_name, media_id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let v3_download_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), v3_download_request).await.unwrap();
    assert_eq!(v3_download_response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(v3_download_response.into_body(), 2048).await.unwrap();
    assert_eq!(body.as_ref(), &[0x89, 0x50, 0x4E, 0x47, 0x0D]);

    let r1_download_request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/media/r1/download/{}/{}/shared.png", server_name, media_id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let r1_download_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), r1_download_request).await.unwrap();
    assert_eq!(r1_download_response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(r1_download_response.into_body(), 2048).await.unwrap();
    assert_eq!(body.as_ref(), &[0x89, 0x50, 0x4E, 0x47, 0x0D]);

    let config_request = Request::builder()
        .method("GET")
        .uri("/_matrix/media/r0/config")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let config_response = ServiceExt::<Request<Body>>::oneshot(app, config_request).await.unwrap();
    assert_eq!(config_response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(config_response.into_body(), 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    // The /config endpoint must report a positive upload size limit; the exact
    // value depends on the test configuration (default 1_000_000 bytes).
    assert!(json["m.upload.size"].as_i64().unwrap_or(0) > 0);
}

/// S27 / G-2: PUT /_matrix/media/v3/upload/{server}/{media_id}（MSC2246 异步上传）
/// 此前漏配 DefaultBodyLimit，落回 Axum 默认 2MB —— 超过 2MB 的合法上传被 413 拒绝。
/// 本测试上传 ~3MB，必须成功（修复前返回 413）。
#[tokio::test]
async fn test_media_upload_with_id_accepts_over_2mb_body() {
    // G-1: 上传 body limit 的单一权威来源是 config.server.max_upload_size。
    // 默认测试 config 为 1MB（对齐 /config 注释），无法承载 3MB 负载；此处显式
    // 放宽到生产默认 50MB，以验证 S27/G-2 的 DefaultBodyLimit 修复（>2MB 不被 413）。
    let (app, _state) = super::setup_fresh_test_app_with_config(|container| {
        super::config_mut(container).server.max_upload_size = 50 * 1024 * 1024;
    })
    .await;
    let token = register_user(&app, &format!("media_put_limit_{}", rand::random::<u32>())).await;

    // 先通过普通上传拿到本地 server_name
    let probe_request = Request::builder()
        .method("POST")
        .uri("/_matrix/media/v1/upload?filename=probe.bin")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/octet-stream")
        .body(Body::from(vec![1u8, 2, 3]))
        .unwrap();
    let probe_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), probe_request).await.unwrap();
    assert_eq!(probe_response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(probe_response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let (server_name, _) = parse_mxc_uri(json["content_uri"].as_str().unwrap());

    // 3MB 负载（大于 Axum 默认 2MB、小于路由 50MB 上限）
    let payload = vec![0xABu8; 3 * 1024 * 1024];
    let media_id = format!("putlimit{}", rand::random::<u64>());
    let put_request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/media/v3/upload/{}/{}", server_name, media_id))
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/octet-stream")
        .body(Body::from(payload.clone()))
        .unwrap();

    let put_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), put_request).await.unwrap();
    let status = put_response.status();
    assert_ne!(status, StatusCode::PAYLOAD_TOO_LARGE, "S27 回归：3MB 的 MSC2246 上传被 413 拒绝");
    assert_eq!(status, StatusCode::OK, "3MB 的 upload_with_id 必须成功");

    // 下载校验内容完整
    let download_request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/media/v3/download/{}/{}", server_name, media_id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let download_response = ServiceExt::<Request<Body>>::oneshot(app, download_request).await.unwrap();
    assert_eq!(download_response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(download_response.into_body(), 4 * 1024 * 1024).await.unwrap();
    assert_eq!(body.as_ref(), payload.as_slice());
}

#[tokio::test]
async fn test_media_preview_and_delete_boundaries() {
    // P2-11: preview_url endpoint requires msc4452_enabled=true to return 200.
    let (app, _state) = super::setup_fresh_test_app_with_config(|container| {
        super::config_mut(container).experimental.msc4452_enabled = true;
    })
    .await;
    let token = register_user(&app, "media_routes_delete").await;

    let upload_request = Request::builder()
        .method("POST")
        .uri("/_matrix/media/r0/upload?filename=delete.txt")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "text/plain")
        .body(Body::from("delete-me"))
        .unwrap();

    let upload_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), upload_request).await.unwrap();
    assert_eq!(upload_response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(upload_response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let (server_name, media_id) = parse_mxc_uri(json["content_uri"].as_str().unwrap());

    // S10: preview_url 强制认证（AuthenticatedUser）。必须携带 access token。
    let v1_preview_request = Request::builder()
        .method("GET")
        .uri("/_matrix/media/v1/preview_url?url=https://example.com")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let v1_preview_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), v1_preview_request).await.unwrap();
    assert_eq!(v1_preview_response.status(), StatusCode::OK);

    // `ts` 是历史参数、**接受但忽略**：`PreviewUrlParams` 声明了 `ts: Option<i64>`，并用
    // `#[expect(dead_code)]` 标明"解析只为兼容、故意不读"。这条请求把它带上并仍期望 200，
    // 锁住的是"降级兼容"这个性质：若有人把 `ts` 变成必填（`ts: i64`），这里会先红，
    // 而不是让真实客户端在线上收 400（CODE-12 的连带断言）。
    //
    // ⚠️ 别指望加 `#[serde(deny_unknown_fields)]` 能红：`ts` 是**已声明字段**，不属于
    // unknown field，加了它这里照样 200（2026-10-26 变异自证实测）。唯一有效的变异是
    // 把 `ts` 改成必填 —— 实测 `left: 400 / right: 200`。
    let v3_preview_request = Request::builder()
        .method("GET")
        .uri("/_matrix/media/v3/preview_url?url=https://example.com&ts=1700000000000")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let v3_preview_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), v3_preview_request).await.unwrap();
    assert_eq!(v3_preview_response.status(), StatusCode::OK);

    let delete_request = Request::builder()
        .method("POST")
        .uri(format!("/_matrix/media/v3/delete/{}/{}", server_name, media_id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let delete_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), delete_request).await.unwrap();
    assert_eq!(delete_response.status(), StatusCode::OK);

    let missing_thumbnail_request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/media/r0/thumbnail/{}/{}?width=64&height=64", server_name, media_id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let missing_thumbnail_response =
        ServiceExt::<Request<Body>>::oneshot(app.clone(), missing_thumbnail_request).await.unwrap();
    assert_eq!(missing_thumbnail_response.status(), StatusCode::NOT_FOUND);

    let download_after_delete_request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/media/v3/download/{}/{}", server_name, media_id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let download_after_delete_response =
        ServiceExt::<Request<Body>>::oneshot(app, download_after_delete_request).await.unwrap();
    assert_eq!(download_after_delete_response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_client_v1_authenticated_media_download_requires_access_token() {
    let app = setup_test_app().await;
    let token = register_user(&app, &format!("media_auth_download_{}", rand::random::<u32>())).await;

    let upload_request = Request::builder()
        .method("POST")
        .uri("/_matrix/media/v3/upload?filename=auth-download.txt")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "text/plain")
        .body(Body::from("authenticated-media"))
        .unwrap();
    let upload_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), upload_request).await.unwrap();
    assert_eq!(upload_response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(upload_response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let (server_name, media_id) = parse_mxc_uri(json["content_uri"].as_str().unwrap());

    let anonymous_request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/client/v1/media/download/{}/{}", server_name, media_id))
        .body(Body::empty())
        .unwrap();
    let anonymous_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), anonymous_request).await.unwrap();
    assert_eq!(anonymous_response.status(), StatusCode::UNAUTHORIZED);

    let authed_request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/client/v1/media/download/{}/{}", server_name, media_id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let authed_response = ServiceExt::<Request<Body>>::oneshot(app, authed_request).await.unwrap();
    assert_eq!(authed_response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(authed_response.into_body(), 2048).await.unwrap();
    assert_eq!(body.as_ref(), b"authenticated-media");
}

#[tokio::test]
async fn test_client_v1_authenticated_media_thumbnail_and_preview_routes_work() {
    // P2-11: preview_url endpoint requires msc4452_enabled=true to return 200.
    let (app, _state) = super::setup_fresh_test_app_with_config(|container| {
        super::config_mut(container).experimental.msc4452_enabled = true;
    })
    .await;
    let token = register_user(&app, &format!("media_auth_thumbnail_{}", rand::random::<u32>())).await;

    let upload_request = Request::builder()
        .method("POST")
        .uri("/_matrix/media/v3/upload?filename=thumb.png")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "image/png")
        .body(Body::from(tiny_png()))
        .unwrap();
    let upload_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), upload_request).await.unwrap();
    assert_eq!(upload_response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(upload_response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let (server_name, media_id) = parse_mxc_uri(json["content_uri"].as_str().unwrap());

    let preview_request = Request::builder()
        .method("GET")
        .uri("/_matrix/client/v1/media/preview_url?url=https://example.com")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let preview_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), preview_request).await.unwrap();
    assert_eq!(preview_response.status(), StatusCode::OK);

    let thumbnail_request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/client/v1/media/thumbnail/{}/{}?width=32&height=32&method=scale", server_name, media_id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let thumbnail_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), thumbnail_request).await.unwrap();
    assert_eq!(thumbnail_response.status(), StatusCode::OK);
    assert_eq!(thumbnail_response.headers().get("content-type").unwrap(), "image/jpeg");

    let anonymous_thumbnail_request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/client/v1/media/thumbnail/{}/{}?width=32&height=32&method=scale", server_name, media_id))
        .body(Body::empty())
        .unwrap();
    let anonymous_thumbnail_response =
        ServiceExt::<Request<Body>>::oneshot(app, anonymous_thumbnail_request).await.unwrap();
    assert_eq!(anonymous_thumbnail_response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_media_delete_forbids_admin_override() {
    let app = setup_test_app().await;
    let owner_token = register_user(&app, &format!("media_owner_{}", rand::random::<u32>())).await;
    let (admin_token, _) = super::get_admin_token(&app).await;

    let upload_request = Request::builder()
        .method("POST")
        .uri("/_matrix/media/r0/upload?filename=admin-delete.txt")
        .header("Authorization", format!("Bearer {}", owner_token))
        .header("Content-Type", "text/plain")
        .body(Body::from("owner-media"))
        .unwrap();

    let upload_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), upload_request).await.unwrap();
    assert_eq!(upload_response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(upload_response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let (server_name, media_id) = parse_mxc_uri(json["content_uri"].as_str().unwrap());

    let admin_delete_request = Request::builder()
        .method("POST")
        .uri(format!("/_matrix/media/v3/delete/{}/{}", server_name, media_id))
        .header("Authorization", format!("Bearer {}", admin_token))
        .body(Body::empty())
        .unwrap();

    let admin_delete_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), admin_delete_request).await.unwrap();
    assert_eq!(admin_delete_response.status(), StatusCode::FORBIDDEN);

    let owner_download_request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/media/v3/download/{}/{}", server_name, media_id))
        .header("Authorization", format!("Bearer {}", owner_token))
        .body(Body::empty())
        .unwrap();

    let owner_download_response = ServiceExt::<Request<Body>>::oneshot(app, owner_download_request).await.unwrap();
    assert_eq!(owner_download_response.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_media_download_requires_authentication_for_unreferenced_local_media() {
    let app = setup_test_app().await;
    let token = register_user(&app, &format!("media_routes_public_read_{}", rand::random::<u32>())).await;

    let upload_request = Request::builder()
        .method("POST")
        .uri("/_matrix/media/v3/upload?filename=authenticated-read.txt")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "text/plain")
        .body(Body::from("authenticated-media"))
        .unwrap();
    let upload_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), upload_request).await.unwrap();
    assert_eq!(upload_response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(upload_response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let (server_name, media_id) = parse_mxc_uri(json["content_uri"].as_str().unwrap());

    let anonymous_download_request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/media/v3/download/{}/{}", server_name, media_id))
        .body(Body::empty())
        .unwrap();
    let anonymous_download_response =
        ServiceExt::<Request<Body>>::oneshot(app.clone(), anonymous_download_request).await.unwrap();
    assert_eq!(
        anonymous_download_response.status(),
        StatusCode::UNAUTHORIZED,
        "unreferenced local media must not be downloadable anonymously"
    );

    let authenticated_download_request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/media/v3/download/{}/{}", server_name, media_id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let authenticated_download_response =
        ServiceExt::<Request<Body>>::oneshot(app.clone(), authenticated_download_request).await.unwrap();
    assert_eq!(authenticated_download_response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(authenticated_download_response.into_body(), 2048).await.unwrap();
    assert_eq!(body.as_ref(), b"authenticated-media");

    let anonymous_delete_request = Request::builder()
        .method("POST")
        .uri(format!("/_matrix/media/v3/delete/{}/{}", server_name, media_id))
        .body(Body::empty())
        .unwrap();
    let anonymous_delete_response = ServiceExt::<Request<Body>>::oneshot(app, anonymous_delete_request).await.unwrap();
    assert_eq!(anonymous_delete_response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_media_upload_and_route_boundaries_are_preserved() {
    let app = setup_test_app().await;
    let token = register_user(&app, "media_routes_boundaries").await;

    let r0_upload_request = Request::builder()
        .method("POST")
        .uri("/_matrix/media/r0/upload?filename=legacy.txt")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "text/plain")
        .body(Body::from("legacy-upload"))
        .unwrap();
    let r0_upload_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), r0_upload_request).await.unwrap();
    assert_eq!(r0_upload_response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(r0_upload_response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let (server_name, media_id) = parse_mxc_uri(json["content_uri"].as_str().unwrap());
    let named_media_id = format!("boundary_media_{}", rand::random::<u32>());

    let v3_put_upload_request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/media/v3/upload/{}/{}?filename=modern.txt", server_name, named_media_id))
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "text/plain")
        .body(Body::from("modern-upload"))
        .unwrap();
    let v3_put_upload_response =
        ServiceExt::<Request<Body>>::oneshot(app.clone(), v3_put_upload_request).await.unwrap();
    assert_eq!(v3_put_upload_response.status(), StatusCode::OK);

    let v1_delete_request = Request::builder()
        .method("POST")
        .uri(format!("/_matrix/media/v1/delete/{}/{}", server_name, media_id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let v1_delete_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), v1_delete_request).await.unwrap();
    assert_eq!(v1_delete_response.status(), StatusCode::OK);

    let r1_preview_request = Request::builder()
        .method("GET")
        .uri("/_matrix/media/r1/preview_url?url=https://example.com")
        .body(Body::empty())
        .unwrap();
    let r1_preview_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), r1_preview_request).await.unwrap();
    assert_eq!(r1_preview_response.status(), StatusCode::NOT_FOUND);

    let r0_delete_request = Request::builder()
        .method("POST")
        .uri(format!("/_matrix/media/r0/delete/{}/{}", server_name, media_id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let r0_delete_response = ServiceExt::<Request<Body>>::oneshot(app, r0_delete_request).await.unwrap();
    assert_eq!(r0_delete_response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_named_media_upload_uses_provided_media_id() {
    let app = setup_test_app().await;
    let token = register_user(&app, &format!("media_routes_named_{}", rand::random::<u32>())).await;

    let bootstrap_upload_request = Request::builder()
        .method("POST")
        .uri("/_matrix/media/v3/upload?filename=bootstrap.txt")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "text/plain")
        .body(Body::from("bootstrap"))
        .unwrap();
    let bootstrap_upload_response =
        ServiceExt::<Request<Body>>::oneshot(app.clone(), bootstrap_upload_request).await.unwrap();
    assert_eq!(bootstrap_upload_response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(bootstrap_upload_response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let (server_name, _) = parse_mxc_uri(json["content_uri"].as_str().unwrap());
    let named_media_id = format!("named_media_{}", rand::random::<u32>());

    let named_upload_request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/media/v3/upload/{}/{}?filename=named.txt", server_name, named_media_id))
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "text/plain")
        .body(Body::from("named-upload"))
        .unwrap();
    let named_upload_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), named_upload_request).await.unwrap();
    assert_eq!(named_upload_response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(named_upload_response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["content_uri"].as_str().unwrap(), format!("mxc://{}/{}", server_name, named_media_id));
    assert_eq!(json["media_id"].as_str().unwrap(), named_media_id);

    let download_request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/media/v3/download/{}/{}", server_name, named_media_id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let download_response = ServiceExt::<Request<Body>>::oneshot(app, download_request).await.unwrap();
    assert_eq!(download_response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(download_response.into_body(), 2048).await.unwrap();
    assert_eq!(body.as_ref(), b"named-upload");
}

#[tokio::test]
async fn test_named_media_upload_rejects_duplicate_media_id() {
    let app = setup_test_app().await;
    let token = register_user(&app, &format!("media_routes_duplicate_{}", rand::random::<u32>())).await;

    let media_id = format!("fixed_media_{}", rand::random::<u32>());
    let bootstrap_upload_request = Request::builder()
        .method("POST")
        .uri("/_matrix/media/v3/upload?filename=bootstrap.txt")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "text/plain")
        .body(Body::from("bootstrap"))
        .unwrap();
    let bootstrap_upload_response =
        ServiceExt::<Request<Body>>::oneshot(app.clone(), bootstrap_upload_request).await.unwrap();
    assert_eq!(bootstrap_upload_response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(bootstrap_upload_response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let (server_name, _) = parse_mxc_uri(json["content_uri"].as_str().unwrap());

    let first_request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/media/v3/upload/{}/{}?filename=first.txt", server_name, media_id))
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "text/plain")
        .body(Body::from("first"))
        .unwrap();
    let first_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), first_request).await.unwrap();
    assert_eq!(first_response.status(), StatusCode::OK);

    let duplicate_request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/media/v3/upload/{}/{}?filename=second.txt", server_name, media_id))
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "text/plain")
        .body(Body::from("second"))
        .unwrap();
    let duplicate_response = ServiceExt::<Request<Body>>::oneshot(app, duplicate_request).await.unwrap();
    assert_eq!(duplicate_response.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn test_named_media_upload_rejects_non_local_server_name() {
    let app = setup_test_app().await;
    let token = register_user(&app, &format!("media_routes_server_name_{}", rand::random::<u32>())).await;
    let media_id = format!("fixed_media_{}", rand::random::<u32>());

    let request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/media/v3/upload/{}/{}?filename=bad.txt", "remote.example.com", media_id))
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "text/plain")
        .body(Body::from("bad-server-name"))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app, request).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let body = axum::body::to_bytes(response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["errcode"], "M_BAD_JSON");
}

#[tokio::test]
async fn test_media_download_rejects_foreign_server_namespace() {
    let app = setup_test_app().await;
    let token = register_user(&app, &format!("media_routes_foreign_download_{}", rand::random::<u32>())).await;

    let upload_request = Request::builder()
        .method("POST")
        .uri("/_matrix/media/v3/upload?filename=foreign-download.txt")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "text/plain")
        .body(Body::from("local-only-media"))
        .unwrap();
    let upload_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), upload_request).await.unwrap();
    assert_eq!(upload_response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(upload_response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let (_, media_id) = parse_mxc_uri(json["content_uri"].as_str().unwrap());

    let download_request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/media/v3/download/{}/{}", "remote.example.com", media_id))
        .body(Body::empty())
        .unwrap();
    let download_response = ServiceExt::<Request<Body>>::oneshot(app, download_request).await.unwrap();
    assert_eq!(download_response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_media_delete_rejects_foreign_server_namespace() {
    let app = setup_test_app().await;
    let token = register_user(&app, &format!("media_routes_foreign_delete_{}", rand::random::<u32>())).await;

    let upload_request = Request::builder()
        .method("POST")
        .uri("/_matrix/media/v3/upload?filename=foreign-delete.txt")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "text/plain")
        .body(Body::from("local-media"))
        .unwrap();
    let upload_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), upload_request).await.unwrap();
    assert_eq!(upload_response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(upload_response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let (server_name, media_id) = parse_mxc_uri(json["content_uri"].as_str().unwrap());

    let delete_request = Request::builder()
        .method("POST")
        .uri(format!("/_matrix/media/v3/delete/{}/{}", "remote.example.com", media_id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let delete_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), delete_request).await.unwrap();
    assert_eq!(delete_response.status(), StatusCode::NOT_FOUND);

    let local_download_request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/media/v3/download/{}/{}", server_name, media_id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let local_download_response = ServiceExt::<Request<Body>>::oneshot(app, local_download_request).await.unwrap();
    assert_eq!(local_download_response.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_media_thumbnail_rejects_foreign_server_namespace() {
    let app = setup_test_app().await;
    let token = register_user(&app, &format!("media_routes_foreign_thumbnail_{}", rand::random::<u32>())).await;

    let upload_request = Request::builder()
        .method("POST")
        .uri("/_matrix/media/v3/upload?filename=foreign-thumbnail.txt")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "text/plain")
        .body(Body::from("local-thumbnail-source"))
        .unwrap();
    let upload_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), upload_request).await.unwrap();
    assert_eq!(upload_response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(upload_response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let (_, media_id) = parse_mxc_uri(json["content_uri"].as_str().unwrap());

    let thumbnail_request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/media/v3/thumbnail/{}/{}?width=64&height=64", "remote.example.com", media_id))
        .body(Body::empty())
        .unwrap();
    let thumbnail_response = ServiceExt::<Request<Body>>::oneshot(app, thumbnail_request).await.unwrap();
    assert_eq!(thumbnail_response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_legacy_media_download_missing_returns_not_found_status() {
    let app = setup_test_app().await;

    let missing_media_id = format!("missing_media_{}", rand::random::<u32>());

    // v1 download remains public (no auth required)
    let v1_request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/media/v1/download/{}/{}", "example.com", missing_media_id))
        .body(Body::empty())
        .unwrap();
    let v1_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), v1_request).await.unwrap();
    assert_eq!(v1_response.status(), StatusCode::NOT_FOUND);

    let body = axum::body::to_bytes(v1_response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["errcode"], "M_NOT_FOUND");

    // r1 download now requires auth (VULN-01/02 fix)
    let token = register_user(&app, &format!("legacy_dl_{}", rand::random::<u32>())).await;
    let r1_request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/media/r1/download/{}/{}/missing.txt", "example.com", missing_media_id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let r1_response = ServiceExt::<Request<Body>>::oneshot(app, r1_request).await.unwrap();
    assert_eq!(r1_response.status(), StatusCode::NOT_FOUND);

    let body = axum::body::to_bytes(r1_response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["errcode"], "M_NOT_FOUND");
}

// ============================================================================
// P2-11: MSC4452 endpoint-level 403 enforcement
// ============================================================================
//
// Synapse v1.154 (#19715) introduced MSC4452: when the
// `io.element.msc4452.preview_url` capability is disabled (controlled by
// `config.experimental.msc4452_enabled`, default false), the
// `GET /_matrix/media/v3/preview_url` endpoint MUST return 403 Forbidden.
//
// The capability declaration already exists in capability_governance.rs; this
// test verifies the endpoint-level enforcement.

/// P2-11 RED: when `msc4452_enabled` is false (default), the preview_url
/// endpoint MUST return 403 Forbidden, matching Synapse v1.154 behavior.
#[tokio::test]
async fn test_p2_11_preview_url_returns_403_when_msc4452_disabled() {
    // Default config has msc4452_enabled = false.
    let app = setup_test_app().await;
    // S10: preview_url 强制认证，须先注册用户拿 token（否则返回 401 而非 403）。
    let token = register_user(&app, &format!("media_preview_disabled_{}", rand::random::<u32>())).await;

    let request = Request::builder()
        .method("GET")
        .uri("/_matrix/media/v3/preview_url?url=https://example.com")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app, request).await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "P2-11: preview_url must return 403 when msc4452_enabled is false (default)"
    );

    let body = axum::body::to_bytes(response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["errcode"], "M_FORBIDDEN", "P2-11: 403 response must use M_FORBIDDEN errcode");
}

// ============================================================================
// Content scanner (U-3): a scanner that reports a threat must block the store
// ============================================================================

/// The scanner has two failure shapes: `Err` = "the scanner could not answer"
/// (already fail-closed via `?`), and `Ok(safe: false)` = "it answered: threat".
/// The upload paths used to discard the latter, so a configured scanner looked
/// protective while every malicious upload was stored. This drives the real
/// route with a webhook scanner that reports a threat.
#[tokio::test]
async fn unsafe_scan_verdict_blocks_upload_and_stores_nothing() {
    use synapse_common::content_scanner::ScannerType;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mock = MockServer::start().await;
    // The bootstrap upload below only exists to learn the local server name, so
    // the scanner answers "safe" exactly once and "threat" afterwards.
    Mock::given(method("POST"))
        .and(path("/scan"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"safe": true})))
        .up_to_n_times(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/scan"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "safe": false,
            "threat_type": "virus",
            "threat_message": "Eicar-Test-Signature"
        })))
        .mount(&mock)
        .await;

    let (app, state) = super::setup_fresh_test_app_with_config(|container| {
        {
            let config = super::config_mut(container);
            config.content_scanner.enabled = true;
            config.content_scanner.scanner_type = ScannerType::Webhook;
            config.content_scanner.webhook_url = Some(format!("{}/scan", mock.uri()));
        }
        // `ContentScanner` captures its config at construction, and the test
        // container is built *before* this closure runs — so rebuild it from the
        // config we just set. (In production the scanner is built once at
        // startup from the file config, which is why a config change needs a
        // restart; that is normal for a homeserver.)
        let scanner_config = super::config_mut(container).content_scanner.clone();
        container.core.content_scanner =
            std::sync::Arc::new(synapse_services::content_scanner::ContentScanner::new(scanner_config));
    })
    .await;

    let token = register_user(&app, &format!("scan_unsafe_{}", rand::random::<u32>())).await;

    // The named-upload route validates the server name against the local one;
    // ask the server for it instead of hard-coding (the test app is `localhost`).
    let bootstrap_request = Request::builder()
        .method("POST")
        .uri("/_matrix/media/v3/upload?filename=bootstrap.txt")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "text/plain")
        .body(Body::from("bootstrap"))
        .unwrap();
    let bootstrap_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), bootstrap_request).await.unwrap();
    assert_eq!(bootstrap_response.status(), StatusCode::OK, "the bootstrap upload must pass the scanner");
    let body = axum::body::to_bytes(bootstrap_response.into_body(), 2048).await.unwrap();
    let bootstrap_json: Value = serde_json::from_slice(&body).unwrap();
    let (server_name, _) = parse_mxc_uri(bootstrap_json["content_uri"].as_str().unwrap());

    let media_id = format!("unsafe_{}", rand::random::<u32>());

    let upload_request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/media/v3/upload/{server_name}/{media_id}?filename=eicar.txt"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "text/plain")
        .body(Body::from("X5O!P%@AP[4\\PZX54(P^)7CC)7}$EICAR-STANDARD-ANTIVIRUS-TEST-FILE"))
        .unwrap();
    let upload_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), upload_request).await.unwrap();
    let status = upload_response.status();
    let body = axum::body::to_bytes(upload_response.into_body(), 2048).await.unwrap();
    let error_json: Value =
        serde_json::from_slice(&body).unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&body)}));
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a scanner verdict of `safe: false` must block the upload; got {error_json}"
    );
    assert_eq!(error_json["errcode"], "M_FORBIDDEN", "got {error_json}");
    assert!(
        error_json["error"].as_str().unwrap_or_default().contains("virus"),
        "the threat must reach the client: {error_json}"
    );

    // The outcome is counted, so an operator can see blocks without reading logs.
    let blocked = state
        .services
        .core
        .metrics
        .get_counter("content_scans_blocked_total")
        .map(|counter| counter.get())
        .unwrap_or_default();
    assert_eq!(blocked, 1, "the blocked upload must be counted under content_scans_blocked_total");

    // Nothing was stored: the media must not be retrievable.
    let download_request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/media/v3/download/{server_name}/{media_id}"))
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let download_response = ServiceExt::<Request<Body>>::oneshot(app, download_request).await.unwrap();
    assert_eq!(download_response.status(), StatusCode::NOT_FOUND, "a rejected upload must not be retrievable");
}

/// Upload `content` through the public media route and return
/// `(server_name, media_id)`.
async fn upload_bytes(app: &axum::Router, token: &str, content: &[u8], filename: &str) -> (String, String) {
    let request = Request::builder()
        .method("POST")
        .uri(format!("/_matrix/media/v3/upload?filename={filename}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/octet-stream")
        .body(Body::from(content.to_vec()))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "upload of {filename} must succeed");
    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    parse_mxc_uri(json["content_uri"].as_str().unwrap())
}

/// Read `media_metadata.quarantine_status` for a media id straight from the
/// per-test schema; `None` means no row.
async fn quarantine_status_in_db(state: &synapse_web::routes::state::AppState, media_id: &str) -> Option<String> {
    sqlx::query_scalar::<_, Option<String>>("SELECT quarantine_status FROM media_metadata WHERE media_id = $1")
        .bind(media_id)
        .fetch_optional(&*state.services.database_pool())
        .await
        .expect("quarantine status read must succeed")
        .flatten()
}

/// U-3 §6.2 acceptance ②: hash-level automatic quarantine.
///
/// Upload content A, quarantine that media through the existing admin path
/// (`MediaDomainService::quarantine_media`), then upload byte-identical content
/// again under a new media id. The second row must already be `quarantined`
/// **without any scanner being configured** — the default test config has the
/// content scanner disabled, so nothing here can be attributed to scanning.
/// Different content must be unaffected.
#[tokio::test]
async fn hash_level_quarantine_auto_quarantines_identical_reupload() {
    let (app, state) = super::setup_fresh_test_app_with_state().await;
    assert!(
        !state.services.core.content_scanner.is_enabled(),
        "this test must prove hash-level quarantine without scanner involvement"
    );

    let token = register_user(&app, &format!("media_hash_q_{}", rand::random::<u32>())).await;

    let identical = b"identical-content-for-hash-quarantine-acceptance".to_vec();
    let (server_name, first_id) = upload_bytes(&app, &token, &identical, "first.bin").await;
    assert_eq!(
        quarantine_status_in_db(&state, &first_id).await.as_deref(),
        None,
        "a fresh upload must not be quarantined"
    );

    // Manual quarantine through the existing admin service path.
    state
        .services
        .extensions
        .media_domain_service
        .quarantine_media(&server_name, &first_id, "@admin:localhost")
        .await
        .expect("admin quarantine must succeed");

    // Byte-identical content, new media id: must be written quarantined.
    let (_, second_id) = upload_bytes(&app, &token, &identical, "second.bin").await;
    assert_ne!(second_id, first_id, "the re-upload must get its own media id");
    assert_eq!(
        quarantine_status_in_db(&state, &second_id).await.as_deref(),
        Some("quarantined"),
        "byte-identical content must be auto-quarantined without scanning"
    );

    // The hit is observable as a counter, not just a log line.
    let hits = state
        .services
        .core
        .metrics
        .get_counter("media_hash_quarantine_uploads_total")
        .map(|counter| counter.get())
        .unwrap_or_default();
    assert_eq!(hits, 1, "the hash-quarantine hit must be counted");

    // Different content is unaffected.
    let (_, third_id) = upload_bytes(&app, &token, b"completely different bytes", "third.bin").await;
    assert_eq!(
        quarantine_status_in_db(&state, &third_id).await.as_deref(),
        None,
        "different content must not inherit the quarantine ruling"
    );
}

/// The `thumbnails` table used to be read/written by nothing — the thumbnail
/// cache was "the filesystem is the index". This pins the closed loop: a lazily
/// generated thumbnail is recorded once per variant, and deleting the media
/// removes the row again.
#[tokio::test]
async fn test_thumbnail_request_records_index_row_and_delete_clears_it() {
    let (app, pool, _cache) = super::setup_fresh_test_app_with_pool().await;
    let token = register_user(&app, &format!("media_thumb_index_{}", rand::random::<u32>())).await;

    let thumbnail_uri = |server_name: &str, media_id: &str| {
        format!("/_matrix/client/v1/media/thumbnail/{server_name}/{media_id}?width=32&height=32&method=scale")
    };

    let upload_request = Request::builder()
        .method("POST")
        .uri("/_matrix/media/v3/upload?filename=indexed-thumb.png")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "image/png")
        .body(Body::from(tiny_png()))
        .unwrap();
    let upload_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), upload_request).await.unwrap();
    assert_eq!(upload_response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(upload_response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let (server_name, media_id) = parse_mxc_uri(json["content_uri"].as_str().unwrap());

    let request_thumbnail = || {
        Request::builder()
            .method("GET")
            .uri(thumbnail_uri(&server_name, &media_id))
            .header("Authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap()
    };

    let thumbnail_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request_thumbnail()).await.unwrap();
    assert_eq!(thumbnail_response.status(), StatusCode::OK);

    // Dimensions are the requested values (the cache key / file name), not the
    // clamped output size; `is_animated` mirrors the `_animated` file suffix.
    let rows = sqlx::query_as::<_, (i32, i32, String, bool, String)>(
        "SELECT width, height, method, is_animated, content_type FROM thumbnails WHERE media_id = $1",
    )
    .bind(&media_id)
    .fetch_all(&*pool)
    .await
    .expect("thumbnails index read must succeed");
    assert_eq!(
        rows,
        vec![(32, 32, "scale".to_string(), false, "image/jpeg".to_string())],
        "one generated variant must record exactly one index row"
    );

    // The second request is served from cache and must not add a variant.
    let cached_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request_thumbnail()).await.unwrap();
    assert_eq!(cached_response.status(), StatusCode::OK);
    let row_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM thumbnails WHERE media_id = $1")
        .bind(&media_id)
        .fetch_one(&*pool)
        .await
        .expect("thumbnails count must succeed");
    assert_eq!(row_count, 1, "a cache hit must not duplicate the index row");

    // Client-side delete (uploader only) must drop the index rows with the files.
    let delete_request = Request::builder()
        .method("POST")
        .uri(format!("/_matrix/media/v3/delete/{server_name}/{media_id}"))
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let delete_response = ServiceExt::<Request<Body>>::oneshot(app, delete_request).await.unwrap();
    assert_eq!(delete_response.status(), StatusCode::OK);

    let row_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM thumbnails WHERE media_id = $1")
        .bind(&media_id)
        .fetch_one(&*pool)
        .await
        .expect("thumbnails count must succeed");
    assert_eq!(row_count, 0, "deleting the media must remove its thumbnail index rows");
}

/// Federation media reads must require the requesting origin server to still have a
/// joined member in a room that references the media. Leaving/being banned removes access.
#[tokio::test]
async fn test_media_room_server_access_tracks_joined_membership() {
    let ctx = super::TestContext::new().await;
    let app = ctx.app.clone();
    let token = register_user(&app, &format!("media_srv_access_{}", rand::random::<u32>())).await;

    let create_room = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/createRoom")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "preset": "public_chat" }).to_string()))
        .unwrap();
    let room_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), create_room).await.unwrap();
    assert_eq!(room_response.status(), StatusCode::OK);
    let room_body = axum::body::to_bytes(room_response.into_body(), 4096).await.unwrap();
    let room_json: Value = serde_json::from_slice(&room_body).unwrap();
    let room_id = room_json["room_id"].as_str().expect("createRoom must return room_id").to_string();

    let upload = Request::builder()
        .method("POST")
        .uri("/_matrix/media/v1/upload?filename=room-secret.png")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "image/png")
        .body(Body::from(tiny_png()))
        .unwrap();
    let upload_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), upload).await.unwrap();
    assert_eq!(upload_response.status(), StatusCode::OK);
    let upload_body = axum::body::to_bytes(upload_response.into_body(), 4096).await.unwrap();
    let upload_json: Value = serde_json::from_slice(&upload_body).unwrap();
    let content_uri = upload_json["content_uri"].as_str().expect("upload must return content_uri");
    let (server_name, media_id) = parse_mxc_uri(content_uri);

    let send = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/client/v3/rooms/{room_id}/send/m.room.message/room_media_ref"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "msgtype": "m.image",
                "body": "room-secret.png",
                "url": content_uri
            })
            .to_string(),
        ))
        .unwrap();
    let send_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), send).await.unwrap();
    assert_eq!(send_response.status(), StatusCode::OK, "sending the room message must succeed");

    let media_service = &ctx.state.services.core.media_service;
    let access = media_service.media_room_access(&server_name, &media_id, None).await.unwrap();
    assert!(
        access.expect("test app is wired to the database").room_scoped,
        "media referenced by a message is room-scoped"
    );

    assert_eq!(
        media_service.media_room_server_access(&server_name, &media_id, "evil.example").await.unwrap(),
        Some(false),
        "origin without any room member must be denied"
    );

    let remote_user = "@bob:evil.example";
    sqlx::query("INSERT INTO users (user_id, username, is_admin, created_ts) VALUES ($1, 'bob_evil', FALSE, $2)")
        .bind(remote_user)
        .bind(chrono::Utc::now().timestamp_millis())
        .execute(&*ctx.pool)
        .await
        .expect("seeding a remote user row must succeed");
    sqlx::query("INSERT INTO room_memberships (room_id, user_id, membership) VALUES ($1, $2, 'join')")
        .bind(&room_id)
        .bind(remote_user)
        .execute(&*ctx.pool)
        .await
        .expect("seeding a remote member must succeed");
    assert_eq!(
        media_service.media_room_server_access(&server_name, &media_id, "evil.example").await.unwrap(),
        Some(true),
        "origin with a joined member in the referencing room must be allowed"
    );

    for membership in ["leave", "ban"] {
        sqlx::query("UPDATE room_memberships SET membership = $1 WHERE room_id = $2 AND user_id = $3")
            .bind(membership)
            .bind(&room_id)
            .bind(remote_user)
            .execute(&*ctx.pool)
            .await
            .expect("updating remote membership must succeed");
        assert_eq!(
            media_service.media_room_server_access(&server_name, &media_id, "evil.example").await.unwrap(),
            Some(false),
            "origin whose only member is {membership} must be denied"
        );
    }
}

/// 加密附件与缩略图字段必须同样参与房间归属反查，匿名访问默认被拒绝。
#[tokio::test]
async fn test_media_room_access_covers_encrypted_and_thumbnail_references() {
    let ctx = super::TestContext::new().await;
    let app = ctx.app.clone();
    let token = register_user(&app, &format!("media_enc_ref_{}", rand::random::<u32>())).await;

    let create_room = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/createRoom")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "preset": "public_chat" }).to_string()))
        .unwrap();
    let room_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), create_room).await.unwrap();
    assert_eq!(room_response.status(), StatusCode::OK);
    let room_body = axum::body::to_bytes(room_response.into_body(), 4096).await.unwrap();
    let room_id = serde_json::from_slice::<Value>(&room_body).unwrap()["room_id"].as_str().unwrap().to_string();

    // 先启用房间加密，否则服务端会拒绝发送 m.room.encrypted。
    let encryption_request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/client/v3/rooms/{room_id}/state/m.room.encryption/"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({"algorithm": "m.megolm.v1.aes-sha2"}).to_string()))
        .unwrap();
    let encryption_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), encryption_request).await.unwrap();
    assert_eq!(encryption_response.status(), StatusCode::OK, "enabling room encryption must succeed");

    // 1) m.room.encrypted + content.file.url
    let (server, id) = upload_bytes(&app, &token, &tiny_png(), "enc-file.png").await;
    let uri = format!("mxc://{server}/{id}");
    send_room_event(
        &app,
        &token,
        &room_id,
        "m.room.encrypted/enc_file",
        json!({
            "algorithm": "m.megolm.v1.aes-sha2",
            "ciphertext": "ZmFrZQ==",
            "session_id": "test-session",
            "device_id": "TESTDEVICE",
            "sender_key": "curve25519:test",
            "file": {"url": uri}
        }),
    )
    .await;
    let media_service = &ctx.state.services.core.media_service;
    assert!(
        media_service.media_room_access(&server, &id, None).await.unwrap().unwrap().room_scoped,
        "content.file.url must mark media as room-scoped"
    );

    // 2) info.thumbnail_url inside m.room.encrypted
    let (thumb_server, thumb_id) = upload_bytes(&app, &token, &tiny_png(), "enc-thumb.png").await;
    let thumb_uri = format!("mxc://{thumb_server}/{thumb_id}");
    send_room_event(
        &app,
        &token,
        &room_id,
        "m.room.encrypted/enc_thumb",
        json!({
            "algorithm": "m.megolm.v1.aes-sha2",
            "ciphertext": "ZmFrZQ==",
            "session_id": "test-session",
            "device_id": "TESTDEVICE",
            "sender_key": "curve25519:test",
            "info": {"thumbnail_url": thumb_uri}
        }),
    )
    .await;
    assert!(
        media_service.media_room_access(&thumb_server, &thumb_id, None).await.unwrap().unwrap().room_scoped,
        "info.thumbnail_url must mark media as room-scoped"
    );

    // 3) m.room.message + content.file.url
    let (file_server, file_id) = upload_bytes(&app, &token, &tiny_png(), "message-file.png").await;
    let file_uri = format!("mxc://{file_server}/{file_id}");
    send_room_event(
        &app,
        &token,
        &room_id,
        "m.room.message/msg_file",
        json!({"msgtype":"m.image","body":"x","file":{"url":file_uri}}),
    )
    .await;
    assert!(
        media_service.media_room_access(&file_server, &file_id, None).await.unwrap().unwrap().room_scoped,
        "content.file.url in m.room.message must mark media as room-scoped"
    );

    // 匿名读取加密附件应被拒绝
    let anonymous = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/media/v3/download/{server}/{id}"))
        .body(Body::empty())
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), anonymous).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

async fn send_room_event(app: &axum::Router, token: &str, room_id: &str, suffix: &str, content: Value) {
    let request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/client/v3/rooms/{room_id}/send/{suffix}?ts={}", rand::random::<u32>()))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(content.to_string()))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 2048).await.unwrap();
    assert_eq!(status, StatusCode::OK, "sending {suffix} must succeed: {}", String::from_utf8_lossy(&body));
}
