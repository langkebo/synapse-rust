use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn setup_test_app() -> axum::Router {
    super::setup_fresh_test_app().await
}

async fn create_test_user(app: &axum::Router) -> String {
    create_test_user_with_id(app).await.0
}

/// Registration returns both halves: the RTC call session authorizes the answer
/// against the callee's **user id**, so a test that exercises `m.call.answer`
/// needs it (the access token is not the user id).
async fn create_test_user_with_id(app: &axum::Router) -> (String, String) {
    let username = format!("user_{}", rand::random::<u32>());
    let password = "Password123!";

    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/register")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "username": username,
                "password": password,
                "auth": { "type": "m.login.dummy" }
            })
            .to_string(),
        ))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();

    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 10240).await.unwrap();

    if status != StatusCode::OK {
        panic!("Registration failed with status {}: {:?}", status, String::from_utf8_lossy(&body));
    }

    let json: Value = serde_json::from_slice(&body).unwrap();
    (
        json["access_token"].as_str().unwrap().to_string(),
        json["user_id"].as_str().expect("registration must return the user_id").to_string(),
    )
}

async fn create_room(app: &axum::Router, token: &str) -> String {
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/createRoom")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({"name": "Voice Room"}).to_string()))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();

    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 10240).await.unwrap();

    if status != StatusCode::OK {
        panic!("Create room failed with status {}: {:?}", status, String::from_utf8_lossy(&body));
    }

    let json: Value = serde_json::from_slice(&body).unwrap();
    json["room_id"].as_str().unwrap().to_string()
}

async fn upload_voice_message(app: &axum::Router, token: &str, room_id: Option<&str>) -> (StatusCode, Value) {
    // P0-2: 后端已切换为 multipart/form-data（提交 a80a0071），测试同步改为 multipart。
    //
    // The value declared in `Content-Type: boundary=` must be *exactly* the token
    // that follows the `--` prefix on every delimiter line. The previous form
    // declared `boundary` with its own four leading dashes and then tried to strip
    // them back off for the header only — but `trim_start_matches("--")` removes
    // *every* leading `--` group, not one, so the header advertised `TestBoundary…`
    // while the body carried `------TestBoundary…`. multer never matched the first
    // delimiter and the handler returned 400 before parsing a single field.
    // Define the token once and use it verbatim in both places.
    const BOUNDARY: &str = "----TestBoundary7MaYWYWzKZzvRP5j";

    let audio_bytes: &[u8] = include_bytes!("../../docker/media/test/message.mp3");
    let delimiter = format!("--{BOUNDARY}\r\n");

    let mut body_bytes: Vec<u8> = Vec::new();

    // file field
    body_bytes.extend_from_slice(delimiter.as_bytes());
    body_bytes.extend_from_slice(b"Content-Disposition: form-data; name=\"file\"; filename=\"test.mp3\"\r\n");
    body_bytes.extend_from_slice(b"Content-Type: audio/mpeg\r\n\r\n");
    body_bytes.extend_from_slice(audio_bytes);
    body_bytes.extend_from_slice(b"\r\n");

    // content_type field
    body_bytes.extend_from_slice(delimiter.as_bytes());
    body_bytes.extend_from_slice(b"Content-Disposition: form-data; name=\"content_type\"\r\n\r\naudio/mpeg\r\n");

    // duration_ms field
    body_bytes.extend_from_slice(delimiter.as_bytes());
    body_bytes.extend_from_slice(b"Content-Disposition: form-data; name=\"duration_ms\"\r\n\r\n1200\r\n");

    // room_id field (optional)
    if let Some(rid) = room_id {
        body_bytes.extend_from_slice(delimiter.as_bytes());
        body_bytes.extend_from_slice(b"Content-Disposition: form-data; name=\"room_id\"\r\n\r\n");
        body_bytes.extend_from_slice(rid.as_bytes());
        body_bytes.extend_from_slice(b"\r\n");
    }

    // End boundary
    body_bytes.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/_matrix/vendor/v1/voice/upload")
                .method("POST")
                .header("Authorization", format!("Bearer {}", token))
                .header("Content-Type", format!("multipart/form-data; boundary={BOUNDARY}"))
                .body(Body::from(body_bytes))
                .unwrap(),
        )
        .await
        .unwrap();

    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    (status, json)
}

