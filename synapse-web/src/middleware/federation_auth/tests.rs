use super::*;
#[cfg(feature = "test-utils")]
use crate::routes::AppState;
#[cfg(feature = "test-utils")]
use axum::extract::FromRef;
#[cfg(feature = "test-utils")]
use ed25519_dalek::Signer;
#[cfg(feature = "test-utils")]
use std::sync::Arc;
#[cfg(feature = "test-utils")]
use synapse_cache::{CacheConfig, CacheManager};
#[cfg(feature = "test-utils")]
use synapse_services::ServiceContainer;

// ── SEC-14 裁决：缺 `ts` 必须放行（`ts` 不在规范的授权参数集里）─────────────
//
// 这几条钉的不是"实现细节"，而是**一个曾经被写成缺陷的裁决**：审计 SEC-14 建议
// "缺 ts ⇒ 401"，照做会让本服务器**拒掉自己发出的每一个联邦请求** ——
// `synapse-federation/src/client.rs` 拼的 X-Matrix 头只有 origin/destination/key/sig。
// 谁想再"加固"这一段，必须先让下面这四条里那条 `missing_is_absent` 改口。

#[test]
fn missing_signature_timestamp_is_accepted() {
    // 关键：`None` 不是错误，是**规范允许的请求形态**。
    assert_eq!(super::evaluate_signature_timestamp(None, 300_000), super::TimestampCheck::Absent);
}

#[test]
fn stale_signature_timestamp_is_rejected() {
    let tolerance = 300_000; // 5 分钟
    let stale = synapse_common::current_timestamp_millis() - tolerance - 60_000;
    match super::evaluate_signature_timestamp(Some(stale), tolerance) {
        super::TimestampCheck::Stale(reason) => assert!(!reason.is_empty(), "拒绝时必须给出原因"),
        other => panic!("超出容差窗口的 ts 必须判 Stale，实际 {other:?}"),
    }
}

#[test]
fn fresh_signature_timestamp_is_accepted() {
    let now = synapse_common::current_timestamp_millis();
    assert_eq!(super::evaluate_signature_timestamp(Some(now), 300_000), super::TimestampCheck::Fresh);
}

#[test]
fn non_positive_tolerance_disables_the_check() {
    // `signing_ts_tolerance_ms <= 0` 是运维的关闭开关：带了 ts 也不校验。
    assert_eq!(super::evaluate_signature_timestamp(Some(0), 0), super::TimestampCheck::Disabled);
    assert_eq!(super::evaluate_signature_timestamp(Some(i64::MAX / 2), -1), super::TimestampCheck::Disabled);
}

#[test]
fn test_extract_verify_key_from_server_key_response() {
    let body = serde_json::json!({
        "server_name": "example.org",
        "verify_keys": {
            "ed25519:abc": { "key": "SGVsbG9Xb3JsZA" }
        }
    });

    let key = extract_verify_key_from_server_keys(&body, "example.org", "ed25519:abc");
    assert_eq!(key, Some(("SGVsbG9Xb3JsZA".to_string(), None)));
}

#[test]
fn test_extract_verify_key_from_query_response() {
    let body = serde_json::json!({
        "server_keys": [
            {
                "server_name": "example.org",
                "verify_keys": {
                    "ed25519:abc": { "key": "SGVsbG9Xb3JsZA" }
                }
            }
        ]
    });

    let key = extract_verify_key_from_server_keys(&body, "example.org", "ed25519:abc");
    assert_eq!(key, Some(("SGVsbG9Xb3JsZA".to_string(), None)));
}

