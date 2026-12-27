//! TJG-Client-Proof v1 协议解析与 P-256 验签。
//!
//! 协议契约见 `docs/CLIENT_ACCESS_SECURITY_OPTIMIZATION_2026-12-27.md` §3.3：
//! - `X-Tjg-Proof: v1.<base64url(payload JSON)>.<base64url(r||s)>`
//! - 签名原文按固定 8 行换行拼接；
//! - 公钥为 P-256 JWK（base64url JSON），`key_id` 为规范化 JWK 的 SHA-256
//!   前 16 字节 base64url（无填充）。

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, VerifyingKey};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// 协议版本头名称。
pub const HEADER_PROOF_VERSION: &str = "x-tjg-proof-version";
/// 安装 ID 头名称。
pub const HEADER_INSTALL_ID: &str = "x-tjg-install-id";
/// 公钥指纹头名称。
pub const HEADER_KEY_ID: &str = "x-tjg-key-id";
/// 时间戳（毫秒）头名称。
pub const HEADER_TIMESTAMP: &str = "x-tjg-timestamp";
/// nonce 头名称。
pub const HEADER_NONCE: &str = "x-tjg-nonce";
/// Token 哈希头名称。
pub const HEADER_TOKEN_HASH: &str = "x-tjg-token-hash";
/// 公钥 JWK 头名称。
pub const HEADER_PUBLIC_KEY: &str = "x-tjg-public-key";
/// Proof 头名称。
pub const HEADER_PROOF: &str = "x-tjg-proof";
/// 应用证明凭证头名称（Play Integrity / App Attest 等）。
pub const HEADER_ATTESTATION: &str = "x-tjg-attestation";
/// 匿名请求使用的 Token 哈希占位符。
pub const ANONYMOUS_TOKEN_HASH: &str = "anonymous";

/// 已解析的 Proof 请求头集合。
#[derive(Debug, Clone, Default)]
pub struct ClientProofHeaders {
    /// `X-Tjg-Proof-Version`。
    pub version: Option<String>,
    /// `X-Tjg-Install-Id`。
    pub install_id: Option<String>,
    /// `X-Tjg-Key-Id`。
    pub key_id: Option<String>,
    /// `X-Tjg-Timestamp`。
    pub timestamp: Option<String>,
    /// `X-Tjg-Nonce`。
    pub nonce: Option<String>,
    /// `X-Tjg-Token-Hash`。
    pub token_hash: Option<String>,
    /// `X-Tjg-Public-Key`。
    pub public_key: Option<String>,
    /// `X-Tjg-Proof`。
    pub proof: Option<String>,
    /// `X-Tjg-Attestation`（`require_attestation=true` 时必需）。
    pub attestation: Option<String>,
}

/// Proof 校验失败原因，对应 §5.7 错误码。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientProofError {
    /// 缺少或无效 Proof（`M_CLIENT_PROOF_REQUIRED`）。
    ProofRequired(String),
    /// nonce 重放（`M_CLIENT_PROOF_REPLAY`）。
    Replay,
    /// Origin 或客户端来源不允许（`M_CLIENT_FORBIDDEN`）。
    Forbidden(String),
    /// 设备安装已吊销（`M_CLIENT_REVOKED`）。
    Revoked,
    /// 需要应用证明（`M_CLIENT_ATTESTATION_REQUIRED`）。
    AttestationRequired,
    /// Token 与设备绑定不匹配（`M_CLIENT_BINDING_MISMATCH`）。
    BindingMismatch,
}

impl ClientProofError {
    /// Matrix 风格错误码。
    pub fn code(&self) -> &'static str {
        match self {
            Self::ProofRequired(_) => "M_CLIENT_PROOF_REQUIRED",
            Self::Replay => "M_CLIENT_PROOF_REPLAY",
            Self::Forbidden(_) => "M_CLIENT_FORBIDDEN",
            Self::Revoked => "M_CLIENT_REVOKED",
            Self::AttestationRequired => "M_CLIENT_ATTESTATION_REQUIRED",
            Self::BindingMismatch => "M_CLIENT_BINDING_MISMATCH",
        }
    }

    /// 建议 HTTP 状态码。
    pub fn status_code(&self) -> u16 {
        match self {
            Self::ProofRequired(_) => 401,
            _ => 403,
        }
    }

    /// 可读错误信息。
    pub fn message(&self) -> String {
        match self {
            Self::ProofRequired(detail) => format!("Client proof required or invalid: {detail}"),
            Self::Replay => "Client proof nonce has already been used".to_string(),
            Self::Forbidden(detail) => format!("Client access forbidden: {detail}"),
            Self::Revoked => "Client installation has been revoked".to_string(),
            Self::AttestationRequired => "Client attestation is required".to_string(),
            Self::BindingMismatch => "Token is not bound to this client installation".to_string(),
        }
    }
}

