use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use base64::engine::general_purpose::STANDARD_NO_PAD;
use base64::Engine as _;
use ed25519_dalek::Signer;
use serde_json::{json, Value};
use std::sync::Arc;
use synapse_common::room_versions::DEFAULT_ROOM_VERSION;
use synapse_web::federation::signing::canonical_federation_request_bytes;
use tower::ServiceExt;

async fn setup_test_app() -> axum::Router {
    super::setup_fresh_test_app().await
}

/// `synapse-services/src/test_config.rs` 里配置的联邦签名种子。
const TEST_SIGNING_KEY: &str = "vaHKerAFvTHAL9lAGI81AoxPGihV/Xj27u6hvUp63as=";

/// 由种子派生 base64 公钥，用来断言"公布的 verify key 就是签名用的密钥"。
fn public_key_of(seed_b64: &str) -> String {
    let seed: [u8; 32] =
        base64::engine::general_purpose::STANDARD.decode(seed_b64).expect("seed").try_into().expect("32-byte seed");
    STANDARD_NO_PAD.encode(ed25519_dalek::SigningKey::from_bytes(&seed).verifying_key().as_bytes())
}

async fn setup_federation_test_app_with_pool(key_id: &str, signing_key_b64: &str) -> (axum::Router, Arc<sqlx::PgPool>) {
    // Use require_test_pool() for per-test schema isolation. These
    // directory-query tests create rooms and aliases that can be
    // interfered with by other tests sharing the same schema in full
    // suite runs. Each call clones a fresh schema from the template.
    let pool = super::require_test_pool().await;
    let mut container = synapse_services::ServiceContainer::new_test_with_pool(pool.clone()).await;
    super::config_mut(&mut container).server.name = "localhost".to_string();
    container.core.server_name = "localhost".to_string();
    super::config_mut(&mut container).federation.enabled = true;
    super::config_mut(&mut container).federation.allow_ingress = true;
    super::config_mut(&mut container).federation.server_name = "localhost".to_string();
    super::config_mut(&mut container).federation.key_id = Some(key_id.to_string());
    super::config_mut(&mut container).federation.signing_key = Some(signing_key_b64.to_string());
    let cache =
        std::sync::Arc::new(synapse_rust::cache::CacheManager::new(&synapse_rust::cache::CacheConfig::default()));
    let state = synapse_web::routes::state::AppState::new(container, cache);
    (synapse_web::create_router(state), pool)
}

fn signed_federation_request(
    method: &str,
    uri: &str,
    origin: &str,
    key_id: &str,
    signing_key: &ed25519_dalek::SigningKey,
    content: Option<&Value>,
) -> Request<Body> {
    let signed_bytes = canonical_federation_request_bytes(method, uri, origin, origin, content).unwrap();
    let sig = signing_key.sign(&signed_bytes);
    let sig_b64 = STANDARD_NO_PAD.encode(sig.to_bytes());

    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("X-Matrix origin=\"{}\",key=\"{}\",sig=\"{}\"", origin, key_id, sig_b64));

    if content.is_some() {
        builder = builder.header("Content-Type", "application/json");
    }

    builder.body(Body::from(content.map(Value::to_string).unwrap_or_default())).unwrap()
}

async fn register_user(app: &axum::Router, username: &str) -> (String, String) {
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/register")
        .header("Content-Type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "username": format!("{}_{}", username, rand::random::<u32>()),
                "password": "Password123!",
                "auth": { "type": "m.login.dummy" }
            })
            .to_string(),
        ))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    (json["access_token"].as_str().unwrap().to_string(), json["user_id"].as_str().unwrap().to_string())
}

async fn create_room(app: &axum::Router, token: &str, name: &str) -> String {
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/createRoom")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "name": name }).to_string()))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    json["room_id"].as_str().unwrap().to_string()
}

async fn set_room_alias(app: &axum::Router, token: &str, alias: &str, room_id: &str) {
    let request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/client/v3/directory/room/{}", urlencoding::encode(alias)))
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "room_id": room_id }).to_string()))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

async fn request_openid_token(app: &axum::Router, token: &str, user_id: &str) -> String {
    let request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/client/v3/user/{}/openid/request_token", user_id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    json["access_token"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn test_federation_version() {
    let app = setup_test_app().await;

    let request = Request::builder().uri("/_matrix/federation/v1/version").body(Body::empty()).unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert!(json["server"]["version"].is_string());
}

#[tokio::test]
async fn test_federation_queries() {
    let app = setup_test_app().await;

    // 1. Query Profile
    let request = Request::builder()
        .uri("/_matrix/federation/v1/query/profile/@alice:localhost?field=displayname")
        .body(Body::empty())
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    // Might be 404 if user doesn't exist, but the endpoint should exist
    assert!(response.status() == StatusCode::OK || response.status() == StatusCode::NOT_FOUND);

    // 2. Query Directory
    let request = Request::builder()
        .uri("/_matrix/federation/v1/query/directory?room_alias=#test:localhost")
        .body(Body::empty())
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert!(response.status() == StatusCode::OK || response.status() == StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_federation_query_directory_returns_not_found_with_clear_message_for_missing_alias() {
    let key_id = "ed25519:test";
    let signing_key_seed = [17u8; 32];
    let signing_key_b64 = STANDARD_NO_PAD.encode(signing_key_seed);
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&signing_key_seed);

    let (app, _pool) = setup_federation_test_app_with_pool(key_id, &signing_key_b64).await;

    let alias = format!("#missing-alias-{}:localhost", rand::random::<u32>());
    let uri = format!("/_matrix/federation/v1/query/directory?room_alias={}", urlencoding::encode(&alias));
    let request = signed_federation_request("GET", &uri, "localhost", key_id, &signing_key, None);

    let response = ServiceExt::<Request<Body>>::oneshot(app, request).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let body = axum::body::to_bytes(response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["errcode"], "M_NOT_FOUND");
    assert!(
        json["error"]
            .as_str()
            .is_some_and(|message| message.contains("Create the alias before querying the federation directory.")),
        "Unexpected error payload: {json}"
    );
}

#[tokio::test]
async fn test_federation_query_directory_resolves_alias_after_creation() {
    let key_id = "ed25519:test";
    let signing_key_seed = [18u8; 32];
    let signing_key_b64 = STANDARD_NO_PAD.encode(signing_key_seed);
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&signing_key_seed);

    let (app, pool) = setup_federation_test_app_with_pool(key_id, &signing_key_b64).await;

    let (token, _) = register_user(&app, "federation_alias").await;
    let room_id = create_room(&app, &token, "Federation Alias").await;
    let alias = format!("#federation-query-{}:localhost", rand::random::<u32>());

    set_room_alias(&app, &token, &alias, &room_id).await;

    let uri = format!("/_matrix/federation/v1/query/directory?room_alias={}", urlencoding::encode(&alias));
    let request = signed_federation_request("GET", &uri, "localhost", key_id, &signing_key, None);
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["room_id"], room_id);
    assert_eq!(json["servers"][0], "localhost");

    // 列名是 `room_alias`（baseline `CREATE TABLE room_aliases (room_alias TEXT …)`），
    // 不是 `alias`：写错会 `42703 column "alias" does not exist`。这个清理只在
    // 测试**跑完**时执行，而 integration 目标在 CI 里从未真正跑过（§14.14.1），
    // 所以这个错列名一直没被暴露。守卫：
    // `tests/unit/ci_test_scope_tests.rs::no_source_queries_a_non_existent_room_aliases_column`。
    sqlx::query("DELETE FROM room_aliases WHERE room_alias = $1")
        .bind(&alias)
        .execute(&*pool)
        .await
        .expect("clean up the federated room alias");
    sqlx::query("DELETE FROM rooms WHERE room_id = $1")
        .bind(&room_id)
        .execute(&*pool)
        .await
        .expect("clean up the federated room");
}

