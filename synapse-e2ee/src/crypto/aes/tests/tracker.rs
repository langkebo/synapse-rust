use std::sync::Arc;

use crate::crypto::CryptoError;

use super::super::*;

#[test]
fn test_nonce_tracker_detects_reuse() {
    let tracker = NonceTracker::new();
    let nonce = [1u8; 12];

    assert!(tracker.check_and_record(&nonce).is_ok());
    assert!(tracker.check_and_record(&nonce).is_err());
    assert_eq!(tracker.check_and_record(&nonce).unwrap_err(), CryptoError::NonceReuseDetected);
}

#[test]
fn test_nonce_tracker_counter_increments() {
    let tracker = NonceTracker::new();
    assert_eq!(tracker.counter(), 0);

    tracker.check_and_record(&[1u8; 12]).unwrap();
    assert_eq!(tracker.counter(), 1);

    tracker.check_and_record(&[2u8; 12]).unwrap();
    assert_eq!(tracker.counter(), 2);
}

#[test]
fn test_nonce_tracker_is_nonce_used() {
    let tracker = NonceTracker::new();
    let nonce = [1u8; 12];

    assert!(!tracker.is_nonce_used(&nonce));
    tracker.check_and_record(&nonce).unwrap();
    assert!(tracker.is_nonce_used(&nonce));
}

#[test]
fn test_nonce_tracker_clear() {
    let tracker = NonceTracker::new();
    tracker.check_and_record(&[1u8; 12]).unwrap();
    tracker.check_and_record(&[2u8; 12]).unwrap();
    assert_eq!(tracker.counter(), 2);

    tracker.clear();
    assert_eq!(tracker.counter(), 0);
    assert!(!tracker.is_nonce_used(&[1u8; 12]));
}

#[test]
fn test_secure_nonce_generator_aes_gcm() {
    let tracker = Arc::new(NonceTracker::new());
    let generator = SecureNonceGenerator::new(Arc::clone(&tracker));

    let nonce1 = generator.generate_aes_gcm_nonce().unwrap();
    let nonce2 = generator.generate_aes_gcm_nonce().unwrap();

    assert_ne!(nonce1.as_bytes(), nonce2.as_bytes());
    assert_eq!(generator.counter(), 2);
}

#[test]
fn test_secure_nonce_generator_xchacha() {
    let tracker = Arc::new(NonceTracker::new());
    let generator = SecureNonceGenerator::new(Arc::clone(&tracker));

    let nonce1 = generator.generate_xchacha_nonce().unwrap();
    let nonce2 = generator.generate_xchacha_nonce().unwrap();

    assert_ne!(nonce1.as_bytes(), nonce2.as_bytes());
    assert_eq!(generator.counter(), 2);
}

#[test]
// 审计 #2：AES-GCM 的 96 位 nonce 必须全部来自 CSPRNG。
//
// 旧实现是「4 字节随机 + 8 字节计数器」，计数器在服务重建时归零，而加密密钥
// 是配置里的长期密钥——跨重启后唯一性退化到 32 位随机前缀。这里锁住的是
// 「计数器不再参与 nonce 构造」这件事：后 8 字节必须不可预测且随样本变化。
fn test_aes_gcm_nonce_is_fully_random_not_counter_derived() {
    let tracker = Arc::new(NonceTracker::new());
    let generator = SecureNonceGenerator::new(Arc::clone(&tracker));

    let nonce1 = generator.generate_aes_gcm_nonce().unwrap();
    let nonce2 = generator.generate_aes_gcm_nonce().unwrap();

    // 旧实现会把计数器 0 / 1 直接写进后 8 字节。
    assert_ne!(&nonce1.bytes[4..12], &0u64.to_be_bytes(), "nonce must not embed a zeroed counter");
    assert_ne!(&nonce2.bytes[4..12], &1u64.to_be_bytes(), "nonce must not embed an incrementing counter");

    // 曾经的计数器位必须是随机的：32 个样本的末字节应呈现高基数分布，
    // 若退回计数器方案，这里只会拿到极少数几个不同取值。
    let last_bytes: std::collections::HashSet<u8> =
        (0..32).map(|_| generator.generate_aes_gcm_nonce().unwrap().bytes[11]).collect();
    assert!(
        last_bytes.len() > 8,
        "trailing nonce byte must be random, got only {} distinct values in 32 samples",
        last_bytes.len()
    );
}