/// 解析后的 Proof 载荷（字段与协议 JSON 一致）。
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
struct ProofPayload {
    install_id: String,
    key_id: String,
    ts: i64,
    nonce: String,
    method: String,
    path: String,
    token_hash: String,
}

/// 校验通过后的设备身份摘要。
#[derive(Debug, Clone)]
pub struct VerifiedProof {
    /// 安装 ID。
    pub install_id: String,
    /// 公钥指纹。
    pub key_id: String,
    /// 规范化公钥 JWK JSON。
    pub public_key_jwk: String,
    /// Proof 中的 Token 哈希（`anonymous` 或 sha256 hex）。
    pub token_hash: String,
    /// 时间戳（毫秒）。
    pub timestamp_ms: i64,
    /// nonce。
    pub nonce: String,
}

/// 计算原始字符串的 SHA-256 小写十六进制。
pub fn sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// 递归规范化 JSON：对象键按字典序排序、无多余空白。
fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = String::from("{");
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).unwrap_or_default());
                out.push(':');
                out.push_str(&canonical_json(&map[*key]));
            }
            out.push('}');
            out
        }
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", parts.join(","))
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// 解析并校验 P-256 公钥 JWK，返回 `(key_id, canonical_jwk)`。
pub fn parse_public_key_jwk(raw_jwk: &str) -> Result<(String, String, VerifyingKey), ClientProofError> {
    let value: Value = serde_json::from_str(raw_jwk)
        .map_err(|e| ClientProofError::ProofRequired(format!("invalid public key JSON: {e}")))?;
    let object =
        value.as_object().ok_or_else(|| ClientProofError::ProofRequired("public key must be a JWK object".into()))?;
    if object.contains_key("d") {
        return Err(ClientProofError::ProofRequired("private key material must not be sent to the server".into()));
    }
    let kty = object.get("kty").and_then(Value::as_str).unwrap_or_default();
    let crv = object.get("crv").and_then(Value::as_str).unwrap_or_default();
    if kty != "EC" || crv != "P-256" {
        return Err(ClientProofError::ProofRequired("public key must be an EC P-256 JWK".into()));
    }
    let x = object
        .get("x")
        .and_then(Value::as_str)
        .ok_or_else(|| ClientProofError::ProofRequired("public key JWK missing x".into()))?;
    let y = object
        .get("y")
        .and_then(Value::as_str)
        .ok_or_else(|| ClientProofError::ProofRequired("public key JWK missing y".into()))?;
    let x_bytes = URL_SAFE_NO_PAD
        .decode(x.trim_end_matches('='))
        .map_err(|_| ClientProofError::ProofRequired("invalid public key x encoding".into()))?;
    let y_bytes = URL_SAFE_NO_PAD
        .decode(y.trim_end_matches('='))
        .map_err(|_| ClientProofError::ProofRequired("invalid public key y encoding".into()))?;
    if x_bytes.len() != 32 || y_bytes.len() != 32 {
        return Err(ClientProofError::ProofRequired("P-256 coordinates must be 32 bytes".into()));
    }
    let mut sec1 = Vec::with_capacity(65);
    sec1.push(0x04);
    sec1.extend_from_slice(&x_bytes);
    sec1.extend_from_slice(&y_bytes);
    let public_key = p256::PublicKey::from_sec1_bytes(&sec1)
        .map_err(|_| ClientProofError::ProofRequired("invalid P-256 public key".into()))?;
    let verifying_key = VerifyingKey::from(public_key);

    let canonical = canonical_json(&value);
    let digest = Sha256::digest(canonical.as_bytes());
    let key_id = URL_SAFE_NO_PAD.encode(&digest[..16]);
    Ok((key_id, canonical, verifying_key))
}

/// 对规范化 JWK 重算 `key_id`（用于已存公钥与请求头比对）。
pub fn key_id_for_jwk(raw_jwk: &str) -> Result<String, ClientProofError> {
    parse_public_key_jwk(raw_jwk).map(|(key_id, _, _)| key_id)
}

