use super::*;
#[test]
fn test_sign_and_verify_json() {
    let (secret_b64, signing_key) = generate_test_key();
    let mut value = serde_json::json!({
        "event_id": "$event1",
        "type": "m.room.message",
        "room_id": "!room:server",
        "sender": "@user:server",
        "content": {"body": "hello"}
    });

    sign_json("server", "ed25519:1", &secret_b64, &mut value).unwrap();

    let sigs = value.get("signatures").unwrap();
    let server_sigs = sigs.get("server").unwrap();
    let sig_value = server_sigs.get("ed25519:1").unwrap().as_str().unwrap();
    assert!(!sig_value.is_empty());

    let verifying_key: VerifyingKey = signing_key.verifying_key();
    let mut copy = value.clone();
    copy.as_object_mut().unwrap().remove("signatures");
    copy.as_object_mut().unwrap().remove("unsigned");
    let canonical = canonical_json(&copy).unwrap();
    let sig_bytes = base64::engine::general_purpose::STANDARD_NO_PAD.decode(sig_value).unwrap();
    let signature = ed25519_dalek::Signature::from_slice(&sig_bytes).unwrap();
    assert!(verifying_key.verify(canonical.as_bytes(), &signature).is_ok());
}

#[test]
fn test_verify_tampered_json_fails() {
    let (secret_b64, _) = generate_test_key();
    let mut value = serde_json::json!({
        "event_id": "$event1",
        "type": "m.room.message",
        "room_id": "!room:server",
        "sender": "@user:server",
        "content": {"body": "hello"}
    });

    sign_json("server", "ed25519:1", &secret_b64, &mut value).unwrap();

    value["content"]["body"] = serde_json::Value::String("tampered".to_string());

    let mut copy = value.clone();
    copy.as_object_mut().unwrap().remove("signatures");
    copy.as_object_mut().unwrap().remove("unsigned");
    let canonical = canonical_json(&copy).unwrap();

    let sig_value = value["signatures"]["server"]["ed25519:1"].as_str().unwrap();
    let sig_bytes = base64::engine::general_purpose::STANDARD_NO_PAD.decode(sig_value).unwrap();

    let tampered_secret: [u8; 32] = [
        99, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30,
        31, 32,
    ];
    let tampered_signing_key = SigningKey::from_bytes(&tampered_secret);
    let verifying_key = tampered_signing_key.verifying_key();
    let signature = ed25519_dalek::Signature::from_slice(&sig_bytes).unwrap();
    assert!(verifying_key.verify(canonical.as_bytes(), &signature).is_err());
}

#[test]
fn test_canonical_json_deterministic() {
    let value1 = serde_json::json!({
        "z_key": "last",
        "a_key": "first",
        "m_key": "middle"
    });
    let value2 = serde_json::json!({
        "a_key": "first",
        "m_key": "middle",
        "z_key": "last"
    });

    let canonical1 = canonical_json(&value1).unwrap();
    let canonical2 = canonical_json(&value2).unwrap();
    assert_eq!(canonical1, canonical2);

    assert!(canonical1.starts_with("{\"a_key\""));
}

#[test]
fn test_sign_federation_request() {
    let bytes = canonical_federation_request_bytes(
        "GET",
        "/_matrix/federation/v1/event/$event",
        "origin.server",
        "destination.server",
        None,
    )
    .unwrap();

    let decoded: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(decoded["method"], "GET");
    assert_eq!(decoded["uri"], "/_matrix/federation/v1/event/$event");
    assert_eq!(decoded["origin"], "origin.server");
    assert_eq!(decoded["destination"], "destination.server");
    assert!(decoded.get("content").is_none());

    let content = serde_json::json!({"key": "value"});
    let bytes_with_content = canonical_federation_request_bytes(
        "PUT",
        "/_matrix/federation/v1/send/$txn",
        "origin.server",
        "destination.server",
        Some(&content),
    )
    .unwrap();
    let decoded_with: Value = serde_json::from_slice(&bytes_with_content).unwrap();
    assert_eq!(decoded_with["method"], "PUT");
    assert!(decoded_with.get("content").is_some());
}