#[test]
fn test_parse_x_matrix_authorization_header() {
    let params =
        parse_x_matrix_authorization(r#"X-Matrix origin="test.example.com", key="ed25519:test", sig="abc123""#)
            .expect("header should parse");

    assert_eq!(params.origin, "test.example.com");
    assert_eq!(params.key, "ed25519:test");
    assert_eq!(params.sig, "abc123");
}

#[test]
fn test_parse_x_matrix_authorization_parameter_names_case_insensitive() {
    let params = parse_x_matrix_authorization(
        r#"X-Matrix Origin="test.example.com", Destination="dest.example.com", Key="ed25519:test", Sig="abc123""#,
    )
    .expect("header should parse");

    assert_eq!(params.origin, "test.example.com");
    assert_eq!(params.destination.as_deref(), Some("dest.example.com"));
    assert_eq!(params.key, "ed25519:test");
    assert_eq!(params.sig, "abc123");
}

// ── S1 修复测试：SigningTs 解析与校验 ──────────────────────────

#[test]
fn test_parse_x_matrix_authorization_with_ts() {
    let params = parse_x_matrix_authorization(
        r#"X-Matrix origin="test.example.com", key="ed25519:test", sig="abc123", ts=1700000000000"#,
    )
    .expect("header with ts should parse");

    assert_eq!(params.origin, "test.example.com");
    assert_eq!(params.key, "ed25519:test");
    assert_eq!(params.sig, "abc123");
    assert_eq!(params.ts, Some(1_700_000_000_000));
}

#[test]
fn test_parse_x_matrix_authorization_ts_optional() {
    // 不带 ts 的头仍应正常解析（向后兼容）
    let params =
        parse_x_matrix_authorization(r#"X-Matrix origin="test.example.com", key="ed25519:test", sig="abc123""#)
            .expect("header without ts should parse");

    assert_eq!(params.origin, "test.example.com");
    assert_eq!(params.ts, None);
}

#[test]
fn test_parse_x_matrix_authorization_ts_quoted() {
    let params = parse_x_matrix_authorization(
        r#"X-Matrix origin="test.example.com", key="ed25519:test", sig="abc123", ts="1700000000000""#,
    )
    .expect("header with quoted ts should parse");

    assert_eq!(params.ts, Some(1_700_000_000_000));
}

#[test]
fn test_parse_x_matrix_authorization_ts_invalid_ignored() {
    // 非数字 ts 应被忽略（解析为 None），不阻止整个头解析
    let params = parse_x_matrix_authorization(
        r#"X-Matrix origin="test.example.com", key="ed25519:test", sig="abc123", ts="not-a-number""#,
    )
    .expect("header with invalid ts should still parse");

    assert_eq!(params.ts, None);
}

// ── S5 修复测试：签名缓存键纳入签名本身 + 不缓存失败 ──────────

#[test]
fn test_compute_signature_content_hash_different_for_different_signed_bytes() {
    // S5: 不同 signed_bytes 产生不同 content_hash（这是已有行为，验证不退化）
    let hash1 = compute_signature_content_hash(b"content with signature A");
    let hash2 = compute_signature_content_hash(b"content with signature B");
    assert_ne!(hash1, hash2, "不同 signed_bytes 必须产生不同 hash");
}

#[cfg(feature = "test-utils")]
#[tokio::test]
async fn test_verify_federation_signature_with_local_config_key() {
    let signing_key_bytes = [7u8; 32];
    let signing_key_b64 = base64::engine::general_purpose::STANDARD_NO_PAD.encode(signing_key_bytes);
    let key_id = "ed25519:test".to_string();
    let origin = "test.example.com".to_string();
    let body = serde_json::json!({
        "invite": {
            "display_name": "Bridge Invite"
        }
    });
    let uri = "/_matrix/federation/v1/exchange_third_party_invite/!room:test.example.com";

    let mut services = ServiceContainer::new_test().await;
    {
        let cfg = services.core.config_mut();
        cfg.federation.enabled = true;
        cfg.federation.allow_ingress = true;
        cfg.federation.server_name = origin.clone();
        cfg.federation.key_id = Some(key_id.clone());
        cfg.federation.signing_key = Some(signing_key_b64);
    }
    services.core.server_name = origin.clone();

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let state = AppState::new(services, cache);
    let ctx = FederationContext::from_ref(&state);

    let signed_bytes = canonical_federation_request_bytes("PUT", uri, &origin, &origin, Some(&body))
        .expect("canonical bytes must be produced for a valid body");
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&signing_key_bytes);
    let signature = signing_key.sign(&signed_bytes);
    let signature_b64 = base64::engine::general_purpose::STANDARD_NO_PAD.encode(signature.to_bytes());

    let header = format!("X-Matrix origin=\"{origin}\", key=\"{key_id}\", sig=\"{signature_b64}\"");
    let params = parse_x_matrix_authorization(&header).expect("header should parse");

    verify_federation_signature_with_cache(&ctx, &params.origin, &params.key, &params.sig, &signed_bytes, false)
        .await
        .expect("signature should verify against local config key");
}

#[test]
fn test_compute_signature_content_hash_deterministic() {
    let content1 = b"test content for hashing with more data";
    let content2 = b"test content for hashing with more data";
    let content3 = b"different content";

    let hash1 = compute_signature_content_hash(content1);
    let hash2 = compute_signature_content_hash(content2);
    let hash3 = compute_signature_content_hash(content3);

    assert_eq!(hash1, hash2, "Same content should produce same hash");
    assert_ne!(hash1, hash3, "Different content should produce different hash");
    assert_eq!(hash1.len(), 43, "SHA256 Base64 output should be 43 characters");
}

#[test]
fn test_compute_signature_content_hash_empty() {
    let empty_content = b"";
    let hash = compute_signature_content_hash(empty_content);

    assert_eq!(hash.len(), 43);
    assert_ne!(hash, "");
}

#[test]
fn test_compute_signature_content_hash_binary_data() {
    let binary_data: [u8; 16] =
        [0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f];
    let hash = compute_signature_content_hash(&binary_data);

    assert_eq!(hash.len(), 43);
    assert!(hash.chars().all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '='));
}

// ------------------------------------------------------------------
// SEC-13: DEBUG logs must not carry the signed request bytes
// ------------------------------------------------------------------

