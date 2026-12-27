//! 客户端接入策略配置（`client_access:`）。
//!
//! `mode: matrix_open`（默认）保持历史行为且不挂载客户端 Proof 中间件；
//! `audit` 仅观测不拦截；`app_only` 强制官方桌面端/移动端 Proof。
//! 该配置段是访问策略的唯一入口，非法组合在启动期校验失败。

use serde::{Deserialize, Serialize};

/// 客户端接入模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ClientAccessMode {
    /// 默认开放模式：不挂载 Proof 中间件，行为与历史版本一致。
    #[default]
    MatrixOpen,
    /// 审计模式：校验并记录拒绝原因，但不拦截请求。
    Audit,
    /// 仅允许携带有效 TJG-Client-Proof 的官方客户端。
    AppOnly,
}

/// `client_access:` 配置段。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClientAccessConfig {
    /// 接入模式，默认 `matrix_open`。
    pub mode: ClientAccessMode,
    /// 允许的客户端 Origin；`app_only` 下必须非空且不允许通配符。
    pub allowed_client_origins: Vec<String>,
    /// 支持的 Proof 协议版本，当前仅支持 1。
    pub proof_version: u8,
    /// 时间戳允许的最大时钟偏差（秒），默认 60。
    pub proof_max_clock_skew_seconds: i64,
    /// nonce 防重放保留时长（秒），默认 120。
    pub proof_nonce_ttl_seconds: u64,
    /// 是否要求应用证明（客户端在 `X-Tjg-Attestation` 提供 Play Integrity / App Attest 凭证，
    /// 由 `attestation_verification_url` 指定的验证服务校验）。
    pub require_attestation: bool,
    /// 应用证明验证服务地址：POST JSON `{attestation, install_id, key_id}`，返回 `{"valid": true}` 视为通过。
    pub attestation_verification_url: Option<String>,
    /// 应用证明验证请求超时（秒），默认 5。
    pub attestation_timeout_seconds: u64,
    /// 是否要求客户端证书（mTLS）：由可信网关终止 mTLS 并透传已验证客户端证书头。
    pub require_mtls: bool,
    /// 可信网关透传的客户端证书头（支持 PEM / percent-encoded PEM / XFCC `Cert="..."`）。
    pub mtls_client_cert_header: String,
    /// 允许注入 `mtls_client_cert_header` 的网关 IP/CIDR 列表；`require_mtls=true` 时必须非空。
    pub mtls_trusted_proxies: Vec<String>,
    /// 可选客户端证书 SHA-256 白名单（证书 DER 的小写十六进制指纹）；为空表示信任网关的链校验结果。
    pub mtls_allowed_cert_sha256: Vec<String>,
}

impl Default for ClientAccessConfig {
    fn default() -> Self {
        Self {
            mode: ClientAccessMode::MatrixOpen,
            allowed_client_origins: vec![
                "tauri://localhost".to_string(),
                "http://tauri.localhost".to_string(),
                "https://tauri.localhost".to_string(),
            ],
            proof_version: 1,
            proof_max_clock_skew_seconds: 60,
            proof_nonce_ttl_seconds: 120,
            require_attestation: false,
            attestation_verification_url: None,
            attestation_timeout_seconds: 5,
            require_mtls: false,
            mtls_client_cert_header: "x-forwarded-client-cert".to_string(),
            mtls_trusted_proxies: Vec::new(),
            mtls_allowed_cert_sha256: Vec::new(),
        }
    }
}

impl ClientAccessConfig {
    /// 校验配置组合；错误信息在启动阶段直接上抛。
    pub fn validate(&self) -> Result<(), String> {
        if self.proof_version != 1 {
            return Err(format!(
                "client_access.proof_version must be 1 (TJG-Client-Proof v1), got {}",
                self.proof_version
            ));
        }
        if !(10..=600).contains(&self.proof_max_clock_skew_seconds) {
            return Err("client_access.proof_max_clock_skew_seconds must be between 10 and 600".to_string());
        }
        if self.proof_nonce_ttl_seconds < self.proof_max_clock_skew_seconds as u64 {
            return Err(
                "client_access.proof_nonce_ttl_seconds must be greater than or equal to proof_max_clock_skew_seconds"
                    .to_string(),
            );
        }
        for origin in &self.allowed_client_origins {
            let trimmed = origin.trim();
            if trimmed.is_empty() {
                return Err("client_access.allowed_client_origins must not contain empty entries".to_string());
            }
            if trimmed == "*" || trimmed.contains('*') {
                return Err(format!("client_access.allowed_client_origins must not contain wildcards: {trimmed}"));
            }
            if !(trimmed.starts_with("https://") || trimmed.starts_with("http://") || trimmed.starts_with("tauri://")) {
                return Err(format!(
                    "client_access.allowed_client_origins entry must use http://, https:// or tauri://: {trimmed}"
                ));
            }
        }
        if self.mode != ClientAccessMode::MatrixOpen && self.allowed_client_origins.is_empty() {
            return Err(
                "client_access.allowed_client_origins must not be empty when client_access.mode is not matrix_open"
                    .to_string(),
            );
        }
        self.validate_mtls()?;
        self.validate_attestation()?;
        Ok(())
    }