/// 校验 nonce 是否满足协议字符与长度约束。
fn validate_nonce(nonce: &str) -> Result<(), ClientProofError> {
    if !(16..=64).contains(&nonce.len()) {
        return Err(ClientProofError::ProofRequired("nonce length must be 16..=64".into()));
    }
    if !nonce.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err(ClientProofError::ProofRequired("nonce must be base64url characters".into()));
    }
    Ok(())
}

/// 校验 Proof 头并完成 ES256 验签。
///
/// `expected_token_hash` 由调用方按路由语义给出（匿名 / access token 哈希 /
/// refresh token 哈希）；`public_key_jwk` 为已绑定设备的公钥，匿名首次登录时传
/// 请求头中的公钥。
#[allow(
    clippy::too_many_arguments,
    reason = "校验所需字段全部来自协议头与路由上下文，逐项传入避免构造额外校验上下文结构体"
)]
pub fn verify_proof_headers(
    headers: &ClientProofHeaders,
    public_key_jwk: &str,
    expected_token_hash: &str,
    method: &str,
    path_with_query: &str,
    max_clock_skew_seconds: i64,
    now_ms: i64,
) -> Result<VerifiedProof, ClientProofError> {
    let version = headers
        .version
        .as_deref()
        .ok_or_else(|| ClientProofError::ProofRequired("missing X-Tjg-Proof-Version".into()))?;
    if version.trim() != "1" {
        return Err(ClientProofError::ProofRequired(format!("unsupported proof version: {version}")));
    }
    let install_id = headers
        .install_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty() && v.len() <= 128)
        .ok_or_else(|| ClientProofError::ProofRequired("missing or invalid X-Tjg-Install-Id".into()))?
        .to_string();
    let key_id = headers
        .key_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty() && v.len() <= 128)
        .ok_or_else(|| ClientProofError::ProofRequired("missing or invalid X-Tjg-Key-Id".into()))?
        .to_string();
    let timestamp_raw = headers
        .timestamp
        .as_deref()
        .ok_or_else(|| ClientProofError::ProofRequired("missing X-Tjg-Timestamp".into()))?;
    let timestamp_ms: i64 =
        timestamp_raw.trim().parse().map_err(|_| ClientProofError::ProofRequired("invalid X-Tjg-Timestamp".into()))?;
    let skew_ms = max_clock_skew_seconds.saturating_mul(1000);
    if (now_ms - timestamp_ms).abs() > skew_ms {
        return Err(ClientProofError::ProofRequired("proof timestamp outside allowed clock skew".into()));
    }
    let nonce = headers
        .nonce
        .as_deref()
        .map(str::trim)
        .ok_or_else(|| ClientProofError::ProofRequired("missing X-Tjg-Nonce".into()))?
        .to_string();
    validate_nonce(&nonce)?;
    let proof = headers
        .proof
        .as_deref()
        .map(str::trim)
        .ok_or_else(|| ClientProofError::ProofRequired("missing X-Tjg-Proof".into()))?;

    let (jwk_key_id, canonical_jwk, verifying_key) = parse_public_key_jwk(public_key_jwk)?;
    if jwk_key_id != key_id {
        return Err(ClientProofError::ProofRequired("key_id does not match public key fingerprint".into()));
    }

    let mut parts = proof.split('.');
    let (Some("v1"), Some(payload_part), Some(signature_part), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(ClientProofError::ProofRequired("proof must have v1.<payload>.<signature> shape".into()));
    };
    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_part.trim_end_matches('='))
        .map_err(|_| ClientProofError::ProofRequired("proof payload is not base64url".into()))?;
    let payload: ProofPayload = serde_json::from_slice(&payload_bytes)
        .map_err(|_| ClientProofError::ProofRequired("proof payload is not valid JSON".into()))?;

    if payload.install_id != install_id || payload.key_id != key_id || payload.ts != timestamp_ms {
        return Err(ClientProofError::ProofRequired("proof payload does not match request headers".into()));
    }
    if payload.nonce != nonce {
        return Err(ClientProofError::ProofRequired("proof nonce does not match header".into()));
    }
    if !payload.method.eq_ignore_ascii_case(method) {
        return Err(ClientProofError::ProofRequired("proof method does not match request".into()));
    }
    if payload.path != path_with_query {
        return Err(ClientProofError::ProofRequired("proof path does not match request".into()));
    }
    if payload.token_hash != expected_token_hash {
        return Err(ClientProofError::BindingMismatch);
    }
    if let Some(header_hash) = headers.token_hash.as_deref() {
        if header_hash.trim() != expected_token_hash {
            return Err(ClientProofError::BindingMismatch);
        }
    }

    let signing_input = format!(
        "v1\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        install_id,
        key_id,
        timestamp_ms,
        nonce,
        method.to_ascii_uppercase(),
        path_with_query,
        expected_token_hash
    );
    let signature_bytes = URL_SAFE_NO_PAD
        .decode(signature_part.trim_end_matches('='))
        .map_err(|_| ClientProofError::ProofRequired("signature is not base64url".into()))?;
    if signature_bytes.len() != 64 {
        return Err(ClientProofError::ProofRequired("ES256 signature must be 64 bytes r||s".into()));
    }
    let signature = Signature::from_slice(&signature_bytes)
        .map_err(|_| ClientProofError::ProofRequired("invalid ES256 signature encoding".into()))?;
    verifying_key
        .verify(signing_input.as_bytes(), &signature)
        .map_err(|_| ClientProofError::ProofRequired("proof signature verification failed".into()))?;

    Ok(VerifiedProof {
        install_id,
        key_id,
        public_key_jwk: canonical_jwk,
        token_hash: expected_token_hash.to_string(),
        timestamp_ms,
        nonce,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::signature::Signer;
    use p256::ecdsa::SigningKey;

    fn make_key() -> (SigningKey, String, String) {
        let signing_key = SigningKey::from_slice(&[7u8; 32]).expect("valid scalar");
        let public = signing_key.verifying_key().to_sec1_point(false);
        let x = URL_SAFE_NO_PAD.encode(&public.as_bytes()[1..33]);
        let y = URL_SAFE_NO_PAD.encode(&public.as_bytes()[33..65]);
        let jwk = format!(r#"{{"kty":"EC","crv":"P-256","x":"{x}","y":"{y}"}}"#);
        let (key_id, canonical, _) = parse_public_key_jwk(&jwk).expect("jwk");
        (signing_key, key_id, canonical)
    }

    struct ProofInput<'a> {
        install_id: &'a str,
        key_id: &'a str,
        ts: i64,
        nonce: &'a str,
        method: &'a str,
        path: &'a str,
        token_hash: &'a str,
    }

    fn sign(signing_key: &SigningKey, input: &ProofInput<'_>) -> String {
        let payload = ProofPayload {
            install_id: input.install_id.to_string(),
            key_id: input.key_id.to_string(),
            ts: input.ts,
            nonce: input.nonce.to_string(),
            method: input.method.to_string(),
            path: input.path.to_string(),
            token_hash: input.token_hash.to_string(),
        };
        let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
        let signing_input = format!(
            "v1\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
            input.install_id, input.key_id, input.ts, input.nonce, input.method, input.path, input.token_hash
        );
        let sig: Signature = signing_key.sign(signing_input.as_bytes());
        let sig_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes());
        format!("v1.{payload_b64}.{sig_b64}")
    }

    #[test]
    fn verifies_valid_v1_proof() {
        let (key, key_id, jwk) = make_key();
        let nonce = "abcdefghijklmnop1234";
        let proof = sign(
            &key,
            &ProofInput {
                install_id: "install-1",
                key_id: &key_id,
                ts: 1_790_000_000_000,
                nonce,
                method: "POST",
                path: "/_matrix/client/v3/sync?timeout=1",
                token_hash: "anonymous",
            },
        );
        let headers = ClientProofHeaders {
            version: Some("1".into()),
            install_id: Some("install-1".into()),
            key_id: Some(key_id.clone()),
            timestamp: Some("1790000000000".into()),
            nonce: Some(nonce.into()),
            token_hash: None,
            public_key: None,
            proof: Some(proof),
            attestation: None,
        };
        let verified = verify_proof_headers(
            &headers,
            &jwk,
            "anonymous",
            "POST",
            "/_matrix/client/v3/sync?timeout=1",
            60,
            1_790_000_000_500,
        )
        .expect("valid proof");
        assert_eq!(verified.install_id, "install-1");
        assert_eq!(verified.key_id, key_id);
    }

    #[test]
    fn rejects_tampered_proof_and_stale_timestamp() {
        let (key, key_id, jwk) = make_key();
        let nonce = "abcdefghijklmnop1234";
        let proof = sign(
            &key,
            &ProofInput {
                install_id: "install-1",
                key_id: &key_id,
                ts: 1_790_000_000_000,
                nonce,
                method: "GET",
                path: "/_matrix/client/v3/sync",
                token_hash: "anonymous",
            },
        );
        let mut headers = ClientProofHeaders {
            version: Some("1".into()),
            install_id: Some("install-1".into()),
            key_id: Some(key_id),
            timestamp: Some("1790000000000".into()),
            nonce: Some(nonce.into()),
            token_hash: None,
            public_key: None,
            proof: Some(proof),
            attestation: None,
        };
        assert!(verify_proof_headers(
            &headers,
            &jwk,
            "anonymous",
            "GET",
            "/_matrix/client/v3/sync",
            60,
            1_790_000_000_000
        )
        .is_ok());
        assert!(verify_proof_headers(
            &headers,
            &jwk,
            "anonymous",
            "GET",
            "/_matrix/client/v3/sync",
            60,
            1_790_000_200_000
        )
        .is_err());
        headers.proof = Some("v1.bad.sig".into());
        assert!(verify_proof_headers(
            &headers,
            &jwk,
            "anonymous",
            "GET",
            "/_matrix/client/v3/sync",
            60,
            1_790_000_000_000
        )
        .is_err());
    }

    #[test]
    fn shared_fixture_vectors_match_protocol_contract() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../../docs/contracts/fixtures/tjg-client-proof-v1-vectors.json"))
                .expect("fixture json");
        let jwk = fixture["test_key"]["canonical_public_jwk"].as_str().expect("canonical jwk");
        let expected_key_id = fixture["test_key"]["key_id"].as_str().expect("key id");
        assert_eq!(fixture["test_key"]["key_id"].as_str(), Some(key_id_for_jwk(jwk).expect("key id").as_str()));
        let vectors = fixture["vectors"].as_array().expect("vectors");
        assert!(vectors.len() >= 9);
        for vector in vectors {
            let name = vector["name"].as_str().expect("name");
            let raw_headers = &vector["headers"];
            let header = |key: &str| raw_headers.get(key).and_then(Value::as_str).map(str::to_string);
            let headers = ClientProofHeaders {
                version: header("X-Tjg-Proof-Version"),
                install_id: header("X-Tjg-Install-Id"),
                key_id: header("X-Tjg-Key-Id"),
                timestamp: header("X-Tjg-Timestamp"),
                nonce: header("X-Tjg-Nonce"),
                token_hash: header("X-Tjg-Token-Hash"),
                public_key: header("X-Tjg-Public-Key"),
                proof: header("X-Tjg-Proof"),
                attestation: None,
            };
            let verify = &vector["verify"];
            let expected_token_hash = verify["expected_token_hash"].as_str().expect("expected token hash");
            let result = verify_proof_headers(
                &headers,
                verify["public_key_jwk"].as_str().expect("jwk"),
                expected_token_hash,
                verify["method"].as_str().expect("method"),
                verify["path"].as_str().expect("path"),
                verify["max_clock_skew_seconds"].as_i64().expect("skew"),
                verify["now_ms"].as_i64().expect("now"),
            );
            let expected = &vector["expected"];
            if expected["valid"].as_bool() == Some(true) {
                let verified = result.unwrap_or_else(|error| panic!("{name}: expected valid, got {}", error.code()));
                assert_eq!(verified.key_id, expected_key_id, "{name}");
                assert_eq!(verified.token_hash, expected_token_hash, "{name}");
            } else {
                let error = result.expect_err(&format!("{name}: expected rejection, got ok"));
                assert_eq!(error.code(), expected["matrix_code"].as_str().expect("matrix code"), "{name}");
            }
            let payload_part = headers.proof.as_deref().expect("proof").split('.').nth(1).expect("payload");
            let payload: Value =
                serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload_part).expect("b64")).expect("payload json");
            assert_eq!(payload["install_id"].as_str(), headers.install_id.as_deref(), "{name}");
            assert_eq!(payload["nonce"].as_str(), headers.nonce.as_deref(), "{name}");
            assert_eq!(payload["ts"].as_i64().map(|ts| ts.to_string()), headers.timestamp, "{name}");
        }
    }
}
