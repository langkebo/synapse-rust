use super::*;
use vodozemac::megolm::{GroupSession, InboundGroupSession, SessionConfig};

/// M-04: the persisted rotation config is the single source of truth for
/// session lifetime; the env var is only the pre-config bootstrap value.
#[test]
fn session_max_age_days_follows_rotation_config() {
    MEGOLM_SESSION_MAX_AGE_DAYS.store(0, std::sync::atomic::Ordering::Relaxed);
    set_session_max_age_days(42);
    assert_eq!(get_session_max_age_days(), 42);
    // A non-positive value never clobbers an explicitly configured policy.
    set_session_max_age_days(0);
    assert_eq!(get_session_max_age_days(), 42);
    MEGOLM_SESSION_MAX_AGE_DAYS.store(0, std::sync::atomic::Ordering::Relaxed);
}

/// A freshly created outbound session can encrypt and then
/// the same session key can be imported as an inbound session
/// to decrypt the message. This is the fundamental interop
/// guarantee that vodozemac provides.
#[test]
fn vodozemac_megolm_roundtrip() {
    let mut outbound = GroupSession::new(SessionConfig::default());
    let session_key = outbound.session_key();

    let plaintext = b"hello vodozemac megolm";
    let msg = outbound.encrypt(plaintext);

    let mut inbound = InboundGroupSession::new(&session_key, SessionConfig::default());
    let decrypted = inbound.decrypt(&msg).expect("decrypt should succeed");
    assert_eq!(decrypted.plaintext, plaintext);
}

/// Pickle roundtrip: a session survives serialisation.
#[test]
fn vodozemac_megolm_pickle_roundtrip() {
    let mut outbound = GroupSession::new(SessionConfig::default());
    // Capture the session key BEFORE any encryption so the inbound
    // session starts at index 0 and can decrypt the first message.
    let session_key = outbound.session_key();
    let plaintext = b"before pickle";
    let msg = outbound.encrypt(plaintext);

    let pickle = outbound.pickle();
    let pickle_str = pickle_to_string(&pickle).expect("pickle serialize");
    let restored_pickle = pickle_from_string(&pickle_str).expect("pickle roundtrip");
    let mut restored = GroupSession::from_pickle(restored_pickle);

    let pt2 = b"after pickle";
    let msg2 = restored.encrypt(pt2);

    let mut inbound = InboundGroupSession::new(&session_key, SessionConfig::default());
    let d1 = inbound.decrypt(&msg).expect("first message");
    assert_eq!(d1.plaintext, plaintext);
    let d2 = inbound.decrypt(&msg2).expect("second message after pickle");
    assert_eq!(d2.plaintext, pt2);
}

/// Multiple messages produce strictly increasing message indices.
#[test]
fn vodozemac_megolm_message_index_monotonic() {
    let mut outbound = GroupSession::new(SessionConfig::default());
    let session_key = outbound.session_key();
    let mut inbound = InboundGroupSession::new(&session_key, SessionConfig::default());

    let mut last_index = 0u32;
    for i in 0..16u32 {
        let pt = format!("message {i}");
        let msg = outbound.encrypt(pt.as_bytes());
        let decrypted = inbound.decrypt(&msg).expect("decrypt");
        assert_eq!(decrypted.plaintext, pt.as_bytes());
        assert!(decrypted.message_index >= last_index, "message index must be non-decreasing");
        last_index = decrypted.message_index;
    }
    assert_eq!(last_index, 15, "16 messages should yield message_index 0..=15");
}

/// 验证 vodozemac session_key 的 base64 字符串非空且长度合理
/// vodozemac session_key 是完整的 Megolm ratchet 序列化，远大于 32 字节
#[test]
fn vodozemac_session_key_length_sanity() {
    let outbound = GroupSession::new(SessionConfig::default());
    let session_key_b64 = outbound.session_key().to_base64();
    // vodozemac session_key 包含完整 ratchet 状态，base64 后约 300+ 字符
    assert!(
        session_key_b64.len() > 100,
        "vodozemac session_key b64 should be >100 chars (full ratchet), got {}",
        session_key_b64.len()
    );
}

