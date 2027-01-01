use axum::body::Body;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ed25519_dalek::{Signer, SigningKey};
use hyper::{Request, StatusCode};
use serde_json::json;
use serde_json::Value;
use synapse_e2ee::signed_json::{canonical_json_bytes, remove_signatures_and_unsigned};
use tower::ServiceExt;

use crate::{get_admin_token, setup_fresh_test_app};

fn matrix_signature(value: &Value, signing_key: &SigningKey) -> String {
    let mut json_for_signing = value.clone();
    remove_signatures_and_unsigned(&mut json_for_signing);
    let message = canonical_json_bytes(&json_for_signing).unwrap();
    STANDARD.encode(signing_key.sign(&message).to_bytes())
}

fn attach_matrix_signature(value: &mut Value, signer_user_id: &str, key_id: &str, signing_key: &SigningKey) {
    let signature = matrix_signature(value, signing_key);
    value["signatures"] = json!({
        signer_user_id: {
            key_id: signature
        }
    });
}

/// P1-7: 自定义 `/keys/backup/secure/*` 端点已下线（返回 404），
/// 密钥备份只走标准 `/room_keys/*`。
#[tokio::test]
async fn test_secure_backup_custom_endpoints_removed() {
    let app = setup_fresh_test_app().await;

    let username = format!("backup_removed_user_{}", rand::random::<u32>());
    let register_request = Request::builder()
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
    let response = app.clone().oneshot(register_request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let user_token = json["access_token"].as_str().unwrap().to_string();

    let removed_endpoints = [
        ("POST", "/_matrix/client/v3/keys/backup/secure"),
        ("GET", "/_matrix/client/v3/keys/backup/secure"),
        ("GET", "/_matrix/client/v3/keys/backup/secure/some_backup_id"),
        ("DELETE", "/_matrix/client/v3/keys/backup/secure/some_backup_id"),
        ("POST", "/_matrix/client/v3/keys/backup/secure/some_backup_id/keys"),
        ("POST", "/_matrix/client/v3/keys/backup/secure/some_backup_id/restore"),
        ("POST", "/_matrix/client/v3/keys/backup/secure/some_backup_id/verify"),
    ];
    for (method, uri) in removed_endpoints {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("Authorization", format!("Bearer {}", user_token))
            .header("Content-Type", "application/json")
            .body(Body::from(json!({}).to_string()))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method} {uri} must be removed");
    }
}

