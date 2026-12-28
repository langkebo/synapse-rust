//! mTLS 网关证书透传校验。
//!
//! 服务本身不终止 TLS：由可信网关（`client_access.mtls_trusted_proxies`）终止 mTLS、
//! 校验证书链，并把已验证的客户端证书透传到 `client_access.mtls_client_cert_header`。
//! 本模块只信任来自可信网关的连接，校验可信代理链（默认 `x-forwarded-for`，按
//! `mtls_trusted_proxy_hops` 核对每一级中间代理）、可选 XFCC `By` 转发者身份，以及
//! 客户端证书 SHA-256 指纹白名单。

use std::net::{IpAddr, SocketAddr};

use axum::http::HeaderMap;
use base64::Engine;
use sha2::{Digest, Sha256};
use synapse_common::config::{ClientAccessConfig, MtlsMode};

use crate::utils::ip::is_trusted_peer;

fn strip_quotes(value: &str) -> &str {
    value.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')).unwrap_or(value)
}

fn decode_forwarded_cert(raw: &str) -> Option<(String, Option<String>)> {
    let entry = raw.split(',').next()?.trim();
    let mut cert = None;
    let mut forwarder = None;
    for part in entry.split(';') {
        let part = part.trim();
        if let Some(value) = part.strip_prefix("Cert=") {
            cert = Some(strip_quotes(value));
        } else if let Some(value) = part.strip_prefix("By=") {
            forwarder = Some(strip_quotes(value).to_string());
        }
    }
    let candidate = cert.unwrap_or(entry);
    let decoded = percent_decode(candidate)?;
    let pem = decoded.trim();
    (pem.starts_with("-----BEGIN CERTIFICATE-----") && pem.contains("-----END CERTIFICATE-----"))
        .then(|| (pem.to_string(), forwarder))
}

fn parse_ip_lossy(raw: &str) -> Option<IpAddr> {
    std::result::Result::ok(raw.parse::<IpAddr>())
}

fn parse_hop_ip(raw: &str) -> Option<IpAddr> {
    let trimmed = raw.trim();
    if let Some(ip) = parse_ip_lossy(trimmed) {
        return Some(ip);
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let end = rest.find(']')?;
        return parse_ip_lossy(&rest[..end]);
    }
    // 仅兼容 IPv4:port；IPv6 应使用方括号形式。
    if trimmed.matches(':').count() == 1 {
        return parse_ip_lossy(trimmed.split(':').next()?);
    }
    None
}

/// 校验代理链：`mtls_trusted_proxy_hops` 同时包含直连 peer 与中间代理。
/// 若携带链头，其条目数必须精确等于层数：最左是客户端地址，其余每一级中间代理都必须命中
/// `mtls_trusted_proxies`。客户端伪造的额外 X-Forwarded-For 条目会因层数不匹配被拒绝。
fn proxy_chain_verified(config: &ClientAccessConfig, headers: &HeaderMap) -> bool {
    let hops = usize::from(config.mtls_trusted_proxy_hops);
    let header_name = config.mtls_proxy_chain_header.trim();
    let Some(value) = headers.get(header_name) else {
        // 单级可信网关可直接省略链头；多级代理必须提供完整链以证明中间代理可信。
        return hops == 1;
    };
    let Ok(raw) = value.to_str() else {
        return false;
    };
    let entries: Vec<&str> = raw.split(',').map(str::trim).filter(|entry| !entry.is_empty()).collect();
    if entries.len() != hops {
        return false;
    }
    let Some(client_ip) = parse_hop_ip(entries[0]) else {
        return false;
    };
    if is_trusted_peer(&client_ip, &config.mtls_trusted_proxies) {
        return false;
    }
    entries[1..]
        .iter()
        .all(|entry| parse_hop_ip(entry).is_some_and(|ip| is_trusted_peer(&ip, &config.mtls_trusted_proxies)))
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

/// mTLS 证书校验结果：区分“未呈现证书”和“呈现但校验失败”，供 optional 模式使用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MtlsStatus {
    /// 无可用客户端证书：peer 不可信、未携带透传头或未呈现证书。
    Missing,
    /// 证书来自可信网关并通过指纹/链与转发者校验。
    Verified,
    /// 携带了证书但格式、转发者或指纹校验失败。
    Invalid,
}

