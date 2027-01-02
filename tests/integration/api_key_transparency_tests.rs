//! Key Transparency wiring regression (Top 10 #5).
//!
//! Covers the database-backed log end to end: device-key upload append hook,
//! HTTP query endpoints, cryptographic verification of returned heads and
//! proofs, idempotent re-upload, consistency across appends and split-view
//! detection through the gossip observation path.

use axum::body::Body;
use axum::Router;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ed25519_dalek::{SigningKey, VerifyingKey};
use hyper::{Request, StatusCode};
use serde_json::{json, Value};
use synapse_e2ee::key_transparency::{
    verify_consistency, verify_inclusion, verify_signed_tree_head, ConsistencyProof, InclusionProof, KeyBinding,
    KeyTransparencyLog, SignedTreeHead,
};
use synapse_e2ee::key_transparency_service::{KeyTransparencyServiceError, KeyTransparencyVerificationKey};
use synapse_e2ee::signed_json::{canonical_json_bytes, remove_signatures_and_unsigned};
use tower::ServiceExt;

use crate::setup_fresh_test_app_with_raw_config;

const HEAD_PATH: &str = "/_matrix/vendor/v1/key_transparency/head";
const KEY_PATH: &str = "/_matrix/vendor/v1/key_transparency/key";
const GOSSIP_STATUS_PATH: &str = "/_matrix/vendor/v1/key_transparency/gossip/status";
const TEST_LOG_ID: &str = "kt.integration.test";
const TEST_SEED: [u8; 32] = [42u8; 32];

