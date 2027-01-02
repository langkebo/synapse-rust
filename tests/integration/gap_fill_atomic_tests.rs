//! Regression coverage for gap-fill batch atomicity and `m.room.create` origin authorization.
//!
//! Security audit follow-up: gap-fill must validate every fetched event before persisting any of
//! them, and `m.room.create` must not be exempt from the origin-in-room check.

use std::sync::Arc;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use synapse_common::pdu::{build_pdu, PduParts};
use synapse_federation::event_finalize::finalize_local_pdu;
use synapse_federation::test_mocks::MockFederationClient;
use synapse_services::federation_inbound::{fill_missing_prev_events, GapFillRequest, InboundPduVerifier};
use tower::ServiceExt;

struct AcceptAllVerifier;

#[async_trait::async_trait]
impl InboundPduVerifier for AcceptAllVerifier {
    async fn verify_pdu_signature(&self, _room_version: &str, _pdu: &Value) -> Result<(), String> {
        Ok(())
    }
}

async fn register_user(app: &axum::Router, username: &str) -> (String, String) {
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/register")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "username": format!("{}_{}", username, rand::random::<u32>()),
                "password": "Password123!",
                "auth": { "type": "m.login.dummy" }
            })
            .to_string(),
        ))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    (json["access_token"].as_str().unwrap().to_string(), json["user_id"].as_str().unwrap().to_string())
}

async fn create_room_with_version(app: &axum::Router, token: &str, room_version: &str) -> String {
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/createRoom")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "preset": "public_chat", "room_version": room_version }).to_string()))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    json["room_id"].as_str().unwrap().to_string()
}

fn pdu_with_id(parts: &PduParts<'_>, signing_origin: &str) -> (String, Value) {
    let finalized = finalize_local_pdu(parts).expect("finalize pdu");
    let mut pdu = build_pdu(parts);
    let object = pdu.as_object_mut().expect("pdu object");
    object.insert("hashes".to_string(), finalized.hashes);
    object.insert("signatures".to_string(), json!({ signing_origin: { "ed25519:test": "AA" } }));
    (finalized.event_id, pdu)
}

#[tokio::test]
async fn gap_fill_rejects_entire_batch_when_one_event_is_unauthorized() {
    let (app, state) = super::setup_fresh_test_app_with_raw_config(|_| {}).await;
    let (owner_token, owner_id) = register_user(&app, "gap_batch_owner").await;
    let (_outsider_token, outsider_id) = register_user(&app, "gap_batch_outsider").await;
    let room_id = create_room_with_version(&app, &owner_token, "12").await;
    let room_service = state.services.rooms.room_service.clone();
    let create_event_id =
        room_service.messaging().get_room_create_event_id(&room_id).await.unwrap().expect("room create event id");

    let prev = vec![create_event_id.clone()];
    let auth = vec![create_event_id.clone()];
    let now = chrono::Utc::now().timestamp_millis();
    let valid_content = json!({ "topic": "valid-gap-topic" });
    let valid_parts = PduParts {
        room_version: "12",
        event_id: None,
        room_id: &room_id,
        sender: &owner_id,
        event_type: "m.room.topic",
        content: &valid_content,
        state_key: Some(""),
        origin_server_ts: now,
        origin: "localhost",
        depth: 5,
        prev_events: &prev,
        auth_events: &auth,
        redacts: None,
    };
    let (valid_id, valid_pdu) = pdu_with_id(&valid_parts, "localhost");
    let invalid_content = json!({ "topic": "unauthorized-gap-topic" });
    let invalid_parts = PduParts {
        room_version: "12",
        event_id: None,
        room_id: &room_id,
        sender: &outsider_id,
        event_type: "m.room.topic",
        content: &invalid_content,
        state_key: Some(""),
        origin_server_ts: now,
        origin: "localhost",
        depth: 5,
        prev_events: &prev,
        auth_events: &auth,
        redacts: None,
    };
    let (invalid_id, invalid_pdu) = pdu_with_id(&invalid_parts, "localhost");

    let mock = Arc::new(MockFederationClient::new("localhost"));
    mock.seed_missing_events(&room_id, json!({ "events": [valid_pdu, invalid_pdu] })).await;

    let prev_events = vec![valid_id.clone(), invalid_id.clone()];
    fill_missing_prev_events(GapFillRequest {
        room_service: &room_service,
        space_service: state.services.rooms.space_service.as_ref(),
        room_auth: state.services.core.room_auth.as_ref(),
        federation_client: mock.as_ref(),
        verifier: &AcceptAllVerifier,
        room_version: "12",
        origin: "localhost",
        room_id: &room_id,
        prev_events: &prev_events,
        event_id: "$referencing_gap_event",
        request_id: "req-gap-batch",
        txn_id: "txn-gap-batch",
    })
    .await
    .expect("gap-fill failure is non-fatal");

    assert!(
        room_service.messaging().get_event_record(&valid_id).await.unwrap().is_none(),
        "a valid event at the head of the batch must not persist when a later event fails authorization"
    );
    assert!(room_service.messaging().get_event_record(&invalid_id).await.unwrap().is_none());
}