/// 请求的 mTLS 校验状态：peer 必须是可信网关，透传头必须包含客户端证书；
/// 配置了 `mtls_allowed_cert_sha256` 时还必须命中证书 DER 的 SHA-256 指纹。
pub(super) fn mtls_status(
    config: &ClientAccessConfig,
    headers: &HeaderMap,
    peer_addr: Option<SocketAddr>,
) -> MtlsStatus {
    let Some(peer_addr) = peer_addr else {
        return MtlsStatus::Missing;
    };
    if !is_trusted_peer(&peer_addr.ip(), &config.mtls_trusted_proxies) {
        return MtlsStatus::Missing;
    }
    if !proxy_chain_verified(config, headers) {
        return MtlsStatus::Missing;
    }
    let Some(value) = headers.get(config.mtls_client_cert_header.trim()) else {
        return MtlsStatus::Missing;
    };
    let Ok(raw) = value.to_str() else {
        return MtlsStatus::Invalid;
    };
    let Some((pem, forwarder)) = decode_forwarded_cert(raw) else {
        return MtlsStatus::Invalid;
    };
    if !config.mtls_allowed_forwarder_identities.is_empty()
        && !forwarder
            .as_deref()
            .is_some_and(|by| config.mtls_allowed_forwarder_identities.iter().any(|allowed| allowed.trim() == by))
    {
        return MtlsStatus::Invalid;
    }
    if config.mtls_allowed_cert_sha256.is_empty() {
        return MtlsStatus::Verified;
    }
    let verified = certificate_fingerprint(&pem).is_some_and(|fingerprint| {
        config.mtls_allowed_cert_sha256.iter().any(|allowed| allowed.trim().eq_ignore_ascii_case(&fingerprint))
    });
    if verified {
        MtlsStatus::Verified
    } else {
        MtlsStatus::Invalid
    }
}

/// 按 `mtls_mode` 与证书状态决定是否拒绝：optional 仅拒绝“呈现但无效”的证书，
/// required 同时拒绝缺失与无效证书，off 不拦截。
pub(super) fn mtls_rejection(mode: MtlsMode, status: MtlsStatus) -> Option<(&'static str, &'static str)> {
    match (mode, status) {
        (_, MtlsStatus::Verified) | (MtlsMode::Off, _) => None,
        (MtlsMode::Optional, MtlsStatus::Missing) => None,
        (MtlsMode::Required, MtlsStatus::Missing) => {
            Some(("mtls_required", "client certificate (mTLS) verification is required"))
        }
        (MtlsMode::Optional | MtlsMode::Required, MtlsStatus::Invalid) => {
            Some(("mtls_invalid", "client certificate (mTLS) verification failed"))
        }
    }
}

/// 是否为无法参与桌面端 mTLS 证书分发的移动端平台。
///
/// 移动端依赖应用层 Client Proof 识别官方客户端；缺少 mTLS 证书时不应在
/// 进入 Proof 校验前被拦截，否则 `mtls_mode=required` 会直接阻断 Android/iOS。
pub(super) fn mobile_proof_platform(headers: &HeaderMap) -> bool {
    let Some(value) = headers.get(synapse_services::client_access::HEADER_PLATFORM) else {
        return false;
    };
    let Ok(platform) = value.to_str() else {
        return false;
    };
    matches!(synapse_common::config::client_access::attestation_platform_group(Some(platform)), "android" | "ios")
}

/// 请求是否通过 mTLS 校验（兼容旧调用；仅测试使用）。
#[cfg(test)]
pub(super) fn mtls_verified(config: &ClientAccessConfig, headers: &HeaderMap, peer_addr: Option<SocketAddr>) -> bool {
    mtls_status(config, headers, peer_addr) == MtlsStatus::Verified
}
