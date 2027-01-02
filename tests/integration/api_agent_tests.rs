//! AI agent capability/provenance transport regression (Top 10 #10).
//!
//! Exercises the disabled-by-default gate, issuer-device-bound registration,
//! server-side authorization/use accounting/revocation, digest-only provenance
//! storage and fail-closed rejection of tampered or misbound artifacts.

use axum::body::Body;
use axum::Router;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey};
use hyper::{Request, StatusCode};
use serde_json::{json, Value};
use synapse_e2ee::agent_capability::{
    sign_capability, sign_provenance, AgentAction, AgentCapabilityClaims, ProvenanceClaims,
};
use synapse_e2ee::signed_json::{canonical_json_bytes, remove_signatures_and_unsigned};
use tower::ServiceExt;

use crate::setup_fresh_test_app_with_raw_config;

const CAPABILITIES_PATH: &str = "/_matrix/vendor/v1/agent/capabilities";
const PROVENANCE_PATH: &str = "/_matrix/vendor/v1/agent/provenance";
const ROOM_ID: &str = "!agentroom:test";

struct TestUser {
    token: String,
    user_id: String,
    device_id: String,
    ed_seed: [u8; 32],
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64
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

fn capability_claims(issuer: &TestUser, agent: &TestUser, token_id: &str) -> AgentCapabilityClaims {
    let now = now_ms();
    AgentCapabilityClaims {
        version: 1,
        token_id: token_id.to_string(),
        issuer_user_id: issuer.user_id.clone(),
        issuer_key_id: format!("ed25519:{}", issuer.device_id),
        agent_user_id: agent.user_id.clone(),
        agent_device_id: agent.device_id.clone(),
        room_id: Some(ROOM_ID.to_string()),
        actions: vec![AgentAction::ReadContext, AgentAction::SendMessage],
        issued_at_ms: now - 10_000,
        expires_at_ms: now + 600_000,
        max_uses: Some(2),
    }
}

fn capability_body(issuer: &TestUser, agent: &TestUser, token_id: &str) -> Value {
    let signed =
        sign_capability(&capability_claims(issuer, agent, token_id), &SigningKey::from_bytes(&issuer.ed_seed)).unwrap();
    json!({ "capability": signed })
}

fn provenance_claims(agent: &TestUser, output_digest: &str) -> ProvenanceClaims {
    ProvenanceClaims {
        version: 1,
        agent_user_id: agent.user_id.clone(),
        agent_device_id: agent.device_id.clone(),
        model_id: "local/offline-template-v1".to_string(),
        prompt_digest: "prompt-digest".to_string(),
        context_digest: "context-digest".to_string(),
        tool_call_digests: vec!["tool-digest".to_string()],
        output_digest: output_digest.to_string(),
        created_at_ms: now_ms(),
    }
}

fn provenance_body(agent: &TestUser, signer_seed: &[u8; 32], output_digest: &str) -> Value {
    let signed =
        sign_provenance(&provenance_claims(agent, output_digest), &SigningKey::from_bytes(signer_seed)).unwrap();
    json!({ "provenance": signed })
}

fn disabled_probe_bodies(alice: &TestUser) -> Vec<(&'static str, String, Option<Value>)> {
    let capability = capability_body(alice, alice, "cap-disabled");
    let provenance = provenance_body(alice, &alice.ed_seed, "digest-disabled");
    vec![
        ("PUT", CAPABILITIES_PATH.to_string(), Some(capability)),
        ("GET", format!("{CAPABILITIES_PATH}/cap-disabled"), None),
        ("POST", format!("{CAPABILITIES_PATH}/cap-disabled/revoke"), None),
        (
            "POST",
            format!("{CAPABILITIES_PATH}/cap-disabled/authorize"),
            Some(json!({ "room_id": ROOM_ID, "action": "read_context" })),
        ),
        ("PUT", PROVENANCE_PATH.to_string(), Some(provenance)),
        ("GET", format!("{PROVENANCE_PATH}/digest-disabled"), None),
    ]
}

#[tokio::test]
async fn agent_routes_are_disabled_by_default() {
    let (app, _state) = setup_fresh_test_app_with_raw_config(|_config| {}).await;
    let alice = register(&app, "agent_off").await;
    for (method, uri, body) in disabled_probe_bodies(&alice) {
        let (status, response) = send(&app, method, &uri, Some(&alice.token), body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri} must be disabled: {response}");
    }
}

#[tokio::test]
async fn agent_capability_register_authorize_and_revoke_round_trip() {
    let (app, _state) = setup_fresh_test_app_with_raw_config(|config| {
        config.agent.enabled = true;
    })
    .await;
    let alice = register(&app, "agent_alice").await;
    let bob = register(&app, "agent_bob").await;
    let carol = register(&app, "agent_carol").await;
    upload_classical_device_keys(&app, &alice).await;
    upload_classical_device_keys(&app, &bob).await;

    let body = capability_body(&alice, &bob, "cap-1");
    let (status, stored) = send(&app, "PUT", CAPABILITIES_PATH, Some(&alice.token), Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "register failed: {stored}");
    assert_eq!(stored["token_id"], "cap-1");
    assert_eq!(stored["uses"], 0);
    assert!(stored["revoked_at_ms"].is_null());
    assert_eq!(stored["capability"], body["capability"]);

    let (status, _) = send(&app, "PUT", CAPABILITIES_PATH, Some(&alice.token), Some(body)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = send(&app, "GET", &format!("{CAPABILITIES_PATH}/cap-1"), Some(&carol.token), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, fetched) = send(&app, "GET", &format!("{CAPABILITIES_PATH}/cap-1"), Some(&bob.token), None).await;
    assert_eq!(status, StatusCode::OK, "agent lookup failed: {fetched}");
    assert_eq!(fetched, stored);

    let authorize_uri = format!("{CAPABILITIES_PATH}/cap-1/authorize");
    let (status, first) = send(
        &app,
        "POST",
        &authorize_uri,
        Some(&bob.token),
        Some(json!({ "room_id": ROOM_ID, "action": "read_context" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "first authorize failed: {first}");
    assert_eq!(first["authorized"], true);
    assert_eq!(first["uses"], 1);
    assert_eq!(first["remaining_uses"], 1);

    let (status, _) = send(
        &app,
        "POST",
        &authorize_uri,
        Some(&bob.token),
        Some(json!({ "room_id": "!other:test", "action": "read_context" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = send(
        &app,
        "POST",
        &authorize_uri,
        Some(&bob.token),
        Some(json!({ "room_id": ROOM_ID, "action": "invoke_tool" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = send(
        &app,
        "POST",
        &authorize_uri,
        Some(&carol.token),
        Some(json!({ "room_id": ROOM_ID, "action": "read_context" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = send(
        &app,
        "POST",
        &authorize_uri,
        Some(&alice.token),
        Some(json!({ "room_id": ROOM_ID, "action": "read_context" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, second) = send(
        &app,
        "POST",
        &authorize_uri,
        Some(&bob.token),
        Some(json!({ "room_id": ROOM_ID, "action": "send_message" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "second authorize failed: {second}");
    assert_eq!(second["uses"], 2);
    assert_eq!(second["remaining_uses"], 0);
    let (status, error) = send(
        &app,
        "POST",
        &authorize_uri,
        Some(&bob.token),
        Some(json!({ "room_id": ROOM_ID, "action": "send_message" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "use limit must fail closed: {error}");
    assert!(error["error"].as_str().unwrap_or_default().contains("use limit"), "{error}");

    // Revocation: only the issuer may revoke; authorization must fail afterwards.
    let revoke_uri = format!("{CAPABILITIES_PATH}/cap-1/revoke");
    let (status, _) = send(&app, "POST", &revoke_uri, Some(&bob.token), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, revoked) = send(&app, "POST", &revoke_uri, Some(&alice.token), None).await;
    assert_eq!(status, StatusCode::OK, "revoke failed: {revoked}");
    assert!(revoked["revoked_at_ms"].as_i64().unwrap() > 0);
    let (status, revoked_again) = send(&app, "POST", &revoke_uri, Some(&alice.token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(revoked_again["revoked_at_ms"], revoked["revoked_at_ms"]);

    let (status, error) = send(
        &app,
        "POST",
        &authorize_uri,
        Some(&bob.token),
        Some(json!({ "room_id": ROOM_ID, "action": "read_context" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "revoked token must fail closed: {error}");
    assert!(error["error"].as_str().unwrap_or_default().contains("revoked"), "{error}");
}

#[tokio::test]
async fn agent_capability_registration_fails_closed_without_storing() {
    let (app, _state) = setup_fresh_test_app_with_raw_config(|config| {
        config.agent.enabled = true;
    })
    .await;
    let alice = register(&app, "agent_bad_alice").await;
    let bob = register(&app, "agent_bad_bob").await;
    upload_classical_device_keys(&app, &alice).await;

    // Tampered claims after signing must be rejected and not stored.
    let mut tampered = capability_body(&alice, &bob, "cap-tampered");
    tampered["capability"]["claims"]["room_id"] = json!(null);
    let (status, _) = send(&app, "PUT", CAPABILITIES_PATH, Some(&alice.token), Some(tampered)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Signed by a different key than the issuer's uploaded identity.
    let other_signer = [99u8; 32];
    let claims = capability_claims(&alice, &bob, "cap-wrong-key");
    let wrong = sign_capability(&claims, &SigningKey::from_bytes(&other_signer)).unwrap();
    let (status, _) =
        send(&app, "PUT", CAPABILITIES_PATH, Some(&alice.token), Some(json!({ "capability": wrong }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A non-issuer submitting the issuer's signed token is rejected.
    let valid = capability_body(&alice, &bob, "cap-not-issuer");
    let (status, _) = send(&app, "PUT", CAPABILITIES_PATH, Some(&bob.token), Some(valid)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // The issuer token device must match the issuer_key_id device.
    let mut claims = capability_claims(&alice, &bob, "cap-wrong-device");
    claims.issuer_key_id = "ed25519:OTHERDEV".to_string();
    let wrong_device = sign_capability(&claims, &SigningKey::from_bytes(&alice.ed_seed)).unwrap();
    let (status, _) =
        send(&app, "PUT", CAPABILITIES_PATH, Some(&alice.token), Some(json!({ "capability": wrong_device }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A malformed issuer_key_id is rejected.
    let mut claims = capability_claims(&alice, &bob, "cap-bad-key-id");
    claims.issuer_key_id = "curve25519:ALICE".to_string();
    let bad_key_id = sign_capability(&claims, &SigningKey::from_bytes(&alice.ed_seed)).unwrap();
    let (status, _) =
        send(&app, "PUT", CAPABILITIES_PATH, Some(&alice.token), Some(json!({ "capability": bad_key_id }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // An already-expired token is rejected at registration.
    let mut claims = capability_claims(&alice, &bob, "cap-expired");
    claims.issued_at_ms = now_ms() - 20_000;
    claims.expires_at_ms = now_ms() - 10_000;
    let expired = sign_capability(&claims, &SigningKey::from_bytes(&alice.ed_seed)).unwrap();
    let (status, error) =
        send(&app, "PUT", CAPABILITIES_PATH, Some(&alice.token), Some(json!({ "capability": expired }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(error["error"].as_str().unwrap_or_default().contains("expired"), "{error}");

    for token_id in ["cap-tampered", "cap-wrong-key", "cap-not-issuer", "cap-wrong-device", "cap-expired"] {
        let (status, _) = send(&app, "GET", &format!("{CAPABILITIES_PATH}/{token_id}"), Some(&alice.token), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{token_id} must not be stored after rejection");
    }
}

#[tokio::test]
async fn agent_provenance_store_and_lookup_round_trip() {
    let (app, _state) = setup_fresh_test_app_with_raw_config(|config| {
        config.agent.enabled = true;
    })
    .await;
    let alice = register(&app, "agent_prov_alice").await;
    let bob = register(&app, "agent_prov_bob").await;
    let carol = register(&app, "agent_prov_carol").await;
    upload_classical_device_keys(&app, &alice).await;
    upload_classical_device_keys(&app, &bob).await;

    let output_digest = "a".repeat(64);
    let body = provenance_body(&bob, &bob.ed_seed, &output_digest);
    let (status, stored) = send(&app, "PUT", PROVENANCE_PATH, Some(&bob.token), Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "provenance store failed: {stored}");
    assert_eq!(stored["output_digest"], output_digest);
    assert_eq!(stored["provenance"], body["provenance"]);

    let lookup_uri = format!("{PROVENANCE_PATH}/{output_digest}");
    let (status, fetched) = send(&app, "GET", &lookup_uri, Some(&alice.token), None).await;
    assert_eq!(status, StatusCode::OK, "provenance lookup failed: {fetched}");
    assert_eq!(fetched, stored);

    // Identical retry is idempotent.
    let (status, repeated) = send(&app, "PUT", PROVENANCE_PATH, Some(&bob.token), Some(body)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(repeated, stored);

    // Conflicting provenance for the same output digest is rejected.
    let mut conflicting_claims = provenance_claims(&bob, &output_digest);
    conflicting_claims.model_id = "local/other-model".to_string();
    let conflicting = sign_provenance(&conflicting_claims, &SigningKey::from_bytes(&bob.ed_seed)).unwrap();
    let (status, _) =
        send(&app, "PUT", PROVENANCE_PATH, Some(&bob.token), Some(json!({ "provenance": conflicting }))).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // A third party cannot submit provenance in the agent's name.
    let foreign_digest = "b".repeat(64);
    let foreign = provenance_body(&bob, &bob.ed_seed, &foreign_digest);
    let (status, _) = send(&app, "PUT", PROVENANCE_PATH, Some(&carol.token), Some(foreign.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = send(&app, "PUT", PROVENANCE_PATH, Some(&alice.token), Some(foreign)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Device mismatch between access token and provenance claims is rejected.
    let mut other_device = provenance_claims(&bob, &"c".repeat(64));
    other_device.agent_device_id = "OTHERDEV".to_string();
    let other_device = sign_provenance(&other_device, &SigningKey::from_bytes(&bob.ed_seed)).unwrap();
    let (status, _) =
        send(&app, "PUT", PROVENANCE_PATH, Some(&bob.token), Some(json!({ "provenance": other_device }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Tampered provenance and provenance signed by a non-agent key fail closed.
    let tampered_digest = "d".repeat(64);
    let mut tampered = provenance_body(&bob, &bob.ed_seed, &tampered_digest);
    tampered["provenance"]["claims"]["model_id"] = json!("local/tampered-model");
    let (status, _) = send(&app, "PUT", PROVENANCE_PATH, Some(&bob.token), Some(tampered)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let wrong_key_digest = "e".repeat(64);
    let wrong_key = provenance_body(&bob, &alice.ed_seed, &wrong_key_digest);
    let (status, _) = send(&app, "PUT", PROVENANCE_PATH, Some(&bob.token), Some(wrong_key)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    for digest in [foreign_digest.clone(), "c".repeat(64), tampered_digest.clone(), wrong_key_digest.clone()] {
        let (status, _) = send(&app, "GET", &format!("{PROVENANCE_PATH}/{digest}"), Some(&alice.token), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "rejected provenance {digest} must not be stored");
    }

    let (status, _) =
        send(&app, "GET", &format!("{PROVENANCE_PATH}/{}", "f".repeat(64)), Some(&alice.token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
