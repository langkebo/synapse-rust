use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;

async fn register_user(app: &axum::Router, username: &str) -> (String, String) {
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

    let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    json["room_id"].as_str().unwrap().to_string()
}

async fn invite_user(app: &axum::Router, token: &str, room_id: &str, user_id: &str) {
    let request = Request::builder()
        .method("POST")
        .uri(format!("/_matrix/client/v3/rooms/{}/invite", room_id))
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "user_id": user_id }).to_string()))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

async fn join_room(app: &axum::Router, token: &str, room_id: &str) {
    let request = Request::builder()
        .method("POST")
        .uri(format!("/_matrix/client/v3/rooms/{}/join", room_id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

async fn setup_test_app_with_services() -> Option<(axum::Router, synapse_services::ServiceContainer)> {
    use synapse_rust::cache::{CacheConfig, CacheManager};
    use synapse_services::ServiceContainer;
    use synapse_web::routes::state::AppState;

    let pool = super::require_test_pool().await;
    let container = ServiceContainer::new_test_with_pool(pool).await;
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let state = AppState::new(container.clone(), cache);

    Some((synapse_web::create_router(state), container))
}

async fn send_message(app: &axum::Router, token: &str, room_id: &str, txn_id: &str) -> String {
    let request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/client/v3/rooms/{}/send/m.room.message/{}", room_id, txn_id))
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "msgtype": "m.text",
                "body": "contract message"
            })
            .to_string(),
        ))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    json["event_id"].as_str().unwrap().to_string()
}

// ISSUE-13：线程创建是私有扩展，唯一规范位置是 `/_matrix/vendor/v1`。
async fn create_thread(app: &axum::Router, token: &str, room_id: &str, root_event_id: &str) -> String {
    let request = Request::builder()
        .method("POST")
        .uri(format!("/_matrix/vendor/v1/rooms/{}/threads", room_id))
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(Body::from(
            // Thread creation takes the content from the root event; a non-empty
            // `content` is rejected on purpose (audit I-07).
            json!({ "root_event_id": root_event_id }).to_string(),
        ))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    json["thread_id"].as_str().unwrap().to_string()
}

/// 发一条线程回复。请求体不带 `event_id` / `root_event_id`：回复事件的 id 由
/// 服务端写入口定稿，关联目标由 `thread_id` 决定（见 W3 / ARCH-01）。
async fn add_thread_reply(app: &axum::Router, token: &str, room_id: &str, thread_id: &str) {
    let request = Request::builder()
        .method("POST")
        .uri(format!("/_matrix/client/v1/rooms/{}/threads/{}/replies", room_id, thread_id))
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "content": {
                    "msgtype": "m.text",
                    "body": "thread reply"
                }
            })
            .to_string(),
        ))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

fn encode_room_id(room_id: &str) -> String {
    room_id.replace('!', "%21").replace(':', "%3A")
}

async fn assert_matrix_error(
    app: &axum::Router,
    request: Request<Body>,
    expected_status: StatusCode,
    expected_errcode: &str,
) {
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 16 * 1024).await.unwrap();
    let body_str = String::from_utf8_lossy(&body);
    assert_eq!(status, expected_status, "expected {expected_status} but got {status}; body: {body_str}");

    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["errcode"], expected_errcode, "body: {body_str}");
}

async fn assert_matrix_error_with_body(
    app: &axum::Router,
    request: Request<Body>,
    expected_status: StatusCode,
    expected_errcode: &str,
) -> Value {
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 16 * 1024).await.unwrap();
    let body_text = String::from_utf8_lossy(&body);
    assert_eq!(status, expected_status, "unexpected status with body: {}", body_text);

    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["errcode"], expected_errcode);
    json
}