    fn validate_mtls(&self) -> Result<(), String> {
        let header = self.mtls_client_cert_header.trim();
        if header.is_empty() {
            return Err("client_access.mtls_client_cert_header must not be empty".to_string());
        }
        if !header.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return Err(format!("client_access.mtls_client_cert_header is not a valid header name: {header}"));
        }
        for proxy in &self.mtls_trusted_proxies {
            if !valid_ip_or_cidr(proxy) {
                return Err(format!(
                    "client_access.mtls_trusted_proxies entry must be an IP or CIDR: {}",
                    proxy.trim()
                ));
            }
        }
        for fingerprint in &self.mtls_allowed_cert_sha256 {
            let trimmed = fingerprint.trim();
            if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!(
                    "client_access.mtls_allowed_cert_sha256 entry must be a 64-char hex SHA-256 fingerprint: {trimmed}"
                ));
            }
        }
        if self.require_mtls && self.mtls_trusted_proxies.is_empty() {
            return Err(
                "client_access.require_mtls requires non-empty client_access.mtls_trusted_proxies (gateway IP/CIDR)"
                    .to_string(),
            );
        }
        Ok(())
    }

    fn validate_attestation(&self) -> Result<(), String> {
        if !(1..=30).contains(&self.attestation_timeout_seconds) {
            return Err("client_access.attestation_timeout_seconds must be between 1 and 30".to_string());
        }
        match self.attestation_verification_url.as_deref().map(str::trim) {
            Some(url) if !url.is_empty() => {
                if !(url.starts_with("http://") || url.starts_with("https://")) {
                    return Err(format!(
                        "client_access.attestation_verification_url must use http:// or https://: {url}"
                    ));
                }
            }
            _ => {
                if self.require_attestation {
                    return Err(
                        "client_access.require_attestation requires client_access.attestation_verification_url"
                            .to_string(),
                    );
                }
            }
        }
        Ok(())
    }

    /// 是否需要在路由层挂载客户端 Proof 中间件。
    pub fn middleware_enabled(&self) -> bool {
        self.mode != ClientAccessMode::MatrixOpen
    }

    /// 当前模式是否强制拒绝未通过校验的请求。
    pub fn enforce(&self) -> bool {
        self.mode == ClientAccessMode::AppOnly
    }
}

/// 校验 `IP` 或 `CIDR` 字面量（IPv4/IPv6）。
fn valid_ip_or_cidr(entry: &str) -> bool {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return false;
    }
    match trimmed.split_once('/') {
        Some((ip, prefix)) => {
            let Ok(ip) = ip.parse::<std::net::IpAddr>() else {
                return false;
            };
            let Ok(prefix) = prefix.parse::<u8>() else {
                return false;
            };
            prefix <= if ip.is_ipv4() { 32 } else { 128 }
        }
        None => trimmed.parse::<std::net::IpAddr>().is_ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_only_requires_origins_and_mtls_requires_trusted_proxies() {
        let mut config = ClientAccessConfig { mode: ClientAccessMode::AppOnly, ..ClientAccessConfig::default() };
        config.allowed_client_origins = vec!["tauri://localhost".to_string()];
        config.validate().expect("valid app_only config");

        let mut mtls = config;
        mtls.require_mtls = true;
        assert!(mtls.validate().expect_err("require_mtls without proxies must fail").contains("mtls_trusted_proxies"));

        mtls.mtls_trusted_proxies = vec!["10.0.0.0/8".to_string(), "127.0.0.1".to_string()];
        mtls.validate().expect("valid mtls config");
        mtls.mtls_allowed_cert_sha256 = vec!["abc".to_string()];
        assert!(mtls.validate().expect_err("bad fingerprint").contains("64-char hex"));
        mtls.mtls_allowed_cert_sha256 = vec!["a".repeat(64)];
        mtls.mtls_trusted_proxies = vec!["not-an-ip".to_string()];
        assert!(mtls.validate().expect_err("bad proxy").contains("IP or CIDR"));
    }

    #[test]
    fn attestation_requires_verification_url_and_valid_timeout() {
        let mut config = ClientAccessConfig { require_attestation: true, ..ClientAccessConfig::default() };
        assert!(config.validate().expect_err("missing verifier").contains("attestation_verification_url"));
        config.attestation_verification_url = Some("https://attestation.internal/verify".to_string());
        config.validate().expect("valid attestation config");
        config.attestation_timeout_seconds = 0;
        assert!(config.validate().expect_err("bad timeout").contains("between 1 and 30"));
        config.attestation_timeout_seconds = 5;
        config.attestation_verification_url = Some("ftp://attestation.internal".to_string());
        assert!(config.validate().expect_err("bad scheme").contains("http:// or https://"));
    }

    #[test]
    fn rejects_wildcard_origin_and_bad_skew() {
        let mut config = ClientAccessConfig { mode: ClientAccessMode::Audit, ..ClientAccessConfig::default() };
        config.allowed_client_origins = vec!["*".to_string()];
        assert!(config.validate().expect_err("wildcard origin").contains("wildcards"));

        let skew = ClientAccessConfig { proof_max_clock_skew_seconds: 1, ..ClientAccessConfig::default() };
        assert!(skew.validate().expect_err("bad skew").contains("between 10 and 600"));
    }
}
