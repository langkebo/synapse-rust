//! B13-6: inbound federated read receipts must start the burn countdown.
//!
//! The local `/receipt` path has always scheduled the burn; the inbound
//! `m.receipt` EDU path used to only persist the receipt, so a "read" coming
//! from the peer's homeserver never armed the timer. These tests drive the real
//! signed federation transaction route end to end:
//!
//! EDU -> `burn_after_read_pending` row -> expiry sweep -> redaction as author.
//!
//! They also pin the two guards added alongside the wiring:
//! * non-members cannot burn messages they never joined (B19);
//! * `m.read.private` is never federated, so it cannot burn either (B13-4);
//! * terminal registry rows (`redacted` / `cancelled`) are not resurrected by a
//!   late receipt.
//!
//! Each test runs on its own isolated, migrated schema (`TestContext`).

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use base64::engine::general_purpose::STANDARD_NO_PAD;
use base64::Engine as _;
use serde_json::{json, Value};
use synapse_services::burn_after_read_service::BurnRolloutConfig;
use tower::ServiceExt;

use super::api_burn_after_read_redaction_tests::{
    burn_force_expire, burn_private_friends_room, burn_redacting_service, burn_redaction_state, burn_send_message,
    burn_service,
};
use super::api_federation_transaction_tests::{build_federation_txn_app, signed_federation_request};

const KEY_ID: &str = "ed25519:federated_burn_receipt";
const KEY_SEED: [u8; 32] = [83u8; 32];
const TTL_MS: i64 = 60_000;

fn test_signing_key() -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&KEY_SEED)
}

/// Build the `m.receipt` EDU content object: `{room_id: {type: {user: {...}}}}`.
fn receipt_content(room_id: &str, event_ids: &[&str], receipt_type: &str, user_id: &str) -> Value {
    let mut users = serde_json::Map::new();
    users.insert(user_id.to_string(), json!({ "event_ids": event_ids, "data": { "ts": 1_700_000_000_000i64 } }));
    let mut by_type = serde_json::Map::new();
    by_type.insert(receipt_type.to_string(), Value::Object(users));
    let mut by_room = serde_json::Map::new();
    by_room.insert(room_id.to_string(), Value::Object(by_type));
    Value::Object(by_room)
}

/// Send one signed federation transaction carrying a single `m.receipt` EDU.
async fn send_receipt_edu(app: axum::Router, txn_id: &str, content: Value) -> StatusCode {
    let body = json!({
        "origin": "localhost",
        "pdus": [],
        "edus": [{ "edu_type": "m.receipt", "content": content }],
    });
    let request = signed_federation_request(
        "PUT",
        &format!("/_matrix/federation/v1/send/{txn_id}"),
        "localhost",
        KEY_ID,
        &test_signing_key(),
        Some(&body),
    );
    ServiceExt::<Request<Body>>::oneshot(app, request)
        .await
        .expect("the router must answer the federation transaction")
        .status()
}

async fn pending_count(pool: &sqlx::PgPool, event_id: &str, user_id: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM burn_after_read_pending WHERE event_id = $1 AND user_id = $2")
        .bind(event_id)
        .bind(user_id)
        .fetch_one(pool)
        .await
        .expect("counting burn pending rows must succeed")
}

async fn receipt_count(pool: &sqlx::PgPool, event_id: &str, user_id: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM event_receipts WHERE event_id = $1 AND user_id = $2")
        .bind(event_id)
        .bind(user_id)
        .fetch_one(pool)
        .await
        .expect("counting receipts must succeed")
}

