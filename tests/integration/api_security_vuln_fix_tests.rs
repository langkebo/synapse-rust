//! P0/P1 安全漏洞回归测试
//!
//! 对应文档：docs/路由安全漏洞修复清单-2026-08-06.md
//!
//! P0 — media r1 下载未授权访问（VULN-01 / VULN-02）
//! P1 — webhook 端点认证顺序错误（VULN-03 / VULN-05）
//! P3 — MSC3916 认证媒体下载（SEC-06）
//!
//! 这些测试断言修复后的行为：无凭证请求应返回 401 Unauthorized。
//! 修复前会失败（media 返回 200，webhook 返回 422），修复后通过。
//! 遵循 TDD red-green：先写失败测试，再实现修复使其通过。

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use tower::ServiceExt;

// --------------------------------------------------------------------------- //
// 测试辅助
// --------------------------------------------------------------------------- //

async fn setup_app() -> Option<axum::Router> {
    // 项目规范：使用 setup_fresh_test_app() 而非 setup_test_app() 以获得隔离 schema
    super::setup_fresh_test_app().await
}

/// 注册一个测试用户，返回 (access_token, user_id)。
async fn register_user(app: &axum::Router, username: &str) -> Option<(String, String)> {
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
        .ok()?;

    let response = app.clone().oneshot(super::with_local_connect_info(request)).await.ok()?;

    if response.status() != StatusCode::OK {
        return None;
    }

    let body = axum::body::to_bytes(response.into_body(), 4096).await.ok()?;
    let json: Value = serde_json::from_slice(&body).ok()?;
    Some((json.get("access_token")?.as_str()?.to_string(), json.get("user_id")?.as_str()?.to_string()))
}

/// 读取响应 body 为 serde_json::Value。
async fn read_json(response: axum::response::Response) -> Value {
    let body = axum::body::to_bytes(response.into_body(), 8192).await.unwrap_or_default();
    serde_json::from_slice(&body).unwrap_or(json!({}))
}

// --------------------------------------------------------------------------- //
// P0 — VULN-01: GET /_matrix/media/r1/download/{server_name}/{media_id} 无认证
// --------------------------------------------------------------------------- //

#[tokio::test]
async fn vuln_01_media_r1_download_without_auth_returns_401() {
    let Some(app) = setup_app().await else {
        eprintln!("[skip] 测试数据库不可用，跳过 VULN-01");
        return;
    };

    // 不存在的 media_id — 修复前返回 200 + {}，修复后应返回 401（无 token）
    let request = Request::builder()
        .method("GET")
        .uri("/_matrix/media/r1/download/matrix.test/nonexistent_media_id_12345")
        .body(Body::empty())
        .unwrap();

    let request = super::with_local_connect_info(request);
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = read_json(response).await;

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "VULN-01: media r1 download 无 Authorization 应返回 401，实际返回 {} | body: {}",
        status,
        body
    );
}

#[tokio::test]
async fn vuln_01_media_r1_download_with_auth_still_works() {
    let Some(app) = setup_app().await else {
        eprintln!("[skip] 测试数据库不可用，跳过 VULN-01 正向测试");
        return;
    };

    let username = format!("vuln01_auth_{}", rand::random::<u32>());
    let Some((token, _user_id)) = register_user(&app, &username).await else {
        eprintln!("[skip] 用户注册失败，跳过 VULN-01 正向测试");
        return;
    };

    // 带 token 请求不存在的 media — 修复后应返回 404（资源不存在），而非 401
    let request = Request::builder()
        .method("GET")
        .uri("/_matrix/media/r1/download/matrix.test/nonexistent_media_id_12345")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let request = super::with_local_connect_info(request);
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();

    // 认证通过后，资源不存在应返回 404（或 404 M_NOT_FOUND）。
    // 关键：不应返回 401（认证应通过）也不应返回 200 + {}（旧行为）。
    assert_ne!(status, StatusCode::UNAUTHORIZED, "VULN-01 正向: 带 token 的请求不应返回 401，实际返回 {}", status);
    assert_ne!(status, StatusCode::OK, "VULN-01 正向: 不存在的媒体不应返回 200（旧行为），实际返回 {}", status);
}