#[test]
fn test_sign_json_rejects_integer_valued_float() {
    let (secret_b64, _) = generate_test_key();
    let mut value: Value = serde_json::from_str(
        r#"{
            "event_id":"$event1",
            "type":"m.room.message",
            "content":{"body":"hello","order":1.0}
        }"#,
    )
    .unwrap();

    let err = sign_json("server", "ed25519:1", &secret_b64, &mut value).unwrap_err();
    assert!(err.contains("Floats are not permitted in canonical JSON"));
}

#[test]
fn test_verify_expired_key_fails() {
    let (secret_b64, _) = generate_test_key();
    let mut value = serde_json::json!({
        "event_id": "$event1",
        "type": "m.room.message",
        "content": {"body": "hello"}
    });

    sign_json("server", "ed25519:1", &secret_b64, &mut value).unwrap();

    let new_secret: [u8; 32] = [
        99, 98, 97, 96, 95, 94, 93, 92, 91, 90, 89, 88, 87, 86, 85, 84, 83, 82, 81, 80, 79, 78, 77, 76, 75, 74, 73, 72,
        71, 70, 69, 68,
    ];
    let new_signing_key = SigningKey::from_bytes(&new_secret);
    let new_verifying_key = new_signing_key.verifying_key();

    let sig_value = value["signatures"]["server"]["ed25519:1"].as_str().unwrap();
    let sig_bytes = base64::engine::general_purpose::STANDARD_NO_PAD.decode(sig_value).unwrap();
    let signature = ed25519_dalek::Signature::from_slice(&sig_bytes).unwrap();

    let mut copy = value.clone();
    copy.as_object_mut().unwrap().remove("signatures");
    copy.as_object_mut().unwrap().remove("unsigned");
    let canonical = canonical_json(&copy).unwrap();

    assert!(new_verifying_key.verify(canonical.as_bytes(), &signature).is_err());
}

#[test]
fn test_sign_with_old_key() {
    let (secret_b64, _) = generate_test_key();

    let mut value = serde_json::json!({
        "event_id": "$event1",
        "type": "m.room.message",
        "content": {"body": "hello"}
    });
    sign_json("server", "ed25519:old", &secret_b64, &mut value).unwrap();

    let old_sig = value["signatures"]["server"]["ed25519:old"].as_str().unwrap();
    assert!(!old_sig.is_empty());

    sign_json("server", "ed25519:new", &secret_b64, &mut value).unwrap();
    let new_sig = value["signatures"]["server"]["ed25519:new"].as_str().unwrap();
    assert!(!new_sig.is_empty());

    assert!(value["signatures"]["server"]["ed25519:old"].is_string());
    assert!(value["signatures"]["server"]["ed25519:new"].is_string());
}

#[test]
fn test_compute_event_content_hash() {
    let event = serde_json::json!({
        "event_id": "$event1",
        "type": "m.room.message",
        "room_id": "!room:server",
        "content": {"body": "hello"},
        "hashes": {}
    });

    let hash = compute_event_content_hash(&event);
    assert!(hash.is_some());
    let hash = hash.unwrap();
    assert_eq!(hash.len(), 43);
}

#[test]
fn test_verify_event_content_hash_valid() {
    let mut event = serde_json::json!({
        "event_id": "$event1",
        "type": "m.room.message",
        "room_id": "!room:server",
        "content": {"body": "hello"}
    });

    let hash = compute_event_content_hash(&event).unwrap();
    event["hashes"] = serde_json::json!({"sha256": hash});

    assert!(verify_event_content_hash(&event).is_ok());
}

#[test]
fn test_verify_event_content_hash_mismatch() {
    let event = serde_json::json!({
        "event_id": "$event1",
        "type": "m.room.message",
        "room_id": "!room:server",
        "content": {"body": "hello"},
        "hashes": {"sha256": "invalidhash"}
    });

    assert!(verify_event_content_hash(&event).is_err());
}