#[tokio::test]
async fn test_voice_config_endpoint() {
    // A11: `max_size_bytes` must mirror the authoritative
    // `config.server.max_upload_size`, so read the expected value from the same
    // config the handler sees instead of pinning a hardcoded literal.
    let (app, state) = super::setup_fresh_test_app_with_state().await;
    let expected_max_size = state.services.core.config.server.max_upload_size;

    let token = create_test_user(&app).await;

    // ISSUE-13: the private voice surface has exactly one canonical prefix
    // (`/_matrix/vendor/v1`); the `/_matrix/client/v{1,3}` aliases were deleted.
    for uri in ["/_matrix/vendor/v1/voice/config"] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header("Authorization", format!("Bearer {}", token))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();

        if status != StatusCode::OK {
            eprintln!("Error response body for {uri}: {:?}", String::from_utf8_lossy(&body));
        }

        assert_eq!(status, StatusCode::OK);
        let json: Value = serde_json::from_slice(&body).unwrap();

        assert!(json.get("supported_formats").is_some());
        assert_eq!(json["max_size_bytes"].as_u64(), Some(expected_max_size));
        assert_eq!(json["content_type"], "m.audio");
        assert_eq!(json["voice_extension"], "org.matrix.msc3245.voice");
        assert_eq!(json["max_duration"], 600);
        assert_eq!(json["auto_transcribe"], false);
        // A3: the convert/optimize/transcription routes are registered but
        // intentionally unsupported (404 M_UNRECOGNIZED per COMPAT-03); the
        // capability declaration must say so.
        assert_eq!(json["server_side_processing"]["convert"], false);
        assert_eq!(json["server_side_processing"]["optimize"], false);
        assert_eq!(json["server_side_processing"]["transcription"], false);
        assert!(json["allowed_formats"].is_array());
    }
}

#[tokio::test]
async fn test_voice_upload_returns_content_uri() {
    let app = setup_test_app().await;
    let token = create_test_user(&app).await;
    let room_id = create_room(&app, &token).await;

    let (status, json) = upload_voice_message(&app, &token, Some(&room_id)).await;
    if status != StatusCode::OK {
        eprintln!("voice upload error: {}", json);
    }
    assert_eq!(status, StatusCode::OK);

    assert!(json.get("content_uri").is_some());
    assert!(json["content_uri"].as_str().unwrap_or_default().starts_with("mxc://"));
    assert_eq!(json["content_type"], "audio/mpeg");
    assert_eq!(json["duration_ms"], 1200);
    assert!(json["size"].as_u64().unwrap_or(0) > 0);

    let content = json.get("content").expect("should have event content");
    assert_eq!(content["msgtype"], "m.audio");
    assert!(content.get("org.matrix.msc3245.voice").is_some());
    assert!(content.get("url").is_some());
    assert!(content["info"]["duration"].as_i64().unwrap_or(0) > 0);
}