// --------------------------------------------------------------------------- //
// P0 — VULN-02: GET /_matrix/media/r1/download/{server_name}/{media_id}/{filename} 无认证
// --------------------------------------------------------------------------- //

#[tokio::test]
async fn vuln_02_media_r1_download_with_filename_without_auth_returns_401() {
    let Some(app) = setup_app().await else {
        eprintln!("[skip] 测试数据库不可用，跳过 VULN-02");
        return;
    };

    let request = Request::builder()
        .method("GET")
        .uri("/_matrix/media/r1/download/matrix.test/nonexistent_media_id_12345/test.png")
        .body(Body::empty())
        .unwrap();

    let request = super::with_local_connect_info(request);
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = read_json(response).await;

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "VULN-02: media r1 download (带文件名) 无 Authorization 应返回 401，实际返回 {} | body: {}",
        status,
        body
    );
}

// --------------------------------------------------------------------------- //
// P3 — SEC-06: MSC3916 认证媒体端点必须要求 access token
//
// MSC3916 用 `/_matrix/client/v1/media/download|thumbnail` 取代匿名的
// `/_matrix/media/*` 下载。本组测试锁定该认证边界：无 token 一律 401
// `M_MISSING_TOKEN`；同时锁定「legacy 路径仍为匿名读」这一已裁决的
// Matrix 兼容语义（见 docker/deploy/README.md「媒体下载的匿名读语义」）。
// --------------------------------------------------------------------------- //

#[tokio::test]
async fn sec_06_msc3916_client_media_download_without_auth_returns_401() {
    let Some(app) = setup_app().await else {
        eprintln!("[skip] 测试数据库不可用，跳过 SEC-06 download");
        return;
    };

    let request = Request::builder()
        .method("GET")
        .uri("/_matrix/client/v1/media/download/matrix.test/nonexistent_media_id_12345")
        .body(Body::empty())
        .unwrap();

    let request = super::with_local_connect_info(request);
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = read_json(response).await;

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "SEC-06: MSC3916 download 无 token 应返回 401，实际返回 {} | body: {}",
        status,
        body
    );
    assert_eq!(body["errcode"], "M_MISSING_TOKEN", "SEC-06: 无 token 的 errcode 应为 M_MISSING_TOKEN：{body}");
}

#[tokio::test]
async fn sec_06_msc3916_client_media_download_with_filename_without_auth_returns_401() {
    let Some(app) = setup_app().await else {
        eprintln!("[skip] 测试数据库不可用，跳过 SEC-06 download(filename)");
        return;
    };

    let request = Request::builder()
        .method("GET")
        .uri("/_matrix/client/v1/media/download/matrix.test/nonexistent_media_id_12345/test.png")
        .body(Body::empty())
        .unwrap();

    let request = super::with_local_connect_info(request);
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "SEC-06: 带文件名的 MSC3916 download 无 token 应返回 401，实际 {}",
        status
    );
}

#[tokio::test]
async fn sec_06_msc3916_client_media_thumbnail_without_auth_returns_401() {
    let Some(app) = setup_app().await else {
        eprintln!("[skip] 测试数据库不可用，跳过 SEC-06 thumbnail");
        return;
    };

    let request = Request::builder()
        .method("GET")
        .uri("/_matrix/client/v1/media/thumbnail/matrix.test/nonexistent_media_id_12345?width=32&height=32")
        .body(Body::empty())
        .unwrap();

    let request = super::with_local_connect_info(request);
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = read_json(response).await;

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "SEC-06: MSC3916 thumbnail 无 token 应返回 401，实际返回 {} | body: {}",
        status,
        body
    );
}

