use super::*;
use crate::pq_hybrid::{HybridKemKeypair, HybridSigningKey, HYBRID_KEM_ALGORITHM, HYBRID_SIGNATURE_ALGORITHM};

fn hybrid_algorithms() -> Vec<String> {
    vec![HYBRID_KEM_ALGORITHM.to_string(), HYBRID_SIGNATURE_ALGORITHM.to_string()]
}

fn sign_upload(
    user_id: &str,
    device_id: &str,
    algorithms: Vec<String>,
    signing: &HybridSigningKey,
) -> (PqHybridUpload, [u8; 32]) {
    let kem_key = HybridKemKeypair::generate().unwrap().public_key().to_bytes();
    let verify_key = signing.verify_key();
    let verify_bytes = verify_key.to_bytes();
    let expected_ed25519 = verify_key.ed25519.to_bytes();
    let message = pq_key_upload_message(user_id, device_id, &algorithms, &kem_key, &verify_bytes);
    let signature = signing.sign(&message).to_bytes();
    let request = PqHybridUpload {
        device_id: device_id.to_string(),
        algorithms,
        kem_key: STANDARD.encode(&kem_key),
        signing_key: STANDARD.encode(&verify_bytes),
        signature: STANDARD.encode(&signature),
    };
    (request, expected_ed25519)
}

fn test_signing_key() -> HybridSigningKey {
    HybridSigningKey::from_seeds(&[7u8; 32], &[9u8; 32]).unwrap()
}

#[test]
fn upload_and_lookup_round_trip() {
    let service = PqHybridService::new();
    let signing = test_signing_key();
    let (request, expected) = sign_upload("@alice:test", "DEV1", hybrid_algorithms(), &signing);

    let stored = service.upload_keys("@alice:test", request.clone(), &expected, 1_700_000_000_123).unwrap();
    assert_eq!(stored.user_id, "@alice:test");
    assert_eq!(stored.device_id, "DEV1");
    assert_eq!(stored.algorithms, hybrid_algorithms());
    assert_eq!(stored.kem_key, STANDARD.decode(&request.kem_key).unwrap());
    assert_eq!(stored.signing_key, STANDARD.decode(&request.signing_key).unwrap());
    assert_eq!(stored.uploaded_at_ms, 1_700_000_000_123);

    assert_eq!(service.get_keys("@alice:test", "DEV1").unwrap(), stored);
    assert_eq!(service.get_keys("@alice:test", "DEV2").unwrap_err(), PqHybridServiceError::NotFound);
}

#[test]
fn upload_rejects_downgrade_when_any_hybrid_algorithm_is_missing() {
    let service = PqHybridService::new();
    let signing = test_signing_key();
    let cases = vec![
        (vec![HYBRID_SIGNATURE_ALGORITHM.to_string()], "hybrid KEM"),
        (vec![HYBRID_KEM_ALGORITHM.to_string()], "hybrid signature"),
        (vec!["m.olm.v1.curve25519-aes-sha2".to_string()], "hybrid KEM"),
    ];
    for (algorithms, expected_missing) in cases {
        let (request, expected) = sign_upload("@alice:test", "DEV1", algorithms, &signing);
        let error = service.upload_keys("@alice:test", request, &expected, 1).unwrap_err();
        assert_eq!(error, PqHybridServiceError::DowngradeRejected(expected_missing));
    }
    assert_eq!(service.get_keys("@alice:test", "DEV1").unwrap_err(), PqHybridServiceError::NotFound);
}

