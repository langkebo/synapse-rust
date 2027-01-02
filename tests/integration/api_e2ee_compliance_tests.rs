//! E2EE 规范符合性可执行回归（`docs/synapse-rust/E2EE_SPEC_COMPLIANCE.md` v1.1，基线 v6.3.0）。
//!
//! 覆盖旧测试未在 HTTP 边界验证的规范条款：
//! - E-1/E-2/S-2：设备密钥与 OTK 上传强制验签；OTK 认领即删（一次性）。
//! - B-1/B-2/B-3：key backup 建版本校验 `public_key` 与算法白名单；客户端密文原样往返。
//! - SS-1/SS-4：SSSS 拒绝未知算法、先校 MAC 再解密（篡改即拒）。
//! - S-12/O-3：key request 兑现只落元数据，不保存/不回显 `session_key`。

use axum::body::Body;
use axum::Router;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use base64::Engine as _;
use ed25519_dalek::{Signer, SigningKey};
use hyper::{Request, StatusCode};
use serde_json::{json, Value};
use synapse_e2ee::signed_json::{canonical_json_bytes, remove_signatures_and_unsigned};
use synapse_e2ee::ssss::{AesHmacSha2EncryptedData, SecretStorageKey, SecretStorageService};
use tower::ServiceExt;

use crate::setup_fresh_test_app;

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

