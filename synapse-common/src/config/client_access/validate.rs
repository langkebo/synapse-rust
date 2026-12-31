//! `client_access` mTLS 与应用证明配置校验。

use super::{
    valid_ip_or_cidr, AttestationPlatformMode, AttestationVerifierMode, ClientAccessConfig, ClientAccessMode, MtlsMode,
};

impl ClientAccessConfig {
    /// 部署锁定校验：项目不提供 Web 客户端。当 `SYNAPSE_DEPLOYMENT_LOCKDOWN=1`
    /// 时（由部署 Compose 注入），强制 app_only + mTLS required，且允许来源只能是
    /// Tauri WebView；发现任何浏览器来源或降级模式直接拒绝启动。
    pub(super) fn validate_deployment_lockdown(&self) -> Result<(), String> {
        let lockdown = std::env::var("SYNAPSE_DEPLOYMENT_LOCKDOWN")
            .is_ok_and(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
        if !lockdown {
            return Ok(());
        }
        validate_deployment_policy(
            self.mode,
            self.effective_mtls_mode(),
            self.require_origin,
            &self.allowed_client_origins,
        )
    }

    pub(super) fn validate_mtls(&self) -> Result<(), String> {
        let header = self.mtls_client_cert_header.trim();
        if header.is_empty() {
            return Err("client_access.mtls_client_cert_header must not be empty".to_string());
        }
        if !header.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return Err(format!("client_access.mtls_client_cert_header is not a valid header name: {header}"));
        }
        let chain_header = self.mtls_proxy_chain_header.trim();
        if chain_header.is_empty() {
            return Err("client_access.mtls_proxy_chain_header must not be empty".to_string());
        }
        if !chain_header.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return Err(format!("client_access.mtls_proxy_chain_header is not a valid header name: {chain_header}"));
        }
        if chain_header.eq_ignore_ascii_case(header) {
            return Err("client_access.mtls_proxy_chain_header must differ from mtls_client_cert_header".to_string());
        }
        if !(1..=8).contains(&self.mtls_trusted_proxy_hops) {
            return Err("client_access.mtls_trusted_proxy_hops must be between 1 and 8".to_string());
        }
        for identity in &self.mtls_allowed_forwarder_identities {
            if identity.trim().is_empty() {
                return Err(
                    "client_access.mtls_allowed_forwarder_identities must not contain empty entries".to_string()
                );
            }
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
        if self.require_mtls && self.mtls_mode.is_some_and(|mode| mode != MtlsMode::Required) {
            return Err(
                "client_access.require_mtls=true conflicts with client_access.mtls_mode; use mtls_mode".to_string()
            );
        }
        let mode = self.effective_mtls_mode();
        if mode != MtlsMode::Off && self.mtls_trusted_proxies.is_empty() {
            return Err(
                "client_access mtls_mode requires non-empty client_access.mtls_trusted_proxies (gateway IP/CIDR)"
                    .to_string(),
            );
        }
        if mode != MtlsMode::Off
            && self.mtls_allowed_cert_sha256.is_empty()
            && !self.mtls_trust_gateway_chain_validation
        {
            return Err("client_access mtls_mode requires either mtls_allowed_cert_sha256 or explicit \
                 mtls_trust_gateway_chain_validation=true"
                .to_string());
        }
        Ok(())
    }