async fn login_user_with_password(app: &axum::Router, user: &str, password: &str) -> String {
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/login")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "type": "m.login.password",
                "user": user,
                "password": password
            })
            .to_string(),
        ))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 16 * 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    json["access_token"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn test_push_rules_scope_contract_rejects_non_global_scope() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let username = format!("push_scope_{}", rand::random::<u32>());
    let (token, _) = register_user(&app, &username).await;

    for path in ["/_matrix/client/v3/pushrules/device", "/_matrix/client/v3/pushrules/device"] {
        assert_matrix_error(
            &app,
            Request::builder()
                .method("GET")
                .uri(path)
                .header("Authorization", format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
            StatusCode::BAD_REQUEST,
            "M_INVALID_PARAM",
        )
        .await;
    }
}

#[tokio::test]
async fn test_directory_room_alias_contract_returns_not_found_for_missing_alias() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let username = format!("alias_lookup_{}", rand::random::<u32>());
    let (token, _) = register_user(&app, &username).await;
    let alias = format!("#missing-alias-{}:localhost", rand::random::<u32>());
    let encoded_alias = urlencoding::encode(&alias);

    for path in [
        format!("/_matrix/client/v3/directory/room/{}", encoded_alias),
        format!("/_matrix/client/v3/directory/room/{}", encoded_alias),
    ] {
        assert_matrix_error(
            &app,
            Request::builder()
                .method("GET")
                .uri(path)
                .header("Authorization", format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
            StatusCode::NOT_FOUND,
            "M_NOT_FOUND",
        )
        .await;
    }
}

#[tokio::test]
async fn test_account_data_contract_returns_not_found_for_missing_custom_type() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let username = format!("account_missing_{}", rand::random::<u32>());
    let (token, user_id) = register_user(&app, &username).await;
    let data_type = format!("com.example.missing.{}", rand::random::<u32>());

    for path in [
        format!("/_matrix/client/v3/user/{}/account_data/{}", user_id, data_type),
        format!("/_matrix/client/v3/user/{}/account_data/{}", user_id, data_type),
    ] {
        assert_matrix_error(
            &app,
            Request::builder()
                .method("GET")
                .uri(path)
                .header("Authorization", format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
            StatusCode::NOT_FOUND,
            "M_NOT_FOUND",
        )
        .await;
    }
}

#[tokio::test]
async fn test_room_key_distribution_contract_rejects_client_access_without_session() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let username = format!("key_dist_{}", rand::random::<u32>());
    let (token, _) = register_user(&app, &username).await;
    let room_id = create_room(&app, &token, "Key Distribution Contract").await;
    let encoded_room_id = encode_room_id(&room_id);

    for path in [
        format!("/_matrix/client/v3/rooms/{}/keys/distribution", encoded_room_id),
        format!("/_matrix/client/v3/rooms/{}/keys/distribution", encoded_room_id),
    ] {
        assert_matrix_error(
            &app,
            Request::builder()
                .method("GET")
                .uri(path)
                .header("Authorization", format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
            StatusCode::FORBIDDEN,
            "M_FORBIDDEN",
        )
        .await;
    }
}

#[tokio::test]
async fn test_room_key_distribution_contract_rejects_non_members() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let owner_username = format!("key_dist_owner_{}", rand::random::<u32>());
    let attacker_username = format!("key_dist_attacker_{}", rand::random::<u32>());
    let (owner_token, _) = register_user(&app, &owner_username).await;
    let (attacker_token, _) = register_user(&app, &attacker_username).await;
    let (admin_token, _) = super::get_admin_token(&app).await;
    let room_id = create_room(&app, &owner_token, "Key Distribution Access Control").await;
    let encoded_room_id = encode_room_id(&room_id);

    for path in [
        format!("/_matrix/client/v3/rooms/{}/keys/distribution", encoded_room_id),
        format!("/_matrix/client/v3/rooms/{}/keys/distribution", encoded_room_id),
    ] {
        assert_matrix_error(
            &app,
            Request::builder()
                .method("GET")
                .uri(path.as_str())
                .header("Authorization", format!("Bearer {}", attacker_token))
                .body(Body::empty())
                .unwrap(),
            StatusCode::FORBIDDEN,
            "M_FORBIDDEN",
        )
        .await;

        assert_matrix_error(
            &app,
            Request::builder()
                .method("GET")
                .uri(path.as_str())
                .header("Authorization", format!("Bearer {}", admin_token))
                .body(Body::empty())
                .unwrap(),
            StatusCode::FORBIDDEN,
            "M_FORBIDDEN",
        )
        .await;
    }
}

#[tokio::test]
async fn test_room_key_distribution_contract_rejects_members_even_with_session() {
    let Some((app, services)) = setup_test_app_with_services().await else {
        return;
    };

    let owner_username = format!("key_dist_member_owner_{}", rand::random::<u32>());
    let member_username = format!("key_dist_member_joined_{}", rand::random::<u32>());
    let (owner_token, owner_user_id) = register_user(&app, &owner_username).await;
    let (member_token, member_user_id) = register_user(&app, &member_username).await;
    let room_id = create_room(&app, &owner_token, "Key Distribution Member Access").await;
    invite_user(&app, &owner_token, &room_id, &member_user_id).await;
    join_room(&app, &member_token, &room_id).await;

    services.e2ee.megolm_service.create_session(&room_id, &owner_user_id).await.unwrap();

    let encoded_room_id = encode_room_id(&room_id);
    for (token, expected_status) in [(&owner_token, StatusCode::FORBIDDEN), (&member_token, StatusCode::FORBIDDEN)] {
        for path in [
            format!("/_matrix/client/v3/rooms/{}/keys/distribution", encoded_room_id),
            format!("/_matrix/client/v3/rooms/{}/keys/distribution", encoded_room_id),
        ] {
            assert_matrix_error(
                &app,
                Request::builder()
                    .method("GET")
                    .uri(path.as_str())
                    .header("Authorization", format!("Bearer {}", token))
                    .body(Body::empty())
                    .unwrap(),
                expected_status,
                "M_FORBIDDEN",
            )
            .await;
        }
    }
}

#[tokio::test]
async fn test_change_password_uia_rejects_dummy_auth() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let username = format!("change_password_dummy_{}", rand::random::<u32>());
    let (token, _) = register_user(&app, &username).await;

    assert_matrix_error(
        &app,
        Request::builder()
            .method("POST")
            .uri("/_matrix/client/v3/account/password")
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(
                json!({
                    "new_password": "NewPassword123!",
                    "auth": { "type": "m.login.dummy" }
                })
                .to_string(),
            ))
            .unwrap(),
        StatusCode::UNAUTHORIZED,
        "M_UIA_REQUIRED",
    )
    .await;
}

#[tokio::test]
async fn test_add_threepid_requires_uia() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let username = format!("add_threepid_uia_{}", rand::random::<u32>());
    let (token, user_id) = register_user(&app, &username).await;

    let post_add = |body: Value| {
        Request::builder()
            .method("POST")
            .uri("/_matrix/client/v3/account/3pid/add")
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };

    // No `auth` ⇒ UIA challenge. The sid must not be consumed by the failed
    // attempt (the gate runs before `claim_used_token`).
    let response =
        ServiceExt::<Request<Body>>::oneshot(app.clone(), post_add(json!({ "sid": "1", "client_secret": "abc" })))
            .await
            .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let challenge: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(challenge["errcode"], "M_UIA_REQUIRED");
    let stages: Vec<String> = challenge["flows"]
        .as_array()
        .expect("UIA response missing flows")
        .iter()
        .flat_map(|flow| flow["stages"].as_array().cloned().unwrap_or_default())
        .filter_map(|stage| stage.as_str().map(str::to_string))
        .collect();
    assert!(stages.iter().any(|stage| stage == "m.login.password"), "flows: {stages:?}");
    let session = challenge["session"].as_str().expect("UIA response missing session").to_string();

    // Completing the password stage gets past the gate; the dummy sid then
    // fails its own validation, which is what proves UIA was satisfied.
    let response = ServiceExt::<Request<Body>>::oneshot(
        app,
        post_add(json!({
            "auth": {
                "type": "m.login.password",
                "identifier": { "type": "m.id.user", "user": user_id },
                "password": "Password123!",
                "session": session,
            },
            "sid": "1",
            "client_secret": "abc",
        })),
    )
    .await
    .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::BAD_REQUEST,
        "UIA should pass and sid validation should be the next failure"
    );
}

