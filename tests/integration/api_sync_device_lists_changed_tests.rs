//! SYNC-DL-01：`device_lists.changed` 必须覆盖「邀请后加入」（上游 #20487）。
//!
//! 上游条目（v1.166.0rc1，Bugfix）：
//! > Fix sliding sync and `/keys/changes` not reporting a user in `device_lists.changed`
//! > when they join a room after being invited.
//!
//! # 缺陷形态（本地实测）
//!
//! `/sync` 的 `device_lists.changed` 由 `sync_helpers::changed_device_lists_since` 产出，
//! 底层 SQL（`synapse-storage/src/device/queries.rs` 的
//! `get_device_lists_since_with_shared_rooms`）只有两个判据：①
//! `device_lists_stream.stream_id > since`；② 当前与请求者共享一个 joined 房间。
//!
//! 而 `device_lists_stream` **只在设备增删改时写入**（`device/crud.rs` 的
//! `create_device` / `record_device_list_change`）。成员加入房间不动设备，因此：
//!
//! 1. alice 拿到 `since` 位点时，bob 早已注册（设备行早就存在，stream_id 很小）；
//! 2. alice 邀请 bob，bob 接受加入 —— 这一刻 alice 必须刷新 bob 的设备密钥，
//!    上游正是在这里补发 `device_lists.changed`；
//! 3. 本地读取面看不到 bob 的任何「新」设备行 ⇒ `changed` 为空，
//!    alice 的客户端不会重新拉取 bob 的设备密钥。
//!
//! 上游（`synapse/handlers/device.py:593-712` 的 `get_user_ids_changed`）是在**读取侧**
//! 用 `m.room.member` 的成员增量补齐：把「请求者已加入的房间里新 join/invite/knock 的
//! 用户」并入 `device_lists.changed`。本地对齐同一口径（见
//! `synapse-storage/src/device/queries.rs` 的 `get_newly_joined_users_since`）。
//!
//! 第二个用例是**反例护栏**：只注册、从不与 alice 共享房间的用户，即使设备行落在
//! `since` 之后，也绝不能出现在 `changed` 里 —— 否则「补成员增量」会退化成「全量返回」。

use axum::body::Body;
use axum::http::StatusCode;
use hyper::Request;
use serde_json::json;
use tower::ServiceExt;

