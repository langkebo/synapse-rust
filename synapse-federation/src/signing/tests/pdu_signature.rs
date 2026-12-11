use super::*;

// ── sender_server_name tests ─────────────────────────────────────

#[test]
fn test_sender_server_name_valid() {
    assert_eq!(sender_server_name("@user:example.com"), Some("example.com"));
    assert_eq!(sender_server_name("@alice:matrix.org"), Some("matrix.org"));
}

#[test]
fn test_sender_server_name_invalid() {
    assert_eq!(sender_server_name("not_an_mxid"), None);
    assert_eq!(sender_server_name("@no_colon"), None);
    assert_eq!(sender_server_name("@user:"), None); // empty server name
    assert_eq!(sender_server_name(""), None);
}

// ── verify_pdu_signature_with_client tests ───────────────────────

#[tokio::test]
async fn test_verify_pdu_signature_valid() {
    let (secret_b64, signing_key) = generate_test_key();
    let server_name = "example.com";
    let key_id = "ed25519:1";

    let mut pdu = serde_json::json!({
        "event_id": "$evt:example.com",
        "type": "m.room.message",
        "room_id": "!room:example.com",
        "sender": "@user:example.com",
        "content": {"body": "hello"},
        "origin": "example.com",
        "origin_server_ts": 1000,
    });
    sign_pdu(server_name, key_id, &secret_b64, &mut pdu);

    let mock = MockFederationClient::new("local.test");
    mock.seed_server_keys(server_name, make_server_keys(server_name, key_id, &signing_key)).await;

    let result = verify_pdu_signature_with_client(&mock, "10", &pdu).await;
    assert!(result.is_ok(), "valid PDU signature should verify: {:?}", result.err());
}

/// The verifier must reject a signature that covers the **unredacted** bytes
/// — the material both halves used before U-13.  Without this, signer and
/// verifier could drift apart again and every other test would still pass
/// (they would agree on the wrong bytes).
#[tokio::test]
async fn test_verify_pdu_signature_rejects_unredacted_material() {
    let (secret_b64, signing_key) = generate_test_key();
    let server_name = "example.com";
    let key_id = "ed25519:1";

    let mut pdu = serde_json::json!({
        "event_id": "$evt:example.com",
        "type": "m.room.message",
        "room_id": "!room:example.com",
        "sender": "@user:example.com",
        "content": {"body": "hello"},
        "origin": "example.com",
        "origin_server_ts": 1000,
    });
    // Old-style material: canonical JSON minus signatures/unsigned, with no
    // per-room-version redaction.  `m.room.message` content is cleared by
    // redaction, so this cannot be what a peer verifies.
    sign_json(server_name, key_id, &secret_b64, &mut pdu).unwrap();

    let mock = MockFederationClient::new("local.test");
    mock.seed_server_keys(server_name, make_server_keys(server_name, key_id, &signing_key)).await;

    let result = verify_pdu_signature_with_client(&mock, "10", &pdu).await;
    assert!(result.is_err(), "a signature over the unredacted event must not verify: {result:?}");
}

#[tokio::test]
async fn test_verify_pdu_signature_tampered_content() {
    let (secret_b64, signing_key) = generate_test_key();
    let server_name = "example.com";
    let key_id = "ed25519:1";

    let mut pdu = serde_json::json!({
        "event_id": "$evt:example.com",
        "type": "m.room.message",
        "room_id": "!room:example.com",
        "sender": "@user:example.com",
        "content": {"body": "hello"},
        "origin": "example.com",
        "origin_server_ts": 1000,
    });
    sign_pdu(server_name, key_id, &secret_b64, &mut pdu);

    // Tamper with a field that **redaction retains**.  `content` is
    // deliberately outside the signed bytes (upstream redaction clears
    // `m.room.message` content); its integrity is covered by
    // `hashes.sha256` / `verify_event_content_hash` instead, so tampering
    // the body must *not* fail signature verification.
    pdu["origin_server_ts"] = serde_json::json!(1001);

    let mock = MockFederationClient::new("local.test");
    mock.seed_server_keys(server_name, make_server_keys(server_name, key_id, &signing_key)).await;

    let result = verify_pdu_signature_with_client(&mock, "10", &pdu).await;
    assert!(result.is_err(), "tampered PDU should fail signature verification");
}

#[tokio::test]
async fn test_verify_pdu_signature_missing_signatures() {
    let pdu = serde_json::json!({
        "event_id": "$evt:example.com",
        "type": "m.room.message",
        "room_id": "!room:example.com",
        "sender": "@user:example.com",
        "content": {"body": "hello"},
    });

    let mock = MockFederationClient::new("local.test");
    let result = verify_pdu_signature_with_client(&mock, "10", &pdu).await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("signatures"));
}

#[tokio::test]
async fn test_verify_pdu_signature_wrong_server_key() {
    let (secret_b64, _) = generate_test_key();
    let server_name = "example.com";
    let key_id = "ed25519:1";

    let mut pdu = serde_json::json!({
        "event_id": "$evt:example.com",
        "type": "m.room.message",
        "room_id": "!room:example.com",
        "sender": "@user:example.com",
        "content": {"body": "hello"},
        "origin": "example.com",
        "origin_server_ts": 1000,
    });
    sign_pdu(server_name, key_id, &secret_b64, &mut pdu);

    // Use a different key pair for the server keys.
    let wrong_secret: [u8; 32] = [
        99, 98, 97, 96, 95, 94, 93, 92, 91, 90, 89, 88, 87, 86, 85, 84, 83, 82, 81, 80, 79, 78, 77, 76, 75, 74, 73, 72,
        71, 70, 69, 68,
    ];
    let wrong_signing_key = SigningKey::from_bytes(&wrong_secret);

    let mock = MockFederationClient::new("local.test");
    mock.seed_server_keys(server_name, make_server_keys(server_name, key_id, &wrong_signing_key)).await;

    let result = verify_pdu_signature_with_client(&mock, "10", &pdu).await;
    assert!(result.is_err(), "PDU signed with different key should fail");
}
