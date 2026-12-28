//! 客户端访问控制加固场景集成测试：
//! appservice 内部通道豁免、mTLS、应用证明验证服务、吊销/登出的缓存即时失效。

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State as AxumState;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use base64::Engine;
use hyper::Request;
use serde_json::{json, Value};
use tower::ServiceExt;

use synapse_common::config::{AttestationPlatformMode, AttestationVerifierMode, ClientAccessMode};
use synapse_services::client_access::{ClientAccessService, ClientAccessStorage};

use super::api_client_access_support::{now_ms, setup_app_only, sha256_hex, signed_request, unique_nonce, TestInstall};
use super::with_local_connect_info;

fn percent_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn xfcc_header(der: &[u8]) -> String {
    let body = base64::engine::general_purpose::STANDARD.encode(der);
    let pem = format!("-----BEGIN CERTIFICATE-----\n{body}\n-----END CERTIFICATE-----");
    format!("By=spiffe://gateway;Cert=\"{}\"", percent_encode(&pem))
}

#[allow(clippy::too_many_arguments)]
async fn signed_request_with_extra_headers(
    app: &Router,
    install: &TestInstall,
    method: &str,
    uri: &str,
    token_hash: &str,
    body: Option<Value>,
    bearer: Option<&str>,
    origin: Option<&str>,
    include_public_key: bool,
    extras: &[(&str, &str)],
) -> (StatusCode, Value) {
    let nonce = unique_nonce();
    let ts = now_ms();
    let attestation =
        extras.iter().find(|(name, _)| name.eq_ignore_ascii_case("x-tjg-attestation")).map(|(_, value)| *value);
    let headers =
        install.proof_headers_with_attestation(method, uri, token_hash, &nonce, ts, include_public_key, attestation);
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    for (name, value) in extras {
        builder = builder.header(*name, *value);
    }
    if let Some(bearer) = bearer {
        builder = builder.header("Authorization", format!("Bearer {bearer}"));
    }
    if let Some(origin) = origin {
        builder = builder.header("Origin", origin);
    }
    let request = if let Some(body) = body {
        builder.header("Content-Type", "application/json").body(Body::from(body.to_string())).unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let response = app.clone().oneshot(with_local_connect_info(request)).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 2 * 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&bytes)}));
    (status, json)
}

async fn register_user(app: &Router, install: &TestInstall, prefix: &str) -> (String, String, String) {
    let username = format!("{prefix}_{}", rand::random::<u32>());
    let (status, body) = signed_request(
        app,
        install,
        "POST",
        "/_matrix/client/v3/register",
        "anonymous",
        Some(json!({
            "username": username,
            "password": "HardeningTest@123",
            "auth": {"type": "m.login.dummy"},
        })),
        None,
        None,
        true,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    (
        body["user_id"].as_str().expect("user_id").to_string(),
        body["access_token"].as_str().expect("access_token").to_string(),
        body["refresh_token"].as_str().expect("refresh_token").to_string(),
    )
}

#[tokio::test]
async fn app_only_exempts_appservice_internal_paths() {
    let (app, _state) = setup_app_only().await;
    for uri in [
        "/_matrix/client/v3/appservice/user?userid=@alice:example.org",
        "/_matrix/client/v3/appservice/alias?alias=%23room:example.org",
        "/_matrix/client/v1/appservice/fed_proxy",
        "/_matrix/client/v1/user/@alice:example.org/appservice",
        "/_matrix/app/v1/ping",
    ] {
        let request = Request::builder().method("GET").uri(uri).body(Body::empty()).unwrap();
        let response = app.clone().oneshot(with_local_connect_info(request)).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let body: Value =
            serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&bytes)}));
        assert_ne!(
            body["errcode"], "M_CLIENT_PROOF_REQUIRED",
            "appservice path must bypass client proof middleware: {uri} -> {status} {body}"
        );
    }
}

