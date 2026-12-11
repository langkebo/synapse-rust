use super::super::*;

#[test]
fn test_aes256_gcm_encrypt_decrypt_roundtrip() {
    let key = Aes256GcmKey::generate();
    let plaintext = b"Hello, World! This is a secret message.";

    let encrypted = Aes256GcmCipher::default().encrypt_with_nonce(&key, plaintext.as_ref()).unwrap();
    assert!(encrypted.len() > 12);

    let (nonce, ciphertext) = Aes256GcmCipher::split_encrypted_data(&encrypted).unwrap();

    let decrypted = Aes256GcmCipher::decrypt(&key, &nonce, ciphertext).unwrap();
    assert_eq!(decrypted, plaintext);
}

#[test]
fn test_aes256_gcm_encrypt_different_nonces() {
    let key = Aes256GcmKey::generate();
    let plaintext = b"Test message";

    let encrypted1 = Aes256GcmCipher::default().encrypt_with_nonce(&key, plaintext.as_ref()).unwrap();
    let encrypted2 = Aes256GcmCipher::default().encrypt_with_nonce(&key, plaintext.as_ref()).unwrap();

    assert_ne!(encrypted1[0..12], encrypted2[0..12]);
    assert_ne!(encrypted1[12..], encrypted2[12..]);
}

#[test]
fn test_aes256_gcm_decrypt_wrong_key() {
    let key1 = Aes256GcmKey::generate();
    let key2 = Aes256GcmKey::generate();
    let plaintext = b"Secret data";

    let encrypted = Aes256GcmCipher::default().encrypt_with_nonce(&key1, plaintext.as_ref()).unwrap();
    let (nonce, ciphertext) = Aes256GcmCipher::split_encrypted_data(&encrypted).unwrap();

    let result = Aes256GcmCipher::decrypt(&key2, &nonce, ciphertext);
    assert!(result.is_err());
}

#[test]
fn test_aes256_gcm_decrypt_wrong_nonce() {
    let key = Aes256GcmKey::generate();
    let plaintext = b"Secret data";

    let encrypted = Aes256GcmCipher::default().encrypt_with_nonce(&key, plaintext.as_ref()).unwrap();
    let ciphertext = &encrypted[12..];

    let wrong_nonce = Aes256GcmNonce::generate();
    let result = Aes256GcmCipher::decrypt(&key, &wrong_nonce, ciphertext);
    assert!(result.is_err());
}

#[test]
fn test_aes256_gcm_decrypt_tampered_ciphertext() {
    let key = Aes256GcmKey::generate();
    let plaintext = b"Secret data";

    let mut encrypted = Aes256GcmCipher::default().encrypt_with_nonce(&key, plaintext.as_ref()).unwrap();
    encrypted[12] ^= 0xff;

    let (nonce, ciphertext) = Aes256GcmCipher::split_encrypted_data(&encrypted).unwrap();

    let result = Aes256GcmCipher::decrypt(&key, &nonce, ciphertext);
    assert!(result.is_err());
}

#[test]
fn test_aes256_gcm_encrypt_empty_plaintext() {
    let key = Aes256GcmKey::generate();
    let plaintext = b"";

    let encrypted = Aes256GcmCipher::default().encrypt_with_nonce(&key, plaintext.as_ref()).unwrap();
    assert_eq!(encrypted.len(), 28);

    let (nonce, ciphertext) = Aes256GcmCipher::split_encrypted_data(&encrypted).unwrap();

    let decrypted = Aes256GcmCipher::decrypt(&key, &nonce, ciphertext).unwrap();
    assert!(decrypted.is_empty());
}

#[test]
fn test_aes256_gcm_encrypt_large_plaintext() {
    let key = Aes256GcmKey::generate();
    let plaintext = vec![0x42u8; 10000];

    let encrypted = Aes256GcmCipher::default().encrypt_with_nonce(&key, &plaintext).unwrap();
    assert_eq!(encrypted.len(), 10028);

    let (nonce, ciphertext) = Aes256GcmCipher::split_encrypted_data(&encrypted).unwrap();

    let decrypted = Aes256GcmCipher::decrypt(&key, &nonce, ciphertext).unwrap();
    assert_eq!(decrypted, plaintext);
}