// 审计 #2：服务重建（新生成器 + 同一持久密钥）不得产生可预测的 nonce。
#[test]
fn test_aes_gcm_nonce_unique_across_generator_restart() {
    let tracker = Arc::new(NonceTracker::new());
    let before = SecureNonceGenerator::new(Arc::clone(&tracker));
    // 模拟服务重建：全新生成器，但共用同一个 tracker（同一持久密钥场景）。
    let after = SecureNonceGenerator::new(Arc::clone(&tracker));

    assert_ne!(
        before.generate_aes_gcm_nonce().unwrap().bytes,
        after.generate_aes_gcm_nonce().unwrap().bytes,
        "a restarted generator must not repeat the previous instance's nonce"
    );
}

#[test]
fn test_e2ee_crypto_provider_aes() {
    let provider = E2eeCryptoProvider::new();
    let key = Aes256GcmKey::generate();
    let plaintext = b"Secret message";

    let encrypted = provider.encrypt_aes(&key, plaintext.as_ref()).unwrap();
    let (nonce, ciphertext) = Aes256GcmCipher::split_encrypted_data(&encrypted).unwrap();

    let decrypted = provider.decrypt_aes(&key, &nonce, ciphertext).unwrap();
    assert_eq!(decrypted, plaintext);
}

#[test]
fn test_e2ee_crypto_provider_xchacha() {
    let provider = E2eeCryptoProvider::new();
    let key = [0x42u8; 32];
    let plaintext = b"Secret message";

    let encrypted = provider.encrypt_xchacha(&key, plaintext.as_ref()).unwrap();
    let nonce = XChaCha20Poly1305Nonce::from_bytes(&encrypted[0..24]).unwrap();
    let ciphertext = &encrypted[24..];

    let decrypted = E2eeCryptoProvider::decrypt_xchacha(&key, &nonce, ciphertext).unwrap();
    assert_eq!(decrypted, plaintext);
}

#[test]
fn test_e2ee_crypto_provider_nonce_tracking() {
    let provider = E2eeCryptoProvider::new();
    let key = Aes256GcmKey::generate();
    let plaintext = b"Test";

    let encrypted = provider.encrypt_aes(&key, plaintext.as_ref()).unwrap();
    let (nonce, _) = Aes256GcmCipher::split_encrypted_data(&encrypted).unwrap();

    assert!(provider.is_nonce_used(&nonce.bytes));
    assert_eq!(provider.nonce_counter(), 1);
}

#[test]
fn test_nonce_uniqueness_stress() {
    let provider = E2eeCryptoProvider::with_history_size(1000);
    let key = Aes256GcmKey::generate();
    let plaintext = b"Test";

    let mut nonces = std::collections::HashSet::new();
    for _ in 0..100 {
        let encrypted = provider.encrypt_aes(&key, plaintext.as_ref()).unwrap();
        let (nonce, _) = Aes256GcmCipher::split_encrypted_data(&encrypted).unwrap();
        assert!(nonces.insert(nonce.bytes.to_vec()), "Duplicate nonce detected!");
    }

    assert_eq!(nonces.len(), 100);
}

#[test]
fn test_xchacha_larger_nonce_space() {
    let provider = E2eeCryptoProvider::new();
    let key = [0x42u8; 32];
    let plaintext = b"Test";

    let encrypted = provider.encrypt_xchacha(&key, plaintext.as_ref()).unwrap();
    assert_eq!(encrypted.len(), 24 + plaintext.len() + 16);
}

#[test]
fn test_nonce_tracker_pruning() {
    let tracker = NonceTracker::with_history_size(100);

    for i in 0..150u8 {
        let nonce = [i; 12];
        tracker.check_and_record(&nonce).unwrap();
    }

    assert!(tracker.used_nonces.len() <= 100);
}

