//! 生产模式平台应用证明验证器：Google Play Integrity 与 Apple DeviceCheck / App Attest。

mod apple;
mod apple_attest;
mod google;

use std::time::Duration;

use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine as _;

use super::normalize_platform;

pub(crate) struct ProviderRequest<'a> {
    pub(crate) platform_group: &'a str,
    pub(crate) attestation: &'a str,
    pub(crate) nonce: &'a str,
    pub(crate) expected_package: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerifiedAttestation {
    pub(crate) package_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProviderError {
    /// 凭证/内容校验失败：按契约返回 200 valid=false。
    Invalid(&'static str),
    /// 上游不可达、认证配置错误或限流：返回 503 让后端按不可用处理。
    Unavailable(&'static str),
}

/// Apple 平台证明提供者：生产默认使用 DeviceCheck 兼容旧凭据，配置 App Attest
/// 根证书与 Team ID 后可切换到 App Attest。
pub(crate) enum AppleProvider {
    DeviceCheck(apple::AppleDeviceCheckConfig),
    AppAttest(apple_attest::AppAttestConfig),
}

pub(crate) struct ProductionProviders {
    client: reqwest::Client,
    google: Option<google::GooglePlayConfig>,
    apple: Option<AppleProvider>,
}

impl ProductionProviders {
    pub(crate) fn from_env() -> Result<Self, String> {
        let platforms = parse_platforms(
            &std::env::var("ATTESTATION_VERIFIER_PLATFORMS").unwrap_or_else(|_| "android,ios".to_string()),
        )?;
        let timeout_seconds = parse_env_u64("ATTESTATION_VERIFIER_UPSTREAM_TIMEOUT_SECONDS", 5)?.clamp(1, 30);
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(timeout_seconds))
            .build()
            .map_err(|error| format!("failed to build attestation verifier HTTP client: {error}"))?;
        let google = if platforms.iter().any(|platform| platform == "android") {
            Some(google::GooglePlayConfig::from_env()?)
        } else {
            None
        };
        let apple =
            if platforms.iter().any(|platform| platform == "ios") { Some(apple_provider_from_env()?) } else { None };
        Ok(Self { client, google, apple })
    }

    pub(crate) fn configured_platforms(&self) -> Vec<&'static str> {
        let mut platforms = Vec::new();
        if self.google.is_some() {
            platforms.push("android");
        }
        if self.apple.is_some() {
            platforms.push("ios");
        }
        platforms
    }

    pub(crate) async fn verify(&self, request: &ProviderRequest<'_>) -> Result<VerifiedAttestation, ProviderError> {
        match request.platform_group {
            "android" => match &self.google {
                Some(config) => google::verify(&self.client, config, request).await,
                None => Err(ProviderError::Invalid("platform_not_configured")),
            },
            "ios" => match &self.apple {
                Some(AppleProvider::DeviceCheck(config)) => apple::verify(&self.client, config, request).await,
                Some(AppleProvider::AppAttest(config)) => apple_attest::verify(config, request),
                None => Err(ProviderError::Invalid("platform_not_configured")),
            },
            _ => Err(ProviderError::Invalid("platform_not_supported")),
        }
    }
}

/// 解析 Apple 证明提供者：
/// - `ATTESTATION_APPLE_PROVIDER=app_attest` 强制 App Attest；
/// - `device_check` 强制 DeviceCheck；
/// - 未设置时：配置了 `ATTESTATION_APPLE_APPATTEST_ROOT_CA_FILE` 走 App Attest，否则回退 DeviceCheck。
fn apple_provider_from_env() -> Result<AppleProvider, String> {
    let raw = std::env::var("ATTESTATION_APPLE_PROVIDER").unwrap_or_default();
    let choice = raw.trim().to_ascii_lowercase();
    match choice.as_str() {
        "" => {
            let root_configured =
                std::env::var("ATTESTATION_APPLE_APPATTEST_ROOT_CA_FILE").is_ok_and(|value| !value.trim().is_empty());
            if root_configured {
                Ok(AppleProvider::AppAttest(apple_attest::AppAttestConfig::from_env()?))
            } else {
                Ok(AppleProvider::DeviceCheck(apple::AppleDeviceCheckConfig::from_env()?))
            }
        }
        "app_attest" | "appattest" | "app-attest" => {
            Ok(AppleProvider::AppAttest(apple_attest::AppAttestConfig::from_env()?))
        }
        "device_check" | "devicecheck" | "device-check" => {
            Ok(AppleProvider::DeviceCheck(apple::AppleDeviceCheckConfig::from_env()?))
        }
        other => Err(format!("unsupported ATTESTATION_APPLE_PROVIDER `{other}` (expected app_attest or device_check)")),
    }
}

fn parse_platforms(raw: &str) -> Result<Vec<String>, String> {
    let mut platforms = Vec::new();
    for item in raw.split(',').map(str::trim).filter(|item| !item.is_empty()) {
        let platform = normalize_platform(item).to_string();
        if !matches!(platform.as_str(), "android" | "ios") {
            return Err(format!(
                "unsupported platform `{item}` in ATTESTATION_VERIFIER_PLATFORMS (expected android or ios)"
            ));
        }
        if !platforms.contains(&platform) {
            platforms.push(platform);
        }
    }
    if platforms.is_empty() {
        return Err("ATTESTATION_VERIFIER_PLATFORMS must list at least one platform".to_string());
    }
    Ok(platforms)
}

pub(crate) fn parse_env_u64(name: &str, default: u64) -> Result<u64, String> {
    match std::env::var(name) {
        Ok(raw) if !raw.trim().is_empty() => {
            raw.trim().parse::<u64>().map_err(|_| format!("{name} must be an unsigned integer, got `{raw}`"))
        }
        _ => Ok(default),
    }
}

pub(crate) fn parse_verdict_list(name: &str, default: &str) -> Vec<String> {
    let raw = std::env::var(name).unwrap_or_else(|_| default.to_string());
    let mut values: Vec<String> =
        raw.split(',').map(str::trim).filter(|value| !value.is_empty()).map(ToOwned::to_owned).collect();
    if values.is_empty() {
        values = default.split(',').map(str::trim).map(ToOwned::to_owned).collect();
    }
    values
}

/// Play Integrity 的 nonce 可能以标准/URL-safe base64 回显；按字节比较以兼容不同编码。
pub(crate) fn nonce_matches(returned: &str, expected: &str) -> bool {
    if returned == expected {
        return true;
    }
    if let Some(returned_bytes) = decode_nonce(returned) {
        if returned_bytes == expected.as_bytes() {
            return true;
        }
        if let Some(expected_bytes) = decode_nonce(expected) {
            if returned_bytes == expected_bytes {
                return true;
            }
        }
    }
    if let Some(expected_bytes) = decode_nonce(expected) {
        if expected_bytes == returned.as_bytes() {
            return true;
        }
    }
    false
}

fn decode_nonce(value: &str) -> Option<Vec<u8>> {
    if let Ok(bytes) = URL_SAFE_NO_PAD.decode(value) {
        return Some(bytes);
    }
    if let Ok(bytes) = URL_SAFE.decode(value) {
        return Some(bytes);
    }
    if let Ok(bytes) = STANDARD_NO_PAD.decode(value) {
        return Some(bytes);
    }
    STANDARD.decode(value).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonce_matches_literal_and_base64_variants() {
        let raw = "challenge-nonce-123";
        let standard = STANDARD.encode(raw);
        let url_safe_no_pad = URL_SAFE_NO_PAD.encode(raw);
        assert!(nonce_matches(raw, raw));
        assert!(nonce_matches(&standard, raw));
        assert!(nonce_matches(&url_safe_no_pad, raw));
        assert!(nonce_matches(&url_safe_no_pad, &standard));
        assert!(!nonce_matches(&STANDARD.encode("other-nonce"), raw));
        assert!(!nonce_matches("not-base64!!", raw));
    }

    #[test]
    fn parse_platforms_accepts_supported_and_rejects_unknown() {
        let platforms = match parse_platforms("android,ios,android") {
            Ok(platforms) => platforms,
            Err(error) => panic!("valid platforms rejected: {error}"),
        };
        assert_eq!(platforms, vec!["android".to_string(), "ios".to_string()]);
        assert!(parse_platforms("android,desktop").is_err());
        assert!(parse_platforms(" , ").is_err());
    }
}