const CLIENT: &str = "/_matrix/client/v3";

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("Authorization", format!("Bearer {token}"));
    }
    let body = match body {
        Some(value) => {
            builder = builder.header("Content-Type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let request = super::with_local_connect_info(builder.body(body).expect("构造请求"));
    let response = app.clone().oneshot(request).await.expect("路由响应");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.expect("读取响应体");
    let value = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
    };
    (status, value)
}

/// 注册一个用户，返回 `(access_token, user_id)`。
async fn register(app: &axum::Router) -> (String, String) {
    let token = super::create_test_user(app).await;
    let (status, body) = send(app, "GET", &format!("{CLIENT}/account/whoami"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "whoami 失败: {body}");
    (token, body["user_id"].as_str().expect("whoami 返回 user_id").to_string())
}

async fn create_room(app: &axum::Router, token: &str, name: &str) -> String {
    let (status, body) = send(
        app,
        "POST",
        &format!("{CLIENT}/createRoom"),
        Some(token),
        Some(json!({ "preset": "public_chat", "name": name })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "createRoom 失败: {body}");
    body["room_id"].as_str().expect("createRoom 返回 room_id").to_string()
}

/// 调 `/sync`（`timeout=0`，绝不长轮询），返回响应体。
async fn sync(app: &axum::Router, token: &str, since: Option<&str>) -> serde_json::Value {
    let uri = match since {
        Some(since) => format!("/_matrix/client/v3/sync?timeout=0&since={since}"),
        None => "/_matrix/client/v3/sync?timeout=0".to_string(),
    };
    let (status, body) = send(app, "GET", &uri, Some(token), None).await;
    assert_eq!(status, StatusCode::OK, "/sync 失败: {body}");
    body
}

fn changed_of(sync_body: &serde_json::Value) -> Vec<String> {
    sync_body["device_lists"]["changed"]
        .as_array()
        .unwrap_or_else(|| panic!("`/sync` 必须返回 `device_lists.changed` 数组: {sync_body}"))
        .iter()
        .filter_map(|value| value.as_str().map(str::to_string))
        .collect()
}

/// #20487：邀请后加入的用户必须出现在请求者的 `device_lists.changed` 里。
#[tokio::test]
async fn sync_device_lists_changed_includes_user_who_joins_after_invite() {
    let Some((app, _pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let (alice_token, alice_id) = register(&app).await;
    let (bob_token, bob_id) = register(&app).await;
    let room_id = create_room(&app, &alice_token, "sync-dl-invite-join").await;

    // 基线位点：此时 bob 的设备行已经存在，且两人还没有共享房间。
    let baseline = sync(&app, &alice_token, None).await;
    let since = baseline["next_batch"].as_str().expect("/sync 必须返回 next_batch").to_string();

    let (status, body) = send(
        &app,
        "POST",
        &format!("{CLIENT}/rooms/{room_id}/invite"),
        Some(&alice_token),
        Some(json!({ "user_id": bob_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "邀请应成功: {body}");

    let (status, body) =
        send(&app, "POST", &format!("{CLIENT}/rooms/{room_id}/join"), Some(&bob_token), Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK, "接受邀请应成功: {body}");

    let after = sync(&app, &alice_token, Some(&since)).await;
    let changed = changed_of(&after);
    assert!(
        changed.iter().any(|user| user == &bob_id),
        "#20487：bob 在 alice 已加入的房间里「邀请后加入」，alice 的 device_lists.changed 必须包含 \
         {bob_id}（实际 {changed:?}）；否则客户端不会重新拉取 bob 的设备密钥"
    );
    assert!(
        !changed.iter().any(|user| user == &alice_id),
        "请求者自己不应出现在 device_lists.changed 里（实际 {changed:?}）"
    );
}

/// 反例护栏：没有任何共享房间的用户不得仅因「设备行落在 since 之后」而被报进 `changed`。
#[tokio::test]
async fn sync_device_lists_changed_ignores_users_without_shared_rooms() {
    let Some((app, _pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let (alice_token, _alice_id) = register(&app).await;
    let since =
        sync(&app, &alice_token, None).await["next_batch"].as_str().expect("/sync 必须返回 next_batch").to_string();

    // carol 的注册在 since 之后：她的 `device_lists_stream` 行严格落在窗口内，
    // 但她从不与 alice 共享房间。
    let (_carol_token, carol_id) = register(&app).await;

    let after = sync(&app, &alice_token, Some(&since)).await;
    let changed = changed_of(&after);
    assert!(
        !changed.iter().any(|user| user == &carol_id),
        "carol 与 alice 没有任何共享房间，不得出现在 device_lists.changed（实际 {changed:?}）"
    );
}

// ---------------------------------------------------------------------------
// 远端加入：走联邦 `send_join`，不走本地 join 服务
// ---------------------------------------------------------------------------

/// 带联邦签名的测试应用（与 `federation_existence_leak_tests` 同构：
/// 同机自签，`origin` = 本机 `server_name` = `localhost`）。
async fn setup_federation_app(
) -> Option<(axum::Router, std::sync::Arc<sqlx::PgPool>, String, ed25519_dalek::SigningKey)> {
    use base64::engine::general_purpose::STANDARD_NO_PAD;
    use base64::Engine as _;

    let key_id = "ed25519:test";
    let signing_key_seed = [17u8; 32];
    let signing_key_b64 = STANDARD_NO_PAD.encode(signing_key_seed);
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&signing_key_seed);

    let pool = super::require_test_pool().await;
    let mut container = synapse_services::ServiceContainer::new_test_with_pool(pool.clone()).await;
    super::config_mut(&mut container).server.name = "localhost".to_string();
    container.core.server_name = "localhost".to_string();
    super::config_mut(&mut container).federation.enabled = true;
    super::config_mut(&mut container).federation.allow_ingress = true;
    super::config_mut(&mut container).federation.server_name = "localhost".to_string();
    super::config_mut(&mut container).federation.key_id = Some(key_id.to_string());
    super::config_mut(&mut container).federation.signing_key = Some(signing_key_b64.clone());
    let _ = container.federation.key_rotation_manager.initialize(&signing_key_b64, key_id).await;
    let cache =
        std::sync::Arc::new(synapse_rust::cache::CacheManager::new(&synapse_rust::cache::CacheConfig::default()));
    let state = synapse_web::routes::state::AppState::new(container, cache);
    Some((synapse_web::create_router(state), pool, key_id.to_string(), signing_key))
}

/// 构造 `send_join` 的签名请求（同机自签）。
fn signed_fed_request(
    method: &str,
    uri: &str,
    origin: &str,
    key_id: &str,
    signing_key: &ed25519_dalek::SigningKey,
    content: &serde_json::Value,
) -> Request<Body> {
    use base64::engine::general_purpose::STANDARD_NO_PAD;
    use base64::Engine as _;
    use ed25519_dalek::Signer;

    let signed_bytes = synapse_web::federation::signing::canonical_federation_request_bytes(
        method,
        uri,
        origin,
        origin,
        Some(content),
    )
    .expect("构造联邦签名原文");
    let sig = signing_key.sign(&signed_bytes);
    let sig_b64 = STANDARD_NO_PAD.encode(sig.to_bytes());
    Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("X-Matrix origin=\"{origin}\",key=\"{key_id}\",sig=\"{sig_b64}\""))
        .header("Content-Type", "application/json")
        .body(Body::from(content.to_string()))
        .expect("构造联邦请求")
}

fn build_join_event_body(room_id: &str, event_id: &str, sender: &str) -> serde_json::Value {
    json!({
        "type": "m.room.member",
        "content": { "membership": "join" },
        "sender": sender,
        "state_key": sender,
        "room_id": room_id,
        "event_id": event_id,
        "origin": "localhost",
        "origin_server_ts": chrono::Utc::now().timestamp_millis()
    })
}

/// #20487 的**远端**形态：B 不在本机，加入事件由联邦 `send_join` 落库，
/// 完全不经过 `membership::actions::join_room`（本地 join 的补写点）。
///
/// 本地 `device_lists_stream` 因此在 `since` 之后没有 B 的任何行，
/// alice 的 `device_lists.changed` 里也就没有 B ⇒ 她的客户端不会去拉 B 的
/// 远程设备密钥，加密房间直接解不开 B 之后的消息。
#[tokio::test]
async fn sync_device_lists_changed_includes_remote_user_joining_via_federation() {
    let Some((app, pool, key_id, signing_key)) = setup_federation_app().await else {
        return;
    };
    let (alice_token, _alice_id) = register(&app).await;
    let room_id = create_room(&app, &alice_token, "sync-dl-remote-join").await;

    let since =
        sync(&app, &alice_token, None).await["next_batch"].as_str().expect("/sync 必须返回 next_batch").to_string();

    let joiner = "@remote_joiner:localhost";
    // `room_memberships.user_id` 有指向 `users` 的外键：join 落库前需要影子行。
    sqlx::query(
        "INSERT INTO users (user_id, username, created_ts) VALUES ($1, $2, $3) ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(joiner)
    .bind("remote_joiner")
    .bind(chrono::Utc::now().timestamp_millis())
    .execute(&*pool)
    .await
    .expect("远端用户必须能落影子行");

    let event_id = format!("$join_{}:localhost", rand::random::<u32>());
    let body = build_join_event_body(&room_id, &event_id, joiner);
    let uri = format!("/_matrix/federation/v2/send_join/{room_id}/{event_id}");
    let request = signed_fed_request("PUT", &uri, "localhost", &key_id, &signing_key, &body);
    let response = app.clone().oneshot(request).await.expect("send_join 响应");
    assert_eq!(response.status(), StatusCode::OK, "public 房间的 send_join 应成功");

    let after = sync(&app, &alice_token, Some(&since)).await;
    let changed = changed_of(&after);
    assert!(
        changed.iter().any(|user| user == joiner),
        "#20487：远端用户经联邦 send_join 加入后，alice 的 device_lists.changed 必须包含 {joiner}\
         （实际 {changed:?}）。本地补写点只在 `membership::actions::join_room` 里，联邦加入绕过了它"
    );
}
