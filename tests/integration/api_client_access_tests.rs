//! `client_access` / TJG-Client-Proof v1 的端到端行为测试。

use axum::body::Body;
use axum::http::StatusCode;
use hmac::{Hmac, KeyInit, Mac};
use hyper::Request;
use serde_json::{json, Value};
use sha2::Sha256;
use tower::ServiceExt;

use synapse_common::config::ClientAccessMode;

use super::api_client_access_support::{
    now_ms, setup_app_only, sha256_hex, signed_request, signed_request_at, unique_nonce, TestInstall,
};
use super::with_local_connect_info;

#[tokio::test]
async fn matrix_open_mode_keeps_historical_routes_unchanged() {
    let app = super::setup_fresh_test_app().await;
    let request = Request::builder()
        .method("GET")
        .uri("/_matrix/client/v3/login")
        .header("X-Tjg-Proof-Version", "1")
        .header("X-Tjg-Install-Id", "garbage")
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(with_local_connect_info(request)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    let types: Vec<&str> = body["flows"].as_array().unwrap().iter().filter_map(|flow| flow["type"].as_str()).collect();
    assert_eq!(types, vec!["m.login.password", "m.login.token"]);
}

#[tokio::test]
async fn app_only_full_flow_binds_refreshes_and_revokes_installations() {
    let (app, _state) = setup_app_only().await;

    // 1) 无 Proof 被拒绝。
    let request = Request::builder().method("GET").uri("/_matrix/client/v3/login").body(Body::empty()).unwrap();
    let response = app.clone().oneshot(with_local_connect_info(request)).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["errcode"], "M_CLIENT_PROOF_REQUIRED");

    let alice = TestInstall::new("alice");

    // 2) 未在允许列表的 Origin 被拒绝。
    let (status, body) = signed_request(
        &app,
        &alice,
        "GET",
        "/_matrix/client/v3/login",
        "anonymous",
        None,
        None,
        Some("https://evil.example"),
        true,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_FORBIDDEN");

    // 3) 首次登录发现带公钥签名成功，且 flows 不含已删除的 SSO 流程。
    let (status, body) =
        signed_request(&app, &alice, "GET", "/_matrix/client/v3/login", "anonymous", None, None, None, true, None)
            .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let types: Vec<&str> = body["flows"].as_array().unwrap().iter().filter_map(|flow| flow["type"].as_str()).collect();
    assert_eq!(types, vec!["m.login.password", "m.login.token"]);

    // 3b) app_only 下浏览器 HTML 回退页（登录静态页与 auth fallback）被关闭。
    for fallback_path in ["/_matrix/static/client/login/", "/_matrix/client/v3/auth/m.login.password/fallback/web"] {
        let request = Request::builder().method("GET").uri(fallback_path).body(Body::empty()).unwrap();
        let response = app.clone().oneshot(with_local_connect_info(request)).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{fallback_path}");
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["errcode"], "M_CLIENT_FORBIDDEN", "{fallback_path}");
    }

    // 4) 带公钥注册，服务端绑定设备安装与 token。
    let username = format!("alice_{}", rand::random::<u32>());
    let register_body = json!({
        "username": username,
        "password": "AliceTest@123",
        "auth": {"type": "m.login.dummy"},
    });
    let (status, body) = signed_request(
        &app,
        &alice,
        "POST",
        "/_matrix/client/v3/register",
        "anonymous",
        Some(register_body),
        None,
        None,
        true,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let user_id = body["user_id"].as_str().unwrap().to_string();
    let access_token = body["access_token"].as_str().unwrap().to_string();
    let refresh_token = body["refresh_token"].as_str().unwrap().to_string();

    // 5) 带 token 的绑定请求可用；重放同一 nonce 被拒绝。
    let nonce = unique_nonce();
    let access_hash = sha256_hex(&access_token);
    let (status, body) = signed_request(
        &app,
        &alice,
        "GET",
        "/_matrix/client/v3/account/whoami",
        &access_hash,
        None,
        Some(&access_token),
        None,
        false,
        Some(&nonce),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["user_id"], user_id.as_str());

    let (status, body) = signed_request(
        &app,
        &alice,
        "GET",
        "/_matrix/client/v3/account/whoami",
        &access_hash,
        None,
        Some(&access_token),
        None,
        false,
        Some(&nonce),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_PROOF_REPLAY");

    // 6) 不带公钥的后续登录也走已存安装记录。
    let (status, body) = signed_request(
        &app,
        &alice,
        "POST",
        "/_matrix/client/v3/login",
        "anonymous",
        Some(json!({
            "type": "m.login.password",
            "identifier": {"type": "m.id.user", "user": &username},
            "password": "AliceTest@123",
        })),
        None,
        None,
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // 7) refresh：用 refresh token 哈希作为 token_hash，并重新绑定新 token。
    let refresh_uri = "/_matrix/client/v3/refresh";
    let refresh_hash = sha256_hex(&refresh_token);
    let (status, body) = signed_request(
        &app,
        &alice,
        "POST",
        refresh_uri,
        &refresh_hash,
        Some(json!({"refresh_token": &refresh_token})),
        None,
        None,
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let new_access = body["access_token"].as_str().expect("new access token");
    let (status, body) = signed_request(
        &app,
        &alice,
        "GET",
        "/_matrix/client/v3/account/whoami",
        &sha256_hex(new_access),
        None,
        Some(new_access),
        None,
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // 8) 管理员通过带 Proof 的登录获取 token，列表并吊销 alice 设备。
    let admin = TestInstall::new("admin");
    let (status, nonce_body) = signed_request(
        &app,
        &admin,
        "GET",
        "/_synapse/admin/v1/register/nonce",
        "anonymous",
        None,
        None,
        None,
        true,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{nonce_body}");
    let reg_nonce = nonce_body["nonce"].as_str().unwrap();
    let admin_username = format!("admin_{}", rand::random::<u32>());
    let shared_secret =
        std::env::var("REGISTRATION_SHARED_SECRET").unwrap_or_else(|_| "test_shared_secret".to_string());
    let mut message = Vec::new();
    message.extend(reg_nonce.as_bytes());
    message.push(b'\x00');
    message.extend(admin_username.as_bytes());
    message.push(b'\x00');
    message.extend(b"AdminTest@123\x00admin\x00\x00\x00\x00super_admin");
    let mut mac = Hmac::<Sha256>::new_from_slice(shared_secret.as_bytes()).unwrap();
    mac.update(&message);
    let mac_hex = hex::encode(mac.finalize().into_bytes());
    let (status, body) = signed_request(
        &app,
        &admin,
        "POST",
        "/_synapse/admin/v1/register",
        "anonymous",
        Some(json!({
            "nonce": reg_nonce,
            "username": &admin_username,
            "password": "AdminTest@123",
            "admin": true,
            "user_type": "super_admin",
            "mac": mac_hex,
        })),
        None,
        None,
        true,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = signed_request(
        &app,
        &admin,
        "POST",
        "/_matrix/client/v3/login",
        "anonymous",
        Some(json!({
            "type": "m.login.password",
            "identifier": {"type": "m.id.user", "user": &admin_username},
            "password": "AdminTest@123",
        })),
        None,
        None,
        true,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let admin_token = body["access_token"].as_str().unwrap().to_string();
    let admin_hash = sha256_hex(&admin_token);

    let list_uri = format!("/_synapse/admin/v1/client_installations?user_id={user_id}");
    let (status, body) =
        signed_request(&app, &admin, "GET", &list_uri, &admin_hash, None, Some(&admin_token), None, false, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["client_installations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["install_id"] == alice.install_id.as_str()),
        "{body}"
    );

    let revoke_uri = format!("/_synapse/admin/v1/client_installations/{}", alice.install_id);
    let (status, body) =
        signed_request(&app, &admin, "DELETE", &revoke_uri, &admin_hash, None, Some(&admin_token), None, false, None)
            .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = signed_request(
        &app,
        &alice,
        "GET",
        "/_matrix/client/v3/account/whoami",
        &sha256_hex(new_access),
        None,
        Some(new_access),
        None,
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_REVOKED");
}

#[tokio::test]
async fn audit_mode_allows_without_proof_and_keeps_browser_fallback() {
    let (app, _state) = super::setup_fresh_test_app_with_raw_config(|config| {
        config.client_access.mode = ClientAccessMode::Audit;
    })
    .await;

    // audit 模式：无 Proof 仍按历史行为放行，不绑定设备，浏览器回退页仍可访问。
    for uri in ["/_matrix/client/v3/login", "/_matrix/static/client/login/"] {
        let request = Request::builder().method("GET").uri(uri).body(Body::empty()).unwrap();
        let response = app.clone().oneshot(with_local_connect_info(request)).await.unwrap();
        assert_ne!(response.status(), StatusCode::FORBIDDEN, "{uri}");
    }

    // 畸形 Proof 头在 audit 模式下记录后放行到业务鉴权（无 token -> M_MISSING_TOKEN）。
    let request = Request::builder()
        .method("GET")
        .uri("/_matrix/client/v3/account/whoami")
        .header("X-Tjg-Proof-Version", "1")
        .header("X-Tjg-Install-Id", "garbage")
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(with_local_connect_info(request)).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["errcode"], "M_MISSING_TOKEN");
}

#[tokio::test]
async fn app_only_rejects_stale_wrong_binding_unknown_install_and_non_admin() {
    let (app, _state) = setup_app_only().await;
    let install = TestInstall::new("guards");
    let username = format!("guards_{}", rand::random::<u32>());
    let (status, body) = signed_request(
        &app,
        &install,
        "POST",
        "/_matrix/client/v3/register",
        "anonymous",
        Some(json!({
            "username": &username,
            "password": "GuardsTest@123",
            "auth": {"type": "m.login.dummy"},
        })),
        None,
        None,
        true,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let access_token = body["access_token"].as_str().expect("access token").to_string();
    let access_hash = sha256_hex(&access_token);

    // 过期时间戳（超出允许时钟偏移）被拒绝。
    let (status, body) = signed_request_at(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/account/whoami",
        &access_hash,
        now_ms() - 3_600_000,
        Some(&access_token),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_PROOF_REQUIRED");

    // token_hash 与 Bearer token 不匹配被拒绝。
    let (status, body) = signed_request(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/account/whoami",
        &sha256_hex("not-the-access-token"),
        None,
        Some(&access_token),
        None,
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_BINDING_MISMATCH");

    // 未登记的安装（省略公钥且 key_id 未知）首次匿名入口被拒绝。
    let ghost = TestInstall::new("ghost");
    let (status, body) =
        signed_request(&app, &ghost, "GET", "/_matrix/client/v3/login", "anonymous", None, None, None, false, None)
            .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_PROOF_REQUIRED");

    // 普通用户调用管理员安装管理接口被拒绝。
    let (status, body) = signed_request(
        &app,
        &install,
        "GET",
        "/_synapse/admin/v1/client_installations?user_id=@none:example.org",
        &access_hash,
        None,
        Some(&access_token),
        None,
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["errcode"], "M_FORBIDDEN");

    // 未知的 refresh token 哈希被拒绝。
    let (status, body) = signed_request(
        &app,
        &install,
        "POST",
        "/_matrix/client/v3/refresh",
        &sha256_hex("unknown-refresh-token"),
        Some(json!({"refresh_token": "unknown-refresh-token"})),
        None,
        None,
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_BINDING_MISMATCH");
}

#[tokio::test]
async fn same_install_supports_two_accounts_and_logout_isolates_bindings() {
    let (app, _state) = setup_app_only().await;
    let install = TestInstall::new("shared-device");

    let register_body = |username: &str| {
        json!({
            "username": username,
            "password": "SharedDevice@123",
            "auth": {"type": "m.login.dummy"},
        })
    };

    let alice_username = format!("shared_alice_{}", rand::random::<u32>());
    let (status, alice_body) = signed_request(
        &app,
        &install,
        "POST",
        "/_matrix/client/v3/register",
        "anonymous",
        Some(register_body(&alice_username)),
        None,
        None,
        true,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{alice_body}");
    let alice_user = alice_body["user_id"].as_str().unwrap().to_string();
    let alice_token = alice_body["access_token"].as_str().unwrap().to_string();

    let bob_username = format!("shared_bob_{}", rand::random::<u32>());
    let (status, bob_body) = signed_request(
        &app,
        &install,
        "POST",
        "/_matrix/client/v3/register",
        "anonymous",
        Some(register_body(&bob_username)),
        None,
        None,
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{bob_body}");
    let bob_user = bob_body["user_id"].as_str().unwrap().to_string();
    let bob_token = bob_body["access_token"].as_str().unwrap().to_string();
    assert_ne!(alice_user, bob_user);

    // 同一安装上的两个账号都可以通过绑定校验。
    for (token, expected_user) in [(&alice_token, &alice_user), (&bob_token, &bob_user)] {
        let (status, body) = signed_request(
            &app,
            &install,
            "GET",
            "/_matrix/client/v3/account/whoami",
            &sha256_hex(token),
            None,
            Some(token),
            None,
            false,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["user_id"], expected_user.as_str());
    }

    // 账号 A 登出只清理 A 的绑定，同设备上的账号 B 不受影响。
    let (status, body) = signed_request(
        &app,
        &install,
        "POST",
        "/_matrix/client/v3/logout",
        &sha256_hex(&alice_token),
        None,
        Some(&alice_token),
        None,
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = signed_request(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/account/whoami",
        &sha256_hex(&alice_token),
        None,
        Some(&alice_token),
        None,
        false,
        None,
    )
    .await;
    assert_ne!(status, StatusCode::OK, "logged-out account token must be rejected: {body}");

    let (status, body) = signed_request(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/account/whoami",
        &sha256_hex(&bob_token),
        None,
        Some(&bob_token),
        None,
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["user_id"], bob_user.as_str());
}