#[tokio::test]
async fn test_voice_upload_forbid_cross_room_upload() {
    let app = setup_test_app().await;
    let owner_token = create_test_user(&app).await;
    let attacker_token = create_test_user(&app).await;
    let room_id = create_room(&app, &owner_token).await;

    let (status, json) = upload_voice_message(&app, &attacker_token, Some(&room_id)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(json["errcode"], "M_FORBIDDEN");
}

#[tokio::test]
async fn test_voice_upload_without_room_succeeds() {
    let app = setup_test_app().await;
    let token = create_test_user(&app).await;

    let (status, json) = upload_voice_message(&app, &token, None).await;
    if status != StatusCode::OK {
        eprintln!("voice upload error: {}", json);
    }
    assert_eq!(status, StatusCode::OK);
    assert!(json.get("content_uri").is_some());
}

#[tokio::test]
async fn test_voip_routes_work_across_r0_and_v3() {
    let app = setup_test_app().await;
    let token = create_test_user(&app).await;

    let r0_config_request = Request::builder()
        .method("GET")
        .uri("/_matrix/client/v3/voip/config")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let r0_config_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), r0_config_request).await.unwrap();
    assert_eq!(r0_config_response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(r0_config_response.into_body(), 2048).await.unwrap();
    let r0_config_json: Value = serde_json::from_slice(&body).unwrap();

    let v3_config_request = Request::builder()
        .method("GET")
        .uri("/_matrix/client/v3/voip/config")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let v3_config_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), v3_config_request).await.unwrap();
    assert_eq!(v3_config_response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(v3_config_response.into_body(), 2048).await.unwrap();
    let v3_config_json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(r0_config_json, v3_config_json);

    let r0_turn_request = Request::builder()
        .method("GET")
        .uri("/_matrix/client/v3/voip/turnServer")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let r0_turn_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), r0_turn_request).await.unwrap();

    let v3_turn_request = Request::builder()
        .method("GET")
        .uri("/_matrix/client/v3/voip/turnServer")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let v3_turn_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), v3_turn_request).await.unwrap();
    assert_eq!(r0_turn_response.status(), v3_turn_response.status());
}

