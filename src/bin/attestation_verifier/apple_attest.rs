//! Apple App Attest 服务端 attestation 校验（生产模式）。
//!
//! 校验对象：客户端首次注册时由 DCAppAttestService 生成的 CBOR attestation：
//! `{fmt: "apple-appattest", attStmt: {x5c: [leaf, intermediate], receipt},
//! authData}`。校验项：
//! - `rpIdHash == SHA256("<TeamID>.<BundleID>")`；
//! - attestation 的 counter 必须为 0；
//! - leaf 证书扩展 `1.2.840.113635.100.8.2` 中的 nonce 必须等于
//!   `SHA256(authData || SHA256(challenge))`，challenge 取本次 Proof 的 nonce；
//! - `x5c[0] <- x5c[1]` 以及 `x5c[1] <- 配置的 Root CA` 的 ECDSA P-256/SHA-256
//!   证书链与有效期（issuer/subject 必须逐字节衔接）。
//!
//! 说明：
//! - 仅覆盖 attestation（一次性注册密钥）；后续 assertion 的 counter/签名验证
//!   需要 verifier 保存 attest 公钥，属于下一阶段双阶段协议；
//! - receipt 由 Apple 签发，离线无法校验；这里只要求字段存在，在线校验可再经
//!   DeviceCheck API 完成；
//! - CBOR/DER 解析器只接受确定长度编码并限制深度/元素数，避免畸形输入放大。

mod cbor;
mod der;
#[cfg(test)]
mod tests;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use chrono::Utc;

use cbor::{decode_attestation_payload, map_get, Cbor, CborDecoder};
use der::{parse_cert, verify_chain};
use sha2::{Digest, Sha256};

use super::{ProviderError, ProviderRequest, VerifiedAttestation};

pub(crate) struct AppAttestConfig {
    team_id: String,
    roots: Vec<Vec<u8>>,
}

impl AppAttestConfig {
    pub(crate) fn from_env() -> Result<Self, String> {
        let team_id = std::env::var("ATTESTATION_APPLE_TEAM_ID")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                "ATTESTATION_APPLE_TEAM_ID is required for production ios App Attest verification".to_string()
            })?;
        let root_file = std::env::var("ATTESTATION_APPLE_APPATTEST_ROOT_CA_FILE")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                "ATTESTATION_APPLE_APPATTEST_ROOT_CA_FILE is required for production ios App Attest verification"
                    .to_string()
            })?;
        let raw = std::fs::read(root_file.trim())
            .map_err(|error| format!("failed to read ATTESTATION_APPLE_APPATTEST_ROOT_CA_FILE: {error}"))?;
        let roots = parse_root_certificates(&raw)?;
        if roots.is_empty() {
            return Err("ATTESTATION_APPLE_APPATTEST_ROOT_CA_FILE contains no certificates".to_string());
        }
        Ok(Self { team_id, roots })
    }
}

fn parse_root_certificates(raw: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    let text = String::from_utf8_lossy(raw);
    if !text.contains("-----BEGIN CERTIFICATE-----") {
        return Ok(vec![raw.to_vec()]);
    }
    let mut roots = Vec::new();
    let mut in_block = false;
    let mut body = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line == "-----BEGIN CERTIFICATE-----" {
            in_block = true;
            body.clear();
        } else if line == "-----END CERTIFICATE-----" {
            in_block = false;
            let der = STANDARD
                .decode(body.as_bytes())
                .map_err(|error| format!("invalid PEM certificate in root CA file: {error}"))?;
            roots.push(der);
        } else if in_block {
            body.push_str(line);
        }
    }
    if in_block {
        return Err("unterminated PEM certificate in root CA file".to_string());
    }
    Ok(roots)
}

fn invalid(reason: &'static str) -> ProviderError {
    ProviderError::Invalid(reason)
}

fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

/// 校验一次 App Attest attestation；任何绑定/签名失败都返回 `Invalid`。
pub(crate) fn verify(
    config: &AppAttestConfig,
    request: &ProviderRequest<'_>,
) -> Result<VerifiedAttestation, ProviderError> {
    let payload = decode_attestation_payload(request.attestation)?;
    let mut decoder = CborDecoder::new(&payload);
    let root = decoder.decode(0).map_err(invalid)?;
    if decoder.pos != payload.len() {
        return Err(invalid("appattest_payload_trailing_bytes"));
    }
    let Cbor::Map(entries) = root else {
        return Err(invalid("appattest_payload_invalid"));
    };
    let Some(Cbor::Text(fmt)) = map_get(&entries, "fmt") else {
        return Err(invalid("appattest_payload_invalid"));
    };
    if *fmt != "apple-appattest" {
        return Err(invalid("appattest_format_invalid"));
    }
    let Some(Cbor::Map(stmt)) = map_get(&entries, "attStmt") else {
        return Err(invalid("appattest_statement_invalid"));
    };
    let Some(Cbor::Array(chain)) = map_get(stmt, "x5c") else {
        return Err(invalid("appattest_chain_missing"));
    };
    if chain.len() < 2 || chain.len() > 4 {
        return Err(invalid("appattest_chain_invalid"));
    }
    let mut certs = Vec::with_capacity(chain.len());
    for item in chain {
        let Cbor::Bytes(der) = item else {
            return Err(invalid("appattest_chain_invalid"));
        };
        certs.push(*der);
    }
    if !matches!(map_get(stmt, "receipt"), Some(Cbor::Bytes(_))) {
        return Err(invalid("appattest_receipt_missing"));
    }
    let Some(Cbor::Bytes(auth_data)) = map_get(&entries, "authData") else {
        return Err(invalid("appattest_auth_data_missing"));
    };
    if auth_data.len() < 55 {
        return Err(invalid("appattest_auth_data_invalid"));
    }
    let credential_length = usize::from(u16::from_be_bytes([auth_data[53], auth_data[54]]));
    if credential_length == 0 || auth_data.len() != 55 + credential_length {
        return Err(invalid("appattest_auth_data_invalid"));
    }
    let counter = u32::from_be_bytes([auth_data[33], auth_data[34], auth_data[35], auth_data[36]]);
    if counter != 0 {
        return Err(invalid("appattest_counter_invalid"));
    }
    if auth_data[32] & 0x40 == 0 {
        return Err(invalid("appattest_flags_invalid"));
    }
    let rp_id = format!("{}.{}", config.team_id, request.expected_package);
    let expected_rp_hash = sha256(&[rp_id.as_bytes()]);
    if auth_data[..32] != expected_rp_hash {
        return Err(invalid("appattest_rp_id_mismatch"));
    }
    let client_data_hash = sha256(&[request.nonce.as_bytes()]);
    let expected_nonce = sha256(&[auth_data, &client_data_hash]);
    let leaf = parse_cert(certs[0]).map_err(invalid)?;
    let intermediate = parse_cert(certs[1]).map_err(invalid)?;
    let now = Utc::now().timestamp();
    if now < leaf.validity.0 || now > leaf.validity.1 {
        return Err(invalid("appattest_certificate_expired"));
    }
    verify_chain(&leaf, &intermediate, &config.roots, now)?;
    let Some(cert_nonce) = leaf.nonce else {
        return Err(invalid("appattest_nonce_extension_missing"));
    };
    if cert_nonce != expected_nonce {
        return Err(invalid("appattest_nonce_mismatch"));
    }
    Ok(VerifiedAttestation { package_name: request.expected_package.to_string() })
}
