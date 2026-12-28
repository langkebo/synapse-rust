//! `client_access` mTLS 与应用证明配置校验。

use super::{
    valid_ip_or_cidr, AttestationPlatformMode, AttestationVerifierMode, ClientAccessConfig, ClientAccessMode, MtlsMode,
};

impl ClientAccessConfig {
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