#[tokio::test]
async fn test_federation_public_rooms() {
    let app = setup_test_app().await;

    let request = Request::builder().uri("/_matrix/federation/v1/publicRooms").body(Body::empty()).unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

/// S-9：`query/destination` 回报的是**本机到该目标的发送/退避状态**。
///
/// 此前它挂在联邦公共路由上，`retry_last_ts` / `retry_interval_ms` 是常量 0 ——
/// 匿名请求也能读到一组看起来像真实探测结果的数字。现在两条都改：
///
/// 1. 未签名请求 401 `M_UNAUTHORIZED`；
/// 2. 数值取自 `federation_servers`，写进真实的失败状态后端点必须读出来
///    （否则断言 0 与常量 0 无法区分，本用例会空转）。
#[tokio::test]
async fn test_federation_query_destination_requires_signature_and_reports_real_state() {
    let key_id = "ed25519:test";
    let signing_key_seed = [61u8; 32];
    let signing_key_b64 = STANDARD_NO_PAD.encode(signing_key_seed);
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&signing_key_seed);

    let (app, pool) = setup_federation_test_app_with_pool(key_id, &signing_key_b64).await;

    let destination = "remote.invalid";
    let uri = format!("/_matrix/federation/v1/query/destination?destination={destination}");

    // ① 未签名 ⇒ 401，且不泄露任何链路状态。
    let (status, payload) = send_unsigned_federation_request(&app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "未签名请求必须 401：{payload}");
    assert_eq!(payload["errcode"].as_str(), Some("M_UNAUTHORIZED"), "{payload}");

    // ② 签名但本机从未记录过该目标 ⇒ 两个时间戳都是 0（"没探测过"），
    //    并且不再回静态的 `retry_interval_ms`。
    //
    //    `nonce` 是忽略的查询参数：同一个 URI 上两次完全相同的签名会被重放保护
    //    正确拦下（`federation_replay_detected`），而本用例要在同一目标上连续读两次。
    let (status, payload) =
        send_signed_federation_request(&app, "GET", &format!("{uri}&nonce=1"), key_id, &signing_key, None).await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert!(payload["server_name"].is_string(), "{payload}");
    assert_eq!(payload["destination"], destination, "{payload}");
    assert_eq!(payload["retry_last_ts"], 0, "没有连接记录时应为 0：{payload}");
    assert_eq!(payload["last_successful_ts"], 0, "没有连接记录时应为 0：{payload}");
    assert!(payload.get("retry_interval_ms").is_none(), "不应再回静态 retry 间隔：{payload}");
    assert_eq!(payload["capabilities"]["m.change_password"], true);

    // G-2 / G-05: this surface used to have no assertion on its room-version
    // content at all, which hid a malformed shape (a flat `{version: {status}}`
    // map with no `available` wrapper). Assert the documented shape and the
    // federatable set, not just `default`.
    let versions = &payload["capabilities"]["m.room_versions"];
    assert_eq!(versions["default"], DEFAULT_ROOM_VERSION);
    let available = versions["available"]
        .as_object()
        .unwrap_or_else(|| panic!("federation m.room_versions must carry an `available` object: {versions}"));
    // Every supported version is federatable (including v1-v11, which are no
    // longer creatable — the two sets legitimately differ since G-1).
    assert_eq!(available.len(), 12, "every supported version must be federatable: {available:?}");
    assert_eq!(available["12"], serde_json::json!("stable"));
    assert_eq!(available["11"], serde_json::json!("stable"), "v11 stays federatable though not creatable");
    assert!(available.get("13").is_none(), "room version 13 does not exist upstream");

    // ③ 写入真实的失败状态 ⇒ 端点必须读到它。这一步才是「不再是 stub」的证据。
    sqlx::query(
        "INSERT INTO federation_servers (server_name, last_failed_connect_at, last_successful_connect_at, failure_count)
         VALUES ($1, $2, $3, 3)
         ON CONFLICT (server_name) DO UPDATE
           SET last_failed_connect_at = EXCLUDED.last_failed_connect_at,
               last_successful_connect_at = EXCLUDED.last_successful_connect_at,
               failure_count = EXCLUDED.failure_count",
    )
    .bind(destination)
    .bind(1_700_000_000_000i64)
    .bind(1_699_999_000_000i64)
    .execute(&*pool)
    .await
    .expect("seed the destination's real connect state");

    let (status, payload) =
        send_signed_federation_request(&app, "GET", &format!("{uri}&nonce=2"), key_id, &signing_key, None).await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload["retry_last_ts"], 1_700_000_000_000i64, "必须回真实失败时间：{payload}");
    assert_eq!(payload["last_successful_ts"], 1_699_999_000_000i64, "必须回真实成功时间：{payload}");
}