#[test]
fn signature_fingerprint_is_short_and_deterministic() {
    let bytes = br#"{"content":{"body":"secret message"},"method":"PUT","uri":"/_matrix/federation/v1/send/1"}"#;
    let fingerprint = signature_fingerprint(bytes);

    assert_eq!(fingerprint.len(), 8, "fingerprint must be short enough to log");
    assert_eq!(fingerprint, signature_fingerprint(bytes), "same bytes must fingerprint the same");
    assert!(!fingerprint.contains("secret message"), "fingerprint must not leak the signed payload: {fingerprint}");
    assert_ne!(
        fingerprint,
        signature_fingerprint(br#"{"content":{"body":"other"}}"#),
        "different payloads must be distinguishable"
    );
}

/// SEC-13 ratchet: the two DEBUG sites that used to dump the canonical
/// request bytes now log `len` + `fingerprint`. Put the dump back and this
/// test goes red.
///
/// The needles are `concat!`ed so this test cannot match its own source.
#[test]
fn debug_logs_do_not_dump_signed_bytes() {
    let sources = [include_str!("middleware.rs"), include_str!("verify.rs")];
    let payload_dump = concat!("String::from_utf8_lossy(", "signed_bytes)");
    let canonical_dump = concat!("Canonical request bytes", ": ");
    for source in sources {
        assert!(!source.contains(payload_dump), "SEC-13: DEBUG logs must not print the signed request bytes");
        assert!(!source.contains(canonical_dump), "SEC-13: DEBUG logs must not print the canonical request bytes");
    }
}

// ------------------------------------------------------------------
// F-01: compute_key_cache_ttl_secs MUST cap at 7 days per Matrix spec §1.2
// ------------------------------------------------------------------

#[test]
fn compute_ttl_caps_at_7_days_when_valid_until_is_1_year() {
    // F-01: a peer advertising valid_until_ts one year in the future
    // must NOT cause us to cache for a full year. The spec caps server
    // key validity at 7 days. Hard invariant: ttl ≤ 7d always.
    let one_year_ms: i64 = 365 * 24 * 60 * 60 * 1000;
    let ttl = compute_key_cache_ttl_secs(Some(current_timestamp_millis() + one_year_ms));
    assert!(
        ttl <= MAX_SERVER_KEY_VALIDITY_SECS,
        "F-01 violation: TTL must cap at 7 days ({}) but got {}",
        MAX_SERVER_KEY_VALIDITY_SECS,
        ttl
    );
    // Current default (1h) is tighter than the 7d cap, so the 1h wins.
    assert_eq!(ttl, FEDERATION_KEY_CACHE_TTL_SECS, "current default 1h is the tightest bound for 1y peer validity");
}

#[test]
fn compute_ttl_uses_min_of_default_and_peer_validity() {
    // Peer validity between 1h and 7d → TTL = FEDERATION_KEY_CACHE_TTL_SECS (1h)
    let five_hours_ms: i64 = 5 * 60 * 60 * 1000;
    let ttl = compute_key_cache_ttl_secs(Some(current_timestamp_millis() + five_hours_ms));
    assert_eq!(ttl, FEDERATION_KEY_CACHE_TTL_SECS, "1h default must cap mid-range peer TTL");

    // Peer validity < 1h → TTL = peer remaining validity
    let five_minutes_ms: i64 = 5 * 60 * 1000;
    let ttl_short = compute_key_cache_ttl_secs(Some(current_timestamp_millis() + five_minutes_ms));
    assert_eq!(ttl_short, 5 * 60, "short peer validity must win");
}

#[test]
fn compute_ttl_falls_back_to_default_when_valid_until_is_none() {
    // Malformed / missing valid_until_ts → use default 1h
    let ttl = compute_key_cache_ttl_secs(None);
    assert_eq!(ttl, FEDERATION_KEY_CACHE_TTL_SECS, "None valid_until_ts must use default TTL");
}

#[test]
fn compute_ttl_zero_when_valid_until_is_in_past() {
    // Defensive: already-expired keys must yield TTL=0 so the caller
    // re-fetches immediately rather than serving a stale key.
    let ttl = compute_key_cache_ttl_secs(Some(current_timestamp_millis() - 60_000));
    assert_eq!(ttl, 0, "expired valid_until_ts must yield TTL=0");
}

// ------------------------------------------------------------------
// WEB-22: federation key_id must be validated before URL/cache use
// ------------------------------------------------------------------

#[test]
fn web22_accepts_well_formed_key_ids() {
    for good in ["ed25519:abc123", "ed25519:1", "ed25519:a_b-c.d+e="] {
        assert!(validate_federation_key_id(good).is_ok(), "{good:?} must be accepted");
    }
}

#[test]
fn web22_rejects_malformed_key_ids() {
    for bad in [
        "",
        "ed25519",
        "ed25519:",
        "rsa:abc",
        "ed25519:../../x",
        "ed25519:abc?x=1",
        "ed25519:abc#frag",
        "ed25519:abc/def",
        "ed25519:abc def",
        "ed25519:abc%2e%2e",
    ] {
        assert!(validate_federation_key_id(bad).is_err(), "{bad:?} must be rejected");
    }
    let too_long = format!("ed25519:{}", "a".repeat(200));
    assert!(validate_federation_key_id(&too_long).is_err(), "over-long key id must be rejected");
}