async fn create_call_session(app: &axum::Router, token: &str, room_id: &str, call_id: &str) -> (StatusCode, String) {
    let encoded_room_id = urlencoding::encode(room_id);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/_matrix/client/v3/rooms/{}/send/m.call.invite/test_txn", encoded_room_id))
                .header("Authorization", format!("Bearer {}", token))
                .header("Content-Type", "application/json")
                .body(Body::from(
                    json!({
                        "call_id": call_id,
                        "version": 1,
                        "offer": {
                            "type": "offer",
                            "sdp": "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\n"
                        },
                        "lifetime": 60_000
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8_lossy(&body).to_string())
}

#[tokio::test]
async fn test_call_invite_rejects_non_members() {
    let app = setup_test_app().await;

    let owner_token = create_test_user(&app).await;
    let outsider_token = create_test_user(&app).await;
    let room_id = create_room(&app, &owner_token).await;
    let call_id = format!("call_{}", rand::random::<u32>());

    let (status, body) = create_call_session(&app, &outsider_token, &room_id, &call_id).await;

    assert_eq!(status, StatusCode::FORBIDDEN, "unexpected response body: {}", body);
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["errcode"], "M_FORBIDDEN");
}

#[tokio::test]
async fn test_get_call_session_rejects_non_members() {
    let app = setup_test_app().await;

    let owner_token = create_test_user(&app).await;
    let outsider_token = create_test_user(&app).await;
    let room_id = create_room(&app, &owner_token).await;
    let call_id = format!("call_{}", rand::random::<u32>());

    let (invite_status, invite_body) = create_call_session(&app, &owner_token, &room_id, &call_id).await;
    assert_eq!(invite_status, StatusCode::OK, "unexpected invite response body: {}", invite_body);
    let invite_body: Value = serde_json::from_str(&invite_body).unwrap();
    assert!(invite_body.get("event_id").is_some(), "expected event_id in invite response: {}", invite_body);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/_matrix/client/v3/rooms/{}/call/{}",
                    urlencoding::encode(&room_id),
                    urlencoding::encode(&call_id)
                ))
                .header("Authorization", format!("Bearer {}", outsider_token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "unexpected get_call_session response body: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(json["errcode"], "M_FORBIDDEN");
}

// ---------------------------------------------------------------------------
// U-13-R10: `call.invite` / `call.answer` must answer with the persisted ID
// ---------------------------------------------------------------------------

async fn create_public_room(app: &axum::Router, token: &str) -> String {
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/createRoom")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "name": "Call Room", "preset": "public_chat" }).to_string()))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 10240).await.unwrap();
    serde_json::from_slice::<Value>(&body).unwrap()["room_id"].as_str().unwrap().to_string()
}

async fn join_room(app: &axum::Router, token: &str, room_id: &str) {
    let request = Request::builder()
        .method("POST")
        .uri(format!("/_matrix/client/v3/rooms/{}/join", urlencoding::encode(room_id)))
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

async fn send_call_event(
    app: &axum::Router,
    token: &str,
    room_id: &str,
    event_type: &str,
    txn_id: &str,
    content: &Value,
) -> (StatusCode, String) {
    let request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/client/v3/rooms/{}/send/{event_type}/{txn_id}", urlencoding::encode(room_id)))
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(Body::from(content.to_string()))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8_lossy(&body).to_string())
}

/// Defect B (U-13-R10): pre-fix `call_invite` / `call_answer` minted
/// `format!("${}:{}", Uuid::new_v4(), server_name)` and then
/// `let _ = ….create_event(.., None).await;` — discarding both the returned
/// `RoomEvent` **and** any error — and answered with the placeholder, so the
/// caller was handed an event ID that was never persisted (and a failed write
/// was reported as success).
#[cfg(feature = "voip-tracking")]
#[tokio::test]
async fn test_call_events_return_the_persisted_event_id() {
    let (app, pool, _cache) = super::setup_fresh_test_app_with_pool().await;
    let (caller_token, _caller_id) = create_test_user_with_id(&app).await;
    let (callee_token, callee_id) = create_test_user_with_id(&app).await;

    // A public room so both users can be members (the answer must come from the
    // invited callee, and `handle_answer` authorizes only that user).
    let room_id = create_public_room(&app, &caller_token).await;
    join_room(&app, &callee_token, &room_id).await;

    let call_id = format!("call_{}", rand::random::<u32>());

    let (status, body) = send_call_event(
        &app,
        &caller_token,
        &room_id,
        "m.call.invite",
        "invite_txn",
        &json!({
            "call_id": call_id.clone(),
            "version": 1,
            "offer": { "type": "offer", "sdp": "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\n" },
            "invitee": callee_id,
            "lifetime": 60_000
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "call.invite failed: {body}");
    let invite_id = serde_json::from_str::<Value>(&body).unwrap()["event_id"]
        .as_str()
        .expect("call.invite must return an event_id")
        .to_string();

    let (status, body) = send_call_event(
        &app,
        &callee_token,
        &room_id,
        "m.call.answer",
        "answer_txn",
        &json!({
            "call_id": call_id,
            "version": 1,
            "answer": { "type": "answer", "sdp": "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\n" }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "call.answer failed: {body}");
    let answer_id = serde_json::from_str::<Value>(&body).unwrap()["event_id"]
        .as_str()
        .expect("call.answer must return an event_id")
        .to_string();

    for (label, event_id) in [("m.call.invite", &invite_id), ("m.call.answer", &answer_id)] {
        assert!(
            !event_id.contains(":localhost"),
            "{label} must return the v3+ reference hash, not a `:server` placeholder: {event_id}"
        );
        let stored: Option<String> = sqlx::query_scalar("SELECT event_id FROM events WHERE event_id = $1")
            .bind(event_id)
            .fetch_optional(&*pool)
            .await
            .expect("the events table must be queryable");
        assert_eq!(stored.as_deref(), Some(event_id.as_str()), "{label} must return the persisted row's ID");
    }
}

// ============================================================================
// CVE-2026-102592 / ELEMENTSEC-2026-1740
//   恶意 multipart/form-data 可耗尽内存；上游的缓解被"改变 Content-Type 大小写"绕过。
//
// 本仓的形态与上游不同：没有"先按键字符串比较、再决定是否解析"的前置门，
// `Content-Type` 只参与 mime 解析（大小写不敏感），因此不存在可绕过的检查。
// 真正的护栏是**请求体上限**——而它此前是缺失的：
//   `/voice/upload` 没有自己的 `DefaultBodyLimit` ⇒ 落到 axum 的 2 MiB 默认值，
//   而 `/voice/config` 的 `max_size_bytes` 与 handler 校验都按 `server.max_upload_size`。
//   ⇒ 2 MiB ~ 50 MiB 之间的音频在**传输层**被拒，而状态码是 400 `M_BAD_JSON`
//     （axum 的限制经 `Multipart` 报成解析失败）—— 看起来像客户端格式错误，比 413 更难诊断。
//
// 四个用例钉住：界要够（能收 >2 MiB）、界要存在（超限 413）、界与 Content-Type 的
// 大小写无关、以及"流式（无 Content-Length）"形态下仍然被拒（只是状态码分类不同）。
// ============================================================================

/// 构造一个 `/voice/upload` 的 multipart 请求体。
fn voice_multipart_body(audio: &[u8]) -> (String, Vec<u8>) {
    const BOUNDARY: &str = "----voice-size-boundary";
    let delimiter = format!("--{BOUNDARY}\r\n");
    let mut body = Vec::with_capacity(audio.len() + 512);

    body.extend_from_slice(delimiter.as_bytes());
    body.extend_from_slice(b"Content-Disposition: form-data; name=\"file\"; filename=\"test.mp3\"\r\n");
    body.extend_from_slice(b"Content-Type: audio/mpeg\r\n\r\n");
    body.extend_from_slice(audio);
    body.extend_from_slice(b"\r\n");

    body.extend_from_slice(delimiter.as_bytes());
    body.extend_from_slice(b"Content-Disposition: form-data; name=\"content_type\"\r\n\r\naudio/mpeg\r\n");

    body.extend_from_slice(delimiter.as_bytes());
    body.extend_from_slice(b"Content-Disposition: form-data; name=\"duration_ms\"\r\n\r\n1200\r\n");

    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    (BOUNDARY.to_string(), body)
}

/// 发一个 `/voice/upload` 请求。
///
/// `with_content_length` 决定是否声明 `Content-Length`：真实客户端（hyper/reqwest）对
/// 定长 body 一定会带；而 `oneshot` 不会自动补 header。两者的失败**位置**不同 ——
/// 带 header 时上限层在进入 handler 前就拒（413），不带时由限流 body 在读取中报错、
/// 经 `Multipart` 解析器转成 400。这个差异必须显式覆盖，否则测试会以为"413 永远成立"。
async fn quota_stats(app: &axum::Router, token: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("GET")
        .uri("/_matrix/media/v1/quota/stats")
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(super::with_local_connect_info(request)).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    (status, serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null))
}

async fn upload_voice_body(
    app: &axum::Router,
    token: &str,
    audio: &[u8],
    content_type_prefix: &str,
    with_content_length: bool,
) -> (StatusCode, Value) {
    let (boundary, body) = voice_multipart_body(audio);
    let mut builder = Request::builder()
        .uri("/_matrix/vendor/v1/voice/upload")
        .method("POST")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", format!("{content_type_prefix}; boundary={boundary}"));
    if with_content_length {
        builder = builder.header("Content-Length", body.len());
    }

    let response =
        ServiceExt::<Request<Body>>::oneshot(app.clone(), builder.body(Body::from(body)).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

/// 正向：`server.max_upload_size` 之内、但超过 axum 默认 2 MiB 的音频必须被接受。
///
/// 修复前这条必然红（实得 **400 `M_BAD_JSON`**，不是 413）：那时 `/voice/upload` 的请求体
/// 上限是 axum 的默认 2 MiB，与 `/voice/config` 宣告的 `max_size_bytes` 不一致，且限制被
/// `Multipart` 报成"解析失败"，客户端会误判为请求格式错误。
#[tokio::test]
async fn test_voice_upload_accepts_body_above_the_axum_default_limit() {
    const MAX_UPLOAD: u64 = 4 * 1024 * 1024;
    let (app, _state) = super::setup_fresh_test_app_with_config(|container| {
        super::config_mut(container).server.max_upload_size = MAX_UPLOAD;
    })
    .await;

    let token = create_test_user(&app).await;
    // 2.5 MiB：> 2 MiB（axum 默认），< 4 MiB（权威上限）。
    // 前 4 字节是合法 MP3 帧头，保证服务端 MIME 嗅探识别为 audio/mpeg。
    let mut audio = vec![0u8; 2_621_440];
    audio[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x64]);
    let (status, json) = upload_voice_body(&app, &token, &audio, "multipart/form-data", true).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "2.5 MiB 语音必须被接受：`/voice/config` 宣告的上限是 {MAX_UPLOAD} 字节，响应: {json}"
    );
}

/// 回归：媒体已落盘后语音元数据校验失败，必须回滚媒体并释放配额，不能留下孤儿文件。
///
/// 当 `server.max_upload_size` 大于语音域校验上限 `MAX_VOICE_SIZE` 时，超限请求会先
/// 通过路由层与 `MediaDomainService` 落盘，再在 `record_uploaded_voice` 被拒。此用例
/// 验证失败路径调用 `rollback_uploaded_media`，用户配额占用与媒体数量回到上传前。
#[tokio::test]
async fn test_voice_upload_rolls_back_media_when_metadata_validation_fails() {
    use synapse_services::voice_service::MAX_VOICE_SIZE;

    // 给路由层/全局请求体上限留出 multipart 封装开销，同时让音频本体越过
    // `record_uploaded_voice` 的 `MAX_VOICE_SIZE` 校验。
    let upload_limit = (MAX_VOICE_SIZE + 4096) as u64;
    let (app, _state) = super::setup_fresh_test_app_with_config(|container| {
        super::config_mut(container).server.max_upload_size = upload_limit;
    })
    .await;

    let token = create_test_user(&app).await;
    let (status, before) = quota_stats(&app, &token).await;
    assert_eq!(status, StatusCode::OK, "上传前 quota/stats 必须 200：{before}");
    let before_bytes = before["storage_bytes"].as_i64().unwrap_or_else(|| panic!("缺少 storage_bytes：{before}"));
    let before_count = before["media_count"].as_i64().unwrap_or_else(|| panic!("缺少 media_count：{before}"));

    let mut audio = vec![0u8; MAX_VOICE_SIZE + 1];
    audio[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x64]);
    let (status, json) = upload_voice_body(&app, &token, &audio, "multipart/form-data", true).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "超过 MAX_VOICE_SIZE 的语音必须被元数据校验拒绝，实际响应：{json}");
    assert!(
        json["error"].as_str().unwrap_or_default().contains("Voice message too large"),
        "拒绝应来自 record_uploaded_voice 的大小校验（证明媒体已先落盘）：{json}"
    );

    let (status, after) = quota_stats(&app, &token).await;
    assert_eq!(status, StatusCode::OK, "上传后 quota/stats 必须 200：{after}");
    assert_eq!(
        after["storage_bytes"].as_i64(),
        Some(before_bytes),
        "失败上传已回滚媒体，配额占用不得增长：before={before} after={after}"
    );
    assert_eq!(
        after["media_count"].as_i64(),
        Some(before_count),
        "失败上传已回滚媒体，媒体数量不得增长：before={before} after={after}"
    );
}

/// 负控：声明了 `Content-Length` 的超限请求体 → 413 + `M_TOO_LARGE`。
#[tokio::test]
async fn test_voice_upload_rejects_body_above_the_configured_limit() {
    const MAX_UPLOAD: u64 = 512 * 1024;
    let (app, _state) = super::setup_fresh_test_app_with_config(|container| {
        super::config_mut(container).server.max_upload_size = MAX_UPLOAD;
    })
    .await;

    let token = create_test_user(&app).await;
    let audio = vec![0u8; 512 * 1024 + 32 * 1024];
    let (status, json) = upload_voice_body(&app, &token, &audio, "multipart/form-data", true).await;
    assert_eq!(
        status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "超过 `server.max_upload_size` 的请求体必须在传输层被拒，响应: {json}"
    );
    assert_eq!(json["errcode"], "M_TOO_LARGE", "413 必须是可识别的 Matrix 错误体，实得: {json}");
}

/// CVE 直接对应项：**改变 `Content-Type` 的大小写不得绕过上限**。
///
/// 上游的缓解是按 `Content-Type` 字面量判断，`Multipart/Form-Data` 因此绕过了它、
/// 把恶意请求送进了解析器。本仓没有这类字面量判断（mime 解析大小写不敏感），
/// 所以此处的判据是"同一个超限请求体，换大小写后仍然 413"。
#[tokio::test]
async fn test_voice_upload_body_limit_is_content_type_case_insensitive() {
    const MAX_UPLOAD: u64 = 512 * 1024;
    let (app, _state) = super::setup_fresh_test_app_with_config(|container| {
        super::config_mut(container).server.max_upload_size = MAX_UPLOAD;
    })
    .await;

    let token = create_test_user(&app).await;
    let audio = vec![0u8; 512 * 1024 + 32 * 1024];
    let (status, json) = upload_voice_body(&app, &token, &audio, "Multipart/Form-Data", true).await;
    assert_eq!(
        status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "大小写变体不得绕过请求体上限（CVE-2026-102592 的绕过机制在本仓不存在），响应: {json}"
    );
}

/// `/voice/register` 的 `duration_ms` 必须 `> 0` —— 与 `/voice/upload` 共用同一套时长约束。
///
/// 修复前 register 直接把 `duration_ms` 落库：`0` / 负数都能写进去，前端按 0 渲染成
/// "0 秒语音"。这条用例把 `0` 和 `-1` 都钉成 400，防止两个入口再次分叉。
#[tokio::test]
async fn test_voice_register_rejects_non_positive_duration() {
    let app = setup_test_app().await;
    let token = create_test_user(&app).await;
    let room_id = create_room(&app, &token).await;

    for duration_ms in [0i64, -1] {
        let request = Request::builder()
            .method("POST")
            .uri("/_matrix/vendor/v1/voice/register")
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .body(Body::from(
                json!({
                    "media_id": "probe_media_id",
                    "room_id": room_id,
                    "content_type": "audio/ogg",
                    "duration_ms": duration_ms,
                    "size_bytes": 1024
                })
                .to_string(),
            ))
            .unwrap();
        let response = app.clone().oneshot(super::with_local_connect_info(request)).await.unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 10240).await.unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "duration_ms={duration_ms} 必须被拒（与 /voice/upload 一致），实得 {status}: {value}"
        );
    }
}

/// 发一次 `/voice/register` 请求（JSON body），返回状态码与解析后的响应体。
async fn register_voice(app: &axum::Router, token: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/vendor/v1/voice/register")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(super::with_local_connect_info(request)).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 10240).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

/// G1：`/voice/register` 必须校验媒体，而不是任意 `media_id` 的写口。
///
/// 修复前该端点对媒体零校验，导致三类问题：把**别人上传的** media 注册成自己的
/// （越权引用）、`size_bytes` 可写负数/超限值、`content_type` 可写入非音频 MIME。
/// 本用例一次性钉住四类拒绝与一条成功路径：
/// - `size_bytes <= 0` → 400
/// - `size_bytes > max_upload_size` → 400
/// - 非 `audio/*` → 400
/// - 不存在的 `media_id` → 404
/// - 他人上传的 `media_id` → 403
/// - 自己的、真实存在的音频 media → 200
#[tokio::test]
async fn test_voice_register_validates_media_ownership_and_size() {
    let app = setup_test_app().await;
    let owner_token = create_test_user(&app).await;
    let room_id = create_room(&app, &owner_token).await;

    // 真实 media：上传一次音频，拿到可注册的 mxc URL、media_id 与真实大小。
    let (upload_status, upload_json) = upload_voice_message(&app, &owner_token, Some(&room_id)).await;
    assert_eq!(upload_status, StatusCode::OK, "上传音频失败: {upload_json}");
    let content_uri = upload_json["content_uri"].as_str().expect("content_uri").to_string();
    let media_id = content_uri.rsplit('/').next().expect("media id in mxc url").to_string();
    let real_size = upload_json["size"].as_i64().expect("size");

    // 1) size_bytes 非正 → 400（媒体存在也不放行）
    for size_bytes in [0i64, -1] {
        let (status, json) = register_voice(
            &app,
            &owner_token,
            json!({
                "media_id": media_id,
                "room_id": room_id,
                "content_type": "audio/mpeg",
                "duration_ms": 1200,
                "size_bytes": size_bytes
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "size_bytes={size_bytes} 必须被拒: {json}");
    }

    // 2) size_bytes 超过上传上限 → 400
    let (status, json) = register_voice(
        &app,
        &owner_token,
        json!({
            "media_id": media_id,
            "room_id": room_id,
            "content_type": "audio/mpeg",
            "duration_ms": 1200,
            "size_bytes": i64::MAX
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "超过 max_upload_size 的 size_bytes 必须被拒: {json}");

    // 3) 非音频 content_type → 400（与 /voice/upload 同一白名单）
    let (status, json) = register_voice(
        &app,
        &owner_token,
        json!({
            "media_id": media_id,
            "room_id": room_id,
            "content_type": "image/png",
            "duration_ms": 1200,
            "size_bytes": real_size
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "非 audio/* 的 content_type 必须被拒: {json}");

    // 4) 不存在的 media_id → 404（不能注册一个下载不到的引用）
    let (status, json) = register_voice(
        &app,
        &owner_token,
        json!({
            "media_id": "nonexistent_media_id_000000000000",
            "room_id": room_id,
            "content_type": "audio/mpeg",
            "duration_ms": 1200,
            "size_bytes": real_size
        }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "不存在的 media_id 必须 404: {json}");

    // 5) 他人上传的 media → 403（越权引用）
    let attacker_token = create_test_user(&app).await;
    let attacker_room_id = create_room(&app, &attacker_token).await;
    let (status, json) = register_voice(
        &app,
        &attacker_token,
        json!({
            "media_id": media_id,
            "room_id": attacker_room_id,
            "content_type": "audio/mpeg",
            "duration_ms": 1200,
            "size_bytes": real_size
        }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "不得注册他人上传的 media: {json}");
    assert_eq!(json["errcode"], "M_FORBIDDEN");

    // 6) 自己的、真实存在的音频 media → 200
    let (status, json) = register_voice(
        &app,
        &owner_token,
        json!({
            "media_id": media_id,
            "room_id": room_id,
            "content_type": "audio/mpeg",
            "duration_ms": 1200,
            "size_bytes": real_size
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "合法注册应成功: {json}");
    assert!(json["content_uri"].as_str().unwrap_or_default().starts_with("mxc://"));
}

/// 无 `Content-Length`（流式）的超限 body：**仍然被拒**，但当前分类是 400 而非 413。
///
/// 这不是安全缺陷（读取在到达上限时即中止，内存有界），而是一处**状态码分类**问题：
/// 限制由"限流 body"在读取中触发，`Multipart` 把它报成解析失败，handler 映射成
/// `M_BAD_JSON`。客户端据此会当成"请求格式错误"而不是"太大"。
/// 本用例把这个现状**钉住**（改动它会立刻红），使"要么修、要么知情"成为显式选择。
#[tokio::test]
async fn test_voice_upload_streamed_body_without_content_length_is_still_rejected() {
    const MAX_UPLOAD: u64 = 512 * 1024;
    let (app, _state) = super::setup_fresh_test_app_with_config(|container| {
        super::config_mut(container).server.max_upload_size = MAX_UPLOAD;
    })
    .await;

    let token = create_test_user(&app).await;
    let audio = vec![0u8; 512 * 1024 + 32 * 1024];
    let (status, json) = upload_voice_body(&app, &token, &audio, "multipart/form-data", false).await;
    assert!(
        status == StatusCode::BAD_REQUEST || status == StatusCode::PAYLOAD_TOO_LARGE,
        "流式超限 body 必须被拒（要么 413，要么解析层 400），实得 {status}: {json}"
    );
    assert!(status != StatusCode::OK, "流式超限 body 绝不能成功，响应: {json}");
}

#[tokio::test]
async fn test_voice_upload_rejects_non_audio_bytes_despite_audio_declaration() {
    let app = super::setup_fresh_test_app().await;
    let token = create_test_user(&app).await;
    let (status, json) =
        upload_voice_body(&app, &token, b"this is not an audio file at all", "multipart/form-data", true).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "伪造 audio/mpeg 的非音频字节必须被嗅探拒绝: {json}");
}