/// The federation discovery endpoint (`GET /_matrix/federation/v1`) must
/// advertise the room versions this server federates with, in the documented
/// `{default, available}` shape. Untested before G-2.
#[tokio::test]
async fn test_federation_discovery_advertises_room_versions() {
    let app = setup_test_app().await;

    let request = Request::builder().uri("/_matrix/federation/v1").body(Body::empty()).unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert!(json["server_name"].is_string());

    let versions = &json["capabilities"]["m.room_versions"];
    assert_eq!(versions["default"], DEFAULT_ROOM_VERSION);
    let available = versions["available"]
        .as_object()
        .unwrap_or_else(|| panic!("federation discovery must carry `available`: {versions}"));
    assert_eq!(available.len(), 12);
    assert_eq!(available["12"], serde_json::json!("stable"));
}

#[tokio::test]
async fn test_federation_get_group_returns_not_found_without_placeholder() {
    let app = setup_test_app().await;

    let request = Request::builder()
        .uri("/_matrix/federation/v1/groups/%2Bexample%3Atest.example.com")
        .body(Body::empty())
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_federation_key_clone_returns_server_keys() {
    let key_id = "ed25519:test";
    let signing_key_seed = [11u8; 32];
    let signing_key_b64 = STANDARD_NO_PAD.encode(signing_key_seed);
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&signing_key_seed);

    let (app, _pool) = setup_federation_test_app_with_pool(key_id, &signing_key_b64).await;

    let request = signed_federation_request(
        "POST",
        "/_synapse/federation/v2/key/clone",
        "localhost",
        key_id,
        &signing_key,
        Some(&json!({})),
    );

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert!(json["server_name"].is_string());
    assert!(json["verify_keys"].is_object());
}

#[tokio::test]
async fn test_server_keys_endpoint_returns_verify_keys_without_config_signing_key() {
    let app = setup_test_app().await;

    let request = Request::builder().uri("/_matrix/key/v2/server").body(Body::empty()).unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(json["server_name"], "test.example.com");
    // 公布的 verify key 必须来自配置的签名种子；否则出站 PDU 的签名对端验不过。
    assert_eq!(json["verify_keys"]["ed25519:test"]["key"], public_key_of(TEST_SIGNING_KEY));
}

/// 接线回归：`federation.signing_key` 必须成为密钥管理器里的当前密钥。
///
/// 此前这条配置只被 `/_matrix/key/v2/server` 的响应构造读取，PDU 签名走的是
/// `federation_signing_keys` 表里的另一把密钥 —— 公布的 verify key 与签名密钥
/// 不一致，联邦事件被对端静默丢弃，且没有任何测试能发现。
#[tokio::test]
async fn config_signing_key_is_the_current_signing_key() {
    let (_app, state) = super::setup_test_app_with_state().await;
    let manager = &state.services.federation.key_rotation_manager;

    manager.load_or_create_key().await.expect("configured signing seed must initialize without DB persistence");

    let key = manager.get_current_key().await.expect("read current key").expect("配置的签名密钥必须是当前密钥");
    assert_eq!(key.key_id, "ed25519:test");
    assert_eq!(key.public_key, public_key_of(TEST_SIGNING_KEY));

    // 同一把密钥必须能真的签出 `/_matrix/key/v2/server`（带 `=` 的种子曾在这里静默失败）。
    let signed = manager.get_server_keys_response().await.expect("configured key must be able to sign");
    assert!(signed["signatures"]["test.example.com"]["ed25519:test"].is_string(), "{signed}");
}

#[tokio::test]
async fn test_local_key_query_reuses_server_key_response() {
    let app = setup_test_app().await;

    let request = Request::builder().uri("/_matrix/key/v2/server").body(Body::empty()).unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    let key_id = json["verify_keys"].as_object().and_then(|keys| keys.keys().next().cloned()).unwrap();

    let request = Request::builder()
        .uri(format!("/_matrix/key/v2/query/test.example.com/{}", key_id))
        .body(Body::empty())
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app, request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 8192).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    // P2-16: Notary query now returns the spec-compliant wrapped format.
    assert!(json["server_keys"].is_array(), "notary query must return wrapped format");
    let server_keys = json["server_keys"].as_array().unwrap();
    assert!(!server_keys.is_empty());
    let first = &server_keys[0];
    assert_eq!(first["server_name"], "test.example.com");
    assert!(first["verify_keys"].get(&key_id).is_some());
}

/// 匿名 notary 批量查询必须限制条目数与非法域名，避免放大出站请求。
#[tokio::test]
async fn test_notary_batch_query_enforces_entry_and_server_name_limits() {
    let app = setup_test_app().await;

    let mut too_many = serde_json::Map::new();
    for index in 0..21 {
        too_many.insert(format!("server{index}.example.com"), json!({ "ed25519:key": {} }));
    }
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/key/v2/query")
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "server_keys": too_many }).to_string()))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST, "batch size above 20 must be rejected");

    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/key/v2/query")
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "server_keys": { "evil.example/path": {} } }).to_string()))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app, request).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST, "server names with path separators must be rejected");
}