#[tokio::test]
async fn sec_06_msc3916_client_media_download_with_auth_not_blocked() {
    let Some(app) = setup_app().await else {
        eprintln!("[skip] 测试数据库不可用，跳过 SEC-06 正向测试");
        return;
    };

    let username = format!("sec06_auth_{}", rand::random::<u32>());
    let Some((token, _user_id)) = register_user(&app, &username).await else {
        eprintln!("[skip] 用户注册失败，跳过 SEC-06 正向测试");
        return;
    };

    let request = Request::builder()
        .method("GET")
        .uri("/_matrix/client/v1/media/download/matrix.test/nonexistent_media_id_12345")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let request = super::with_local_connect_info(request);
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();

    // 认证通过后资源不存在应是 404，不应再是 401（认证边界生效但放行）。
    assert_ne!(
        status,
        StatusCode::UNAUTHORIZED,
        "SEC-06 正向: 带 token 的 MSC3916 download 不应返回 401，实际 {}",
        status
    );
}

#[tokio::test]
async fn sec_06_legacy_media_v3_download_stays_anonymous() {
    let Some(app) = setup_app().await else {
        eprintln!("[skip] 测试数据库不可用，跳过 SEC-06 legacy 语义测试");
        return;
    };

    // legacy `/_matrix/media/v3/download` 对**未被房间引用的媒体**仍是匿名读路径，
    // 已在 docker/deploy/README.md 登记为「按设计保留」；不得在此处回退成 401。
    let request = Request::builder()
        .method("GET")
        .uri("/_matrix/media/v3/download/matrix.test/nonexistent_media_id_12345")
        .body(Body::empty())
        .unwrap();

    let request = super::with_local_connect_info(request);
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();

    assert_ne!(
        status,
        StatusCode::UNAUTHORIZED,
        "SEC-06: 未被房间引用的 legacy media v3 download 应保持匿名读（不得 401），实际 {}",
        status
    );
}

// --------------------------------------------------------------------------- //
// P3 — SEC-06: legacy 路径上的房间媒体需要 token + 房间成员资格
//
// 判定依据：媒体被 `m.room.message` / `m.sticker` 事件的 `content.url`
// （`mxc://{server}/{media_id}`）引用。仅靠 `media_metadata` 无法得知房间归属，
// 因此这是一次 `events` 反查（索引 `idx_events_media_id`）。
// --------------------------------------------------------------------------- //

/// 上传一段固定内容，返回 `(server_name, media_id)`。
async fn sec06_upload_media(app: &axum::Router, token: &str, filename: &str) -> Option<(String, String)> {
    let request = Request::builder()
        .method("POST")
        .uri(format!("/_matrix/media/v3/upload?filename={filename}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/octet-stream")
        .body(Body::from(b"sec-06-room-media".to_vec()))
        .ok()?;
    let response = app.clone().oneshot(super::with_local_connect_info(request)).await.ok()?;
    if response.status() != StatusCode::OK {
        return None;
    }
    let body = axum::body::to_bytes(response.into_body(), 4096).await.ok()?;
    let json: Value = serde_json::from_slice(&body).ok()?;
    let rest = json.get("content_uri")?.as_str()?.strip_prefix("mxc://")?;
    let (server_name, media_id) = rest.split_once('/')?;
    Some((server_name.to_string(), media_id.to_string()))
}

/// 建一个房间，返回 `room_id`。
async fn sec06_create_room(app: &axum::Router, token: &str) -> Option<String> {
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/createRoom")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "name": "SEC-06 room", "preset": "public_chat" }).to_string()))
        .ok()?;
    let response = app.clone().oneshot(super::with_local_connect_info(request)).await.ok()?;
    if response.status() != StatusCode::OK {
        return None;
    }
    let body = axum::body::to_bytes(response.into_body(), 8192).await.ok()?;
    let json: Value = serde_json::from_slice(&body).ok()?;
    Some(json.get("room_id")?.as_str()?.to_string())
}

/// 在房间里发送一条引用 `url` 的 `m.image` 消息。
async fn sec06_send_image(app: &axum::Router, token: &str, room_id: &str, txn_id: &str, url: &str) -> bool {
    let request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/client/v3/rooms/{room_id}/send/m.room.message/{txn_id}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "msgtype": "m.image", "body": "sec-06.png", "url": url }).to_string()))
        .unwrap();
    let response = app.clone().oneshot(super::with_local_connect_info(request)).await.unwrap();
    response.status() == StatusCode::OK
}