fn test_signing_key() -> SigningKey {
    // Mirror the configured STH seed so the test can verify heads.
    SigningKey::from_bytes(&TEST_SEED)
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

fn matrix_signature(value: &Value, signing_key: &SigningKey) -> String {
    use ed25519_dalek::Signer as _;
    let mut json_for_signing = value.clone();
    remove_signatures_and_unsigned(&mut json_for_signing);
    let message = canonical_json_bytes(&json_for_signing).unwrap();
    STANDARD.encode(signing_key.sign(&message).to_bytes())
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
        signing_key: SigningKey::from_bytes(&[seed; 32]),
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
    let mut json_for_signing = device_keys.clone();
    remove_signatures_and_unsigned(&mut json_for_signing);
    let signature = matrix_signature(&json_for_signing, &user.signing_key);
    device_keys["signatures"] = json!({
        user.user_id.clone(): { ed25519_key_id: signature }
    });
    device_keys
}

async fn upload_device_keys(app: &Router, user: &TestUser) -> Value {
    let (status, body) = send(
        app,
        "POST",
        "/_matrix/client/v3/keys/upload",
        Some(&user.token),
        Some(json!({ "device_keys": device_keys_payload(user) })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "device key upload failed: {body}");
    body
}

fn encode_path(value: &str) -> String {
    value.replace('@', "%40").replace(':', "%3A")
}

async fn fetch_verifying_key(app: &Router) -> VerifyingKey {
    let (status, body) = send(app, "GET", KEY_PATH, None, None).await;
    assert_eq!(status, StatusCode::OK, "key endpoint failed: {body}");
    let key: KeyTransparencyVerificationKey = serde_json::from_value(body).unwrap();
    assert_eq!(key.log_id, TEST_LOG_ID);
    assert_eq!(key.algorithm, "ed25519");
    let bytes: [u8; 32] = STANDARD.decode(&key.public_key).unwrap().try_into().unwrap();
    VerifyingKey::from_bytes(&bytes).unwrap()
}

#[tokio::test]
async fn device_key_upload_is_logged_and_queries_return_verifiable_proofs() {
    let (app, state) = setup_fresh_test_app_with_raw_config(|config| {
        config.key_transparency.enabled = true;
        config.key_transparency.log_id = TEST_LOG_ID.to_string();
        config.key_transparency.signing_key_base64 = STANDARD.encode(TEST_SEED);
        config.key_transparency.witness_quorum = 2;
    })
    .await;

    let verifying_key = fetch_verifying_key(&app).await;
    assert_eq!(verifying_key, test_signing_key().verifying_key());

    // Empty log: head is a valid signed empty tree.
    let (status, head_json) = send(&app, "GET", HEAD_PATH, None, None).await;
    assert_eq!(status, StatusCode::OK, "head failed: {head_json}");
    let head: SignedTreeHead = serde_json::from_value(head_json).unwrap();
    assert_eq!(head.tree_size, 0);
    verify_signed_tree_head(&head, &verifying_key).expect("empty head signature");

    // Upload a device key: the upload hook appends exactly one leaf.
    let user = register_user(&app, "kt_user", 17).await;
    upload_device_keys(&app, &user).await;

    let (status, head_json) = send(&app, "GET", HEAD_PATH, None, None).await;
    assert_eq!(status, StatusCode::OK);
    let head: SignedTreeHead = serde_json::from_value(head_json).unwrap();
    assert_eq!(head.tree_size, 1, "one device key should be appended: {head:?}");
    verify_signed_tree_head(&head, &verifying_key).expect("head signature");

    // Entry lookup returns the binding plus a verifiable inclusion proof.
    let entry_uri = format!(
        "/_matrix/vendor/v1/key_transparency/entry/{}/{}",
        encode_path(&user.user_id),
        encode_path(&user.device_id)
    );
    let (status, entry_json) = send(&app, "GET", &entry_uri, None, None).await;
    assert_eq!(status, StatusCode::OK, "entry failed: {entry_json}");
    assert_eq!(entry_json["entry"]["user_id"], user.user_id);
    assert_eq!(entry_json["entry"]["device_id"], user.device_id);
    assert_eq!(entry_json["entry"]["key_id"], format!("ed25519:{}", user.device_id));
    assert_eq!(entry_json["entry"]["leaf_index"], 0);
    let inclusion: InclusionProof = serde_json::from_value(entry_json["inclusion_proof"].clone()).unwrap();
    verify_inclusion(&inclusion, &head.root_hash).expect("inclusion proof verifies");

    // The leaf hash is bound to the exact uploaded public key.
    let expected_key = STANDARD.encode(user.signing_key.verifying_key().as_bytes());
    assert_eq!(entry_json["entry"]["public_key"], expected_key);

    // Direct inclusion endpoint matches the entry proof.
    let (status, proof_json) =
        send(&app, "GET", "/_matrix/vendor/v1/key_transparency/proof/inclusion/0", None, None).await;
    assert_eq!(status, StatusCode::OK, "inclusion endpoint failed: {proof_json}");
    let proof: InclusionProof = serde_json::from_value(proof_json["proof"].clone()).unwrap();
    verify_inclusion(&proof, &head.root_hash).expect("inclusion endpoint proof verifies");

    // Re-uploading the same device keys is idempotent: no duplicate leaf.
    upload_device_keys(&app, &user).await;
    let (_, head_json) = send(&app, "GET", HEAD_PATH, None, None).await;
    let head_again: SignedTreeHead = serde_json::from_value(head_json).unwrap();
    assert_eq!(head_again.tree_size, 1, "re-upload must not append a duplicate leaf");
    assert_eq!(head_again.root_hash, head.root_hash);

    // A second user grows the tree; the consistency proof from size 1 verifies.
    let second = register_user(&app, "kt_user2", 19).await;
    upload_device_keys(&app, &second).await;
    let (status, head2_json) = send(&app, "GET", HEAD_PATH, None, None).await;
    assert_eq!(status, StatusCode::OK);
    let head2: SignedTreeHead = serde_json::from_value(head2_json).unwrap();
    assert_eq!(head2.tree_size, 2);
    verify_signed_tree_head(&head2, &verifying_key).expect("second head signature");

    let (status, consistency_json) =
        send(&app, "GET", "/_matrix/vendor/v1/key_transparency/proof/consistency/1", None, None).await;
    assert_eq!(status, StatusCode::OK, "consistency endpoint failed: {consistency_json}");
    let consistency: ConsistencyProof = serde_json::from_value(consistency_json["proof"].clone()).unwrap();
    verify_consistency(&consistency).expect("consistency proof verifies");
    assert_eq!(consistency.first_root, head.root_hash);
    assert_eq!(consistency.second_root, head2.root_hash);

    // Out-of-range queries are client errors, not 500s.
    let (status, _) = send(&app, "GET", "/_matrix/vendor/v1/key_transparency/proof/inclusion/99", None, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(&app, "GET", "/_matrix/vendor/v1/key_transparency/proof/consistency/9", None, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) =
        send(&app, "GET", "/_matrix/vendor/v1/key_transparency/entry/%40nobody%3Atest/none", None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Split view: a same-size head with a different root signed by the log key
    // is rejected and the conflicting observation is persisted for evidence.
    let mut forged_log = KeyTransparencyLog::new(TEST_LOG_ID, test_signing_key());
    for i in 0..2u8 {
        forged_log
            .append(&KeyBinding {
                user_id: format!("@evil{i}:test"),
                device_id: "EVIL".to_string(),
                key_id: "ed25519:EVIL".to_string(),
                public_key: STANDARD.encode([i + 1; 32]),
            })
            .unwrap();
    }
    let forged = forged_log.signed_tree_head(9_999_999);
    assert_eq!(forged.tree_size, head2.tree_size);
    assert_ne!(forged.root_hash, head2.root_hash);
    verify_signed_tree_head(&forged, &verifying_key).expect("forged head is correctly signed by the same key");

    let service = state
        .services
        .e2ee
        .key_transparency_service
        .as_ref()
        .expect("key transparency service must be wired when enabled");
    let err = service.observe_remote_head(&forged, "witness.invalid").await.expect_err("split view must fail closed");
    assert!(matches!(err, KeyTransparencyServiceError::SplitView { tree_size: 2, .. }), "unexpected error: {err}");
    let evidence = service.conflicting_observations(2, &head2.root_hash).await.unwrap();
    assert_eq!(evidence.len(), 1);
    assert_eq!(evidence[0].source, "witness.invalid");
    assert_eq!(evidence[0].root_hash, forged.root_hash);

    // Witness quorum arbitration: one witness is not enough for quorum 2, but
    // a second distinct witness reporting the same conflicting root confirms it.
    let pending = service.arbitrate_witness_quorum(2, &head2.root_hash, 2).await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].conflicting_root, forged.root_hash);
    assert_eq!(pending[0].witnesses, vec!["witness.invalid".to_string()]);
    assert!(!pending[0].confirmed);
    service
        .observe_remote_head(&forged, "witness2.invalid")
        .await
        .expect_err("second split view observation must fail closed too");
    let confirmed = service.arbitrate_witness_quorum(2, &head2.root_hash, 2).await.unwrap();
    assert_eq!(confirmed.len(), 1);
    assert_eq!(confirmed[0].witnesses.len(), 2);
    assert!(confirmed[0].confirmed);
    assert!(matches!(
        service.arbitrate_witness_quorum(2, &head2.root_hash, 0).await.unwrap_err(),
        KeyTransparencyServiceError::InvalidQuorum
    ));

    // The public gossip status endpoint exposes the quorum-ranked conflicts
    // for client alert UIs and verifies its head signature in the client.
    let (status, gossip_json) = send(&app, "GET", GOSSIP_STATUS_PATH, None, None).await;
    assert_eq!(status, StatusCode::OK, "gossip status failed: {gossip_json}");
    assert_eq!(gossip_json["quorum_required"], 2);
    assert_eq!(gossip_json["head"]["tree_size"], 2);
    assert_eq!(gossip_json["conflicts"][0]["conflicting_root"], forged.root_hash);
    assert_eq!(gossip_json["conflicts"][0]["witnesses"].as_array().unwrap().len(), 2);
    assert_eq!(gossip_json["conflicts"][0]["confirmed"], true);
}

#[tokio::test]
async fn disabled_key_transparency_returns_not_found() {
    let app = super::setup_fresh_test_app().await;
    let (status, body) = send(&app, "GET", HEAD_PATH, None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "disabled log must answer 404: {body}");
    assert_eq!(body["errcode"], "M_NOT_FOUND");
}