#[tokio::test]
async fn test_remote_key_query_fetches_real_remote_server_response() {
    // The key_query handler enforces HTTPS-only remote fetches and SSRF IP
    // blacklisting, so a wiremock HTTP server on localhost cannot be reached.
    // Instead, we pre-populate the federation key cache with a properly
    // signed, valid Ed25519 key response and verify the handler returns it.
    let (app, state) = super::setup_fresh_test_app_with_state().await;

    let key_id = "ed25519:test";
    let server_name = "remote.example.com";

    // Generate a valid Ed25519 signing key and derive the verify key.
    let signing_key_seed = [42u8; 32];
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&signing_key_seed);
    let verifying_key = signing_key.verifying_key();
    let verify_key_b64 = STANDARD_NO_PAD.encode(verifying_key.as_bytes());

    // Build the response body without signatures.
    let mut body = json!({
        "server_name": server_name,
        "valid_until_ts": 4_102_444_800_000_i64,
        "verify_keys": {
            key_id: {
                "key": verify_key_b64
            }
        },
        "old_verify_keys": {},
        "signatures": {}
    });

    // Compute the canonical JSON of the body with signatures removed, then
    // sign it with the Ed25519 signing key.  The signature is base64-encoded
    // with STANDARD (padded) encoding to match the verification code.
    let mut body_without_sigs = body.clone();
    body_without_sigs.as_object_mut().unwrap().remove("signatures");
    let canonical = synapse_common::canonical_json::canonical_json(&body_without_sigs).unwrap();
    let signature = signing_key.sign(canonical.as_bytes());
    let signature_b64 = base64::engine::general_purpose::STANDARD.encode(signature.to_bytes());

    // Add the self-signature.
    body["signatures"][server_name][key_id] = json!(signature_b64);

    // Pre-populate the cache so the key query handler returns the cached
    // response without needing to fetch over HTTPS.
    let cache_key = format!("federation:server_keys:{}:{}", server_name, key_id);
    let _ = state.cache.set(&cache_key, &body, 3600).await;

    let request = Request::builder()
        .uri(format!("/_matrix/key/v2/query/{}/{}", server_name, key_id))
        .body(Body::empty())
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app, request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let resp_body = axum::body::to_bytes(response.into_body(), 8192).await.unwrap();
    let json: Value = serde_json::from_slice(&resp_body).unwrap();

    // P2-16: Notary query now returns the spec-compliant wrapped format.
    assert!(json["server_keys"].is_array(), "remote notary query must return wrapped format");
    let server_keys = json["server_keys"].as_array().unwrap();
    assert!(!server_keys.is_empty());
    let first = &server_keys[0];
    assert_eq!(first["server_name"], server_name);
    assert_eq!(first["verify_keys"][key_id]["key"], verify_key_b64);
}

#[tokio::test]
async fn test_federation_openid_userinfo_validates_openid_token_without_placeholder() {
    let app = setup_test_app().await;

    let (access_token, user_id) = register_user(&app, "federation_openid").await;
    let openid_token = request_openid_token(&app, &access_token, &user_id).await;

    let request = Request::builder()
        .uri(format!("/_matrix/federation/v1/openid/userinfo?access_token={}", openid_token))
        .body(Body::empty())
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["sub"], user_id);

    let invalid_request = Request::builder()
        .uri("/_matrix/federation/v1/openid/userinfo?access_token=invalid_token")
        .body(Body::empty())
        .unwrap();

    let invalid_response = ServiceExt::<Request<Body>>::oneshot(app, invalid_request).await.unwrap();
    assert_eq!(invalid_response.status(), StatusCode::UNAUTHORIZED);
}

// =============================================================================
// P2-16: Federation key query/notary semantic convergence (MSC4242-adjacent)
// =============================================================================
//
// Matrix spec v1.18 server-server-api defines three notary query endpoints:
//   1. GET  /_matrix/key/v2/query/{serverName}           — all keys for a server
//   2. GET  /_matrix/key/v2/query/{serverName}/{keyId}   — specific key (Synapse ext)
//   3. POST /_matrix/key/v2/query                         — batch notary query
//
// All three MUST return the spec-compliant wrapped format:
//   { "server_keys": [ { "server_name": ..., "verify_keys": ..., ... } ] }
//
// The single-object format (returned by /_matrix/key/v2/server) is NOT
// spec-compliant for notary query endpoints and breaks interoperability with
// Synapse/Dendrite, which expect the wrapped array format.

/// Spec compliance: `GET /_matrix/key/v2/query/{serverName}` (without key_id)
/// must be registered and return the spec-compliant wrapped format.
#[tokio::test]
async fn test_p2_16_notary_query_without_key_id_returns_wrapped_format() {
    let app = setup_test_app().await;

    // Query own server via the spec-defined notary path (no key_id).
    let request = Request::builder().uri("/_matrix/key/v2/query/test.example.com").body(Body::empty()).unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app, request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "notary query without key_id must be accepted");

    let body = axum::body::to_bytes(response.into_body(), 8192).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    // Spec: response must be { "server_keys": [Server Keys] } — wrapped in array.
    assert!(json["server_keys"].is_array(), "notary query response must be wrapped in server_keys array; got: {json}");
    let server_keys = json["server_keys"].as_array().unwrap();
    assert!(!server_keys.is_empty(), "server_keys array must not be empty for local server");

    let first = &server_keys[0];
    assert_eq!(first["server_name"], "test.example.com");
    assert!(first["verify_keys"].as_object().is_some_and(|keys| !keys.is_empty()));
    assert!(first["valid_until_ts"].is_i64());
    // signatures may be absent in test env without a valid signing key.
}

/// Spec compliance: `GET /_matrix/key/v2/query/{serverName}/{keyId}` (Synapse
/// extension) must also return the spec-compliant wrapped format for
/// interoperability with Synapse/Dendrite.
#[tokio::test]
async fn test_p2_16_notary_query_with_key_id_returns_wrapped_format() {
    let app = setup_test_app().await;

    // First fetch own server keys to discover the key_id.
    let request = Request::builder().uri("/_matrix/key/v2/server").body(Body::empty()).unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    let server_key_json: Value = serde_json::from_slice(&body).unwrap();
    let key_id = server_key_json["verify_keys"].as_object().and_then(|keys| keys.keys().next().cloned()).unwrap();

    // Query own server via the Synapse-extension notary path (with key_id).
    let request = Request::builder()
        .uri(format!("/_matrix/key/v2/query/test.example.com/{}", key_id))
        .body(Body::empty())
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app, request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 8192).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    // Spec: response must be { "server_keys": [Server Keys] } — wrapped in array.
    assert!(json["server_keys"].is_array(), "notary query with key_id must return wrapped format; got: {json}");
    let server_keys = json["server_keys"].as_array().unwrap();
    assert!(!server_keys.is_empty(), "server_keys array must not be empty");

    let first = &server_keys[0];
    assert_eq!(first["server_name"], "test.example.com");
    assert!(first["verify_keys"].get(&key_id).is_some(), "queried key_id must be present in response");
}

/// Spec compliance: `POST /_matrix/key/v2/query` batch notary query must be
/// registered and return the spec-compliant wrapped format.
#[tokio::test]
async fn test_p2_16_batch_notary_query_returns_wrapped_format() {
    let app = setup_test_app().await;

    // Batch query for own server's keys.
    let body = serde_json::json!({
        "server_keys": {
            "test.example.com": {}
        }
    });
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/key/v2/query")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app, request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "POST /_matrix/key/v2/query must be accepted");

    let body = axum::body::to_bytes(response.into_body(), 8192).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    // Spec: response must be { "server_keys": [Server Keys] } — wrapped in array.
    assert!(
        json["server_keys"].is_array(),
        "batch notary query response must be wrapped in server_keys array; got: {json}"
    );
    let server_keys = json["server_keys"].as_array().unwrap();
    assert!(!server_keys.is_empty(), "server_keys array must contain own server's keys");

    let first = &server_keys[0];
    assert_eq!(first["server_name"], "test.example.com");
    assert!(first["verify_keys"].as_object().is_some_and(|keys| !keys.is_empty()));
}