/// Happy path: a joined reader's federated `m.read` arms the timer, and once it
/// expires the message is redacted as the original author.
#[tokio::test]
async fn federated_receipt_edu_starts_burn_and_redacts_on_expiry() {
    let Some(ctx) = super::TestContext::new().await else {
        return;
    };
    let app =
        build_federation_txn_app(ctx.pool.clone(), KEY_ID, &STANDARD_NO_PAD.encode(test_signing_key().to_bytes()))
            .await;
    let (room_id, sender_token, sender_id, _reader_token, reader_id) = burn_private_friends_room(&app).await;
    let event_id = burn_send_message(&app, &sender_token, &room_id).await;

    // What `/burn/track` does for a real send: register the per-message TTL.
    burn_service(&ctx.pool)
        .register_burn_event(&event_id, &room_id, &sender_id, TTL_MS)
        .await
        .expect("registering the burn TTL must succeed");
    assert_eq!(pending_count(&ctx.pool, &event_id, &reader_id).await, 0, "no countdown before the receipt");

    let status =
        send_receipt_edu(app, "federated_burn_read", receipt_content(&room_id, &[&event_id], "m.read", &reader_id))
            .await;
    assert_eq!(status, StatusCode::OK, "the signed transaction must be accepted");

    assert_eq!(
        pending_count(&ctx.pool, &event_id, &reader_id).await,
        1,
        "a federated read receipt must schedule exactly one burn for the reader"
    );

    let delete_ts: i64 =
        sqlx::query_scalar("SELECT delete_ts FROM burn_after_read_pending WHERE event_id = $1 AND user_id = $2")
            .bind(&event_id)
            .bind(&reader_id)
            .fetch_one(&*ctx.pool)
            .await
            .expect("the pending row must expose its deadline");
    let now = synapse_common::current_timestamp_millis();
    assert!(
        (now + TTL_MS - 5_000..=now + TTL_MS + 5_000).contains(&delete_ts),
        "the countdown must use the registered {TTL_MS}ms TTL, got delete_ts={delete_ts} (now={now})"
    );

    burn_force_expire(&ctx.pool, &event_id).await;
    let service = burn_redacting_service(
        &ctx,
        BurnRolloutConfig { enabled: true, dry_run: false, media_grace_ms: 86_400_000, ..Default::default() },
        &sender_id,
    );
    let expired = service.process_expired_burns().await.expect("the sweep must succeed");
    assert_eq!(expired.len(), 1, "the federated pending row must expire");

    let redacted = service.process_burn_redactions().await.expect("the redaction pass must succeed");
    assert_eq!(redacted, vec![event_id.clone()], "the expired event must be redacted exactly once");

    let (is_redacted, redacted_by) = burn_redaction_state(&ctx.pool, &event_id).await;
    assert!(is_redacted, "an expired burn in an eligible DM must be redacted");

    let redaction_event_id = redacted_by.expect("a redacted event must reference its redaction event");
    let redaction_sender: Option<String> = sqlx::query_scalar("SELECT sender FROM events WHERE event_id = $1")
        .bind(&redaction_event_id)
        .fetch_optional(&*ctx.pool)
        .await
        .expect("reading the redaction event must succeed");
    assert_eq!(
        redaction_sender.as_deref(),
        Some(sender_id.as_str()),
        "the redaction must be authored by the original sender, never by the reader"
    );
}