async fn send(app: &Router, method: &str, uri: &str, token: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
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
    let response = app.clone().oneshot(builder.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    (status, json)
}

struct TestUser {
    token: String,
    user_id: String,
    device_id: String,
    signing_key: SigningKey,
}

fn signing_key_for(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

async fn register_user(app: &Router, prefix: &str, seed: u8) -> TestUser {
    let username = format!("{prefix}_{}", rand::random::<u32>());
    let (status, body) = send(
        app,
        "POST",
        "/_matrix/client/v3/register",
        None,
        Some(json!({
            "username": username,
            "password": "Password123!",
            "auth": { "type": "m.login.dummy" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "register failed: {body}");
    TestUser {
        token: body["access_token"].as_str().unwrap().to_string(),
        user_id: body["user_id"].as_str().unwrap().to_string(),
        device_id: body["device_id"].as_str().unwrap().to_string(),
        signing_key: signing_key_for(seed),
    }
}

fn device_keys_payload(user: &TestUser) -> Value {
    let ed25519_key_id = format!("ed25519:{}", user.device_id);
    let mut device_keys = json!({
        "user_id": user.user_id,
        "device_id": user.device_id,
        "algorithms": ["m.olm.v1.curve25519-aes-sha2", "m.megolm.v1.aes-sha2"],
        "keys": {
            format!("curve25519:{}", user.device_id): STANDARD.encode([7u8; 32]),
            ed25519_key_id.clone(): STANDARD.encode(user.signing_key.verifying_key().as_bytes()),
        }
    });
    attach_matrix_signature(&mut device_keys, &user.user_id, &ed25519_key_id, &user.signing_key);
    device_keys
}

async fn upload_device_keys(app: &Router, user: &TestUser) {
    let (status, body) = send(
        app,
        "POST",
        "/_matrix/client/v3/keys/upload",
        Some(&user.token),
        Some(json!({ "device_keys": device_keys_payload(user) })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "device key upload failed: {body}");
}

/// E-1：伪造设备密钥签名必须被拒绝（400），不得落库。
#[tokio::test]
async fn device_key_upload_rejects_forged_signature() {
    let app = setup_fresh_test_app().await;
    let user = register_user(&app, "e2ee_forged_dk", 11).await;

    let mut forged = device_keys_payload(&user);
    let ed25519_key_id = format!("ed25519:{}", user.device_id);
    forged["signatures"] = json!({
        user.user_id.clone(): {
            ed25519_key_id: STANDARD.encode([0u8; 64]),
        }
    });

    let (status, body) =
        send(&app, "POST", "/_matrix/client/v3/keys/upload", Some(&user.token), Some(json!({ "device_keys": forged })))
            .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "forged device key must be rejected: {body}");
    assert!(body["errcode"].is_string(), "error must carry matrix errcode: {body}");

    let (status, query) = send(
        &app,
        "POST",
        "/_matrix/client/v3/keys/query",
        Some(&user.token),
        Some(json!({ "device_keys": { user.user_id.clone(): [] } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let devices = query["device_keys"][&user.user_id].as_object();
    assert!(devices.is_none_or(|m| m.is_empty()), "rejected device keys must not be queryable: {query}");
}

/// E-2 + S-2：OTK 上传强制验签；合法 OTK 认领后立即删除，第二次认领拿不到。
#[tokio::test]
async fn one_time_key_upload_verifies_signature_and_claim_is_single_use() {
    let app = setup_fresh_test_app().await;
    let owner = register_user(&app, "e2ee_otk_owner", 21).await;
    let claimer = register_user(&app, "e2ee_otk_claimer", 22).await;
    upload_device_keys(&app, &owner).await;

    let ed25519_key_id = format!("ed25519:{}", owner.device_id);
    let key_id = "signed_curve25519:AAAAAQ";

    // 伪造签名的 OTK 必须被拒绝。
    let forged_otk = json!({
        "key": STANDARD.encode([9u8; 32]),
        "signatures": {
            owner.user_id.clone(): {
                ed25519_key_id.clone(): STANDARD.encode([0u8; 64]),
            }
        }
    });
    let (status, body) = send(
        &app,
        "POST",
        "/_matrix/client/v3/keys/upload",
        Some(&owner.token),
        Some(json!({ "one_time_keys": { key_id: forged_otk } })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "forged OTK must be rejected: {body}");

    // 合法签名的 OTK 正常入库。
    let mut valid_otk = json!({ "key": STANDARD.encode([9u8; 32]) });
    attach_matrix_signature(&mut valid_otk, &owner.user_id, &ed25519_key_id, &owner.signing_key);
    let (status, body) = send(
        &app,
        "POST",
        "/_matrix/client/v3/keys/upload",
        Some(&owner.token),
        Some(json!({ "one_time_keys": { key_id: valid_otk } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "valid OTK upload failed: {body}");

    let claim_body = json!({
        "one_time_keys": { owner.user_id.clone(): { owner.device_id.clone(): "signed_curve25519" } }
    });
    let (status, first) =
        send(&app, "POST", "/_matrix/client/v3/keys/claim", Some(&claimer.token), Some(claim_body.clone())).await;
    assert_eq!(status, StatusCode::OK, "first claim failed: {first}");
    let claimed = &first["one_time_keys"][&owner.user_id][&owner.device_id];
    assert!(claimed.get(key_id).is_some(), "first claim must return the one-time key: {first}");
    assert_eq!(claimed[key_id]["key"], STANDARD.encode([9u8; 32]));

    let (status, second) =
        send(&app, "POST", "/_matrix/client/v3/keys/claim", Some(&claimer.token), Some(claim_body)).await;
    assert_eq!(status, StatusCode::OK, "second claim failed: {second}");
    let second_claimed = assert_key_absent_or_empty(&second, &owner, key_id);
    assert!(second_claimed, "OTK must be consumed on first claim: {second}");
}

fn assert_key_absent_or_empty(response: &Value, owner: &TestUser, key_id: &str) -> bool {
    let user_entry = response["one_time_keys"].get(&owner.user_id);
    let Some(user_entry) = user_entry else {
        return true;
    };
    let Some(device_entry) = user_entry.get(&owner.device_id) else {
        return true;
    };
    match device_entry.as_object() {
        Some(map) => map.is_empty() || !map.contains_key(key_id),
        None => false,
    }
}

/// B-1/B-2：`/room_keys/version` 建版本必须带 `public_key` 且算法在白名单内。
#[tokio::test]
async fn key_backup_version_requires_public_key_and_known_algorithm() {
    let app = setup_fresh_test_app().await;
    let user = register_user(&app, "e2ee_backup_version", 31).await;

    let (status, body) = send(
        &app,
        "POST",
        "/_matrix/client/v3/room_keys/version",
        Some(&user.token),
        Some(json!({
            "algorithm": "m.megolm_backup.v1.curve25519-aes-sha2",
            "auth_data": { "private_key_salt": "salt" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "missing public_key must be rejected: {body}");

    let (status, body) = send(
        &app,
        "POST",
        "/_matrix/client/v3/room_keys/version",
        Some(&user.token),
        Some(json!({
            "algorithm": "m.megolm_backup.v1.curve25519-aes-sha3",
            "auth_data": { "public_key": "pub" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "unknown backup algorithm must be rejected: {body}");

    let auth_data = json!({
        "public_key": "climb_public_key_material",
        "private_key_salt": "salt",
        "private_key_iterations": 500000
    });
    let (status, created) = send(
        &app,
        "POST",
        "/_matrix/client/v3/room_keys/version",
        Some(&user.token),
        Some(json!({
            "algorithm": "m.megolm_backup.v1.curve25519-aes-sha2",
            "auth_data": auth_data
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "valid backup version creation failed: {created}");
    let version = created["version"].as_str().expect("missing version").to_string();

    let (status, fetched) =
        send(&app, "GET", &format!("/_matrix/client/v3/room_keys/version/{version}"), Some(&user.token), None).await;
    assert_eq!(status, StatusCode::OK, "backup version fetch failed: {fetched}");
    assert_eq!(fetched["algorithm"], "m.megolm_backup.v1.curve25519-aes-sha2");
    assert_eq!(fetched["auth_data"]["public_key"], "climb_public_key_material");
    assert_eq!(fetched["version"], version);
}

/// B-3 + S-5：上传的房间密钥是客户端密文，服务端逐字段原样存储/返回。
#[tokio::test]
async fn key_backup_stores_client_ciphertext_verbatim() {
    let app = setup_fresh_test_app().await;
    let user = register_user(&app, "e2ee_backup_cipher", 41).await;

    let (status, created) = send(
        &app,
        "POST",
        "/_matrix/client/v3/room_keys/version",
        Some(&user.token),
        Some(json!({
            "algorithm": "m.megolm_backup.v1.curve25519-aes-sha2",
            "auth_data": { "public_key": "pub" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "backup version creation failed: {created}");
    let version = created["version"].as_str().unwrap().to_string();

    // backup_keys 对 room_id 有外键约束，必须使用真实房间。
    let (status, room) = send(
        &app,
        "POST",
        "/_matrix/client/v3/createRoom",
        Some(&user.token),
        Some(json!({ "name": "e2ee backup compliance" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create room failed: {room}");
    let room_id = room["room_id"].as_str().expect("missing room_id").to_string();
    let session_id = "SESSION+compliance";
    let key_backup_data = json!({
        "first_message_index": 3,
        "forwarded_count": 1,
        "is_verified": true,
        "session_data": {
            "ephemeral": "client_ephemeral_public_key",
            "ciphertext": "client_ciphertext_only_server_never_sees_plaintext",
            "mac": "client_mac_16_bytes"
        }
    });

    let uri = format!("/_matrix/client/v3/room_keys/keys/{room_id}/{session_id}?version={version}");
    let (status, body) = send(&app, "PUT", &uri, Some(&user.token), Some(key_backup_data.clone())).await;
    assert_eq!(status, StatusCode::OK, "backup session upload failed: {body}");

    let (status, stored) = send(&app, "GET", &uri, Some(&user.token), None).await;
    assert_eq!(status, StatusCode::OK, "backup session fetch failed: {stored}");
    assert_eq!(stored, key_backup_data, "session_data must round-trip verbatim without server decoding");
}

/// SS-1/SS-4：SSSS 只接受 `aes-hmac-sha2`；解密前先校 MAC，篡改密文/标签必须拒绝。
#[tokio::test]
async fn ssss_rejects_unknown_algorithm_and_tampered_mac() {
    let key = SecretStorageKey {
        key_id: "compliance_key".to_string(),
        user_id: "@compliance:localhost".to_string(),
        algorithm: "m.secret_storage.v1.aes-hmac-sha2".to_string(),
        encrypted_key: STANDARD_NO_PAD.encode([5u8; 32]),
        public_key: None,
        signatures: json!({}),
        created_ts: 1,
    };

    let encrypted = SecretStorageService::encrypt_secret("top-secret", "m.cross_signing.master", &key).unwrap();
    let decrypted = SecretStorageService::decrypt_secret(&encrypted, "m.cross_signing.master", &key).unwrap();
    assert_eq!(decrypted, "top-secret");

    let mut tampered = AesHmacSha2EncryptedData {
        iv: encrypted.iv.clone(),
        ciphertext: encrypted.ciphertext.clone(),
        mac: encrypted.mac.clone(),
    };
    let last = tampered.mac.pop().unwrap();
    tampered.mac.push(if last == 'A' { 'B' } else { 'A' });
    let err = SecretStorageService::decrypt_secret(&tampered, "m.cross_signing.master", &key).unwrap_err();
    assert!(err.is_forbidden(), "tampered MAC must fail with 403: {err}");

    let mut unknown = key;
    unknown.algorithm = "m.secret_storage.v1.curve25519-aes-sha2".to_string();
    let encrypt_err =
        SecretStorageService::encrypt_secret("top-secret", "m.cross_signing.master", &unknown).unwrap_err();
    assert!(encrypt_err.is_bad_request(), "unknown algorithm must fail with 400: {encrypt_err}");
    let decrypt_err = SecretStorageService::decrypt_secret(&encrypted, "m.cross_signing.master", &unknown).unwrap_err();
    assert!(decrypt_err.is_bad_request(), "unknown algorithm must fail with 400: {decrypt_err}");
}

/// S-12/O-3：兑现 key request 只落元数据；body 里的 `session_key` 既不落库也不回显。
#[tokio::test]
async fn key_request_fulfill_never_persists_or_echoes_session_key() {
    let app = setup_fresh_test_app().await;
    let user = register_user(&app, "e2ee_keyreq", 51).await;

    let (status, created) = send(
        &app,
        "POST",
        "/_matrix/client/v3/room_keys/request",
        Some(&user.token),
        Some(json!({
            "algorithm": "m.megolm.v1.aes-sha2",
            "room_id": "!compliance:localhost",
            "session_id": "SESSION+request",
            "request_id": "compliance-key-request",
            "request_type": "request",
            "sender_key": "SENDER_KEY_MUST_NOT_SURVIVE"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create key request failed: {created}");
    let request_id = created["request_id"].as_str().unwrap().to_string();

    let (status, body) = send(
        &app,
        "POST",
        &format!("/_matrix/client/v3/room_keys/request/{request_id}/fulfill"),
        Some(&user.token),
        Some(json!({
            "session_key": "SESSION_KEY_PLAINTEXT_MUST_NOT_SURVIVE",
            "sender_key": "SENDER_KEY_MUST_NOT_SURVIVE"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "fulfill key request failed: {body}");
    assert_eq!(body, json!({}), "fulfill must return empty JSON, never the session key");

    let (status, listed) =
        send(&app, "GET", "/_matrix/client/v3/room_keys/request?status=fulfilled", Some(&user.token), None).await;
    assert_eq!(status, StatusCode::OK, "list key requests failed: {listed}");
    let requests = listed["requests"].as_array().expect("requests array");
    let fulfilled = requests.iter().find(|r| r["request_id"] == request_id).expect("fulfilled request must be listed");
    assert_eq!(fulfilled["is_fulfilled"], true);
    assert_eq!(fulfilled["status"], "fulfilled");
    let serialized = listed.to_string();
    assert!(
        !serialized.contains("SESSION_KEY_PLAINTEXT_MUST_NOT_SURVIVE"),
        "session_key must never be echoed: {serialized}"
    );
    assert!(!serialized.contains("SENDER_KEY_MUST_NOT_SURVIVE"), "sender_key must not be persisted: {serialized}");
}