/// Spec compliance: `POST /_matrix/key/v2/query` with empty server_keys request
/// must return an empty server_keys array (per spec: "If no servers are given,
/// the notary server must return an empty server_keys array in the response").
#[tokio::test]
async fn test_p2_16_batch_notary_query_empty_request_returns_empty_array() {
    let app = setup_test_app().await;

    let body = serde_json::json!({ "server_keys": {} });
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/key/v2/query")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app, request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    assert!(json["server_keys"].is_array(), "response must contain server_keys array");
    assert!(json["server_keys"].as_array().unwrap().is_empty(), "empty request must return empty server_keys array");
}

// ── D-110 / D-111：federation 侧 `POST /_matrix/federation/v1/publicRooms` 的 `filter` ──────
//
// 这个端点在 `create_federation_router` 的 **protected** 组里（`ServerSignatures`，见 ruma 的
// `authentication: ServerSignatures`）⇒ 用例必须带 `X-Matrix` 签名，且 app 的
// `federation.allow_ingress` 必须为 true（否则 `federation_auth_middleware` 直接 404）。
// 因此这些用例复用本文件的 `setup_federation_test_app_with_pool` / `signed_federation_request`。

/// 插入一个公开房间 + 它的 `room_summaries` 行（`room_type = None` 即"普通房间"）。
async fn insert_federated_directory_room(pool: &sqlx::PgPool, room_id: &str, name: &str, room_type: Option<&str>) {
    sqlx::query(
        "INSERT INTO rooms (room_id, creator, is_public, room_version, created_ts, name) \
         VALUES ($1, '@fed:localhost', TRUE, '10', 1700000000000, $2)",
    )
    .bind(room_id)
    .bind(name)
    .execute(pool)
    .await
    .expect("insert fixture room");
    sqlx::query(
        "INSERT INTO room_summaries (room_id, room_type, is_space, updated_ts, created_ts) \
         VALUES ($1, $2, $3, 1700000000000, 1700000000000)",
    )
    .bind(room_id)
    .bind(room_type)
    .bind(room_type == Some("m.space"))
    .execute(pool)
    .await
    .expect("insert fixture room summary");
}