#[tokio::test]
async fn app_only_requires_mtls_certificate_from_trusted_proxy() {
    let (app, _state) = super::setup_fresh_test_app_with_raw_config(|config| {
        config.client_access.mode = ClientAccessMode::AppOnly;
        config.client_access.require_mtls = true;
        config.client_access.mtls_trusted_proxies = vec!["127.0.0.1".to_string()];
        config.client_access.mtls_trust_gateway_chain_validation = true;
    })
    .await;
    let install = TestInstall::new("mtls-basic");
    let (status, body) =
        signed_request(&app, &install, "GET", "/_matrix/client/v3/login", "anonymous", None, None, None, true, None)
            .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_FORBIDDEN");

    let invalid_header = "By=spiffe://gateway;Hash=deadbeef";
    let (status, body) = signed_request_with_extra_headers(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/login",
        "anonymous",
        None,
        None,
        None,
        true,
        &[("x-forwarded-client-cert", invalid_header)],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_FORBIDDEN");

    let header = xfcc_header(b"test-client-cert-der");
    let (status, body) = signed_request_with_extra_headers(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/login",
        "anonymous",
        None,
        None,
        None,
        true,
        &[("x-forwarded-client-cert", header.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["flows"].is_array());
}

#[tokio::test]
async fn app_only_mtls_required_defers_missing_cert_for_mobile_proof_clients() {
    let (app, _state) = super::setup_fresh_test_app_with_raw_config(|config| {
        config.client_access.mode = ClientAccessMode::AppOnly;
        config.client_access.require_mtls = true;
        config.client_access.mtls_trusted_proxies = vec!["127.0.0.1".to_string()];
        config.client_access.mtls_trust_gateway_chain_validation = true;
    })
    .await;
    let install = TestInstall::new("mtls-mobile");

    let (status, body) = signed_request_with_extra_headers(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/login",
        "anonymous",
        None,
        None,
        None,
        true,
        &[("x-tjg-platform", "android")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "android proof without cert should pass: {body}");
    assert!(body["flows"].is_array());

    let (status, body) = signed_request_with_extra_headers(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/login",
        "anonymous",
        None,
        None,
        None,
        true,
        &[("x-tjg-platform", "ios")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "ios proof without cert should pass: {body}");

    let (status, body) = signed_request_with_extra_headers(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/login",
        "anonymous",
        None,
        None,
        None,
        true,
        &[("x-tjg-platform", "macos")],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "desktop without cert must stay rejected: {body}");
    assert_eq!(body["errcode"], "M_CLIENT_FORBIDDEN");

    let invalid_header = "By=spiffe://gateway;Hash=deadbeef";
    let (status, body) = signed_request_with_extra_headers(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/login",
        "anonymous",
        None,
        None,
        None,
        true,
        &[("x-tjg-platform", "android"), ("x-forwarded-client-cert", invalid_header)],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "invalid cert must not be bypassed on mobile: {body}");
    assert_eq!(body["errcode"], "M_CLIENT_FORBIDDEN");

    let request = Request::builder()
        .method("GET")
        .uri("/_matrix/client/v3/login")
        .header("x-tjg-platform", "android")
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(with_local_connect_info(request)).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let body: Value =
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&bytes)}));
    assert_eq!(status, StatusCode::UNAUTHORIZED, "mobile without proof must still fail: {body}");
    assert_eq!(body["errcode"], "M_CLIENT_PROOF_REQUIRED");
}

#[tokio::test]
async fn app_only_mtls_fingerprint_allowlist_is_enforced() {
    let (app, _state) = super::setup_fresh_test_app_with_raw_config(|config| {
        config.client_access.mode = ClientAccessMode::AppOnly;
        config.client_access.require_mtls = true;
        config.client_access.mtls_trusted_proxies = vec!["127.0.0.1/32".to_string()];
        config.client_access.mtls_allowed_cert_sha256 = vec![sha256_hex("allowed-client-cert")];
    })
    .await;
    let install = TestInstall::new("mtls-allowlist");
    let allowed = xfcc_header(b"allowed-client-cert");
    let (status, body) = signed_request_with_extra_headers(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/login",
        "anonymous",
        None,
        None,
        None,
        true,
        &[("x-forwarded-client-cert", allowed.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let denied = xfcc_header(b"other-client-cert");
    let (status, body) = signed_request_with_extra_headers(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/login",
        "anonymous",
        None,
        None,
        None,
        true,
        &[("x-forwarded-client-cert", denied.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_FORBIDDEN");
}

async fn handle_attestation(
    AxumState(seen): AxumState<Arc<Mutex<Vec<Value>>>>,
    headers: axum::http::HeaderMap,
    Json(payload): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let authorized =
        headers.get("authorization").and_then(|value| value.to_str().ok()) == Some("Bearer test-verifier-token");
    if !authorized {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "valid": false })));
    }
    let attestation = payload.get("attestation").and_then(Value::as_str).unwrap_or_default();
    let nonce = payload.get("nonce").and_then(Value::as_str).unwrap_or_default();
    let contract_ok = payload.get("install_id").and_then(Value::as_str).is_some_and(|value| !value.is_empty())
        && payload.get("key_id").and_then(Value::as_str).is_some_and(|value| !value.is_empty())
        && payload.get("challenge").and_then(Value::as_str) == Some(nonce)
        && payload.get("platform").is_some()
        && payload.get("expected_package_name").and_then(Value::as_str) == Some("com.example.tjg");
    seen.lock().expect("verifier state poisoned").push(payload.clone());
    let response = match attestation {
        "good-attestation" if contract_ok => json!({
            "valid": true,
            "nonce": nonce,
            "challenge": nonce,
            "package_name": "com.example.tjg",
        }),
        "integrity-ok" if contract_ok => json!({
            "integrity_ok": true,
            "nonce": nonce,
            "package_name": "com.example.tjg",
        }),
        "stale-nonce" if contract_ok => json!({
            "valid": true,
            "nonce": "other-nonce",
            "package_name": "com.example.tjg",
        }),
        "wrong-package" if contract_ok => json!({
            "valid": true,
            "nonce": nonce,
            "package_name": "com.example.other",
        }),
        "expired" if contract_ok => json!({
            "valid": true,
            "nonce": nonce,
            "package_name": "com.example.tjg",
            "expires_at_ms": 0,
        }),
        _ => json!({ "valid": false }),
    };
    (StatusCode::OK, Json(response))
}

#[tokio::test]
async fn app_only_attestation_verifier_accepts_and_rejects() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind verifier");
    let url = format!("http://{}/verify", listener.local_addr().expect("verifier addr"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let verifier = Router::new().route("/verify", post(handle_attestation)).with_state(seen.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, verifier).await;
    });

    let token_env = format!("SYNAPSE_TEST_ATTESTATION_TOKEN_{}", unique_nonce());
    std::env::set_var(&token_env, "test-verifier-token");
    let token_ref = format!("env:{token_env}");
    let (app, _state) = super::setup_fresh_test_app_with_raw_config(move |config| {
        config.client_access.mode = ClientAccessMode::AppOnly;
        config.client_access.require_attestation = true;
        config.client_access.attestation_verifier_mode = AttestationVerifierMode::Development;
        config.client_access.allow_development_verifier = true;
        config.client_access.attestation_verification_url = Some(url);
        config.client_access.attestation_timeout_seconds = 3;
        config.client_access.attestation_cache_ttl_seconds = 60;
        config.client_access.attestation_expected_package_name = Some("com.example.tjg".to_string());
        config.client_access.attestation_verifier_auth_token = Some(token_ref.as_str().into());
    })
    .await;
    let install = TestInstall::new("attestation");

    let (status, body) =
        signed_request(&app, &install, "GET", "/_matrix/client/v3/login", "anonymous", None, None, None, true, None)
            .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_ATTESTATION_REQUIRED");
    assert!(seen.lock().expect("verifier state").is_empty(), "missing header must not call verifier");

    // 无效 Proof 即使携带合法 attestation 头也必须在验签阶段拒绝，不得调用外部验证服务。
    let nonce = unique_nonce();
    let ts = now_ms();
    let mut builder = Request::builder().method("GET").uri("/_matrix/client/v3/login");
    for (name, value) in install.proof_headers("GET", "/_matrix/client/v3/login", "anonymous", &nonce, ts, true) {
        let value = if name == "X-Tjg-Proof" { "v1.invalid.invalid".to_string() } else { value };
        builder = builder.header(name, value);
    }
    let request = builder.header("x-tjg-attestation", "good-attestation").body(Body::empty()).unwrap();
    let response = app.clone().oneshot(with_local_connect_info(request)).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_PROOF_REQUIRED");
    assert!(seen.lock().expect("verifier state").is_empty(), "invalid proof must not call verifier");

    let (status, body) = signed_request_with_extra_headers(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/login",
        "anonymous",
        None,
        None,
        None,
        true,
        &[("x-tjg-attestation", "bad-attestation")],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_ATTESTATION_REQUIRED");

    let nonce = unique_nonce();
    let ts = now_ms();
    let build_good_request = |nonce: &str, ts: i64| {
        let mut builder = Request::builder().method("GET").uri("/_matrix/client/v3/login");
        for (name, value) in install.proof_headers_with_attestation(
            "GET",
            "/_matrix/client/v3/login",
            "anonymous",
            nonce,
            ts,
            true,
            Some("good-attestation"),
        ) {
            builder = builder.header(name, value);
        }
        builder.header("x-tjg-attestation", "good-attestation").body(Body::empty()).unwrap()
    };
    let response = app.clone().oneshot(with_local_connect_info(build_good_request(&nonce, ts))).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["flows"].is_array());

    // 相同 nonce 重放必须在 attestation 校验前被拒绝，不重复调用外部验证服务。
    let response = app.clone().oneshot(with_local_connect_info(build_good_request(&nonce, ts))).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_PROOF_REPLAY");

    let payloads = seen.lock().expect("verifier state").clone();
    assert_eq!(payloads.len(), 2, "bad and good attestations must both be verified");
    assert_eq!(payloads[0]["attestation"], "bad-attestation");
    assert_eq!(payloads[1]["attestation"], "good-attestation");
    assert_eq!(payloads[1]["install_id"], install.install_id.as_str());
    assert_eq!(payloads[1]["key_id"], install.key_id.as_str());
    assert_eq!(payloads[1]["nonce"], nonce.as_str());
    assert_eq!(payloads[1]["timestamp_ms"], ts);
    assert_eq!(payloads[1]["method"], "GET");
    assert_eq!(payloads[1]["path"], "/_matrix/client/v3/login");

    // 相同 attestation + 新 nonce 必须重新经过验证服务，证明结果不能跨请求 nonce 复用。
    let new_nonce = unique_nonce();
    let response = app.clone().oneshot(with_local_connect_info(build_good_request(&new_nonce, ts))).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    let payloads = seen.lock().expect("verifier state").clone();
    assert_eq!(payloads.len(), 3, "new proof nonce must re-verify attestation");
    assert_eq!(payloads[2]["nonce"], new_nonce.as_str());
    assert_eq!(payloads[2]["challenge"], new_nonce.as_str());
    assert_eq!(payloads[2]["expected_package_name"], "com.example.tjg");

    // 验证服务返回 integrity_ok 也可作为完整性 verdict。
    let (status, body) = signed_request_with_extra_headers(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/login",
        "anonymous",
        None,
        None,
        None,
        true,
        &[("x-tjg-attestation", "integrity-ok"), ("x-tjg-platform", "android")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    for attestation in ["stale-nonce", "wrong-package", "expired"] {
        let (status, body) = signed_request_with_extra_headers(
            &app,
            &install,
            "GET",
            "/_matrix/client/v3/login",
            "anonymous",
            None,
            None,
            None,
            true,
            &[("x-tjg-attestation", attestation)],
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{attestation}: {body}");
        assert_eq!(body["errcode"], "M_CLIENT_ATTESTATION_REQUIRED", "{attestation}: {body}");
    }
    std::env::remove_var(&token_env);
    server.abort();
}

#[tokio::test]
async fn app_only_revocation_and_logout_all_immediately_invalidate_caches() {
    let (app, state) = setup_app_only().await;
    let install = TestInstall::new("cache-revoke");
    let (_user_id, access_token, refresh_token) = register_user(&app, &install, "cache").await;
    let access_hash = sha256_hex(&access_token);
    let refresh_hash = sha256_hex(&refresh_token);
    let binding_key = format!("client:binding:{access_hash}");
    let refresh_binding_key = format!("client:binding:{refresh_hash}");
    let installation_key = format!("client:installation:{}", install.key_id);

    // 预热缓存：一次已认证请求同时写入绑定与安装缓存。
    let (status, body) = signed_request(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/account/whoami",
        &access_hash,
        None,
        Some(&access_token),
        None,
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(state.cache.get_raw_shared(&binding_key).await.is_some(), "binding cache should be warm");
    assert!(state.cache.get_raw_shared(&installation_key).await.is_some(), "installation cache should be warm");

    // 直接调用服务层吊销，验证数据库绑定 + 绑定/安装缓存同步失效（不依赖 TTL）。
    let storage = ClientAccessStorage::new((*state.services.database_pool()).clone());
    let service =
        ClientAccessService::new(storage, state.cache.clone(), state.services.core.config.client_access.clone());
    let revoked = service.revoke_installation(&install.install_id, "integration_test").await.expect("revoke");
    assert!(revoked.is_some());
    assert!(state.cache.get_raw_shared(&binding_key).await.is_none(), "access binding cache must be cleared");
    assert!(state.cache.get_raw_shared(&refresh_binding_key).await.is_none(), "refresh binding cache must be cleared");
    assert!(state.cache.get_raw_shared(&installation_key).await.is_none(), "installation cache must be cleared");

    let (status, body) = signed_request(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/account/whoami",
        &access_hash,
        None,
        Some(&access_token),
        None,
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_REVOKED");

    // logout/all 清空用户全部绑定并立即失效绑定缓存。
    let logout_install = TestInstall::new("cache-logout");
    let (_user_id, logout_access, logout_refresh) = register_user(&app, &logout_install, "logout").await;
    let logout_hash = sha256_hex(&logout_access);
    let logout_refresh_hash = sha256_hex(&logout_refresh);
    let logout_binding_key = format!("client:binding:{logout_hash}");
    let logout_refresh_key = format!("client:binding:{logout_refresh_hash}");
    let (status, body) = signed_request(
        &app,
        &logout_install,
        "GET",
        "/_matrix/client/v3/account/whoami",
        &logout_hash,
        None,
        Some(&logout_access),
        None,
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(state.cache.get_raw_shared(&logout_binding_key).await.is_some());

    let (status, body) = signed_request(
        &app,
        &logout_install,
        "POST",
        "/_matrix/client/v3/logout/all",
        &logout_hash,
        None,
        Some(&logout_access),
        None,
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(state.cache.get_raw_shared(&logout_binding_key).await.is_none(), "logout/all must clear binding cache");
    assert!(
        state.cache.get_raw_shared(&logout_refresh_key).await.is_none(),
        "logout/all must clear refresh binding cache"
    );

    let (status, body) = signed_request(
        &app,
        &logout_install,
        "GET",
        "/_matrix/client/v3/account/whoami",
        &logout_hash,
        None,
        Some(&logout_access),
        None,
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_BINDING_MISMATCH");
}

#[tokio::test]
async fn app_only_attestation_verifier_auth_failure_is_fail_closed() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind verifier");
    let url = format!("http://{}/verify", listener.local_addr().expect("verifier addr"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let verifier = Router::new().route("/verify", post(handle_attestation)).with_state(seen.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, verifier).await;
    });

    // 不配置验证器 Bearer Token：验证服务返回 401，必须 fail-closed 拒绝请求。
    let (app, _state) = super::setup_fresh_test_app_with_raw_config(move |config| {
        config.client_access.mode = ClientAccessMode::AppOnly;
        config.client_access.require_attestation = true;
        config.client_access.attestation_verifier_mode = AttestationVerifierMode::Development;
        config.client_access.allow_development_verifier = true;
        config.client_access.attestation_verification_url = Some(url);
        config.client_access.attestation_timeout_seconds = 3;
    })
    .await;
    let install = TestInstall::new("attestation-auth");
    let (status, body) = signed_request_with_extra_headers(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/login",
        "anonymous",
        None,
        None,
        None,
        true,
        &[("x-tjg-attestation", "good-attestation")],
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_ATTESTATION_UNAVAILABLE");
    assert!(seen.lock().expect("verifier state").is_empty(), "unauthorized verifier must not record payload");
    server.abort();
}

#[tokio::test]
async fn multi_level_mtls_proxy_chain_and_forwarder_identity_are_enforced() {
    let (app, _state) = super::setup_fresh_test_app_with_raw_config(|config| {
        config.client_access.mode = ClientAccessMode::AppOnly;
        config.client_access.require_mtls = true;
        config.client_access.mtls_trusted_proxies = vec!["127.0.0.1".to_string(), "10.0.0.0/8".to_string()];
        config.client_access.mtls_trust_gateway_chain_validation = true;
        config.client_access.mtls_trusted_proxy_hops = 2;
        config.client_access.mtls_allowed_forwarder_identities = vec!["edge-gateway".to_string()];
    })
    .await;
    let install = TestInstall::new("mtls-chain");
    let pem = "-----BEGIN CERTIFICATE-----\nZmFrZS1kZXItY2VydA==\n-----END CERTIFICATE-----";
    let encoded = percent_encode(pem);
    let good_cert = format!("By=\"edge-gateway\";Cert=\"{encoded}\"");
    let wrong_forwarder = format!("By=\"other-gateway\";Cert=\"{encoded}\"");
    let good_chain = "203.0.113.7, 10.1.0.5";
    let untrusted_chain = "203.0.113.7, 192.168.1.5";

    let (status, body) = signed_request_with_extra_headers(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/login",
        "anonymous",
        None,
        None,
        None,
        true,
        &[("x-forwarded-client-cert", good_cert.as_str()), ("x-forwarded-for", good_chain)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = signed_request_with_extra_headers(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/login",
        "anonymous",
        None,
        None,
        None,
        true,
        &[("x-forwarded-client-cert", good_cert.as_str()), ("x-forwarded-for", untrusted_chain)],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_FORBIDDEN");

    let (status, body) = signed_request_with_extra_headers(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/login",
        "anonymous",
        None,
        None,
        None,
        true,
        &[("x-forwarded-client-cert", good_cert.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body) = signed_request_with_extra_headers(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/login",
        "anonymous",
        None,
        None,
        None,
        true,
        &[("x-forwarded-client-cert", wrong_forwarder.as_str()), ("x-forwarded-for", good_chain)],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_FORBIDDEN");
}

#[tokio::test]
async fn app_only_attestation_platform_policy_requires_mobile_but_not_desktop() {
    let (app, _state) = super::setup_fresh_test_app_with_raw_config(|config| {
        config.client_access.mode = ClientAccessMode::AppOnly;
        config.client_access.require_attestation = false;
        config.client_access.attestation_verifier_mode = AttestationVerifierMode::Development;
        config.client_access.allow_development_verifier = true;
        config.client_access.attestation_verification_url =
            Some("http://127.0.0.1:1/client-attestation/verify".to_string());
        config.client_access.attestation_platform_policy = [
            ("android".to_string(), AttestationPlatformMode::Required),
            ("desktop".to_string(), AttestationPlatformMode::Exempt),
        ]
        .into_iter()
        .collect();
    })
    .await;
    let install = TestInstall::new("platform-policy");

    let (status, body) = signed_request_with_extra_headers(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/login",
        "anonymous",
        None,
        None,
        None,
        true,
        &[("x-tjg-platform", "desktop")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = signed_request_with_extra_headers(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/login",
        "anonymous",
        None,
        None,
        None,
        true,
        &[("x-tjg-platform", "android")],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_ATTESTATION_REQUIRED");
}

#[tokio::test]
async fn app_only_require_origin_rejects_missing_header_and_accepts_allowlisted_origin() {
    let (app, _state) = super::setup_fresh_test_app_with_raw_config(|config| {
        config.client_access.mode = ClientAccessMode::AppOnly;
        config.client_access.require_origin = true;
        config.client_access.allowed_client_origins = vec!["https://app.tjg.example".to_string()];
    })
    .await;
    let install = TestInstall::new("require-origin");

    let (status, body) = signed_request_with_extra_headers(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/login",
        "anonymous",
        None,
        None,
        None,
        true,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["errcode"], "M_CLIENT_FORBIDDEN");

    let (status, body) = signed_request_with_extra_headers(
        &app,
        &install,
        "GET",
        "/_matrix/client/v3/login",
        "anonymous",
        None,
        None,
        Some("https://app.tjg.example"),
        true,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}