// 审计 #5：剪枝必须淘汰**最旧**的条目。此前直接迭代 DashSet，得到的是哈希序，
// 等于随机丢弃一半——近期用过的 nonce 也可能被丢掉而失去重用保护。
#[test]
fn test_nonce_tracker_prunes_oldest_first() {
    let tracker = NonceTracker::with_history_size(4);

    for i in 0..4u8 {
        tracker.check_and_record(&[i; 12]).unwrap();
    }

    // 填满后剪到 max/2 = 2 条，留下的必须是最新的两条。
    assert_eq!(tracker.used_nonces.len(), 2, "tracker should retain max_history_size / 2 entries");
    assert!(!tracker.is_nonce_used(&[0u8; 12]), "oldest nonce must be evicted first");
    assert!(!tracker.is_nonce_used(&[1u8; 12]), "second-oldest nonce must be evicted next");
    assert!(tracker.is_nonce_used(&[2u8; 12]), "recently used nonce must survive pruning");
    assert!(tracker.is_nonce_used(&[3u8; 12]), "most recent nonce must survive pruning");
}

// 审计 #5：键按 (长度, 字节) 索引，12 字节的 AES-GCM nonce 不能和同前缀的
// 24 字节 XChaCha nonce 视为同一条，否则会误报 nonce 重用。
#[test]
fn test_nonce_tracker_distinguishes_nonce_lengths() {
    let tracker = NonceTracker::new();

    tracker.check_and_record(&[1u8; 12]).unwrap();
    tracker.check_and_record(&[1u8; 24]).unwrap();

    assert!(tracker.is_nonce_used(&[1u8; 12]));
    assert!(tracker.is_nonce_used(&[1u8; 24]));
}

#[test]
fn test_nonce_tracker_rejects_invalid_lengths() {
    let tracker = NonceTracker::new();

    assert_eq!(tracker.check_and_record(&[]).unwrap_err(), CryptoError::InvalidNonceLength);
    assert_eq!(tracker.check_and_record(&[0u8; 25]).unwrap_err(), CryptoError::InvalidNonceLength);
    assert_eq!(tracker.counter(), 0, "rejected nonces must not advance the counter");
}

#[test]
fn test_concurrent_nonce_generation() {
    use std::thread;

    let provider = Arc::new(E2eeCryptoProvider::new());
    let key = Arc::new(Aes256GcmKey::generate());
    let mut handles = vec![];

    for _ in 0..10 {
        let provider_clone = Arc::clone(&provider);
        let key_clone = Arc::clone(&key);
        handles.push(thread::spawn(move || {
            let mut nonces = vec![];
            for _ in 0..10 {
                let encrypted = provider_clone.encrypt_aes(&key_clone, b"test").unwrap();
                let (nonce, _) = Aes256GcmCipher::split_encrypted_data(&encrypted).unwrap();
                nonces.push(nonce.bytes.to_vec());
            }
            nonces
        }));
    }

    let all_nonces: Vec<Vec<u8>> = handles.into_iter().flat_map(|h| h.join().unwrap()).collect();
    let unique_nonces: std::collections::HashSet<Vec<u8>> = all_nonces.iter().cloned().collect();

    assert_eq!(all_nonces.len(), 100);
    assert_eq!(unique_nonces.len(), 100, "Duplicate nonces detected in concurrent test!");
}

#[test]
fn test_secure_nonce_generator_prevents_reuse() {
    let tracker = Arc::new(NonceTracker::new());
    let generator = SecureNonceGenerator::new(Arc::clone(&tracker));

    let nonce = generator.generate_aes_gcm_nonce().unwrap();
    assert!(tracker.is_nonce_used(&nonce.bytes));

    let result = tracker.check_and_record(&nonce.bytes);
    assert_eq!(result.unwrap_err(), CryptoError::NonceReuseDetected);
}

#[test]
fn test_aes_gcm_nonce_invalid_length() {
    let short_bytes = [0u8; 8];
    let result = Aes256GcmNonce::from_bytes(short_bytes);
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), CryptoError::InvalidNonceLength);
}

#[test]
fn test_xchacha_nonce_invalid_length() {
    let short_bytes = [0u8; 12];
    let result = XChaCha20Poly1305Nonce::from_bytes(short_bytes);
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), CryptoError::InvalidNonceLength);
}