/// Upstream known-answer vector #1: `tests/crypto/test_event_signing.py::test_sign_minimal`
/// (`element-hq/synapse` release-v1.161).  The expected value is the
/// `hashes.sha256` Synapse computes for this exact event dict, so it pins
/// the whole content-hash pipeline (field removal + canonical JSON +
/// SHA-256 + unpadded standard Base64) against an independent
/// implementation.
#[test]
fn content_hash_matches_synapse_known_answer_minimal() {
    let event = serde_json::json!({
        "event_id": "$0:domain",
        "origin_server_ts": 1000000,
        "signatures": {},
        "type": "X",
        "content": {},
        "unsigned": {"age_ts": 1000000},
    });
    assert_eq!(compute_event_content_hash(&event).as_deref(), Some("mq4QfPPpC+QsBd6eqfVsmJIEz8uvMSVK0+AU67PLESk"));
}

/// Upstream known-answer vector #2: `test_sign_message` (same file).
#[test]
fn content_hash_matches_synapse_known_answer_message() {
    let event = serde_json::json!({
        "content": {"body": "Here is the message content"},
        "event_id": "$0:domain",
        "origin_server_ts": 1000000,
        "type": "m.room.message",
        "room_id": "!r:domain",
        "sender": "@u:domain",
        "signatures": {},
        "unsigned": {"age_ts": 1000000},
    });
    assert_eq!(compute_event_content_hash(&event).as_deref(), Some("rDCeYBepPlI891h/RkI2/Lkf9bt7u0TxFku4tMs7WKk"));
}

/// The content hash is taken over the **unredacted** event: unlike the
/// signature material, an `m.room.message` body is part of it, while
/// `hashes`/`signatures`/`unsigned`/`age_ts` are not.
#[test]
fn content_hash_covers_unredacted_content_but_not_hash_fields() {
    let base = serde_json::json!({
        "event_id": "$e",
        "type": "m.room.message",
        "room_id": "!r:domain",
        "sender": "@u:domain",
        "content": {"body": "hello", "msgtype": "m.text"},
    });
    let baseline = compute_event_content_hash(&base).unwrap();

    let mut other_body = base.clone();
    other_body["content"] = serde_json::json!({"body": "goodbye", "msgtype": "m.text"});
    assert_ne!(compute_event_content_hash(&other_body).unwrap(), baseline, "content is hashed unredacted");

    let mut with_noise = base;
    with_noise["unsigned"] = serde_json::json!({"age_ts": 1, "transaction_id": "t"});
    with_noise["signatures"] = serde_json::json!({"domain": {"ed25519:1": "sig"}});
    with_noise["hashes"] = serde_json::json!({"sha256": "placeholder"});
    with_noise["age_ts"] = serde_json::json!(999);
    with_noise["outlier"] = serde_json::json!(true);
    with_noise["destinations"] = serde_json::json!(["other.example"]);
    assert_eq!(
        compute_event_content_hash(&with_noise).unwrap(),
        baseline,
        "hashes/signatures/unsigned/age_ts/outlier/destinations are excluded"
    );
}

#[test]
fn test_check_pdu_size_limits_valid() {
    let event = serde_json::json!({
        "event_id": "$event1",
        "type": "m.room.message",
        "content": {"body": "hello"}
    });
    assert!(check_pdu_size_limits(&event).is_ok());
}

#[test]
fn test_check_pdu_size_limits_too_large() {
    let big_string = "x".repeat(70000);
    let event = serde_json::json!({
        "event_id": "$event1",
        "type": "m.room.message",
        "content": {"body": big_string}
    });
    assert!(check_pdu_size_limits(&event).is_err());
}

#[test]
fn test_check_event_federate() {
    let federating = serde_json::json!({"content": {"m.federate": true}});
    assert!(check_event_federate(&federating));

    let no_federate = serde_json::json!({"content": {"m.federate": false}});
    assert!(!check_event_federate(&no_federate));

    let missing = serde_json::json!({"content": {}});
    assert!(check_event_federate(&missing));
}

#[test]
fn test_canonical_json_types() {
    assert_eq!(canonical_json(&Value::Null).unwrap(), "null");
    assert_eq!(canonical_json(&Value::Bool(true)).unwrap(), "true");
    assert_eq!(canonical_json(&Value::Bool(false)).unwrap(), "false");
    assert_eq!(canonical_json(&serde_json::json!(42)).unwrap(), "42");
    assert_eq!(canonical_json(&serde_json::json!("hello")).unwrap(), "\"hello\"");
    assert_eq!(canonical_json(&serde_json::json!([1, 2, 3])).unwrap(), "[1,2,3]");
}
