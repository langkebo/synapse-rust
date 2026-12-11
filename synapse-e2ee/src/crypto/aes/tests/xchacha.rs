use super::super::*;

#[test]
fn test_xchacha20_poly1305_nonce_generate() {
    let nonce = XChaCha20Poly1305Nonce::generate();
    assert_eq!(nonce.as_bytes().len(), 24);
}

#[test]
fn test_xchacha20_poly1305_nonce_from_bytes() {
    let bytes = [0x56u8; 24];
    let nonce = XChaCha20Poly1305Nonce::from_bytes(bytes).unwrap();
    assert_eq!(nonce.as_bytes(), &bytes);
}

#[test]
fn test_xchacha20_poly1305_nonce_different_each_time() {
    let nonce1 = XChaCha20Poly1305Nonce::generate();
    let nonce2 = XChaCha20Poly1305Nonce::generate();
    assert_ne!(&nonce1.bytes, &nonce2.bytes);
}

#[test]
fn test_xchacha20_poly1305_encrypt_decrypt_roundtrip() {
    let key = [0x42u8; 32];
    let plaintext = b"Hello, XChaCha20-Poly1305!";

    let encrypted = XChaCha20Poly1305Cipher::new().encrypt(&key, plaintext.as_ref()).unwrap();
    assert!(encrypted.len() > 24);

    let nonce = XChaCha20Poly1305Nonce::from_bytes(&encrypted[0..24]).unwrap();
    let ciphertext = &encrypted[24..];

    let decrypted = XChaCha20Poly1305Cipher::decrypt(&key, &nonce, ciphertext).unwrap();
    assert_eq!(decrypted, plaintext);
}

#[test]
fn test_xchacha20_poly1305_encrypt_different_nonces() {
    let key = [0x42u8; 32];
    let plaintext = b"Test message";

    let encrypted1 = XChaCha20Poly1305Cipher::new().encrypt(&key, plaintext.as_ref()).unwrap();
    let encrypted2 = XChaCha20Poly1305Cipher::new().encrypt(&key, plaintext.as_ref()).unwrap();

    assert_ne!(encrypted1[0..24], encrypted2[0..24]);
    assert_ne!(encrypted1[24..], encrypted2[24..]);
}