#[tokio::test]
async fn sec_06_room_media_on_legacy_path_requires_token_and_membership() {
    let Some(app) = setup_app().await else {
        eprintln!("[skip] 测试数据库不可用，跳过 SEC-06 房间媒体测试");
        return;
    };

    let Some((owner_token, _)) = register_user(&app, &format!("sec06_owner_{}", rand::random::<u32>())).await else {
        eprintln!("[skip] 房主注册失败，跳过 SEC-06 房间媒体测试");
        return;
    };
    let Some((outsider_token, _)) = register_user(&app, &format!("sec06_outsider_{}", rand::random::<u32>())).await
    else {
        eprintln!("[skip] 非成员注册失败，跳过 SEC-06 房间媒体测试");
        return;
    };

    let Some((server_name, media_id)) = sec06_upload_media(&app, &owner_token, "room.png").await else {
        eprintln!("[skip] 媒体上传失败，跳过 SEC-06 房间媒体测试");
        return;
    };
    let Some(room_id) = sec06_create_room(&app, &owner_token).await else {
        eprintln!("[skip] 建房失败，跳过 SEC-06 房间媒体测试");
        return;
    };
    let url = format!("mxc://{server_name}/{media_id}");
    assert!(
        sec06_send_image(&app, &owner_token, &room_id, "sec06-room-media", &url).await,
        "SEC-06: 发送引用媒体的消息必须成功"
    );

    let uri = format!("/_matrix/media/v3/download/{server_name}/{media_id}");

    // 1) 匿名：房间媒体不再允许匿名读 → 401 M_MISSING_TOKEN
    let request = Request::builder().method("GET").uri(&uri).body(Body::empty()).unwrap();
    let response = app.clone().oneshot(super::with_local_connect_info(request)).await.unwrap();
    let status = response.status();
    let body = read_json(response).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "SEC-06: 房间媒体匿名下载应返回 401，实际 {status} | body: {body}");
    assert_eq!(body["errcode"], "M_MISSING_TOKEN", "SEC-06: 房间媒体匿名下载的 errcode：{body}");

    // 2) 非成员：401 之后仍需成员资格 → 403 M_FORBIDDEN
    let request = Request::builder()
        .method("GET")
        .uri(&uri)
        .header("Authorization", format!("Bearer {outsider_token}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(super::with_local_connect_info(request)).await.unwrap();
    let status = response.status();
    let body = read_json(response).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "SEC-06: 非成员下载房间媒体应返回 403，实际 {status} | body: {body}");
    assert_eq!(body["errcode"], "M_FORBIDDEN", "SEC-06: 非成员下载房间媒体的 errcode：{body}");

    // 3) 成员：放行并返回原始内容
    let request = Request::builder()
        .method("GET")
        .uri(&uri)
        .header("Authorization", format!("Bearer {owner_token}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(super::with_local_connect_info(request)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "SEC-06: 成员下载房间媒体应返回 200");
    let content = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    assert_eq!(content.as_ref(), b"sec-06-room-media", "SEC-06: 成员下载应拿到原始字节");
}

#[tokio::test]
async fn sec_06_unreferenced_media_on_legacy_path_is_readable_anonymously() {
    let Some(app) = setup_app().await else {
        eprintln!("[skip] 测试数据库不可用，跳过 SEC-06 非房间媒体测试");
        return;
    };

    let Some((token, _)) = register_user(&app, &format!("sec06_plain_{}", rand::random::<u32>())).await else {
        eprintln!("[skip] 用户注册失败，跳过 SEC-06 非房间媒体测试");
        return;
    };
    let Some((server_name, media_id)) = sec06_upload_media(&app, &token, "plain.png").await else {
        eprintln!("[skip] 媒体上传失败，跳过 SEC-06 非房间媒体测试");
        return;
    };

    let request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/media/v3/download/{server_name}/{media_id}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(super::with_local_connect_info(request)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "SEC-06: 未被房间引用的媒体应保持匿名可读");
    let content = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    assert_eq!(content.as_ref(), b"sec-06-room-media", "SEC-06: 匿名下载应拿到原始字节");
}

// --------------------------------------------------------------------------- //
// P1 — VULN-05: POST /_synapse/external/webhook/{service_id} 认证顺序
// --------------------------------------------------------------------------- //

#[tokio::test]
async fn vuln_05_generic_webhook_without_auth_returns_401() {
    let Some(app) = setup_app().await else {
        eprintln!("[skip] 测试数据库不可用，跳过 VULN-05");
        return;
    };

    let request = Request::builder()
        .method("POST")
        .uri("/_synapse/external/webhook/test_service_id")
        .header("Content-Type", "application/json")
        .body(Body::from(json!({}).to_string()))
        .unwrap();

    let request = super::with_local_connect_info(request);
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = read_json(response).await;

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "VULN-05: generic webhook 无认证头应返回 401，实际返回 {} | body: {}",
        status,
        body
    );
}

// --------------------------------------------------------------------------- //
// P1 — webhook 认证正向测试：带有效 token 的请求不应被 401 拦截
// --------------------------------------------------------------------------- //

#[tokio::test]
async fn vuln_05_webhook_with_auth_not_blocked_by_401() {
    let Some(app) = setup_app().await else {
        eprintln!("[skip] 测试数据库不可用，跳过 webhook 正向测试");
        return;
    };

    let username = format!("vuln_webhook_{}", rand::random::<u32>());
    let Some((token, _user_id)) = register_user(&app, &username).await else {
        eprintln!("[skip] 用户注册失败，跳过 webhook 正向测试");
        return;
    };

    // 带 Bearer token 的 webhook 请求 — 不应返回 401。
    // 可能返回 422（body 不完整）、403（权限不足）、200 等，但不应是 401。
    let request = Request::builder()
        .method("POST")
        .uri("/_synapse/external/webhook/test_service_id")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::from(json!({}).to_string()))
        .unwrap();

    let request = super::with_local_connect_info(request);
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();

    assert_ne!(status, StatusCode::UNAUTHORIZED, "webhook 正向: 带 token 的请求不应返回 401，实际返回 {}", status);
}

