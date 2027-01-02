//! PQ hybrid device key route wiring regression (Top 10 #6).
//!
//! Exercises the disabled-by-default gate, dual-signed upload and lookup, and
//! fail-closed rejection of downgrade attempts, tampered signatures, identity
//! mismatches and device/token mismatches.

use axum::body::Body;
use axum::Router;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey};
use hyper::{Request, StatusCode};
use serde_json::{json, Value};
use synapse_e2ee::pq_hybrid::{
    pq_key_upload_message, HybridKemKeypair, HybridSigningKey, HYBRID_KEM_ALGORITHM, HYBRID_SIGNATURE_ALGORITHM,
};
use synapse_e2ee::signed_json::{canonical_json_bytes, remove_signatures_and_unsigned};
use tower::ServiceExt;

use crate::setup_fresh_test_app_with_raw_config;

const KEYS_PATH: &str = "/_matrix/vendor/v1/pq_hybrid/keys";

struct TestUser {
    token: String,
    user_id: String,
    device_id: String,
    ed_seed: [u8; 32],
}

fn hybrid_algorithms() -> Vec<String> {
    vec![HYBRID_KEM_ALGORITHM.to_string(), HYBRID_SIGNATURE_ALGORITHM.to_string()]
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

async fn register(app: &Router, prefix: &str) -> TestUser {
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
        ed_seed: [rand::random::<u8>(); 32],
    }
}

