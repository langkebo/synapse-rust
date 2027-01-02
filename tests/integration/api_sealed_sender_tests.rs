//! Sealed sender delivery route wiring regression (Top 10 #8).
//!
//! Exercises the disabled-by-default gate and the full authenticated key/token
//! lifecycle plus unauthenticated opaque-token delivery and inbox claim.

use axum::body::Body;
use axum::Router;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use hyper::{Request, StatusCode};
use serde_json::{json, Value};
use synapse_e2ee::sealed_sender::{open_envelope, seal_envelope, SealedEnvelope, SealedPayload, SealedSenderKeys};
use tower::ServiceExt;

use crate::setup_fresh_test_app_with_raw_config;

const KEY_PATH: &str = "/_matrix/vendor/v1/sealed_sender/key";
const TOKEN_PATH: &str = "/_matrix/vendor/v1/sealed_sender/token";
const DELIVER_PATH: &str = "/_matrix/vendor/v1/sealed_sender/deliver";
const CLAIM_PATH: &str = "/_matrix/vendor/v1/sealed_sender/inbox/claim";
const REPORT_PATH: &str = "/_matrix/vendor/v1/sealed_sender/report";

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
    let bytes = axum::body::to_bytes(response.into_body(), 2 * 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    (status, json)
}

async fn register(app: &Router, prefix: &str) -> (String, String) {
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
    (body["access_token"].as_str().unwrap().to_string(), body["user_id"].as_str().unwrap().to_string())
}

fn encode_path(value: &str) -> String {
    value.replace('@', "%40").replace(':', "%3A")
}

fn payload(sender: &str, room_id: &str) -> SealedPayload {
    SealedPayload {
        version: 1,
        sender_user_id: sender.to_string(),
        sender_device_id: "DEV1".to_string(),
        room_id: room_id.to_string(),
        event_type: "m.room.message".to_string(),
        timestamp_ms: 1_700_000_000_000,
        content: "{\"msgtype\":\"m.text\",\"body\":\"sealed hello\"}".to_string(),
    }
}

async fn create_room(app: &Router, token: &str) -> String {
    let (status, body) = send(app, "POST", "/_matrix/client/v3/createRoom", Some(token), Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK, "createRoom failed: {body}");
    body["room_id"].as_str().expect("room_id").to_string()
}