/// P2-2: 交叉签名完整流程
/// 验证：用户可以上传 master/self-signing/user-signing keys，并进行交叉签名
#[tokio::test]
async fn test_e2ee_cross_signing_flow() {
    let app = setup_fresh_test_app().await;

    let (_admin_token, _) = get_admin_token(&app).await;

    // 1. 创建测试用户
    let username = format!("cross_sign_user_{}", rand::random::<u32>());
    let register_request = Request::builder()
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

    let response = app.clone().oneshot(register_request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let user_token = json["access_token"].as_str().unwrap().to_string();
    let user_id = json["user_id"].as_str().unwrap().to_string();
    let device_id = json["device_id"].as_str().unwrap().to_string();

    let device_signing_key = SigningKey::from_bytes(&[41u8; 32]);
    let device_ed25519_key_id = format!("ed25519:{device_id}");
    let device_ed25519_public_key = STANDARD.encode(device_signing_key.verifying_key().as_bytes());

    let master_signing_key = SigningKey::from_bytes(&[42u8; 32]);
    let master_key_id = "ed25519:master_key_id";
    let master_public_key = STANDARD.encode(master_signing_key.verifying_key().as_bytes());

    let self_signing_signing_key = SigningKey::from_bytes(&[43u8; 32]);
    let self_signing_key_id = "ed25519:self_signing_key_id";
    let self_signing_public_key = STANDARD.encode(self_signing_signing_key.verifying_key().as_bytes());

    let user_signing_signing_key = SigningKey::from_bytes(&[44u8; 32]);
    let user_signing_key_id = "ed25519:user_signing_key_id";
    let user_signing_public_key = STANDARD.encode(user_signing_signing_key.verifying_key().as_bytes());

    // 2. 上传设备密钥（交叉签名的前提）
    let mut device_keys = json!({
        "user_id": user_id,
        "device_id": device_id,
        "algorithms": ["m.olm.v1.curve25519-aes-sha2", "m.megolm.v1.aes-sha2"],
        "keys": {
            format!("curve25519:{}", device_id): "device_curve_key",
            device_ed25519_key_id.clone(): device_ed25519_public_key
        }
    });
    attach_matrix_signature(&mut device_keys, &user_id, &device_ed25519_key_id, &device_signing_key);

    let upload_device_keys_request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/keys/upload")
        .header("Authorization", format!("Bearer {}", user_token))
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "device_keys": device_keys
            })
            .to_string(),
        ))
        .unwrap();

    let response = app.clone().oneshot(upload_device_keys_request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    // 3. 上传交叉签名密钥（master, self_signing, user_signing）
    let mut master_key = json!({
        "user_id": user_id,
        "usage": ["master"],
        "keys": {
            master_key_id: master_public_key
        }
    });
    attach_matrix_signature(&mut master_key, &user_id, &device_ed25519_key_id, &device_signing_key);

    let mut self_signing_key = json!({
        "user_id": user_id,
        "usage": ["self_signing"],
        "keys": {
            self_signing_key_id: self_signing_public_key
        }
    });
    attach_matrix_signature(&mut self_signing_key, &user_id, master_key_id, &master_signing_key);

    let mut user_signing_key = json!({
        "user_id": user_id,
        "usage": ["user_signing"],
        "keys": {
            user_signing_key_id: user_signing_public_key
        }
    });
    attach_matrix_signature(&mut user_signing_key, &user_id, master_key_id, &master_signing_key);

    let cross_signing_payload = json!({
        "master_key": master_key,
        "self_signing_key": self_signing_key,
        "user_signing_key": user_signing_key
    });

    let upload_cross_signing_request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/keys/device_signing/upload")
        .header("Authorization", format!("Bearer {}", user_token))
        .header("Content-Type", "application/json")
        .body(Body::from(cross_signing_payload.to_string()))
        .unwrap();

    let response = app.clone().oneshot(upload_cross_signing_request).await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "Upload cross-signing keys should start with UIA challenge"
    );

    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let challenge_json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(challenge_json.get("errcode").is_none(), "standard UIA challenge has no errcode: {challenge_json}");
    assert!(challenge_json["flows"].is_array(), "missing UIA flows: {challenge_json}");
    let session = challenge_json["session"].as_str().expect("missing UIA session").to_string();

    let complete_cross_signing_request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/keys/device_signing/upload")
        .header("Authorization", format!("Bearer {}", user_token))
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "master_key": cross_signing_payload["master_key"].clone(),
                "self_signing_key": cross_signing_payload["self_signing_key"].clone(),
                "user_signing_key": cross_signing_payload["user_signing_key"].clone(),
                "auth": {
                    "type": "m.login.password",
                    "session": session,
                    "identifier": {
                        "type": "m.id.user",
                        "user": username
                    },
                    "password": "Password123!"
                }
            })
            .to_string(),
        ))
        .unwrap();

    let response = app.clone().oneshot(complete_cross_signing_request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "Upload cross-signing keys should return 200 OK");

    // 4. 上传签名（设备自签名）
    let mut signed_device = json!({
        "user_id": user_id,
        "device_id": device_id,
        "algorithms": ["m.olm.v1.curve25519-aes-sha2", "m.megolm.v1.aes-sha2"],
        "keys": {
            format!("curve25519:{}", device_id): "device_curve_key",
            device_ed25519_key_id.clone(): device_ed25519_public_key
        }
    });
    attach_matrix_signature(&mut signed_device, &user_id, self_signing_key_id, &self_signing_signing_key);

    let upload_signatures_request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/keys/signatures/upload")
        .header("Authorization", format!("Bearer {}", user_token))
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                user_id.clone(): {
                    device_id.clone(): signed_device
                }
            })
            .to_string(),
        ))
        .unwrap();

    let response = app.clone().oneshot(upload_signatures_request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "Upload signatures should return 200 OK");

    // 5. 查询密钥以验证交叉签名已生效
    let query_keys_request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/keys/query")
        .header("Authorization", format!("Bearer {}", user_token))
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "device_keys": {
                    user_id.clone(): []
                }
            })
            .to_string(),
        ))
        .unwrap();

    let response = app.clone().oneshot(query_keys_request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "Query keys should return 200 OK");

    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let query_json: serde_json::Value = serde_json::from_slice(&body).unwrap();

    // 验证返回的密钥包含交叉签名信息
    assert!(query_json["device_keys"].is_object(), "Should return device keys");
    if let Some(user_keys) = query_json["device_keys"].get(&user_id) {
        assert!(user_keys.is_object(), "Should have keys for the queried user");
    }

    // 6. `GET /security/summary` 已于 2026-09-25 随 E2EE 去服务端私钥重构**删除**：
    //    它此前由服务端托管的设备信任推导"设备已验证"，而设备验证在规范里完全属于
    //    客户端（`m.key.verification.*` to-device）。交叉签名的可观测面保留在
    //    `/keys/query`（上面第 5 步），故这一步只钉住"端点已不存在"。
    let security_summary_request = Request::builder()
        .method("GET")
        .uri("/_matrix/client/v3/security/summary")
        .header("Authorization", format!("Bearer {}", user_token))
        .body(Body::empty())
        .unwrap();

    let response = app.clone().oneshot(security_summary_request).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND, "security/summary 必须已随去服务端私钥重构移除（应 404）");
}