async fn upload_classical_device_keys(app: &Router, user: &TestUser) {
    let signing_key = SigningKey::from_bytes(&user.ed_seed);
    let ed_key_id = format!("ed25519:{}", user.device_id);
    let mut device_keys = json!({
        "user_id": user.user_id,
        "device_id": user.device_id,
        "algorithms": ["m.olm.v1.curve25519-aes-sha2", "m.megolm.v1.aes-sha2"],
        "keys": {
            format!("curve25519:{}", user.device_id): STANDARD.encode([7u8; 32]),
            ed_key_id.clone(): STANDARD.encode(signing_key.verifying_key().as_bytes()),
        }
    });
    let mut json_for_signing = device_keys.clone();
    remove_signatures_and_unsigned(&mut json_for_signing);
    let message = canonical_json_bytes(&json_for_signing).unwrap();
    let signature = STANDARD.encode(signing_key.sign(&message).to_bytes());
    device_keys["signatures"] = json!({ user.user_id.clone(): { ed_key_id: signature } });
    let (status, body) = send(
        app,
        "POST",
        "/_matrix/client/v3/keys/upload",
        Some(&user.token),
        Some(json!({ "device_keys": device_keys })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "device key upload failed: {body}");
}

fn upload_payload(user_id: &str, device_id: &str, ed_seed: &[u8; 32], algorithms: &[String]) -> Value {
    let signing = HybridSigningKey::from_seeds(ed_seed, &[11u8; 32]).unwrap();
    let kem_key = HybridKemKeypair::generate().unwrap().public_key().to_bytes();
    let verify_key = signing.verify_key().to_bytes();
    let message = pq_key_upload_message(user_id, device_id, algorithms, &kem_key, &verify_key);
    let signature = signing.sign(&message).to_bytes();
    json!({
        "device_id": device_id,
        "algorithms": algorithms,
        "kem_key": STANDARD.encode(&kem_key),
        "signing_key": STANDARD.encode(&verify_key),
        "signature": STANDARD.encode(&signature),
    })
}

fn encode_path(value: &str) -> String {
    value.replace('@', "%40").replace(':', "%3A")
}

#[tokio::test]
async fn pq_hybrid_routes_are_disabled_by_default() {
    let (app, _state) = setup_fresh_test_app_with_raw_config(|_config| {}).await;
    let alice = register(&app, "pq_off").await;
    let payload = upload_payload(&alice.user_id, &alice.device_id, &alice.ed_seed, &hybrid_algorithms());

    let (status, _) = send(&app, "PUT", KEYS_PATH, Some(&alice.token), Some(payload)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let uri = format!("{KEYS_PATH}/{}/{}", encode_path(&alice.user_id), alice.device_id);
    let (status, _) = send(&app, "GET", &uri, Some(&alice.token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn pq_hybrid_upload_and_lookup_round_trip() {
    let (app, _state) = setup_fresh_test_app_with_raw_config(|config| {
        config.pq_hybrid.enabled = true;
    })
    .await;
    let alice = register(&app, "pq_alice").await;
    upload_classical_device_keys(&app, &alice).await;
    let bob = register(&app, "pq_bob").await;

    let payload = upload_payload(&alice.user_id, &alice.device_id, &alice.ed_seed, &hybrid_algorithms());
    let (status, stored) = send(&app, "PUT", KEYS_PATH, Some(&alice.token), Some(payload.clone())).await;
    assert_eq!(status, StatusCode::OK, "PQ upload failed: {stored}");
    assert_eq!(stored["user_id"], alice.user_id);
    assert_eq!(stored["device_id"], alice.device_id);
    assert_eq!(stored["algorithms"], json!(hybrid_algorithms()));
    assert_eq!(stored["kem_key"], payload["kem_key"]);
    assert_eq!(stored["signing_key"], payload["signing_key"]);
    assert!(stored["uploaded_at_ms"].as_i64().unwrap() > 0);

    let uri = format!("{KEYS_PATH}/{}/{}", encode_path(&alice.user_id), alice.device_id);
    let (status, fetched) = send(&app, "GET", &uri, Some(&bob.token), None).await;
    assert_eq!(status, StatusCode::OK, "PQ lookup failed: {fetched}");
    assert_eq!(fetched, stored);

    let missing_uri = format!("{KEYS_PATH}/{}/MISSING", encode_path(&alice.user_id));
    let (status, _) = send(&app, "GET", &missing_uri, Some(&bob.token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn pq_hybrid_upload_fails_closed_without_storing() {
    let (app, state) = setup_fresh_test_app_with_raw_config(|config| {
        config.pq_hybrid.enabled = true;
    })
    .await;
    let alice = register(&app, "pq_fail_alice").await;
    upload_classical_device_keys(&app, &alice).await;
    let bob = register(&app, "pq_fail_bob").await;
    upload_classical_device_keys(&app, &bob).await;
    let carol = register(&app, "pq_fail_carol").await;
    let lookup_uri = format!("{KEYS_PATH}/{}/{}", encode_path(&alice.user_id), alice.device_id);

    // Downgrade attempt: a valid hybrid signature over an advertisement that
    // omits both post-quantum algorithms must be rejected and counted.
    let downgrade =
        upload_payload(&alice.user_id, &alice.device_id, &alice.ed_seed, &["m.olm.v1.curve25519-aes-sha2".to_string()]);
    let before = state.services.core.server_metrics.pq_hybrid_downgrade_rejections_total.get();
    let (status, error) = send(&app, "PUT", KEYS_PATH, Some(&alice.token), Some(downgrade)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "downgrade must be rejected: {error}");
    assert!(error["error"].as_str().unwrap_or_default().contains("downgrade"), "{error}");
    assert_eq!(
        state.services.core.server_metrics.pq_hybrid_downgrade_rejections_total.get(),
        before + 1,
        "downgrade rejection must increment the metric"
    );

    // Tampered signature bytes must be rejected.
    let mut tampered = upload_payload(&alice.user_id, &alice.device_id, &alice.ed_seed, &hybrid_algorithms());
    let mut signature = STANDARD.decode(tampered["signature"].as_str().unwrap()).unwrap();
    signature[0] ^= 0x01;
    tampered["signature"] = json!(STANDARD.encode(signature));
    let (status, _) = send(&app, "PUT", KEYS_PATH, Some(&alice.token), Some(tampered)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A signing key whose Ed25519 half is not Alice's device identity is rejected.
    let mismatched = upload_payload(&alice.user_id, &alice.device_id, &[99u8; 32], &hybrid_algorithms());
    let (status, _) = send(&app, "PUT", KEYS_PATH, Some(&alice.token), Some(mismatched)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Alice's valid payload sent with Bob's token must be rejected by device binding.
    let valid = upload_payload(&alice.user_id, &alice.device_id, &alice.ed_seed, &hybrid_algorithms());
    let (status, _) = send(&app, "PUT", KEYS_PATH, Some(&bob.token), Some(valid.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A device with no uploaded Ed25519 identity cannot bind PQ keys.
    let no_identity = upload_payload(&carol.user_id, &carol.device_id, &carol.ed_seed, &hybrid_algorithms());
    let (status, _) = send(&app, "PUT", KEYS_PATH, Some(&carol.token), Some(no_identity)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = send(&app, "GET", &lookup_uri, Some(&alice.token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "failed uploads must not store keys");

    let (status, stored) = send(&app, "PUT", KEYS_PATH, Some(&alice.token), Some(valid)).await;
    assert_eq!(status, StatusCode::OK, "valid upload after failures must succeed: {stored}");
}