/// B19: a receipt reported for a user who never joined the room cannot burn.
#[tokio::test]
async fn federated_receipt_edu_from_non_member_is_dropped() {
    let Some(ctx) = super::TestContext::new().await else {
        return;
    };
    let app =
        build_federation_txn_app(ctx.pool.clone(), KEY_ID, &STANDARD_NO_PAD.encode(test_signing_key().to_bytes()))
            .await;
    let (room_id, sender_token, sender_id, _reader_token, _reader_id) = burn_private_friends_room(&app).await;
    let event_id = burn_send_message(&app, &sender_token, &room_id).await;
    burn_service(&ctx.pool)
        .register_burn_event(&event_id, &room_id, &sender_id, TTL_MS)
        .await
        .expect("registering the burn TTL must succeed");

    let (_outsider_token, outsider_id) =
        super::api_burn_after_read_redaction_tests::burn_register_user(&app, "burn_fed_outsider").await;

    let status = send_receipt_edu(
        app,
        "federated_burn_outsider",
        receipt_content(&room_id, &[&event_id], "m.read", &outsider_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the transaction itself is still accepted");

    assert_eq!(
        pending_count(&ctx.pool, &event_id, &outsider_id).await,
        0,
        "a non-member receipt must not schedule a burn"
    );
    assert_eq!(
        receipt_count(&ctx.pool, &event_id, &outsider_id).await,
        0,
        "the receipt must be dropped before persisting, not just before scheduling"
    );
}

/// B13-4 / MSC2285: `m.read.private` is never federated, so it must not burn.
#[tokio::test]
async fn federated_private_receipt_edu_never_starts_burn() {
    let Some(ctx) = super::TestContext::new().await else {
        return;
    };
    let app =
        build_federation_txn_app(ctx.pool.clone(), KEY_ID, &STANDARD_NO_PAD.encode(test_signing_key().to_bytes()))
            .await;
    let (room_id, sender_token, sender_id, _reader_token, reader_id) = burn_private_friends_room(&app).await;
    let event_id = burn_send_message(&app, &sender_token, &room_id).await;
    burn_service(&ctx.pool)
        .register_burn_event(&event_id, &room_id, &sender_id, TTL_MS)
        .await
        .expect("registering the burn TTL must succeed");

    let status = send_receipt_edu(
        app,
        "federated_burn_private",
        receipt_content(&room_id, &[&event_id], "m.read.private", &reader_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    assert_eq!(
        pending_count(&ctx.pool, &event_id, &reader_id).await,
        0,
        "an illegally federated private receipt must not schedule a burn"
    );
    assert_eq!(
        receipt_count(&ctx.pool, &event_id, &reader_id).await,
        0,
        "an illegally federated private receipt must not be persisted"
    );
}

/// Terminal registry rows must not be resurrected by a late federated receipt.
#[tokio::test]
async fn federated_receipt_edu_does_not_resurrect_terminal_burns() {
    let Some(ctx) = super::TestContext::new().await else {
        return;
    };
    let app =
        build_federation_txn_app(ctx.pool.clone(), KEY_ID, &STANDARD_NO_PAD.encode(test_signing_key().to_bytes()))
            .await;
    let (room_id, sender_token, sender_id, _reader_token, reader_id) = burn_private_friends_room(&app).await;
    let redacted_event = burn_send_message(&app, &sender_token, &room_id).await;
    let cancelled_event = burn_send_message(&app, &sender_token, &room_id).await;

    let service = burn_service(&ctx.pool);
    for event_id in [&redacted_event, &cancelled_event] {
        service
            .register_burn_event(event_id, &room_id, &sender_id, TTL_MS)
            .await
            .expect("registering the burn TTL must succeed");
    }
    sqlx::query("UPDATE burn_events SET state = 'redacted' WHERE event_id = $1")
        .bind(&redacted_event)
        .execute(&*ctx.pool)
        .await
        .expect("marking the registry row redacted must succeed");
    sqlx::query("UPDATE burn_events SET state = 'cancelled' WHERE event_id = $1")
        .bind(&cancelled_event)
        .execute(&*ctx.pool)
        .await
        .expect("marking the registry row cancelled must succeed");

    let status = send_receipt_edu(
        app,
        "federated_burn_terminal",
        receipt_content(&room_id, &[&redacted_event, &cancelled_event], "m.read", &reader_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    for event_id in [&redacted_event, &cancelled_event] {
        assert_eq!(
            pending_count(&ctx.pool, event_id, &reader_id).await,
            0,
            "a terminal burn ({event_id}) must not be scheduled again by a late receipt"
        );
    }
    // The receipt itself is still recorded; only the burn countdown is skipped.
    // `add_receipt` keeps a single current position per (room, user, receipt_type),
    // so the last event in the EDU wins and the earlier one is deleted by design.
    assert_eq!(receipt_count(&ctx.pool, &redacted_event, &reader_id).await, 0);
    assert_eq!(receipt_count(&ctx.pool, &cancelled_event, &reader_id).await, 1);
}