// --------------------------------------------------------------------------- //
// 回归保护：确保修复不破坏已注册路由的正常认证行为
// --------------------------------------------------------------------------- //

#[tokio::test]
async fn regression_protected_route_still_requires_auth() {
    let Some(app) = setup_app().await else {
        eprintln!("[skip] 测试数据库不可用，跳过回归测试");
        return;
    };

    // /_matrix/client/v3/account/whoami 是标准受保护路由，无 token 应返回 401。
    // 此测试确保 media/webhook 的认证修复未意外破坏全局认证中间件。
    let request =
        Request::builder().method("GET").uri("/_matrix/client/v3/account/whoami").body(Body::empty()).unwrap();

    let request = super::with_local_connect_info(request);
    let response = app.clone().oneshot(request).await.unwrap();

    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "回归: whoami 无 token 应返回 401，实际返回 {}",
        response.status()
    );
}

#[tokio::test]
async fn regression_public_route_still_accessible() {
    let Some(app) = setup_app().await else {
        eprintln!("[skip] 测试数据库不可用，跳过公开路由回归测试");
        return;
    };

    // /_matrix/client/versions 是公开路由，无需认证。
    // 此测试确保 media 认证修复未意外将公开路由也加入认证要求。
    let request = Request::builder().method("GET").uri("/_matrix/client/versions").body(Body::empty()).unwrap();

    let request = super::with_local_connect_info(request);
    let response = app.clone().oneshot(request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK, "回归: /versions 公开路由应返回 200，实际返回 {}", response.status());
}