#[test]
fn upload_rejects_tampered_ed25519_or_ml_dsa_signature_half() {
    let service = PqHybridService::new();
    let signing = test_signing_key();
    let (request, expected) = sign_upload("@alice:test", "DEV1", hybrid_algorithms(), &signing);

    let mut ed_tampered = STANDARD.decode(&request.signature).unwrap();
    ed_tampered[0] ^= 0x01;
    let mut request_ed = request.clone();
    request_ed.signature = STANDARD.encode(&ed_tampered);
    let error = service.upload_keys("@alice:test", request_ed, &expected, 1).unwrap_err();
    assert_eq!(error, PqHybridServiceError::InvalidSignature("Ed25519 half rejected"));

    let mut ml_tampered = STANDARD.decode(&request.signature).unwrap();
    ml_tampered[64 + 100] ^= 0x01;
    let mut request_ml = request;
    request_ml.signature = STANDARD.encode(&ml_tampered);
    let error = service.upload_keys("@alice:test", request_ml, &expected, 1).unwrap_err();
    assert_eq!(error, PqHybridServiceError::InvalidSignature("ML-DSA half rejected"));

    assert_eq!(service.get_keys("@alice:test", "DEV1").unwrap_err(), PqHybridServiceError::NotFound);
}

#[test]
fn upload_rejects_signing_key_not_bound_to_device_ed25519_identity() {
    let service = PqHybridService::new();
    let signing = test_signing_key();
    let (request, _expected) = sign_upload("@alice:test", "DEV1", hybrid_algorithms(), &signing);
    let other_identity = [42u8; 32];

    let error = service.upload_keys("@alice:test", request, &other_identity, 1).unwrap_err();
    assert_eq!(error, PqHybridServiceError::IdentityMismatch);
    assert_eq!(service.get_keys("@alice:test", "DEV1").unwrap_err(), PqHybridServiceError::NotFound);
}

#[test]
fn upload_rejects_classical_only_or_truncated_key_material() {
    let service = PqHybridService::new();
    let signing = test_signing_key();
    let (base, expected) = sign_upload("@alice:test", "DEV1", hybrid_algorithms(), &signing);

    let mut classical_kem = base.clone();
    classical_kem.kem_key = STANDARD.encode([3u8; 32]);
    let error = service.upload_keys("@alice:test", classical_kem, &expected, 1).unwrap_err();
    assert!(matches!(error, PqHybridServiceError::InvalidPublicKey(_)));

    let mut classical_signing = base.clone();
    classical_signing.signing_key = STANDARD.encode([4u8; 32]);
    let error = service.upload_keys("@alice:test", classical_signing, &expected, 1).unwrap_err();
    assert!(matches!(error, PqHybridServiceError::InvalidPublicKey(_)));

    let mut truncated_sig = base.clone();
    truncated_sig.signature = STANDARD.encode([5u8; 64]);
    let error = service.upload_keys("@alice:test", truncated_sig, &expected, 1).unwrap_err();
    assert_eq!(error, PqHybridServiceError::InvalidSignature("length"));

    let mut bad_base64 = base;
    bad_base64.signature = "***not-base64***".to_string();
    let error = service.upload_keys("@alice:test", bad_base64, &expected, 1).unwrap_err();
    assert_eq!(error, PqHybridServiceError::InvalidBase64("signature"));
}

#[test]
fn upload_rejects_replay_under_another_user_or_device() {
    let service = PqHybridService::new();
    let signing = test_signing_key();
    let (request, expected) = sign_upload("@alice:test", "DEV1", hybrid_algorithms(), &signing);

    let error = service.upload_keys("@bob:test", request.clone(), &expected, 1).unwrap_err();
    assert_eq!(error, PqHybridServiceError::InvalidSignature("Ed25519 half rejected"));
    assert_eq!(service.get_keys("@bob:test", "DEV1").unwrap_err(), PqHybridServiceError::NotFound);

    let mut moved = request;
    moved.device_id = "DEV2".to_string();
    let error = service.upload_keys("@alice:test", moved, &expected, 1).unwrap_err();
    assert_eq!(error, PqHybridServiceError::InvalidSignature("Ed25519 half rejected"));
    assert_eq!(service.get_keys("@alice:test", "DEV2").unwrap_err(), PqHybridServiceError::NotFound);
}