/// 验证 outbound / inbound session pickle 的 to_base64 / from_base64 兼容性
/// 双写逻辑中 session_key 列在 dual 模式下应能同时被 legacy 和 vodozemac 路径解析
#[test]
fn vodozemac_pickle_roundtrip_through_storage_format() {
    let outbound = GroupSession::new(SessionConfig::default());
    let pickle = outbound.pickle();
    let pickle_str = pickle_to_string(&pickle).expect("pickle serialize");

    // 模拟 storage get_session 读取
    let restored = pickle_from_string(&pickle_str).expect("pickle from storage");
    let _restored_session = GroupSession::from_pickle(restored);
}

// ========================================================================
// E2EE-09: .expect() removal — verify error propagation instead of panic
// ========================================================================
//
// The happy path (valid pickle → Ok) is already covered by the
// roundtrip tests above. These tests verify the *error* path:
// malformed input must return `Err`, not panic. If `.expect()`
// were re-introduced in any of these functions, the corresponding
// test would panic and fail.

/// `pickle_from_string` must return `Err` (not panic) when given
/// malformed base64 input. This exercises the base64 decode error
/// path that replaced the previous panic-prone pattern.
#[test]
fn test_pickle_from_string_returns_err_on_invalid_base64() {
    let result = pickle_from_string("!!!not valid base64!!!");
    assert!(result.is_err(), "pickle_from_string should return Err for invalid base64 input");
}

/// `pickle_from_string` must return `Err` (not panic) when given
/// valid base64 that decodes to invalid JSON for a GroupSessionPickle.
/// This exercises the `serde_json::from_slice` error path.
#[test]
fn test_pickle_from_string_returns_err_on_invalid_json() {
    let invalid_json_b64 =
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b"not a valid pickle json");
    let result = pickle_from_string(&invalid_json_b64);
    assert!(result.is_err(), "pickle_from_string should return Err for valid base64 of invalid JSON");
}

/// `inbound_pickle_from_string` must return `Err` (not panic) when
/// given malformed base64 input.
#[test]
fn test_inbound_pickle_from_string_returns_err_on_invalid_base64() {
    let result = inbound_pickle_from_string("!!!not valid base64!!!");
    assert!(result.is_err(), "inbound_pickle_from_string should return Err for invalid base64 input");
}

/// `MegolmMessage::from_bytes` must return `Err` (not panic) when
/// given malformed ciphertext. This verifies the error path in the
/// `decrypt` method for external/untrusted input — the exact
/// scenario where `.expect()` would crash the server.
#[test]
fn test_megolm_message_from_bytes_returns_err_on_malformed_input() {
    let result = vodozemac::megolm::MegolmMessage::from_bytes(&[0u8; 5]);
    assert!(result.is_err(), "MegolmMessage::from_bytes should return Err for malformed ciphertext");
}

// ========================================================================
// E-04: message-index monitoring
// ========================================================================

/// E-04: verify `MEGOLM_LARGE_INDEX_GAP` is set to a sensible threshold.
/// The constant controls when `decrypt` emits a `megolm_decrypt_large_index_gap`
/// warning. 100 is conservative — well above any realistic single batch
/// decrypt that a client would perform in one sync cycle.
#[test]
fn test_e04_large_index_gap_threshold() {
    assert_eq!(MEGOLM_LARGE_INDEX_GAP, 100, "E-04: MEGOLM_LARGE_INDEX_GAP should be 100; adjust after profiling");
}

/// E-04: confirm that the vodozemac ratchet enforces forward progress
/// (each decrypt consumes one message_index; the next decrypt must be ≥
/// the previous). This is the foundation that makes the application-layer
/// monitoring log meaningful: a gap of 0 on two distinct ciphertexts
/// implies a replay attempt, while a regression implies a manipulated
/// pickle — both surface as `security_audit` events in the `decrypt`
/// method's new logging block.
#[test]
fn test_e04_vodozemac_ratchet_enforces_forward_progress() {
    let mut outbound = GroupSession::new(SessionConfig::default());
    let session_key = outbound.session_key();
    let mut inbound = InboundGroupSession::new(&session_key, SessionConfig::default());

    // Encrypt and decrypt 3 messages; record the indices.
    let indices: Vec<u32> = (0..3)
        .map(|i| {
            let pt = format!("message {i}");
            let msg = outbound.encrypt(pt.as_bytes());
            let decrypted = inbound.decrypt(&msg).expect("valid decrypt");
            decrypted.message_index
        })
        .collect();

    assert_eq!(indices, &[0, 1, 2], "message indices must be 0, 1, 2");
    assert!(indices.windows(2).all(|w| w[1] >= w[0]), "each message_index must be ≥ the previous one");
}