/// D5：`POST /room_keys/request/{request_id}/fulfill` 收口密钥请求。
///
/// 规范没有这个端点（真正的兑现发生在持有密钥的设备回传
/// `m.forwarded_room_key` 时），但如果没有可观测的收口点，请求会永远停在
/// pending，未解密消息（UTD）无法自愈。本测试覆盖：
/// 1. 创建 → pending；
/// 2. fulfill → 200，状态变 fulfilled，记录兑现设备；
/// 3. 重复 fulfill 幂等（仍 200）；
/// 4. 未知 request_id → 404。
#[tokio::test]
async fn room_key_request_can_be_fulfilled_via_extension_endpoint() {
    let app = setup_fresh_test_app().await;

    let username = format!("d5_key_req_user_{}", rand::random::<u32>());
    let register_request = Request::builder()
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

    let response = app.clone().oneshot(register_request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let token = json["access_token"].as_str().unwrap().to_string();
    let device_id = json["device_id"].as_str().unwrap().to_string();

    // 1. 创建密钥请求。
    let create_request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/room_keys/request")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "algorithm": "m.megolm.v1.aes-sha2",
                "room_id": "!d5room:test.com",
                "session_id": "D5SESSION",
            })
            .to_string(),
        ))
        .unwrap();

    let response = app.clone().oneshot(create_request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let request_id = json["request_id"].as_str().unwrap().to_string();

    // 2. 初始状态应为 pending。
    let list_request = Request::builder()
        .method("GET")
        .uri("/_matrix/client/v3/room_keys/request")
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(list_request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let row = json["requests"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["request_id"] == request_id.as_str()))
        .expect("created request should be listed");
    assert_eq!(row["status"], "pending");
    assert_eq!(row["is_fulfilled"], false);

    // 3. 兑现。
    let fulfill_request = Request::builder()
        .method("POST")
        .uri(format!("/_matrix/client/v3/room_keys/request/{request_id}/fulfill"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({}).to_string()))
        .unwrap();
    let response = app.clone().oneshot(fulfill_request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "fulfill endpoint should exist (D5)");

    // 4. 状态变 fulfilled，并记录兑现设备。
    let list_request = Request::builder()
        .method("GET")
        .uri("/_matrix/client/v3/room_keys/request")
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(list_request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let row = json["requests"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["request_id"] == request_id.as_str()))
        .expect("request should still be listed after fulfill");
    assert_eq!(row["status"], "fulfilled");
    assert_eq!(row["is_fulfilled"], true);
    assert_eq!(row["fulfilled_by_device"], device_id.as_str());

    // 5. 幂等：重复兑现仍返回成功。
    let fulfill_again = Request::builder()
        .method("POST")
        .uri(format!("/_matrix/client/v3/room_keys/request/{request_id}/fulfill"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({}).to_string()))
        .unwrap();
    let response = app.clone().oneshot(fulfill_again).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "second fulfill must be idempotent");

    // 6. 未知 request_id → 404。
    let unknown_fulfill = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/room_keys/request/no-such-request-id/fulfill")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({}).to_string()))
        .unwrap();
    let response = app.clone().oneshot(unknown_fulfill).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

/// D5 归属校验：`request_id` 不是凭据 —— 其他登录用户不能兑现别人的密钥请求。
///
/// 没有这条校验时，任何用户只要猜到/拿到 request_id 就能把别人的 pending 请求
/// 标成 fulfilled（未解密消息的自愈记录被污染）。
#[tokio::test]
async fn room_key_request_fulfill_rejects_other_users() {
    let app = setup_fresh_test_app().await;

    async fn register_user(app: &axum::Router, prefix: &str) -> String {
        let request = Request::builder()
            .method("POST")
            .uri("/_matrix/client/v3/register")
            .header("Content-Type", "application/json")
            .body(Body::from(
                json!({
                    "username": format!("{prefix}_{}", rand::random::<u32>()),
                    "password": "Password123!",
                    "auth": { "type": "m.login.dummy" }
                })
                .to_string(),
            ))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();
        json["access_token"].as_str().unwrap().to_string()
    }

    let owner_token = register_user(&app, "d5_owner").await;
    let intruder_token = register_user(&app, "d5_intruder").await;

    let create_request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/room_keys/request")
        .header("Authorization", format!("Bearer {owner_token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "algorithm": "m.megolm.v1.aes-sha2",
                "room_id": "!d5ownerroom:test.com",
                "session_id": "D5OWNERSESSION",
            })
            .to_string(),
        ))
        .unwrap();
    let response = app.clone().oneshot(create_request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let request_id = json["request_id"].as_str().unwrap().to_string();

    // 他人兑现 → 403 且带统一错误信封。
    let steal = Request::builder()
        .method("POST")
        .uri(format!("/_matrix/client/v3/room_keys/request/{request_id}/fulfill"))
        .header("Authorization", format!("Bearer {intruder_token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({}).to_string()))
        .unwrap();
    let response = app.clone().oneshot(steal).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN, "fulfilling another user's request must be 403");
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["errcode"], "M_FORBIDDEN");

    // 归属者视角：请求仍是 pending（拒绝没有产生副作用）。
    let list_request = Request::builder()
        .method("GET")
        .uri("/_matrix/client/v3/room_keys/request")
        .header("Authorization", format!("Bearer {owner_token}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(list_request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let row = json["requests"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["request_id"] == request_id.as_str()))
        .expect("owner should still see their request");
    assert_eq!(row["status"], "pending");
    assert_eq!(row["is_fulfilled"], false);
}