#[tokio::test]
async fn sealed_sender_routes_are_disabled_by_default() {
    let (app, _state) = setup_fresh_test_app_with_raw_config(|_config| {}).await;
    let (bob_token, _) = register(&app, "sealed_off").await;
    let keys = SealedSenderKeys::from_seed([3u8; 32]);
    let envelope =
        seal_envelope(&keys.public_key(), &payload("@alice:test", "!room:test"), "bogus-token").expect("seal bogus");

    let (status, _) = send(&app, "POST", TOKEN_PATH, Some(&bob_token), Some(json!({ "room_id": "!room:test" }))).await;
    assert!(status == StatusCode::NOT_FOUND || status == StatusCode::BAD_REQUEST, "unexpected: {status}");
    let (status, body) = send(&app, "POST", DELIVER_PATH, None, Some(serde_json::to_value(envelope).unwrap())).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "disabled delivery must be 404: {body}");
    let (status, body) = send(
        &app,
        "POST",
        REPORT_PATH,
        Some(&bob_token),
        Some(json!({ "token_id": "tok", "room_id": "!room:test", "reason": "spam" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "disabled abuse report must be 404: {body}");
}

#[tokio::test]
async fn sealed_sender_delivery_round_trip_and_fail_closed_replay() {
    let (app, _state) = setup_fresh_test_app_with_raw_config(|config| {
        config.sealed_sender.enabled = true;
        config.sealed_sender.token_ttl_secs = 60;
        config.sealed_sender.token_max_uses = 1;
        config.sealed_sender.tokens_per_window = 60;
        config.sealed_sender.max_pending_per_recipient = 2;
    })
    .await;
    let (bob_token, bob_id) = register(&app, "sealed_bob").await;
    let (alice_token, alice_id) = register(&app, "sealed_alice").await;
    let room_id = create_room(&app, &bob_token).await;
    let keys = SealedSenderKeys::from_seed([9u8; 32]);
    let public_key = STANDARD.encode(keys.public_key());

    let (status, body) = send(&app, "PUT", KEY_PATH, Some(&bob_token), Some(json!({ "key": public_key }))).await;
    assert_eq!(status, StatusCode::OK, "publish key failed: {body}");
    let key_path = format!("{KEY_PATH}/{}", encode_path(&bob_id));
    let (status, body) = send(&app, "GET", &key_path, Some(&alice_token), None).await;
    assert_eq!(status, StatusCode::OK, "get key failed: {body}");
    assert_eq!(body["key"], public_key);

    let (status, body) = send(&app, "POST", TOKEN_PATH, Some(&bob_token), Some(json!({ "room_id": room_id }))).await;
    assert_eq!(status, StatusCode::OK, "issue token failed: {body}");
    let token = body["token"].as_str().unwrap().to_string();
    let token_id = body["token_id"].as_str().unwrap().to_string();
    assert!(body["expires_at_ms"].as_i64().unwrap() > 0);

    let envelope = seal_envelope(&keys.public_key(), &payload(&alice_id, &room_id), &token).expect("seal");
    let wire = serde_json::to_value(&envelope).unwrap();
    let wire_text = wire.to_string();
    assert!(!wire_text.contains(&alice_id));
    assert!(!wire_text.contains(&room_id));
    assert_eq!(wire.as_object().unwrap().len(), 3);

    let (status, body) = send(&app, "POST", DELIVER_PATH, None, Some(wire.clone())).await;
    assert_eq!(status, StatusCode::OK, "deliver failed: {body}");
    assert_eq!(body["accepted"], true);
    assert_eq!(body["token_id"], token_id);
    assert_eq!(body["remaining_uses"], 0);

    let (status, body) = send(&app, "POST", DELIVER_PATH, None, Some(wire)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "replay must be rejected: {body}");
    assert_eq!(body["errcode"], "M_UNKNOWN_TOKEN");

    // Recipient-only abuse report: matches the delivery log and echoes no sender/token.
    let (status, body) = send(
        &app,
        "POST",
        REPORT_PATH,
        Some(&alice_token),
        Some(json!({
            "token_id": token_id,
            "room_id": room_id,
            "reason": "spam"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "non-recipient report must fail closed: {body}");
    let (status, body) = send(
        &app,
        "POST",
        REPORT_PATH,
        Some(&bob_token),
        Some(json!({
            "token_id": token_id,
            "room_id": room_id,
            "event_id": "$evt:test",
            "reason": "spam"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "report failed: {body}");
    assert_eq!(body["reported"], true);
    assert_eq!(body["token_id"], token_id);
    assert_eq!(body["room_id"], room_id);
    assert!(!body["report_id"].as_str().unwrap_or_default().is_empty());
    assert!(!body.to_string().contains(&alice_id));
    assert!(!body.to_string().contains(&token));

    let (status, body) = send(&app, "POST", CLAIM_PATH, Some(&bob_token), None).await;
    assert_eq!(status, StatusCode::OK, "claim failed: {body}");
    let messages = body["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["room_id"], room_id);
    let claimed: SealedEnvelope = serde_json::from_value(messages[0]["envelope"].clone()).unwrap();
    let opened = open_envelope(&keys, &claimed, &room_id).expect("open");
    assert_eq!(opened.sender_user_id, alice_id);
    assert_eq!(opened.content, payload(&alice_id, &room_id).content);

    let (_, body) = send(&app, "POST", CLAIM_PATH, Some(&alice_token), None).await;
    assert_eq!(body["messages"].as_array().unwrap().len(), 0);
    let (_, body) = send(&app, "POST", CLAIM_PATH, Some(&bob_token), None).await;
    assert_eq!(body["messages"].as_array().unwrap().len(), 0);

    let (status, body) = send(&app, "POST", TOKEN_PATH, Some(&bob_token), Some(json!({ "room_id": room_id }))).await;
    assert_eq!(status, StatusCode::OK, "second token failed: {body}");
    let second_token = body["token"].as_str().unwrap().to_string();
    let second_id = body["token_id"].as_str().unwrap().to_string();
    let revoke_path = format!("{TOKEN_PATH}/{second_id}/revoke");
    let (status, body) = send(&app, "POST", &revoke_path, Some(&bob_token), Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK, "revoke failed: {body}");
    let revoked_envelope =
        seal_envelope(&keys.public_key(), &payload(&alice_id, &room_id), &second_token).expect("seal revoked");
    let (status, body) =
        send(&app, "POST", DELIVER_PATH, None, Some(serde_json::to_value(revoked_envelope).unwrap())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "revoked token must fail: {body}");
}