#[tokio::test]
async fn gap_fill_rejects_create_event_from_origin_outside_room() {
    let (app, state) = super::setup_fresh_test_app_with_raw_config(|_| {}).await;
    let (owner_token, _owner_id) = register_user(&app, "gap_create_owner").await;
    let room_id = create_room_with_version(&app, &owner_token, "12").await;
    let room_service = state.services.rooms.room_service.clone();

    // Lower the required power level for m.room.create below the non-member floor (-1),
    // so the only remaining guard is the origin-in-room check that previously exempted
    // m.room.create.
    let power_levels_request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/client/v3/rooms/{room_id}/state/m.room.power_levels/"))
        .header("Authorization", format!("Bearer {owner_token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "events": { "m.room.create": -100 },
                "state_default": 50,
                "users_default": 0,
                "ban": 50,
                "kick": 50,
                "redact": 50,
                "invite": 0
            })
            .to_string(),
        ))
        .unwrap();
    let power_levels_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), power_levels_request).await.unwrap();
    let power_levels_status = power_levels_response.status();
    let power_levels_body = axum::body::to_bytes(power_levels_response.into_body(), 4096).await.unwrap();
    assert_eq!(power_levels_status, StatusCode::OK, "body: {}", String::from_utf8_lossy(&power_levels_body));

    // A legacy-version create event carries room_id explicitly, so the envelope check
    // on room identity passes and the origin-in-room guard is the control under test.
    let attacker = "@attacker:evil.example";
    let content = json!({ "creator": attacker, "room_version": "10" });
    let empty: Vec<String> = Vec::new();
    let parts = PduParts {
        room_version: "10",
        event_id: None,
        room_id: &room_id,
        sender: attacker,
        event_type: "m.room.create",
        content: &content,
        state_key: Some(""),
        origin_server_ts: chrono::Utc::now().timestamp_millis(),
        origin: "evil.example",
        depth: 0,
        prev_events: &empty,
        auth_events: &empty,
        redacts: None,
    };
    let (evil_create_id, evil_create_pdu) = pdu_with_id(&parts, "evil.example");

    let mock = Arc::new(MockFederationClient::new("localhost"));
    mock.seed_missing_events(&room_id, json!({ "events": [evil_create_pdu] })).await;

    let prev_events = vec![evil_create_id.clone()];
    fill_missing_prev_events(GapFillRequest {
        room_service: &room_service,
        space_service: state.services.rooms.space_service.as_ref(),
        room_auth: state.services.core.room_auth.as_ref(),
        federation_client: mock.as_ref(),
        verifier: &AcceptAllVerifier,
        room_version: "10",
        origin: "evil.example",
        room_id: &room_id,
        prev_events: &prev_events,
        event_id: "$referencing_create_gap_event",
        request_id: "req-gap-create",
        txn_id: "txn-gap-create",
    })
    .await
    .expect("gap-fill failure is non-fatal");

    assert!(
        room_service.messaging().get_event_record(&evil_create_id).await.unwrap().is_none(),
        "m.room.create from an origin with no member in the room must be rejected in gap-fill"
    );
}

#[tokio::test]
async fn gap_fill_rejects_space_room_invite_from_non_creator() {
    let (app, state) = super::setup_fresh_test_app_with_raw_config(|_| {}).await;
    let (owner_token, _owner_id) = register_user(&app, "gap_space_owner").await;
    let (member_token, member_id) = register_user(&app, "gap_space_member").await;
    let (_invitee_token, invitee_id) = register_user(&app, "gap_space_invitee").await;
    let room_id = create_room_with_version(&app, &owner_token, "12").await;
    let room_service = state.services.rooms.room_service.clone();
    let create_event_id =
        room_service.messaging().get_room_create_event_id(&room_id).await.unwrap().expect("room create event id");

    let join_request = Request::builder()
        .method("POST")
        .uri(format!("/_matrix/client/v3/rooms/{room_id}/join"))
        .header("Authorization", format!("Bearer {member_token}"))
        .header("Content-Type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let join_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), join_request).await.unwrap();
    assert_eq!(join_response.status(), StatusCode::OK, "non-creator member must be able to join the public room");

    let space_request = Request::builder()
        .method("POST")
        .uri("/_matrix/vendor/v1/spaces")
        .header("Authorization", format!("Bearer {owner_token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "room_id": room_id,
                "name": "Gap Fill Space",
                "join_rule": "public",
                "visibility": "public",
                "is_public": true
            })
            .to_string(),
        ))
        .unwrap();
    let space_response = ServiceExt::<Request<Body>>::oneshot(app, space_request).await.unwrap();
    assert_eq!(space_response.status(), StatusCode::CREATED, "registering the room as a space must succeed");

    let invite_content = json!({ "membership": "invite" });
    let prev = vec![create_event_id.clone()];
    let auth = vec![create_event_id.clone()];
    let parts = PduParts {
        room_version: "12",
        event_id: None,
        room_id: &room_id,
        sender: &member_id,
        event_type: "m.room.member",
        content: &invite_content,
        state_key: Some(&invitee_id),
        origin_server_ts: chrono::Utc::now().timestamp_millis(),
        origin: "localhost",
        depth: 5,
        prev_events: &prev,
        auth_events: &auth,
        redacts: None,
    };
    let (invite_id, invite_pdu) = pdu_with_id(&parts, "localhost");

    let mock = Arc::new(MockFederationClient::new("localhost"));
    mock.seed_missing_events(&room_id, json!({ "events": [invite_pdu] })).await;

    let prev_events = vec![invite_id.clone()];
    fill_missing_prev_events(GapFillRequest {
        room_service: &room_service,
        space_service: state.services.rooms.space_service.as_ref(),
        room_auth: state.services.core.room_auth.as_ref(),
        federation_client: mock.as_ref(),
        verifier: &AcceptAllVerifier,
        room_version: "12",
        origin: "localhost",
        room_id: &room_id,
        prev_events: &prev_events,
        event_id: "$referencing_space_invite_gap_event",
        request_id: "req-gap-space-invite",
        txn_id: "txn-gap-space-invite",
    })
    .await
    .expect("gap-fill failure is non-fatal");

    assert!(
        room_service.messaging().get_event_record(&invite_id).await.unwrap().is_none(),
        "gap-filled invite from a non-creator member into a space room must be rejected"
    );
}
