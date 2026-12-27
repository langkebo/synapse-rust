//! mTLS 网关证书透传校验。
//!
//! 服务本身不终止 TLS：由可信网关（`client_access.mtls_trusted_proxies`）终止 mTLS、
//! 校验证书链，并把已验证的客户端证书透传到 `client_access.mtls_client_cert_header`。
//! 本模块只信任来自可信网关的连接，按需校验证书 SHA-256 指纹白名单。

use std::net::SocketAddr;

use axum::http::HeaderMap;
use base64::Engine;
use sha2::{Digest, Sha256};
use synapse_common::config::ClientAccessConfig;

use crate::utils::ip::is_trusted_peer;

fn decode_forwarded_cert(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let candidate = trimmed
        .split(';')
        .find_map(|part| part.trim().strip_prefix("Cert=\""))
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(trimmed);
    let decoded = percent_decode(candidate)?;
    let pem = decoded.trim();
    (pem.starts_with("-----BEGIN CERTIFICATE-----") && pem.contains("-----END CERTIFICATE-----"))
        .then(|| pem.to_string())
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = input.get(index + 1..index + 3)?;
            let byte = match u8::from_str_radix(hex, 16) {
                Ok(byte) => byte,
                Err(_) => return None,
            };
            output.push(byte);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    let Ok(decoded) = String::from_utf8(output) else {
        return None;
    };
    Some(decoded)
}

fn certificate_fingerprint(pem: &str) -> Option<String> {
    let body = pem
        .split("-----BEGIN CERTIFICATE-----")
        .nth(1)?
        .split("-----END CERTIFICATE-----")
        .next()?
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect::<String>();
    let Ok(der) = base64::engine::general_purpose::STANDARD.decode(body) else {
        return None;
    };
    let digest = Sha256::digest(&der);
    let mut fingerprint = String::with_capacity(digest.len() * 2);
    for byte in digest {
        fingerprint.push_str(&format!("{byte:02x}"));
    }
    Some(fingerprint)
}

/// 请求是否通过 mTLS 校验：peer 必须是可信网关，透传头必须包含客户端证书；
/// 配置了 `mtls_allowed_cert_sha256` 时还必须命中证书 DER 的 SHA-256 指纹。
pub(super) fn mtls_verified(config: &ClientAccessConfig, headers: &HeaderMap, peer_addr: Option<SocketAddr>) -> bool {
    let Some(peer_addr) = peer_addr else {
        return false;
    };
    if !is_trusted_peer(&peer_addr.ip(), &config.mtls_trusted_proxies) {
        return false;
    }
    let Some(value) = headers.get(config.mtls_client_cert_header.trim()) else {
        return false;
    };
    let Ok(raw) = value.to_str() else {
        return false;
    };
    let Some(pem) = decode_forwarded_cert(raw) else {
        return false;
    };
    if config.mtls_allowed_cert_sha256.is_empty() {
        return true;
    }
    certificate_fingerprint(&pem).is_some_and(|fingerprint| {
        config.mtls_allowed_cert_sha256.iter().any(|allowed| allowed.trim().eq_ignore_ascii_case(&fingerprint))
    })
}
