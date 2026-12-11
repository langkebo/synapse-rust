use zeroize::{Zeroize, ZeroizeOnDrop};

use super::super::*;

#[test]
fn test_aes256_gcm_key_generate() {
    let key = Aes256GcmKey::generate();
    assert_eq!(key.bytes.len(), 32);
}

#[test]
fn test_aes256_gcm_key_from_bytes() {
    let bytes = [0x12u8; 32];
    let key = Aes256GcmKey::from_bytes(bytes);
    assert_eq!(&key.bytes, &bytes);
}

#[test]
fn test_aes256_gcm_key_different_each_time() {
    let key1 = Aes256GcmKey::generate();
    let key2 = Aes256GcmKey::generate();
    assert_ne!(&key1.bytes, &key2.bytes);
}

// E2EE-03: AES 密钥材料必须与 Ed25519 私钥一样实现零化
#[test]
fn test_aes256_gcm_key_implements_zeroize_on_drop() {
    fn assert_zeroize_on_drop<T: ZeroizeOnDrop>() {}
    assert_zeroize_on_drop::<Aes256GcmKey>();
}

#[test]
fn test_aes256_gcm_key_zeroize_clears_bytes() {
    let mut key = Aes256GcmKey::from_bytes([0xABu8; 32]);
    key.zeroize();
    assert_eq!(&key.bytes, &[0u8; 32]);
}

#[test]
fn test_aes256_gcm_nonce_generate() {
    let nonce = Aes256GcmNonce::generate();
    assert_eq!(nonce.bytes.len(), 12);
}

#[test]
fn test_aes256_gcm_nonce_from_bytes() {
    let bytes = [0x34u8; 12];
    let nonce = Aes256GcmNonce::from_bytes(bytes).unwrap();
    assert_eq!(&nonce.bytes, &bytes);
}

#[test]
fn test_aes256_gcm_nonce_different_each_time() {
    let nonce1 = Aes256GcmNonce::generate();
    let nonce2 = Aes256GcmNonce::generate();
    assert_ne!(&nonce1.bytes, &nonce2.bytes);
}

#[test]
fn test_aes256_gcm_ciphertext_new() {
    let nonce = Aes256GcmNonce::from_bytes([0x12u8; 12]).unwrap();
    let ciphertext = vec![0x34u8; 20];
    let cipher = Aes256GcmCiphertext::new(nonce.clone(), ciphertext.clone());
    assert_eq!(cipher.nonce(), &nonce);
    assert_eq!(cipher.ciphertext(), &ciphertext);
}

#[test]
fn test_aes256_gcm_ciphertext_as_ref() {
    let nonce = Aes256GcmNonce::from_bytes([0x12u8; 12]).unwrap();
    let ciphertext = vec![0x34u8; 20];
    let cipher = Aes256GcmCiphertext::new(nonce, ciphertext.clone());
    assert_eq!(cipher.as_ref(), &ciphertext);
}
