use super::*;

fn payload(room_id: &str, content: &str) -> SealedPayload {
    SealedPayload {
        version: 1,
        sender_user_id: "@alice:example.org".to_string(),
        sender_device_id: "ALICE1".to_string(),
        room_id: room_id.to_string(),
        event_type: "m.room.message".to_string(),
        timestamp_ms: 1_700_000_000_000,
        content: content.to_string(),
    }
}

#[test]
fn relay_token_is_scoped_single_use_and_hashed() {
    let mut store = RelayTokenStore::new();
    let issued = store.issue("@bob:example.org", "!room:example.org", 1_000, 10_000, 1).unwrap();
    assert!(!store.retains_plaintext_token(&issued.token));
    assert!(store.records.keys().all(|hash| hash != issued.token.as_bytes()));

    // Wrong room and wrong recipient fail without consuming the token.
    assert_eq!(
        store.redeem(&issued.token, "!other:example.org", "@bob:example.org", 2_000),
        Err(SealedSenderError::ScopeMismatch("room"))
    );
    assert_eq!(
        store.redeem(&issued.token, "!room:example.org", "@carol:example.org", 2_000),
        Err(SealedSenderError::ScopeMismatch("recipient"))
    );

    let redeemed = store.redeem(&issued.token, "!room:example.org", "@bob:example.org", 2_000).unwrap();
    assert_eq!(redeemed.token_id, issued.token_id);
    assert_eq!(redeemed.remaining_uses, 0);
    // Replay after single use is rejected.
    assert_eq!(
        store.redeem(&issued.token, "!room:example.org", "@bob:example.org", 2_001),
        Err(SealedSenderError::TokenConsumed)
    );
    // Unknown/garbage tokens fail closed.
    assert_eq!(
        store.redeem("not-a-token", "!room:example.org", "@bob:example.org", 2_001),
        Err(SealedSenderError::UnknownToken)
    );
}

#[test]
fn relay_token_expiry_revocation_and_rate_limit() {
    let mut store = RelayTokenStore::with_rate_limit(2, 1_000);
    let first = store.issue("@bob:example.org", "!room:example.org", 1_000, 500, 5).unwrap();
    let second = store.issue("@bob:example.org", "!room:example.org", 1_100, 10_000, 5).unwrap();
    // Third issuance within window is rate-limited.
    assert_eq!(
        store.issue("@bob:example.org", "!room:example.org", 1_200, 10_000, 5),
        Err(SealedSenderError::RateLimited)
    );
    // Expired token fails even with remaining uses.
    assert_eq!(
        store.redeem(&first.token, "!room:example.org", "@bob:example.org", 1_500),
        Err(SealedSenderError::TokenExpired)
    );
    // Revoked token fails.
    store.revoke(&second.token_id).unwrap();
    assert_eq!(
        store.redeem(&second.token, "!room:example.org", "@bob:example.org", 2_000),
        Err(SealedSenderError::TokenRevoked)
    );
    // After the window passes, issuance is allowed again.
    assert!(store.issue("@bob:example.org", "!room:example.org", 2_200, 10_000, 1).is_ok());
}

#[test]
fn sealed_envelope_hides_sender_and_round_trips() {
    let recipient = SealedSenderKeys::generate().unwrap();
    let mut store = RelayTokenStore::new();
    let issued = store.issue("@bob:example.org", "!room:example.org", 1_000, 10_000, 1).unwrap();

    let sealed = seal_envelope(&recipient.public_key(), &payload("!room:example.org", "hello"), &issued.token).unwrap();
    let wire = serde_json::to_value(&sealed).unwrap();
    let wire_text = wire.to_string();
    assert!(!wire_text.contains("@alice:example.org"), "sender identity leaked on wire: {wire_text}");
    assert!(!wire_text.contains("hello"), "plaintext leaked on wire: {wire_text}");
    assert!(wire.get("sender_user_id").is_none());
    assert_eq!(wire.as_object().unwrap().len(), 3);

    let delivered = store.redeem(&sealed.relay_token, "!room:example.org", "@bob:example.org", 2_000).unwrap();
    let log = crate::sealed_sender_service::SealedDeliveryLog::new(
        &delivered.token_id,
        "@bob:example.org",
        "!room:example.org",
        &sealed,
        2_000,
    )
    .unwrap();
    let log_json = log.to_log_json().unwrap();
    assert!(!log_json.contains("@alice:example.org"));
    assert!(!log_json.contains(&sealed.relay_token));
    assert!(!log_json.contains("hello"));
    assert!(log_json.contains("token_id"));
    assert_eq!(log.ciphertext_len, STANDARD.decode(&sealed.ciphertext).unwrap().len());
    assert_eq!(log.ciphertext_len % SEALED_PADDING_BUCKET, 16);

    let opened = open_envelope(&recipient, &sealed, "!room:example.org").unwrap();
    // Only recipient decryption reveals sender identity (abuse report path).
    assert_eq!(opened.sender_user_id, "@alice:example.org");
    assert_eq!(opened.content, "hello");
}

#[test]
fn sealed_envelope_padding_is_bucket_aligned() {
    let recipient = SealedSenderKeys::generate().unwrap();
    let token = "opaque-token";
    let small = seal_envelope(&recipient.public_key(), &payload("!room:x", "a"), token).unwrap();
    let large = seal_envelope(&recipient.public_key(), &payload("!room:x", &"b".repeat(400)), token).unwrap();
    let small_len = STANDARD.decode(&small.ciphertext).unwrap().len();
    let large_len = STANDARD.decode(&large.ciphertext).unwrap().len();
    assert_eq!(small_len, SEALED_PADDING_BUCKET + 16);
    assert_eq!(large_len, 3 * SEALED_PADDING_BUCKET + 16);
    assert_eq!(large_len % SEALED_PADDING_BUCKET, 16);
    assert!(large_len > small_len);
}

#[test]
fn sealed_envelope_rejects_tamper_wrong_recipient_and_cross_room() {
    let recipient = SealedSenderKeys::generate().unwrap();
    let other = SealedSenderKeys::generate().unwrap();
    let token = "opaque-token";
    let sealed = seal_envelope(&recipient.public_key(), &payload("!room:x", "secret"), token).unwrap();

    // Tampered ciphertext fails AEAD.
    let mut tampered = sealed.clone();
    let mut bytes = STANDARD.decode(&tampered.ciphertext).unwrap();
    bytes[0] ^= 0x01;
    tampered.ciphertext = STANDARD.encode(bytes);
    assert_eq!(open_envelope(&recipient, &tampered, "!room:x"), Err(SealedSenderError::DecryptionFailed));

    // Wrong recipient key fails AEAD.
    assert_eq!(open_envelope(&other, &sealed, "!room:x"), Err(SealedSenderError::DecryptionFailed));

    // Token swapping (ciphertext bound to token AAD) fails AEAD.
    let mut swapped = sealed.clone();
    swapped.relay_token = "different-token".to_string();
    assert_eq!(open_envelope(&recipient, &swapped, "!room:x"), Err(SealedSenderError::DecryptionFailed));

    // Cross-room replay fails inside decryption scope check.
    assert_eq!(
        open_envelope(&recipient, &sealed, "!other-room:x"),
        Err(SealedSenderError::ScopeMismatch("payload room"))
    );
}