/// 签名的 `POST /_matrix/federation/v1/publicRooms`，返回 `(状态码, JSON)`。
async fn post_signed_federated_public_rooms(
    app: &axum::Router,
    key_id: &str,
    signing_key: &ed25519_dalek::SigningKey,
    body: &Value,
) -> (StatusCode, Value) {
    let request = signed_federation_request(
        "POST",
        "/_matrix/federation/v1/publicRooms",
        "localhost",
        key_id,
        signing_key,
        Some(body),
    );
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 256 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// **D-110**：federation 侧必须真的按 `filter.generic_search_term` 过滤（此前该 handler 只读
/// `limit`，`filter` 被静默忽略）；`total_room_count_estimate` 必须是**过滤后**的匹配数。
#[tokio::test]
async fn test_federation_public_rooms_post_filter_generic_search_term_filters_the_directory() {
    let key_id = "ed25519:test";
    let signing_key_seed = [21u8; 32];
    let signing_key_b64 = STANDARD_NO_PAD.encode(signing_key_seed);
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&signing_key_seed);

    let (app, pool) = setup_federation_test_app_with_pool(key_id, &signing_key_b64).await;

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let term = format!("zzfed{suffix}");
    let matching = format!("!fed_match_{suffix}:localhost");
    let other = format!("!fed_other_{suffix}:localhost");
    insert_federated_directory_room(&pool, &matching, &format!("{term} federated directory room"), None).await;
    insert_federated_directory_room(&pool, &other, "unrelated federated public room", None).await;

    let (status, payload) = post_signed_federated_public_rooms(
        &app,
        key_id,
        &signing_key,
        &json!({"limit": 50, "filter": {"generic_search_term": term}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "federation POST /publicRooms 必须成功：{payload}");
    let chunk = payload["chunk"].as_array().expect("响应的 chunk 必须是数组");
    let ids: Vec<&str> = chunk.iter().filter_map(|room| room["room_id"].as_str()).collect();

    assert!(ids.contains(&matching.as_str()), "federation 搜索必须返回命中的房间：{ids:?}");
    assert!(!ids.contains(&other.as_str()), "federation 搜索不得返回不匹配的房间（filter 未被忽略的证据）：{ids:?}");

    let needle = term.to_lowercase();
    for room in chunk {
        let hit = ["name", "topic", "canonical_alias"]
            .iter()
            .any(|field| room[*field].as_str().is_some_and(|value| value.to_lowercase().contains(&needle)));
        assert!(hit, "federation chunk 里出现了不匹配搜索词的房间：{room}");
    }

    let expected_total: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM rooms r WHERE r.is_public = TRUE \
         AND (LOWER(r.name) LIKE $1 OR LOWER(r.topic) LIKE $1 OR LOWER(r.canonical_alias) LIKE $1)",
    )
    .bind(format!("%{needle}%"))
    .fetch_one(&*pool)
    .await
    .expect("count matching rooms");
    assert_eq!(
        payload["total_room_count_estimate"].as_i64(),
        Some(expected_total),
        "federation 的 total_room_count_estimate 必须是**过滤后**的匹配总数：{payload}"
    );
}

/// **D-110**：federation 侧与 C-S 侧共用同一份解析器 ⇒ `filter.room_types` 在 federation 上
/// 同样生效（搜索路径与列表路径都要应用，不允许"只接一半"）。
#[tokio::test]
async fn test_federation_public_rooms_post_filter_room_types_selects_normal_and_space_rooms() {
    let key_id = "ed25519:test";
    let signing_key_seed = [22u8; 32];
    let signing_key_b64 = STANDARD_NO_PAD.encode(signing_key_seed);
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&signing_key_seed);

    let (app, pool) = setup_federation_test_app_with_pool(key_id, &signing_key_b64).await;

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let prefix = format!("zzfedrt{suffix}");
    let normal = format!("!fedrt_normal_{suffix}:localhost");
    let space = format!("!fedrt_space_{suffix}:localhost");
    insert_federated_directory_room(&pool, &normal, &format!("{prefix} normal"), None).await;
    insert_federated_directory_room(&pool, &space, &format!("{prefix} space"), Some("m.space")).await;

    let count_space: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM rooms r LEFT JOIN room_summaries rs ON rs.room_id = r.room_id \
         WHERE r.is_public = TRUE AND rs.room_type = ANY(ARRAY['m.space'])",
    )
    .fetch_one(&*pool)
    .await
    .unwrap();

    // 搜索路径（带 generic_search_term）+ 类型过滤：只要空间，普通房间必须被排除
    let (status, payload) = post_signed_federated_public_rooms(
        &app,
        key_id,
        &signing_key,
        &json!({"limit": 50, "filter": {"room_types": ["m.space"], "generic_search_term": prefix}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "federation POST /publicRooms 必须成功：{payload}");
    let ids: Vec<&str> = payload["chunk"]
        .as_array()
        .expect("chunk 必须是数组")
        .iter()
        .filter_map(|room| room["room_id"].as_str())
        .collect();
    assert!(ids.contains(&space.as_str()), "类型过滤必须保留空间：{ids:?}");
    assert!(!ids.contains(&normal.as_str()), "类型过滤必须排除普通房间：{ids:?}");
    assert_eq!(
        payload["total_room_count_estimate"].as_i64(),
        Some(count_space),
        "带 room_types 的计数必须用同一谓词：{payload}"
    );

    // 列表路径（无搜索词）+ `[null]`：只要普通房间
    let (status, payload) = post_signed_federated_public_rooms(
        &app,
        key_id,
        &signing_key,
        &json!({"limit": 50, "filter": {"room_types": [null]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "federation POST /publicRooms 必须成功：{payload}");
    let ids: Vec<&str> = payload["chunk"]
        .as_array()
        .expect("chunk 必须是数组")
        .iter()
        .filter_map(|room| room["room_id"].as_str())
        .collect();
    assert!(ids.contains(&normal.as_str()), "`[null]` 必须保留普通房间：{ids:?}");
    assert!(!ids.contains(&space.as_str()), "`[null]` 必须排除空间：{ids:?}");
}

/// **D-110 + D-111**：形状非法 / 本仓不支持的 filter 在 federation 侧同样 **400 `M_INVALID_PARAM`**；
/// `RoomNetwork` 的两个字段按规范在**请求体顶层**，放进 `filter` 里属形状非法。
#[tokio::test]
async fn test_federation_public_rooms_post_filter_rejects_unsupported_and_malformed_fields() {
    let key_id = "ed25519:test";
    let signing_key_seed = [23u8; 32];
    let signing_key_b64 = STANDARD_NO_PAD.encode(signing_key_seed);
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&signing_key_seed);

    let (app, _pool) = setup_federation_test_app_with_pool(key_id, &signing_key_b64).await;

    for (label, body) in [
        ("include_all_networks=true（顶层）", json!({"include_all_networks": true})),
        ("third_party_instance_id（顶层）", json!({"third_party_instance_id": "irc"})),
        ("include_all_networks 错放进 filter", json!({"filter": {"include_all_networks": true}})),
        ("third_party_instance_id 错放进 filter", json!({"filter": {"third_party_instance_id": "irc"}})),
        ("filter 不是对象", json!({"filter": "nope"})),
        ("room_types 不是数组", json!({"filter": {"room_types": "m.space"}})),
        ("room_types 条目非法", json!({"filter": {"room_types": [42]}})),
        ("generic_search_term 不是字符串", json!({"filter": {"generic_search_term": 42}})),
    ] {
        let (status, payload) = post_signed_federated_public_rooms(&app, key_id, &signing_key, &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: federation 侧必须 400：{payload}");
        assert_eq!(payload["errcode"].as_str(), Some("M_INVALID_PARAM"), "{label}: 必须是 M_INVALID_PARAM：{payload}");
    }

    // `include_all_networks: false`（顶层）是规范默认值 ⇒ 接受（与 C-S 侧一致）
    let (status, payload) = post_signed_federated_public_rooms(
        &app,
        key_id,
        &signing_key,
        &json!({"limit": 5, "include_all_networks": false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "include_all_networks=false 必须被接受：{payload}");
}

// ── FED-DAG-01（路由层前置校验）：`POST /_matrix/federation/v1/get_missing_events/{roomId}` ──
//
// SQL 层的递归 CTE 已按房间收窄（`synapse-storage/src/event/dag.rs` 的 `e.room_id = $5`）；
// 路由层再前移一层：`latest_events` 是远端可控输入，任何「本地不存在」或「属于别的房间」
// 的种子都直接 400 `M_BAD_JSON`，不进入 DAG 遍历（计划 §1.1 的可选叠加项）。

/// 以本地用户身份向房间发一条消息，返回 `event_id`。
async fn send_room_message(app: &axum::Router, token: &str, room_id: &str, body: &str) -> String {
    let txn = uuid::Uuid::new_v4().simple().to_string();
    let request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/client/v3/rooms/{room_id}/send/m.room.message/{txn}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "msgtype": "m.text", "body": body }).to_string()))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    json["event_id"].as_str().unwrap().to_string()
}

/// 签名的 `POST /_matrix/federation/v1/get_missing_events/{roomId}`，返回 `(状态码, JSON)`。
async fn post_signed_get_missing_events(
    app: &axum::Router,
    key_id: &str,
    signing_key: &ed25519_dalek::SigningKey,
    room_id: &str,
    body: &Value,
) -> (StatusCode, Value) {
    let request = signed_federation_request(
        "POST",
        &format!("/_matrix/federation/v1/get_missing_events/{room_id}"),
        "localhost",
        key_id,
        signing_key,
        Some(body),
    );
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 256 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn test_get_missing_events_rejects_latest_event_outside_the_room() {
    let key_id = "ed25519:test";
    let signing_key_seed = [31u8; 32];
    let signing_key_b64 = STANDARD_NO_PAD.encode(signing_key_seed);
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&signing_key_seed);

    let (app, _pool) = setup_federation_test_app_with_pool(key_id, &signing_key_b64).await;

    let (token, _user_id) = register_user(&app, "dag01").await;
    let room_a = create_room(&app, &token, "FED-DAG-01 room A").await;
    let room_b = create_room(&app, &token, "FED-DAG-01 room B").await;
    let message_a = send_room_message(&app, &token, &room_a, "in room A").await;
    let message_b = send_room_message(&app, &token, &room_b, "in room B").await;

    // 1. 正常请求（`latest_events` 全在本房）行为不变：200 + `events` 数组。
    let (status, payload) = post_signed_get_missing_events(
        &app,
        key_id,
        &signing_key,
        &room_a,
        &json!({"earliest_events": [], "latest_events": [message_a], "limit": 10}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "同房请求必须成功：{payload}");
    assert!(payload["events"].is_array(), "响应必须带 events 数组：{payload}");

    // 2. 跨房种子：`latest_events` 混入房间 B 的事件 ⇒ 400 `M_BAD_JSON`，不进入 DAG。
    let (status, payload) = post_signed_get_missing_events(
        &app,
        key_id,
        &signing_key,
        &room_a,
        &json!({"earliest_events": [], "latest_events": [message_a, message_b], "limit": 10}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "跨房种子必须被拒绝：{payload}");
    assert_eq!(payload["errcode"].as_str(), Some("M_BAD_JSON"), "必须是 400 M_BAD_JSON（不是 403）：{payload}");

    // 3. 本地不存在的 event_id 同样被拒绝（计划 §1.1 的 COUNT 语义）。
    let unknown = format!("$unknown_{}:localhost", uuid::Uuid::new_v4().simple());
    let (status, payload) = post_signed_get_missing_events(
        &app,
        key_id,
        &signing_key,
        &room_a,
        &json!({"earliest_events": [], "latest_events": [unknown], "limit": 10}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "未知 event_id 必须被拒绝：{payload}");
    assert_eq!(payload["errcode"].as_str(), Some("M_BAD_JSON"), "必须是 400 M_BAD_JSON：{payload}");

    // 4. 校验只覆盖 `latest_events`：跨房 id 放进 `earliest_events`（排除集）不触发拒绝。
    let (status, payload) = post_signed_get_missing_events(
        &app,
        key_id,
        &signing_key,
        &room_a,
        &json!({"earliest_events": [message_b], "latest_events": [message_a], "limit": 10}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "跨房 id 只在 earliest_events 时不应被拒绝：{payload}");
}

/// 发起一个**不带** `X-Matrix` 签名的联邦请求，返回 `(状态码, JSON)`。
async fn send_unsigned_federation_request(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<&Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if body.is_some() {
        builder = builder.header("Content-Type", "application/json");
    }
    let request = builder.body(Body::from(body.map(Value::to_string).unwrap_or_default())).unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// 发起一个**带** `X-Matrix` 签名的联邦请求，返回 `(状态码, JSON)`。
async fn send_signed_federation_request(
    app: &axum::Router,
    method: &str,
    uri: &str,
    key_id: &str,
    signing_key: &ed25519_dalek::SigningKey,
    body: Option<&Value>,
) -> (StatusCode, Value) {
    let request = signed_federation_request(method, uri, "localhost", key_id, signing_key, body);
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 256 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// P1-5：联邦**读**端点（不是只有 `/send_transaction`）必须校验 `X-Matrix` 签名。
///
/// 未签名请求一律 401 `M_UNAUTHORIZED`，且不同端点/不同房间给出**同一个**错误 ——
/// 不会因为"房间不存在"先返回 404 而泄露房间的存在性（签名校验先于业务校验）。
#[tokio::test]
async fn test_federation_endpoints_reject_unsigned_requests() {
    let key_id = "ed25519:test";
    let signing_key_seed = [37u8; 32];
    let signing_key_b64 = STANDARD_NO_PAD.encode(signing_key_seed);

    let (app, _pool) = setup_federation_test_app_with_pool(key_id, &signing_key_b64).await;

    let (token, _user_id) = register_user(&app, "fed_unsigned").await;
    let room_id = create_room(&app, &token, "FED-UNSIGNED room").await;
    let event_id = send_room_message(&app, &token, &room_id, "unsigned probe").await;
    let remote_user = "@remote:localhost".to_string();

    let encoded_room = urlencoding::encode(&room_id);
    let encoded_event = urlencoding::encode(&event_id);
    let encoded_remote = urlencoding::encode(&remote_user);

    let cases: Vec<(&str, String, Option<Value>)> = vec![
        ("GET", format!("/_matrix/federation/v1/make_join/{encoded_room}/{encoded_remote}"), None),
        (
            "PUT",
            format!("/_matrix/federation/v2/send_join/{encoded_room}/{encoded_event}"),
            Some(json!({ "event": {} })),
        ),
        ("GET", format!("/_matrix/federation/v1/state_ids/{encoded_room}?event_id={encoded_event}"), None),
        ("GET", format!("/_matrix/federation/v1/backfill/{encoded_room}?v=10&from={encoded_event}&limit=10"), None),
        ("GET", format!("/_matrix/federation/v1/event/{encoded_event}"), None),
    ];

    for (method, uri, body) in cases {
        let (status, payload) = send_unsigned_federation_request(&app, method, &uri, body.as_ref()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri} 未签名必须 401：{payload}");
        assert_eq!(
            payload["errcode"].as_str(),
            Some("M_UNAUTHORIZED"),
            "{method} {uri} 必须是 401 M_UNAUTHORIZED：{payload}"
        );
    }

    // 头部形状合法但签名不正确：必须 401，不能因为"解析成功"就被当作已认证。
    let request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/federation/v1/state_ids/{encoded_room}"))
        .header("Authorization", "X-Matrix origin=\"localhost\",key=\"ed25519:test\",sig=\"AAAA\"")
        .body(Body::empty())
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "伪造签名必须 401");
    let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024).await.unwrap();
    let payload: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert_eq!(payload["errcode"].as_str(), Some("M_UNAUTHORIZED"), "伪造签名必须是 M_UNAUTHORIZED：{payload}");

    // 房间 ID 不存在时也必须先过签名校验（401 而非 404）。
    let unknown_room_id = format!("!unknown{}:localhost", uuid::Uuid::new_v4().simple());
    let unknown_room = urlencoding::encode(&unknown_room_id);
    let (status, payload) = send_unsigned_federation_request(
        &app,
        "GET",
        &format!("/_matrix/federation/v1/state_ids/{unknown_room}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "未知房间也必须先 401（不泄露存在性）：{payload}");
}

/// P1-5：`/backfill` 的 `limit` 是远端可控输入，必须按 `1..=100` 夹取；
/// `from` 是分页游标，缺失是 400、指向不存在的本地事件是 404（不静默回落到最新事件）。
#[tokio::test]
async fn test_federation_backfill_limit_boundaries_and_cursor_validation() {
    let key_id = "ed25519:test";
    let signing_key_seed = [38u8; 32];
    let signing_key_b64 = STANDARD_NO_PAD.encode(signing_key_seed);
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&signing_key_seed);

    let (app, _pool) = setup_federation_test_app_with_pool(key_id, &signing_key_b64).await;

    let (token, _user_id) = register_user(&app, "fed_backfill").await;
    let room_id = create_room(&app, &token, "FED-BACKFILL room").await;
    let _first = send_room_message(&app, &token, &room_id, "backfill-1").await;
    let _second = send_room_message(&app, &token, &room_id, "backfill-2").await;
    let cursor = send_room_message(&app, &token, &room_id, "backfill-3").await;

    let encoded_room = urlencoding::encode(&room_id);
    let encoded_cursor = urlencoding::encode(&cursor);

    // limit=0 夹到 1：不能退化成"不限量"，也不能 400。
    let (status, payload) = send_signed_federation_request(
        &app,
        "GET",
        &format!("/_matrix/federation/v1/backfill/{encoded_room}?v=10&from={encoded_cursor}&limit=0"),
        key_id,
        &signing_key,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "limit=0 必须被夹取而不是报错：{payload}");
    let pdus = payload["pdus"].as_array().expect("backfill 必须返回 pdus 数组");
    assert_eq!(pdus.len(), 1, "limit=0 必须夹到 1 条：{payload}");
    assert_eq!(payload["origin"].as_str(), Some("localhost"), "响应必须回显 origin：{payload}");

    // limit=1000 夹到 100。
    let (status, payload) = send_signed_federation_request(
        &app,
        "GET",
        &format!("/_matrix/federation/v1/backfill/{encoded_room}?v=10&from={encoded_cursor}&limit=1000"),
        key_id,
        &signing_key,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "limit=1000 必须被夹取：{payload}");
    let pdus = payload["pdus"].as_array().expect("backfill 必须返回 pdus 数组");
    assert!(pdus.len() <= 100, "limit 上限必须是 100：实际 {}", pdus.len());

    // 缺 `from`（分页游标）⇒ 400；`v` 缺失 ⇒ 400。
    let (status, payload) = send_signed_federation_request(
        &app,
        "GET",
        &format!("/_matrix/federation/v1/backfill/{encoded_room}?v=10"),
        key_id,
        &signing_key,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "缺 from 必须 400：{payload}");

    let (status, payload) = send_signed_federation_request(
        &app,
        "GET",
        &format!("/_matrix/federation/v1/backfill/{encoded_room}?from={encoded_cursor}"),
        key_id,
        &signing_key,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "缺 v 必须 400：{payload}");

    // 游标指向本地不存在的事件 ⇒ 404（旧实现会静默回落到最新事件）。
    let unknown_cursor_id = format!("$missing{}:localhost", uuid::Uuid::new_v4().simple());
    let unknown_cursor = urlencoding::encode(&unknown_cursor_id);
    let (status, payload) = send_signed_federation_request(
        &app,
        "GET",
        &format!("/_matrix/federation/v1/backfill/{encoded_room}?v=10&from={unknown_cursor}&limit=10"),
        key_id,
        &signing_key,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "未知游标必须 404：{payload}");
    assert_eq!(payload["errcode"].as_str(), Some("M_NOT_FOUND"), "未知游标必须是 M_NOT_FOUND：{payload}");
}

/// P1-5：`make_join` 的 happy path —— 返回的模板必须自带完整的图字段
/// （`prev_events` / `auth_events` / `depth`），加入方才能签出与本服务器
/// 落库行一致的 PDU；缺任何一项都会让 `send_join` 端的引用哈希校验失败。
#[tokio::test]
async fn test_federation_make_join_returns_a_complete_event_template() {
    let key_id = "ed25519:test";
    let signing_key_seed = [39u8; 32];
    let signing_key_b64 = STANDARD_NO_PAD.encode(signing_key_seed);
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&signing_key_seed);

    let (app, _pool) = setup_federation_test_app_with_pool(key_id, &signing_key_b64).await;

    let (token, _user_id) = register_user(&app, "fed_makejoin").await;
    let room_id = create_room(&app, &token, "FED-MAKEJOIN room").await;
    let remote_user = "@joiner:localhost".to_string();

    let (status, payload) = send_signed_federation_request(
        &app,
        "GET",
        &format!(
            "/_matrix/federation/v1/make_join/{}/{}",
            urlencoding::encode(&room_id),
            urlencoding::encode(&remote_user)
        ),
        key_id,
        &signing_key,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "make_join 必须成功：{payload}");

    assert!(payload["room_version"].is_string(), "必须带 room_version：{payload}");
    let event = &payload["event"];
    assert_eq!(event["type"], "m.room.member", "模板必须是 membership 事件：{event}");
    assert_eq!(event["state_key"], remote_user, "state_key 必须是加入者：{event}");
    assert_eq!(event["content"]["membership"], "join", "membership 必须是 join：{event}");
    assert_eq!(event["room_id"], room_id, "必须带 room_id：{event}");
    assert_eq!(event["sender"], remote_user, "sender 必须是加入者：{event}");
    assert_eq!(event["origin"], "localhost", "origin 必须是本服务器：{event}");

    let prev_events = event["prev_events"].as_array().expect("模板必须带 prev_events");
    assert!(!prev_events.is_empty(), "prev_events 不能为空（否则是 DAG 孤儿）：{event}");
    let auth_events = event["auth_events"].as_array().expect("模板必须带 auth_events");
    assert!(!auth_events.is_empty(), "auth_events 不能为空：{event}");
    let depth = event["depth"].as_i64().expect("模板必须带 depth");
    assert!(depth >= 1, "depth 必须是正整数：{event}");
}