    pub(super) fn validate_attestation(&self) -> Result<(), String> {
        if self.mode == ClientAccessMode::AppOnly
            && self.attestation_verifier_mode == AttestationVerifierMode::Development
            && !self.allow_development_verifier
        {
            return Err(
                "client_access.mode=app_only refuses the development attestation verifier stub; set \
                 attestation_verifier_mode=production for real Play Integrity / App Attest / DeviceCheck \
                 verification, or explicitly opt in for local testing with client_access.allow_development_verifier=true"
                    .to_string(),
            );
        }
        if !(1..=30).contains(&self.attestation_timeout_seconds) {
            return Err("client_access.attestation_timeout_seconds must be between 1 and 30".to_string());
        }
        if self.attestation_cache_ttl_seconds > 3600 {
            return Err("client_access.attestation_cache_ttl_seconds must be between 0 and 3600".to_string());
        }
        if let Some(token) = &self.attestation_verifier_auth_token {
            if token.source_kind() == "unsupported" {
                return Err(
                    "client_access.attestation_verifier_auth_token must use env:, file:, kms: or hsm:".to_string()
                );
            }
        }
        for (platform, package_name) in &self.attestation_expected_package_names {
            if !matches!(platform.as_str(), "android" | "ios") {
                return Err(format!(
                    "client_access.attestation_expected_package_names contains unsupported platform '{platform}' \
                     (expected android or ios)"
                ));
            }
            if package_name.trim().is_empty() {
                return Err(format!("client_access.attestation_expected_package_names.{platform} must not be empty"));
            }
        }
        for (platform, mode) in &self.attestation_platform_policy {
            if !matches!(platform.as_str(), "android" | "ios" | "desktop" | "unknown") {
                return Err(format!(
                    "client_access.attestation_platform_policy contains unsupported platform '{platform}' \
                     (expected android, ios, desktop or unknown)"
                ));
            }
            if platform == "desktop" && *mode == AttestationPlatformMode::Required {
                return Err(
                    "client_access.attestation_platform_policy.desktop must not be required (desktop attestation \
                     collection is unavailable; use optional or exempt)"
                        .to_string(),
                );
            }
        }
        if self.require_attestation && !self.attestation_platform_policy.is_empty() {
            let any_required = ["android", "ios", "unknown"]
                .iter()
                .any(|platform| self.attestation_mode_for(Some(platform)) == AttestationPlatformMode::Required);
            if !any_required {
                return Err(
                    "client_access.require_attestation has no applicable platform to enforce; set android/ios/unknown \
                     to required or disable require_attestation"
                        .to_string(),
                );
            }
        }
        if let Some(package_name) = &self.attestation_expected_package_name {
            if package_name.trim().is_empty() {
                return Err("client_access.attestation_expected_package_name must not be empty".to_string());
            }
        }
        let production = self.attestation_verifier_mode == AttestationVerifierMode::Production;
        match self.attestation_verification_url.as_deref().map(str::trim) {
            Some(url) if !url.is_empty() => {
                let parsed = url::Url::parse(url)
                    .map_err(|_| format!("client_access.attestation_verification_url is not a valid URL: {url}"))?;
                if !matches!(parsed.scheme(), "http" | "https") {
                    return Err(format!(
                        "client_access.attestation_verification_url must use http:// or https://: {url}"
                    ));
                }
                if parsed.host_str().is_none() {
                    return Err(format!("client_access.attestation_verification_url must include a host: {url}"));
                }
                if !parsed.username().is_empty() || parsed.password().is_some() {
                    return Err("client_access.attestation_verification_url must not contain credentials".to_string());
                }
                let loopback = matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "::1" | "[::1]"));
                if parsed.scheme() == "http" && !loopback {
                    return Err(format!(
                        "client_access.attestation_verification_url must use https:// for non-loopback hosts: {url}"
                    ));
                }
                if production && self.any_attestation_required() {
                    if parsed.scheme() != "https" {
                        return Err(
                            "client_access.attestation_verification_url must use https:// in production verifier mode"
                                .to_string(),
                        );
                    }
                    if loopback {
                        return Err(
                            "client_access.attestation_verification_url must not be a loopback host in production \
                             verifier mode"
                                .to_string(),
                        );
                    }
                }
            }
            _ => {
                if self.any_attestation_required() {
                    return Err("client_access attestation policy requires client_access.attestation_verification_url"
                        .to_string());
                }
            }
        }
        if production && self.any_attestation_required() {
            if self.attestation_verifier_auth_token.is_none() {
                return Err(
                    "client_access.attestation_verifier_auth_token is required in production verifier mode".to_string()
                );
            }
            for platform in ["android", "ios"] {
                if self.attestation_mode_for(Some(platform)) == AttestationPlatformMode::Required
                    && self.expected_package_name_for(Some(platform)).is_none()
                {
                    return Err(format!(
                        "client_access.attestation_expected_package_names must configure `{platform}` package name in \
                         production verifier mode"
                    ));
                }
            }
        }
        Ok(())
    }
}

fn is_tauri_client_origin(origin: &str) -> bool {
    matches!(
        origin.trim().to_ascii_lowercase().as_str(),
        "tauri://localhost" | "http://tauri.localhost" | "https://tauri.localhost"
    )
}

fn validate_deployment_policy(
    mode: ClientAccessMode,
    mtls_mode: MtlsMode,
    require_origin: bool,
    allowed_client_origins: &[String],
) -> Result<(), String> {
    if mode != ClientAccessMode::AppOnly {
        return Err(
            "client_access.mode 必须为 app_only（项目不支持 Web 客户端，部署禁止 matrix_open/audit）".to_string()
        );
    }
    if mtls_mode != MtlsMode::Required {
        return Err("client_access mtls_mode 必须为 required（部署禁止 optional/off）".to_string());
    }
    if !require_origin {
        return Err("client_access.require_origin 必须为 true（部署强制校验 Tauri 来源）".to_string());
    }
    for origin in allowed_client_origins {
        if !is_tauri_client_origin(origin) {
            return Err(format!(
                "部署环境 allowed_client_origins 仅允许 Tauri 来源，拒绝浏览器来源: {}",
                origin.trim()
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tauri_origins() -> Vec<String> {
        vec![
            "tauri://localhost".to_string(),
            "http://tauri.localhost".to_string(),
            "https://tauri.localhost".to_string(),
        ]
    }

    #[test]
    fn deployment_policy_accepts_locked_tauri_config() {
        assert!(
            validate_deployment_policy(ClientAccessMode::AppOnly, MtlsMode::Required, true, &tauri_origins()).is_ok()
        );
    }

    #[test]
    fn deployment_policy_rejects_non_app_only_modes() {
        for mode in [ClientAccessMode::Audit, ClientAccessMode::MatrixOpen] {
            let err = validate_deployment_policy(mode, MtlsMode::Required, true, &tauri_origins()).unwrap_err();
            assert!(err.contains("app_only"), "{err}");
        }
    }

    #[test]
    fn deployment_policy_rejects_relaxed_mtls_or_origin() {
        for mtls in [MtlsMode::Off, MtlsMode::Optional] {
            let err = validate_deployment_policy(ClientAccessMode::AppOnly, mtls, true, &tauri_origins()).unwrap_err();
            assert!(err.contains("required"), "{err}");
        }
        let err = validate_deployment_policy(ClientAccessMode::AppOnly, MtlsMode::Required, false, &tauri_origins())
            .unwrap_err();
        assert!(err.contains("require_origin"), "{err}");
    }

    #[test]
    fn deployment_policy_rejects_browser_origins() {
        let mut origins = tauri_origins();
        origins.push("http://localhost:5210".to_string());
        let err =
            validate_deployment_policy(ClientAccessMode::AppOnly, MtlsMode::Required, true, &origins).unwrap_err();
        assert!(err.contains("浏览器来源"), "{err}");
    }
}
