use super::*;

#[test]
fn hybrid_kem_round_trip_produces_same_secret() {
    let recipient = HybridKemKeypair::generate().unwrap();
    let public = recipient.public_key();

    let (ciphertext, sender_secret) = encapsulate(&public).unwrap();
    let recipient_secret = recipient.decapsulate(&ciphertext).unwrap();

    assert_eq!(sender_secret, recipient_secret);
    assert_ne!(sender_secret, [0u8; 32]);
    assert_eq!(public.to_bytes().len(), HYBRID_KEM_PUBLIC_KEY_LEN);
    assert_eq!(ciphertext.to_bytes().len(), HYBRID_KEM_CIPHERTEXT_LEN);
}

#[test]
fn hybrid_kem_public_key_and_ciphertext_round_trip() {
    let recipient = HybridKemKeypair::generate().unwrap();
    let public = recipient.public_key();
    let encoded_public = HybridKemPublicKey::from_bytes(&public.to_bytes()).unwrap();
    assert_eq!(encoded_public, public);

    let (ciphertext, secret) = encapsulate(&encoded_public).unwrap();
    let decoded_ct = HybridKemCiphertext::from_bytes(&ciphertext.to_bytes()).unwrap();
    assert_eq!(decoded_ct, ciphertext);
    assert_eq!(recipient.decapsulate(&decoded_ct).unwrap(), secret);
}

#[test]
fn hybrid_kem_rejects_missing_post_quantum_half() {
    let recipient = HybridKemKeypair::generate().unwrap();
    let public = recipient.public_key();

    // Classical-only X25519 public key (32 bytes) must be rejected.
    let err = HybridKemPublicKey::from_bytes(&public.x25519).unwrap_err();
    assert!(matches!(err, PqHybridError::InvalidLength { expected: 1216, actual: 32 }));

    // Truncated ML-KEM encapsulation key must also be rejected.
    let mut truncated = public.to_bytes();
    truncated.truncate(32 + 100);
    assert!(matches!(HybridKemPublicKey::from_bytes(&truncated).unwrap_err(), PqHybridError::InvalidLength { .. }));

    // Classical-only X25519 ephemeral ciphertext must be rejected.
    let err = HybridKemCiphertext::from_bytes(&[9u8; 32]).unwrap_err();
    assert!(matches!(err, PqHybridError::InvalidLength { expected: 1120, actual: 32 }));
}

#[test]
fn hybrid_kem_rejects_tampered_ml_kem_ciphertext() {
    let recipient = HybridKemKeypair::generate().unwrap();
    let (mut ciphertext, sender_secret) = encapsulate(&recipient.public_key()).unwrap();
    ciphertext.ml_kem[10] ^= 0x01;

    // ML-KEM implicit rejection returns a different secret (not an error),
    // so the combined secret must diverge and never match the sender's.
    let recipient_secret = recipient.decapsulate(&ciphertext).unwrap();
    assert_ne!(sender_secret, recipient_secret);
}

#[test]
fn hybrid_kem_rejects_tampered_x25519_ephemeral_and_wrong_recipient() {
    let recipient = HybridKemKeypair::generate().unwrap();
    let (mut ciphertext, sender_secret) = encapsulate(&recipient.public_key()).unwrap();
    ciphertext.x25519_ephemeral[0] ^= 0x01;
    let tampered = recipient.decapsulate(&ciphertext).unwrap();
    assert_ne!(sender_secret, tampered);

    let other = HybridKemKeypair::generate().unwrap();
    let (ciphertext, sender_secret) = encapsulate(&recipient.public_key()).unwrap();
    assert_ne!(other.decapsulate(&ciphertext).unwrap(), sender_secret);
}

#[test]
fn hybrid_kem_rejects_low_order_x25519_key() {
    let recipient = HybridKemKeypair::generate().unwrap();
    let mut public = recipient.public_key();
    public.x25519 = [0u8; 32];
    assert!(matches!(encapsulate(&public).unwrap_err(), PqHybridError::InvalidPublicKey(_)));
}

#[test]
fn hybrid_signatures_verify_and_tamper_is_rejected() {
    let key = HybridSigningKey::generate().unwrap();
    let verify_key = key.verify_key();
    let message = b"pq hybrid transcript";

    let signature = key.sign(message);
    verify_key.verify(message, &signature).unwrap();

    // Tampering the message fails both halves.
    assert!(verify_key.verify(b"other message", &signature).is_err());

    // Tampering Ed25519 half is rejected.
    let mut bad_ed = signature.clone();
    bad_ed.ed25519[0] ^= 0x01;
    let err = verify_key.verify(message, &bad_ed).unwrap_err();
    assert!(matches!(err, PqHybridError::InvalidEd25519Signature | PqHybridError::MalformedMlDsaSignature));

    // Tampering ML-DSA half is rejected (never silently accepted by Ed25519 only).
    let mut bad_ml = signature;
    bad_ml.ml_dsa[0] ^= 0x01;
    let err = verify_key.verify(message, &bad_ml).unwrap_err();
    assert!(matches!(err, PqHybridError::InvalidMlDsaSignature | PqHybridError::MalformedMlDsaSignature));
}

#[test]
fn hybrid_signature_bytes_round_trip_and_classical_only_rejected() {
    let key = HybridSigningKey::from_seeds(&[7u8; 32], &[9u8; 32]).unwrap();
    let verify_key = key.verify_key();
    let signature = key.sign(b"payload");
    let bytes = signature.to_bytes();
    assert_eq!(bytes.len(), HYBRID_SIGNATURE_LEN);
    let decoded = HybridSignature::from_bytes(&bytes).unwrap();
    verify_key.verify(b"payload", &decoded).unwrap();

    // Ed25519-only 64-byte signature must be rejected.
    let classical_only = &bytes[..ED25519_SIG_LEN];
    assert!(matches!(HybridSignature::from_bytes(classical_only).unwrap_err(), PqHybridError::InvalidLength { .. }));

    // Public key round trip and classical-only rejection.
    let pk_bytes = verify_key.to_bytes();
    assert_eq!(HybridVerifyKey::from_bytes(&pk_bytes).unwrap().to_bytes(), pk_bytes);
    assert!(HybridVerifyKey::from_bytes(&pk_bytes[..ED25519_KEY_LEN]).is_err());
}

#[test]
fn negotiation_rejects_classical_only_downgrade() {
    assert_eq!(negotiate_hybrid_suite(&[HYBRID_KEM_ALGORITHM, HYBRID_SIGNATURE_ALGORITHM]).unwrap(), HybridSuite::V1);
    assert!(matches!(
        negotiate_hybrid_suite(&["m.olm.v1.curve25519-aes-sha2"]).unwrap_err(),
        PqHybridError::DowngradeNotPermitted(_)
    ));
    assert!(matches!(
        negotiate_hybrid_suite(&[HYBRID_KEM_ALGORITHM]).unwrap_err(),
        PqHybridError::DowngradeNotPermitted(_)
    ));
    assert!(matches!(
        negotiate_hybrid_suite(&[HYBRID_SIGNATURE_ALGORITHM]).unwrap_err(),
        PqHybridError::DowngradeNotPermitted(_)
    ));
}
