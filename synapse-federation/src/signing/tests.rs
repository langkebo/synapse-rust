//! `signing` 的单元测试：共享夹具与导入在本模块，用例按被测函数拆子模块。

use super::*;
use ed25519_dalek::{Verifier, VerifyingKey};
use synapse_common::canonical_json;

mod edge_content;
mod json_and_hash;
mod pdu_signature;
mod signing_material;

fn generate_test_key() -> (String, ed25519_dalek::SigningKey) {
    let secret_bytes: [u8; 32] = [
        1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30,
        31, 32,
    ];
    let signing_key = SigningKey::from_bytes(&secret_bytes);
    let secret_b64 = base64::engine::general_purpose::STANDARD_NO_PAD.encode(secret_bytes);
    (secret_b64, signing_key)
}

use crate::client::ServerKeys;
use crate::test_mocks::MockFederationClient;

/// Helper: build a ServerKeys struct from a signing key's public key.
fn make_server_keys(server_name: &str, key_id: &str, signing_key: &SigningKey) -> ServerKeys {
    let pub_b64 = base64::engine::general_purpose::STANDARD_NO_PAD.encode(signing_key.verifying_key().to_bytes());
    ServerKeys {
        server_name: server_name.to_string(),
        verify_keys: serde_json::json!({ key_id: { "key": pub_b64 } }),
        old_verify_keys: serde_json::json!({}),
        signatures: serde_json::json!({}),
        valid_until_ts: synapse_common::current_timestamp_millis() + 3_600_000,
    }
}

/// Helper: sign a PDU the way production does.
///
/// U-13: this used a bare `sign_json` (no per-room-version redaction), which
/// is exactly why the verifier's incorrect byte computation was invisible
/// here — signer and verifier were both wrong in the same direction. It now
/// goes through [`sign_and_hash_event`], so the verifier must accept what the
/// server actually emits.
fn sign_pdu(server_name: &str, key_id: &str, secret_b64: &str, pdu: &mut Value) {
    sign_and_hash_event("10", server_name, key_id, secret_b64, pdu).unwrap();
}