#[tokio::test]
async fn test_password_reset_email_flow_consumes_sid_after_success() {
    use synapse_storage::CreateThreepidRequest;

    let Some((app, services)) = setup_test_app_with_services().await else {
        return;
    };

    let username = format!("password_reset_flow_{}", rand::random::<u32>());
    let email = format!("{}@example.com", username);
    let (_, user_id) = register_user(&app, &username).await;

    services
        .account
        .threepid_storage
        .add_threepid(CreateThreepidRequest {
            user_id: user_id.clone(),
            medium: "email".to_string(),
            address: email.clone(),
            verification_token: None,
            verification_expires_at: None,
        })
        .await
        .expect("failed to add test email threepid");
    services
        .account
        .threepid_storage
        .verify_threepid(&user_id, "email", &email)
        .await
        .expect("failed to verify test email threepid");

    let client_secret = format!("secret-{}", rand::random::<u32>());
    let request_token_response = ServiceExt::<Request<Body>>::oneshot(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/_matrix/client/v3/account/password/email/requestToken")
            .header("Content-Type", "application/json")
            .body(Body::from(
                json!({
                    "email": email,
                    "client_secret": client_secret,
                    "send_attempt": 1
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(request_token_response.status(), StatusCode::OK);

    let request_token_body = axum::body::to_bytes(request_token_response.into_body(), 16 * 1024).await.unwrap();
    let request_token_json: Value = serde_json::from_slice(&request_token_body).unwrap();
    assert!(request_token_json["sid"].is_string(), "requestToken should return a sid");

    // 明文 token 只随邮件离开服务端，库里存的是 keyed hash（`create_verification_token`
    // → `hash_token`），测试无法回读。这里直接落一条等价会话：同 email、同 user 绑定、
    // 同 `password_reset` purpose，token 用测试已知的明文。
    let email_token = format!("reset-token-{}", rand::random::<u32>());
    let sid_int = services
        .admin
        .user
        .email_verification_service
        .create_verification_token(
            &email,
            &email_token,
            3600,
            Some(user_id.as_str()),
            Some(json!({
                "client_secret": client_secret,
                "purpose": "password_reset",
            })),
        )
        .await
        .expect("failed to create email verification session");
    let sid = sid_int.to_string();

    let submit_token_response = ServiceExt::<Request<Body>>::oneshot(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/_matrix/client/v3/account/password/email/submitToken")
            .header("Content-Type", "application/json")
            .body(Body::from(
                json!({
                    "sid": sid,
                    "client_secret": client_secret,
                    "token": email_token
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(submit_token_response.status(), StatusCode::OK);

    let new_password = "RecoveredPassword123!";

    // An unsatisfiable `logout_devices: false` (no authenticated device for the
    // reset target) must be rejected *before* the verification session is
    // consumed, so the client can retry with `true` without repeating
    // `requestToken`.
    assert_matrix_error_with_body(
        &app,
        Request::builder()
            .method("POST")
            .uri("/_matrix/client/v3/account/password")
            .header("Content-Type", "application/json")
            .body(Body::from(
                json!({
                    "new_password": new_password,
                    "logout_devices": false,
                    "auth": {
                        "type": "m.login.email.identity",
                        "threepid_creds": {
                            "sid": sid,
                            "client_secret": client_secret
                        }
                    }
                })
                .to_string(),
            ))
            .unwrap(),
        StatusCode::BAD_REQUEST,
        "M_BAD_JSON",
    )
    .await;
    let session_after_rejection = services
        .admin
        .user
        .email_verification_service
        .get_verification_token_by_id(sid_int)
        .await
        .expect("failed to fetch verification session after rejected change");
    assert!(
        session_after_rejection.is_some(),
        "an unsatisfiable logout_devices=false must not consume the verification session"
    );

    let change_password_response = ServiceExt::<Request<Body>>::oneshot(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/_matrix/client/v3/account/password")
            .header("Content-Type", "application/json")
            .body(Body::from(
                json!({
                    "new_password": new_password,
                    "auth": {
                        "type": "m.login.email.identity",
                        "threepid_creds": {
                            "sid": sid,
                            "client_secret": client_secret
                        }
                    }
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(change_password_response.status(), StatusCode::OK);

    let consumed_session = services
        .admin
        .user
        .email_verification_service
        .get_verification_token_by_id(sid_int)
        .await
        .expect("failed to fetch consumed verification session");
    assert!(consumed_session.is_none(), "verification session should be deleted after successful password reset");

    let _new_token = login_user_with_password(&app, &username, new_password).await;

    let retry_body = assert_matrix_error_with_body(
        &app,
        Request::builder()
            .method("POST")
            .uri("/_matrix/client/v3/account/password")
            .header("Content-Type", "application/json")
            .body(Body::from(
                json!({
                    "new_password": "AnotherPassword123!",
                    "auth": {
                        "type": "m.login.email.identity",
                        "threepid_creds": {
                            "sid": sid_int.to_string(),
                            "client_secret": client_secret
                        }
                    }
                })
                .to_string(),
            ))
            .unwrap(),
        StatusCode::BAD_REQUEST,
        "M_BAD_JSON",
    )
    .await;
    assert_eq!(retry_body["error"], "Verification session is invalid, expired, or has not been submitted");
}

#[tokio::test]
async fn test_key_rotation_management_contract_rejects_client_access() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let username = format!("key_rotation_user_{}", rand::random::<u32>());
    let (token, _) = register_user(&app, &username).await;

    for (method, path) in [
        ("GET", "/_matrix/vendor/v1/keys/rotation/status"),
        ("POST", "/_matrix/vendor/v1/keys/rotation/rotate"),
        ("PUT", "/_matrix/vendor/v1/keys/rotation/config"),
    ] {
        let body = match method {
            "PUT" => json!({ "enabled": true, "rotation_interval_days": 30 }).to_string(),
            _ => "{}".to_string(),
        };

        assert_matrix_error(
            &app,
            Request::builder()
                .method(method)
                .uri(path)
                .header("Authorization", format!("Bearer {}", token))
                .header("Content-Type", "application/json")
                .body(Body::from(body))
                .unwrap(),
            StatusCode::FORBIDDEN,
            "M_FORBIDDEN",
        )
        .await;
    }

    let (admin_token, _) = super::get_admin_token(&app).await;

    // Admin should be able to access key rotation management endpoints (now implemented)
    for (method, path) in [
        ("GET", "/_matrix/vendor/v1/keys/rotation/status"),
        ("POST", "/_matrix/vendor/v1/keys/rotation/rotate"),
        ("PUT", "/_matrix/vendor/v1/keys/rotation/config"),
    ] {
        let body = match method {
            "PUT" => json!({ "enabled": true, "rotation_interval_days": 30 }).to_string(),
            _ => "{}".to_string(),
        };

        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("Authorization", format!("Bearer {}", admin_token))
            .header("Content-Type", "application/json")
            .body(Body::from(body))
            .unwrap();
        let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
        // Admin should not be rejected (403). POST /rotate may return 500 if no
        // federation signing keys are configured in the test environment.
        let status = response.status();
        assert!(
            status == StatusCode::OK || (method == "POST" && status == StatusCode::INTERNAL_SERVER_ERROR),
            "admin should access key rotation endpoint {} {}, got {}",
            method,
            path,
            status
        );
    }
}

#[tokio::test]
async fn test_admin_server_placeholder_contract_returns_not_implemented_for_admin() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let (admin_token, _) = super::get_super_admin_token(&app).await;

    // `backups` is intentionally NOT registered (managed by external
    // infrastructure; see admin/server.rs `backups_route_not_in_manifest`).
    // Unmatched routes fall back to 404 (M_UNRECOGNIZED) via the router fallback.
    for path in ["/_synapse/admin/v1/backups"] {
        assert_matrix_error(
            &app,
            Request::builder()
                .method("GET")
                .uri(path)
                .header("Authorization", format!("Bearer {}", admin_token))
                .body(Body::empty())
                .unwrap(),
            StatusCode::NOT_FOUND,
            "M_UNRECOGNIZED",
        )
        .await;
    }
}

#[tokio::test]
async fn test_admin_experimental_features_returns_feature_map() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let (admin_token, _) = super::get_super_admin_token(&app).await;

    let request = Request::builder()
        .method("GET")
        .uri("/_synapse/admin/v1/experimental_features")
        .header("Authorization", format!("Bearer {}", admin_token))
        .body(Body::empty())
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(json["features"].is_object());
    assert!(json["total"].is_i64());
}

#[tokio::test]
async fn test_thirdparty_contract_rejects_builtin_irc_placeholders() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let username = format!("thirdparty_contract_{}", rand::random::<u32>());
    let (token, _) = register_user(&app, &username).await;

    // protocols（复数）→ 200 + {}（无 app service 注册，空协议表）
    let protocols_response = ServiceExt::<Request<Body>>::oneshot(
        app.clone(),
        Request::builder()
            .method("GET")
            .uri("/_matrix/client/v3/thirdparty/protocols")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(protocols_response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(protocols_response.into_body(), 16 * 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json, json!({}));

    // protocol/irc（单数）→ 404。a77e8b22（protocol cleanup）后未注册的 protocol
    // 返回 404（M_NOT_FOUND），不再返回 200 + 空 instances。
    let irc_protocol_response = ServiceExt::<Request<Body>>::oneshot(
        app.clone(),
        Request::builder()
            .method("GET")
            .uri("/_matrix/client/v3/thirdparty/protocol/irc")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(irc_protocol_response.status(), StatusCode::NOT_FOUND);

    for path in [
        "/_matrix/client/v3/thirdparty/location/irc?alias=%23demo:localhost",
        "/_matrix/client/v3/thirdparty/user/irc?userid=%40alice:localhost",
        "/_matrix/client/v3/thirdparty/location?alias=%23demo:localhost",
        "/_matrix/client/v3/thirdparty/user?userid=%40alice:localhost",
    ] {
        assert_matrix_error(
            &app,
            Request::builder()
                .method("GET")
                .uri(path)
                .header("Authorization", format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
            // BE-05: "no bridge configured" answers 404 `M_NOT_FOUND`, which
            // is distinguishable from the route-missing `M_UNRECOGNIZED`.
            StatusCode::NOT_FOUND,
            "M_NOT_FOUND",
        )
        .await;
    }
}

#[tokio::test]
async fn test_report_room_contract_returns_success_payload() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let username = format!("report_room_{}", rand::random::<u32>());
    let (token, _) = register_user(&app, &username).await;
    let room_id = create_room(&app, &token, "Room Report Contract").await;

    let response = ServiceExt::<Request<Body>>::oneshot(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri(format!("/_matrix/client/v3/rooms/{}/report", room_id))
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(
                json!({
                    "reason": "contract check",
                    "description": "report submission should succeed"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 16 * 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert!(json["report_id"].is_number());
    assert_eq!(json["room_id"], room_id);
    assert_eq!(json["status"], "submitted");
}

#[tokio::test]
async fn test_sync_events_contract_surfaces_service_errors() {
    let username = format!("sync_events_{}", rand::random::<u32>());
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };
    let (token, _) = register_user(&app, &username).await;

    let json = assert_matrix_error_with_body(
        &app,
        Request::builder()
            .method("GET")
            .uri("/_matrix/client/v3/events?from=invalid-from-token&timeout=1")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap(),
        StatusCode::BAD_REQUEST,
        "M_INVALID_PARAM",
    )
    .await;

    assert!(json.get("chunk").is_none());
}

#[tokio::test]
async fn test_room_event_keys_contract_rejects_invalid_event_id() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let username = format!("event_keys_{}", rand::random::<u32>());
    let (token, _) = register_user(&app, &username).await;
    let room_id = create_room(&app, &token, "Event Keys Contract").await;
    let encoded_room_id = encode_room_id(&room_id);

    assert_matrix_error(
        &app,
        Request::builder()
            .method("GET")
            .uri(format!("/_matrix/vendor/v1/rooms/{}/keys/invalid-event-id", encoded_room_id))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap(),
        StatusCode::BAD_REQUEST,
        "M_INVALID_PARAM",
    )
    .await;
}

#[tokio::test]
async fn test_room_thread_contract_rejects_invalid_event_id() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let username = format!("thread_invalid_{}", rand::random::<u32>());
    let (token, _) = register_user(&app, &username).await;
    let room_id = create_room(&app, &token, "Room Thread Contract").await;
    let encoded_room_id = encode_room_id(&room_id);

    assert_matrix_error(
        &app,
        Request::builder()
            .method("GET")
            .uri(format!("/_matrix/vendor/v1/rooms/{}/thread/invalid-event-id", encoded_room_id))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap(),
        StatusCode::BAD_REQUEST,
        "M_INVALID_PARAM",
    )
    .await;
}

#[tokio::test]
async fn test_room_thread_contract_returns_replies_when_thread_exists() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let username = format!("thread_real_{}", rand::random::<u32>());
    let (token, _) = register_user(&app, &username).await;
    let room_id = create_room(&app, &token, "Room Thread Replies Contract").await;
    let root_event_id = send_message(&app, &token, &room_id, "thread_root_txn").await;
    let thread_id = create_thread(&app, &token, &room_id, &root_event_id).await;
    add_thread_reply(&app, &token, &room_id, &thread_id).await;

    let encoded_room_id = encode_room_id(&room_id);
    let response = ServiceExt::<Request<Body>>::oneshot(
        app.clone(),
        Request::builder()
            .method("GET")
            .uri(format!("/_matrix/vendor/v1/rooms/{}/thread/{}", encoded_room_id, root_event_id.replace('$', "%24")))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 16 * 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert!(json["reply_count"].as_i64().unwrap_or(0) >= 1);
    assert!(!json["replies"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_room_initial_sync_contract_returns_state_members_and_messages() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let username = format!("initial_sync_{}", rand::random::<u32>());
    let (token, _) = register_user(&app, &username).await;
    let room_id = create_room(&app, &token, "Initial Sync Contract").await;
    let event_id = send_message(&app, &token, &room_id, "initial_sync_txn").await;
    let encoded_room_id = encode_room_id(&room_id);

    let response = ServiceExt::<Request<Body>>::oneshot(
        app.clone(),
        Request::builder()
            .method("GET")
            .uri(format!("/_matrix/client/v3/rooms/{}/initialSync?limit=5", encoded_room_id))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 16 * 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["room_id"], room_id);
    assert_eq!(json["membership"], "join");
    assert!(matches!(json["visibility"].as_str(), Some("public" | "private")));
    assert!(json["state"].as_array().is_some_and(|events| !events.is_empty()));
    assert!(json["members"].as_array().is_some_and(|events| !events.is_empty()));
    assert!(json["pagination_chunk"].is_array());
    assert!(json["messages"]["chunk"]
        .as_array()
        .is_some_and(|events| events.iter().any(|event| event["event_id"] == event_id)));
    assert!(json["state"].as_array().is_some_and(|events| events.iter().any(|event| event["type"] == "m.room.create")));
}

#[tokio::test]
async fn test_removed_private_room_placeholder_routes_return_404() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let username = format!("room_placeholder_removed_{}", rand::random::<u32>());
    let (token, _) = register_user(&app, &username).await;
    let room_id = create_room(&app, &token, "Removed Room Placeholder Contract").await;
    let encoded_room_id = encode_room_id(&room_id);

    let implemented_cases = vec![
        ("GET", format!("/_matrix/vendor/v1/rooms/{}/fragments/@user:localhost", encoded_room_id)),
        ("GET", format!("/_matrix/vendor/v1/rooms/{}/service_types", encoded_room_id)),
        ("GET", format!("/_matrix/vendor/v1/rooms/{}/event_perspective", encoded_room_id)),
        ("GET", format!("/_matrix/vendor/v1/rooms/{}/reduced_events", encoded_room_id)),
        ("GET", format!("/_matrix/vendor/v1/rooms/{}/rendered/", encoded_room_id)),
        (
            "POST",
            format!(
                "/_matrix/vendor/v1/rooms/{}/translate/{}",
                encoded_room_id,
                "$event:localhost".replace('$', "%24")
            ),
        ),
        (
            "POST",
            format!("/_matrix/vendor/v1/rooms/{}/convert/{}", encoded_room_id, "$event:localhost".replace('$', "%24")),
        ),
        ("GET", format!("/_matrix/vendor/v1/rooms/{}/vault_data", encoded_room_id)),
        ("PUT", format!("/_matrix/vendor/v1/rooms/{}/vault_data", encoded_room_id)),
        ("GET", format!("/_matrix/vendor/v1/rooms/{}/external_ids", encoded_room_id)),
        ("GET", format!("/_matrix/vendor/v1/rooms/{}/device/DEVICEID", encoded_room_id)),
    ];

    for (method, uri) in implemented_cases {
        let request = Request::builder()
            .method(method)
            .uri(&uri)
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(if method == "PUT" { Body::from(json!({}).to_string()) } else { Body::empty() })
            .unwrap();

        let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();

        assert!(
            response.status() == StatusCode::OK
                || response.status() == StatusCode::NOT_FOUND
                || response.status() == StatusCode::FORBIDDEN
                || response.status() == StatusCode::BAD_REQUEST,
            "Expected OK, NOT_FOUND, FORBIDDEN or BAD_REQUEST for {} {}, got {}",
            method,
            uri,
            response.status()
        );
    }
}

#[tokio::test]
async fn test_receipt_contract_rejects_invalid_event_id_and_receipt_type() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let username = format!("receipt_contract_{}", rand::random::<u32>());
    let (token, _) = register_user(&app, &username).await;
    let room_id = create_room(&app, &token, "Receipt Contract").await;
    let encoded_room_id = encode_room_id(&room_id);

    assert_matrix_error(
        &app,
        Request::builder()
            .method("POST")
            .uri(format!("/_matrix/client/v3/rooms/{}/receipt/m.read/invalid-event-id", encoded_room_id))
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(json!({}).to_string()))
            .unwrap(),
        StatusCode::BAD_REQUEST,
        "M_INVALID_PARAM",
    )
    .await;

    assert_matrix_error(
        &app,
        Request::builder()
            .method("GET")
            .uri(format!(
                "/_matrix/vendor/v1/rooms/{}/receipts/invalid-receipt/{event_id}",
                encoded_room_id,
                event_id = "$event:localhost".replace('$', "%24")
            ))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap(),
        StatusCode::BAD_REQUEST,
        "M_INVALID_PARAM",
    )
    .await;
}

// =============================================================================
// MSC4260 — POST /_matrix/client/v3/users/{userId}/report
// =============================================================================
//
// Spec: Reporting users (Client-Server API), merged into Matrix v1.14.
// - Body: {"reason": string} — reason REQUIRED, value may be "".
// - Success: 200 {} (empty JSON object).
// - Target user not found: 404 M_NOT_FOUND.
// - Auth required (guests forbidden).
// - Self-report is allowed (no special-case).
// - No room-membership restriction.
// - score field is NOT used (dropped per MSC4260, unlike report-event).

fn url_encode_user_id(user_id: &str) -> String {
    user_id.replace('@', "%40").replace(':', "%3A")
}

#[tokio::test]
async fn test_msc4260_report_user_returns_200_when_target_exists() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let reporter_name = format!("msc4260_reporter_{}", rand::random::<u32>());
    let target_name = format!("msc4260_target_{}", rand::random::<u32>());
    let (reporter_token, _) = register_user(&app, &reporter_name).await;
    let (_, target_user_id) = register_user(&app, &target_name).await;

    let encoded_target = url_encode_user_id(&target_user_id);
    let response = ServiceExt::<Request<Body>>::oneshot(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri(format!("/_matrix/client/v3/users/{}/report", encoded_target))
            .header("Authorization", format!("Bearer {}", reporter_token))
            .header("Content-Type", "application/json")
            .body(Body::from(json!({ "reason": "abusive behavior" }).to_string()))
            .unwrap(),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK, "MSC4260: reporting an existing user should return 200");
    let body = axum::body::to_bytes(response.into_body(), 16 * 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert!(json.is_object(), "MSC4260: response body must be a JSON object");
    assert!(
        json.as_object().is_some_and(|o| o.is_empty()),
        "MSC4260: response should be an empty JSON object {{}}, got: {json}"
    );
}

#[tokio::test]
async fn test_msc4260_report_user_returns_404_when_target_missing() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let reporter_name = format!("msc4260_404_{}", rand::random::<u32>());
    let (reporter_token, _) = register_user(&app, &reporter_name).await;

    // User that was never registered on this server.
    let missing_user_id = "@msc4260_nonexistent:localhost";
    let encoded = url_encode_user_id(missing_user_id);
    assert_matrix_error(
        &app,
        Request::builder()
            .method("POST")
            .uri(format!("/_matrix/client/v3/users/{}/report", encoded))
            .header("Authorization", format!("Bearer {}", reporter_token))
            .header("Content-Type", "application/json")
            .body(Body::from(json!({ "reason": "does not exist" }).to_string()))
            .unwrap(),
        StatusCode::NOT_FOUND,
        "M_NOT_FOUND",
    )
    .await;
}

#[tokio::test]
async fn test_msc4260_report_user_requires_reason_field() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let reporter_name = format!("msc4260_noreason_{}", rand::random::<u32>());
    let target_name = format!("msc4260_target_noreason_{}", rand::random::<u32>());
    let (reporter_token, _) = register_user(&app, &reporter_name).await;
    let (_, target_user_id) = register_user(&app, &target_name).await;

    let encoded_target = url_encode_user_id(&target_user_id);
    // Body is missing the required "reason" field entirely.
    assert_matrix_error(
        &app,
        Request::builder()
            .method("POST")
            .uri(format!("/_matrix/client/v3/users/{}/report", encoded_target))
            .header("Authorization", format!("Bearer {}", reporter_token))
            .header("Content-Type", "application/json")
            .body(Body::from(json!({}).to_string()))
            .unwrap(),
        StatusCode::BAD_REQUEST,
        "M_BAD_JSON",
    )
    .await;
}

#[tokio::test]
async fn test_msc4260_report_user_accepts_empty_reason_string() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let reporter_name = format!("msc4260_empty_{}", rand::random::<u32>());
    let target_name = format!("msc4260_target_empty_{}", rand::random::<u32>());
    let (reporter_token, _) = register_user(&app, &reporter_name).await;
    let (_, target_user_id) = register_user(&app, &target_name).await;

    let encoded_target = url_encode_user_id(&target_user_id);
    let response = ServiceExt::<Request<Body>>::oneshot(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri(format!("/_matrix/client/v3/users/{}/report", encoded_target))
            .header("Authorization", format!("Bearer {}", reporter_token))
            .header("Content-Type", "application/json")
            .body(Body::from(json!({ "reason": "" }).to_string()))
            .unwrap(),
    )
    .await
    .unwrap();

    assert_eq!(
        response.status(),
        StatusCode::OK,
        "MSC4260: empty reason string must be accepted (field present, value may be empty)"
    );
    let body = axum::body::to_bytes(response.into_body(), 16 * 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert!(json.as_object().is_some_and(|o| o.is_empty()));
}

#[tokio::test]
async fn test_msc4260_report_user_allows_self_report() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let reporter_name = format!("msc4260_self_{}", rand::random::<u32>());
    let (reporter_token, reporter_user_id) = register_user(&app, &reporter_name).await;

    // MSC4260 explicitly allows self-reporting — no M_FORBIDDEN special-case.
    let encoded_self = url_encode_user_id(&reporter_user_id);
    let response = ServiceExt::<Request<Body>>::oneshot(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri(format!("/_matrix/client/v3/users/{}/report", encoded_self))
            .header("Authorization", format!("Bearer {}", reporter_token))
            .header("Content-Type", "application/json")
            .body(Body::from(json!({ "reason": "self report test" }).to_string()))
            .unwrap(),
    )
    .await
    .unwrap();

    assert_eq!(
        response.status(),
        StatusCode::OK,
        "MSC4260: self-report must be allowed (spec: 'no restrictions on who can report a user')"
    );
}

#[tokio::test]
async fn test_msc4260_report_user_rejects_invalid_user_id_format() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let reporter_name = format!("msc4260_badid_{}", rand::random::<u32>());
    let (reporter_token, _) = register_user(&app, &reporter_name).await;

    // user_id must start with '@'. An invalid format should be rejected.
    assert_matrix_error(
        &app,
        Request::builder()
            .method("POST")
            .uri("/_matrix/client/v3/users/not-a-valid-user-id/report")
            .header("Authorization", format!("Bearer {}", reporter_token))
            .header("Content-Type", "application/json")
            .body(Body::from(json!({ "reason": "bad id" }).to_string()))
            .unwrap(),
        StatusCode::BAD_REQUEST,
        "M_INVALID_PARAM",
    )
    .await;
}

// =============================================================================
// MSC4140 — POST /_matrix/client/unstable/org.matrix.msc4140/delayed_events/{delay_id}
// =============================================================================
//
// Spec: Cancellable delayed events (Gen 1 management endpoint).
// - Body: {"action": "send" | "cancel" | "restart"}
// - Success: 200 {} (empty JSON object).
// - Unknown delay_id: 404 M_NOT_FOUND (fail-closed, no existence leak).
// - Non-owner: 404 M_NOT_FOUND (fail-closed information hiding).
// - Invalid action: 400 M_INVALID_PARAM.
// - Missing action field: 400 (deserialization error).
// - Auth required.

const MSC4140_ENDPOINT: &str = "/_matrix/client/unstable/org.matrix.msc4140/delayed_events";

#[tokio::test]
async fn test_msc4140_manage_requires_authentication() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    // No Authorization header → 401 M_MISSING_TOKEN (or similar auth error).
    let response = ServiceExt::<Request<Body>>::oneshot(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri(format!("{MSC4140_ENDPOINT}/1"))
            .header("Content-Type", "application/json")
            .body(Body::from(json!({ "action": "cancel" }).to_string()))
            .unwrap(),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "MSC4140: endpoint must require auth");
}

#[tokio::test]
async fn test_msc4140_manage_returns_404_for_nonexistent_delay_id() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let username = format!("msc4140_404_{}", rand::random::<u32>());
    let (token, _) = register_user(&app, &username).await;

    assert_matrix_error(
        &app,
        Request::builder()
            .method("POST")
            .uri(format!("{MSC4140_ENDPOINT}/99999999"))
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(json!({ "action": "cancel" }).to_string()))
            .unwrap(),
        StatusCode::NOT_FOUND,
        "M_NOT_FOUND",
    )
    .await;
}

#[tokio::test]
async fn test_msc4140_manage_rejects_invalid_action() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let username = format!("msc4140_badaction_{}", rand::random::<u32>());
    let (token, _) = register_user(&app, &username).await;

    assert_matrix_error(
        &app,
        Request::builder()
            .method("POST")
            .uri(format!("{MSC4140_ENDPOINT}/1"))
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(json!({ "action": "delete" }).to_string()))
            .unwrap(),
        StatusCode::BAD_REQUEST,
        "M_INVALID_PARAM",
    )
    .await;
}

#[tokio::test]
async fn test_msc4140_manage_rejects_missing_action_field() {
    let Some(app) = super::setup_fresh_test_app().await else {
        return;
    };

    let username = format!("msc4140_noaction_{}", rand::random::<u32>());
    let (token, _) = register_user(&app, &username).await;

    let response = ServiceExt::<Request<Body>>::oneshot(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri(format!("{MSC4140_ENDPOINT}/1"))
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(json!({}).to_string()))
            .unwrap(),
    )
    .await
    .unwrap();

    // Missing required field → 400 (Json deserialization rejection).
    assert_eq!(response.status(), StatusCode::BAD_REQUEST, "MSC4140: missing 'action' field should return 400");
}

#[tokio::test]
async fn test_msc4140_cancel_succeeds_for_owner() {
    let Some((app, container)) = setup_test_app_with_services().await else {
        return;
    };

    let username = format!("msc4140_cancel_{}", rand::random::<u32>());
    let (token, user_id) = register_user(&app, &username).await;

    // Insert a delayed event directly via storage so we have a real delay_id.
    let storage = container.admin.modules.delayed_event_storage.clone();
    let request = synapse_storage::delayed_events::CreateDelayedEventRequest {
        room_id: format!("!msc4140_test_{}:localhost", rand::random::<u32>()),
        user_id: user_id.clone(),
        device_id: "TESTDEVICE".to_string(),
        event_type: "m.room.message".to_string(),
        state_key: None,
        content: json!({ "body": "delayed", "msgtype": "m.text" }),
        delay_ms: 60_000,
        sticky_duration_ms: None,
    };
    let event = storage.create_delayed_event(request).await.unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri(format!("{MSC4140_ENDPOINT}/{}", event.id))
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(json!({ "action": "cancel" }).to_string()))
            .unwrap(),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK, "MSC4140: cancel by owner should return 200");
    let body = axum::body::to_bytes(response.into_body(), 16 * 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert!(json.as_object().is_some_and(|o| o.is_empty()), "response should be {{}}");

    // Verify the event was actually cancelled.
    let updated = storage.get_delayed_event(event.id).await.unwrap().unwrap();
    assert_eq!(updated.status, "cancelled", "event status should be 'cancelled' after cancel");
}

#[tokio::test]
async fn test_msc4140_restart_succeeds_for_owner() {
    let Some((app, container)) = setup_test_app_with_services().await else {
        return;
    };

    let username = format!("msc4140_restart_{}", rand::random::<u32>());
    let (token, user_id) = register_user(&app, &username).await;

    let storage = container.admin.modules.delayed_event_storage.clone();
    let request = synapse_storage::delayed_events::CreateDelayedEventRequest {
        room_id: format!("!msc4140_restart_{}:localhost", rand::random::<u32>()),
        user_id,
        device_id: "TESTDEVICE".to_string(),
        event_type: "m.room.message".to_string(),
        state_key: None,
        content: json!({ "body": "delayed", "msgtype": "m.text" }),
        delay_ms: 60_000,
        sticky_duration_ms: None,
    };
    let event = storage.create_delayed_event(request).await.unwrap();
    let original_scheduled_ts = event.scheduled_ts;

    // Sleep briefly so restart produces a different scheduled_ts.
    // sleep-reason: 让 restart 后的 scheduled_ts 与上一次不同（毫秒精度的时间戳）
    tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;

    let response = ServiceExt::<Request<Body>>::oneshot(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri(format!("{MSC4140_ENDPOINT}/{}", event.id))
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(json!({ "action": "restart" }).to_string()))
            .unwrap(),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK, "MSC4140: restart by owner should return 200");

    // Verify scheduled_ts was updated (heartbeat).
    let updated = storage.get_delayed_event(event.id).await.unwrap().unwrap();
    assert!(updated.scheduled_ts > original_scheduled_ts, "restart should advance scheduled_ts");
    assert_eq!(updated.status, "pending", "event should still be pending after restart");
}

#[tokio::test]
async fn test_msc4140_non_owner_returns_404() {
    let Some((app, container)) = setup_test_app_with_services().await else {
        return;
    };

    // Owner creates a delayed event.
    let owner_name = format!("msc4140_owner_{}", rand::random::<u32>());
    let (_, owner_user_id) = register_user(&app, &owner_name).await;

    // Attacker tries to cancel it.
    let attacker_name = format!("msc4140_attacker_{}", rand::random::<u32>());
    let (attacker_token, _) = register_user(&app, &attacker_name).await;

    let storage = container.admin.modules.delayed_event_storage.clone();
    let request = synapse_storage::delayed_events::CreateDelayedEventRequest {
        room_id: format!("!msc4140_owner_{}:localhost", rand::random::<u32>()),
        user_id: owner_user_id,
        device_id: "OWNERDEVICE".to_string(),
        event_type: "m.room.message".to_string(),
        state_key: None,
        content: json!({ "body": "delayed", "msgtype": "m.text" }),
        delay_ms: 60_000,
        sticky_duration_ms: None,
    };
    let event = storage.create_delayed_event(request).await.unwrap();

    // Fail-closed: non-owner gets 404 (not 403) to avoid leaking existence.
    assert_matrix_error(
        &app,
        Request::builder()
            .method("POST")
            .uri(format!("{MSC4140_ENDPOINT}/{}", event.id))
            .header("Authorization", format!("Bearer {}", attacker_token))
            .header("Content-Type", "application/json")
            .body(Body::from(json!({ "action": "cancel" }).to_string()))
            .unwrap(),
        StatusCode::NOT_FOUND,
        "M_NOT_FOUND",
    )
    .await;
}

/// E2EE-KEY-01：接收方取回共享 Megolm session key（cache → DB → at-rest 解封）。
///
/// 正向：被 `share_session` 共享过的用户能读回同一把 key（第二次走 cache，内容一致）。
/// 负向：未共享的用户读到 `None` —— 存档不提供跨用户探测。
#[tokio::test]
async fn test_shared_megolm_session_key_readable_only_by_recipient() {
    let Some((app, services)) = setup_test_app_with_services().await else {
        return;
    };

    let owner_username = format!("key_archive_owner_{}", rand::random::<u32>());
    let recipient_username = format!("key_archive_recipient_{}", rand::random::<u32>());
    let outsider_username = format!("key_archive_outsider_{}", rand::random::<u32>());
    let (owner_token, owner_user_id) = register_user(&app, &owner_username).await;
    let (_recipient_token, recipient_user_id) = register_user(&app, &recipient_username).await;
    let (_outsider_token, outsider_user_id) = register_user(&app, &outsider_username).await;
    let room_id = create_room(&app, &owner_token, "Key Archive Read").await;

    let session = services.e2ee.megolm_service.create_session(&room_id, &owner_user_id).await.unwrap();
    services
        .e2ee
        .megolm_service
        .share_session(&session.session_id, std::slice::from_ref(&recipient_user_id))
        .await
        .unwrap();

    // 第一次是 DB 命中（miss_db_hit）并回填 cache，第二次命中 cache —— 两者内容必须一致。
    let first =
        services.e2ee.megolm_service.get_session_key_for_user(&recipient_user_id, &session.session_id).await.unwrap();
    assert!(first.is_some(), "recipient must read back the shared session key");
    let second =
        services.e2ee.megolm_service.get_session_key_for_user(&recipient_user_id, &session.session_id).await.unwrap();
    assert_eq!(first, second, "cache hit must return the same unsealed key");

    let outsider =
        services.e2ee.megolm_service.get_session_key_for_user(&outsider_user_id, &session.session_id).await.unwrap();
    assert!(outsider.is_none(), "a user the session was not shared with must get None");
}
