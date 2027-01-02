//! 客户端应用证明验证器（TJG-Client-Proof v1 契约）。
//!
//! 两种运行模式：
//! - `development`（必须显式设置）：本地/测试用契约 stub，只校验 Bearer Token、字段、
//!   nonce/challenge、平台包名与 attestation 字符串规则，不做平台签名校验；`app_only` 下会打印强告警。
//! - `production`（默认）：调用真实平台验证能力（Google Play Integrity 标准 API、
//!   Apple DeviceCheck `validate_device_token` 或 App Attest 证书链/nonce 校验），严格校验平台返回的
//!   包名、nonce 与 verdict；上游不可用返回 503。
//!
//! 服务接收 `synapse-rust` 在 Proof 验签与 nonce 防重放之后 POST 的证明请求，并按契约返回
//! `{valid, integrity_ok, nonce, challenge, package_name, reason}`。

#[path = "attestation_verifier/providers.rs"]
mod providers;

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use providers::{ProductionProviders, ProviderError, ProviderRequest};
use serde::{Deserialize, Serialize};

const DEFAULT_BIND: &str = "127.0.0.1:8099";
const DEFAULT_ANDROID_PACKAGE: &str = "com.tjg.app";
const DEFAULT_IOS_PACKAGE: &str = "com.tjg.ios";
const MAX_ATTESTATION_LEN: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VerifierMode {
    Development,
    Production,
}

impl VerifierMode {
    fn label(self) -> &'static str {
        match self {
            Self::Development => "development",
            Self::Production => "production",
        }
    }
}

struct VerifierConfig {
    token: String,
    mode: VerifierMode,
    expected_package_names: BTreeMap<String, String>,
    expected_package_name: String,
    production: Option<ProductionProviders>,
}

impl VerifierConfig {
    fn expected_package_for(&self, platform_group: &str) -> &str {
        self.expected_package_names.get(platform_group).map_or(self.expected_package_name.as_str(), String::as_str)
    }
}

#[derive(Debug, Deserialize)]
struct VerificationRequest {
    attestation: String,
    install_id: String,
    key_id: String,
    nonce: String,
    #[serde(default)]
    challenge: Option<String>,
    platform: String,
    #[serde(default)]
    expected_package_name: Option<String>,
    #[serde(default)]
    timestamp_ms: i64,
    #[serde(default)]
    method: String,
    #[serde(default)]
    path: String,
}

#[derive(Debug, Serialize)]
struct VerificationResponse {
    valid: bool,
    integrity_ok: bool,
    nonce: String,
    challenge: String,
    package_name: String,
    reason: &'static str,
}

enum EvaluateError {
    InvalidRequest(&'static str),
    Unavailable(&'static str),
}

impl std::fmt::Display for EvaluateError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidRequest(reason) | Self::Unavailable(reason) => formatter.write_str(reason),
        }
    }
}

fn verify_authorization(config: &VerifierConfig, headers: &HeaderMap) -> bool {
    let raw = headers.get(axum::http::header::AUTHORIZATION).and_then(|value| value.to_str().ok());
    let Some(raw) = raw else { return false };
    let Some(token) = raw.strip_prefix("Bearer ").map(str::trim) else { return false };
    !token.is_empty() && token == config.token
}

fn verdict(
    reason: &'static str,
    valid: bool,
    nonce: &str,
    challenge: &str,
    package_name: &str,
) -> VerificationResponse {
    VerificationResponse {
        valid,
        integrity_ok: valid,
        nonce: nonce.to_string(),
        challenge: challenge.to_string(),
        package_name: package_name.to_string(),
        reason,
    }
}

/// 归一化平台分组：android / ios / desktop / unknown。
pub(crate) fn platform_group(platform: &str) -> &'static str {
    match platform.trim().to_ascii_lowercase().as_str() {
        "android" => "android",
        "ios" | "iphone" | "ipad" => "ios",
        "desktop" | "windows" | "macos" | "linux" => "desktop",
        _ => "unknown",
    }
}

fn normalize_platform(raw: &str) -> &'static str {
    platform_group(raw)
}

/// 按契约处理一次校验请求；包名/nonce/challenge 不匹配属于凭证无效（200 + valid=false），
/// 请求自身缺字段或认证失败属于调用方错误（4xx），上游不可用返回 503。
async fn evaluate(
    config: &VerifierConfig,
    request: &VerificationRequest,
) -> Result<VerificationResponse, EvaluateError> {
    if config.token.is_empty() {
        return Err(EvaluateError::InvalidRequest("verifier_auth_not_configured"));
    }
    if request.attestation.trim().is_empty()
        || request.attestation.len() > MAX_ATTESTATION_LEN
        || request.install_id.trim().is_empty()
        || request.key_id.trim().is_empty()
        || request.nonce.trim().is_empty()
        || request.timestamp_ms <= 0
        || request.method.trim().is_empty()
        || !request.path.starts_with('/')
    {
        return Err(EvaluateError::InvalidRequest("invalid_request"));
    }
    let challenge = request.challenge.as_deref().unwrap_or(request.nonce.as_str());
    let group = platform_group(&request.platform);
    let configured_package = config.expected_package_for(group).to_string();
    if challenge != request.nonce {
        return Ok(verdict("nonce_mismatch", false, &request.nonce, challenge, &configured_package));
    }
    match config.mode {
        VerifierMode::Development => evaluate_development(config, request, group, challenge),
        VerifierMode::Production => evaluate_production(config, request, group, challenge).await,
    }
}

fn evaluate_development(
    config: &VerifierConfig,
    request: &VerificationRequest,
    group: &str,
    challenge: &str,
) -> Result<VerificationResponse, EvaluateError> {
    let configured_package = config.expected_package_for(group);
    if let Some(expected) = request.expected_package_name.as_deref().map(str::trim).filter(|value| !value.is_empty()) {
        if expected != configured_package {
            return Ok(verdict("package_mismatch", false, &request.nonce, challenge, configured_package));
        }
    }
    let attestation = request.attestation.to_ascii_lowercase();
    if request.attestation.trim().len() < 16
        || attestation.contains("invalid")
        || attestation.starts_with("expired")
        || !matches!(group, "android" | "ios" | "unknown")
    {
        return Ok(verdict("attestation_rejected", false, &request.nonce, challenge, configured_package));
    }
    Ok(verdict("ok", true, &request.nonce, challenge, configured_package))
}

async fn evaluate_production(
    config: &VerifierConfig,
    request: &VerificationRequest,
    group: &str,
    challenge: &str,
) -> Result<VerificationResponse, EvaluateError> {
    let expected = request
        .expected_package_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| config.expected_package_for(group));
    if let Some(configured) = config.expected_package_names.get(group) {
        if expected != configured {
            return Ok(verdict("package_mismatch", false, &request.nonce, challenge, expected));
        }
    }
    if !matches!(group, "android" | "ios") {
        return Ok(verdict("platform_not_supported", false, &request.nonce, challenge, expected));
    }
    let Some(production) = &config.production else {
        return Err(EvaluateError::Unavailable("verifier_not_configured"));
    };
    let provider_request = ProviderRequest {
        platform_group: group,
        attestation: &request.attestation,
        nonce: &request.nonce,
        expected_package: expected,
    };
    match production.verify(&provider_request).await {
        Ok(verified) => {
            if verified.package_name != expected {
                return Ok(verdict("package_mismatch", false, &request.nonce, challenge, &verified.package_name));
            }
            Ok(verdict("ok", true, &request.nonce, challenge, &verified.package_name))
        }
        Err(ProviderError::Invalid(reason)) => Ok(verdict(reason, false, &request.nonce, challenge, expected)),
        Err(ProviderError::Unavailable(reason)) => Err(EvaluateError::Unavailable(reason)),
    }
}

async fn verify_handler(
    State(config): State<Arc<VerifierConfig>>,
    headers: HeaderMap,
    Json(request): Json<VerificationRequest>,
) -> (StatusCode, Json<VerificationResponse>) {
    let group = platform_group(&request.platform);
    let package = config.expected_package_for(group).to_string();
    if !verify_authorization(&config, &headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(verdict("unauthorized", false, &request.nonce, &request.nonce, &package)),
        );
    }
    match evaluate(&config, &request).await {
        Ok(response) => (StatusCode::OK, Json(response)),
        Err(EvaluateError::InvalidRequest(reason)) => {
            (StatusCode::BAD_REQUEST, Json(verdict(reason, false, &request.nonce, &request.nonce, &package)))
        }
        Err(EvaluateError::Unavailable(reason)) => {
            (StatusCode::SERVICE_UNAVAILABLE, Json(verdict(reason, false, &request.nonce, &request.nonce, &package)))
        }
    }
}

async fn health_handler() -> &'static str {
    "ok"
}

fn build_router(config: Arc<VerifierConfig>) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/v1/client-attestation", post(verify_handler))
        .with_state(config)
}

fn read_token() -> Result<String, String> {
    if let Ok(path) = std::env::var("ATTESTATION_VERIFIER_TOKEN_FILE") {
        let path = path.trim();
        if !path.is_empty() {
            let value = std::fs::read_to_string(path)
                .map_err(|error| format!("failed to read ATTESTATION_VERIFIER_TOKEN_FILE {path}: {error}"))?;
            let value = value.trim().to_string();
            if value.is_empty() {
                return Err(format!("ATTESTATION_VERIFIER_TOKEN_FILE {path} is empty"));
            }
            return Ok(value);
        }
    }
    let token = std::env::var("ATTESTATION_VERIFIER_TOKEN").unwrap_or_default().trim().to_string();
    if token.is_empty() {
        return Err("ATTESTATION_VERIFIER_TOKEN or ATTESTATION_VERIFIER_TOKEN_FILE is required".to_string());
    }
    Ok(token)
}

fn read_mode() -> Result<VerifierMode, String> {
    // 生产默认 fail-closed：未显式声明 development 时不进入契约 stub。
    let raw = std::env::var("ATTESTATION_VERIFIER_MODE").unwrap_or_else(|_| "production".to_string());
    match raw.trim().to_ascii_lowercase().as_str() {
        "development" | "dev" => Ok(VerifierMode::Development),
        "production" | "prod" => Ok(VerifierMode::Production),
        "" => Err("ATTESTATION_VERIFIER_MODE must not be empty (expected development or production)".to_string()),
        other => Err(format!("unsupported ATTESTATION_VERIFIER_MODE `{other}` (expected development or production)")),
    }
}

fn parse_expected_package_names() -> Result<(BTreeMap<String, String>, String), String> {
    let mut packages = BTreeMap::new();
    packages.insert("android".to_string(), DEFAULT_ANDROID_PACKAGE.to_string());
    packages.insert("ios".to_string(), DEFAULT_IOS_PACKAGE.to_string());
    if let Ok(legacy) = std::env::var("ATTESTATION_VERIFIER_EXPECTED_PACKAGE_NAME") {
        let legacy = legacy.trim();
        if !legacy.is_empty() {
            packages.insert("android".to_string(), legacy.to_string());
        }
    }
    if let Ok(raw) = std::env::var("ATTESTATION_VERIFIER_EXPECTED_PACKAGE_NAMES") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if trimmed.starts_with('{') {
                let parsed: BTreeMap<String, String> = serde_json::from_str(trimmed)
                    .map_err(|error| format!("invalid ATTESTATION_VERIFIER_EXPECTED_PACKAGE_NAMES json: {error}"))?;
                for (platform, package) in parsed {
                    insert_expected_package(&mut packages, &platform, &package)?;
                }
            } else {
                for pair in trimmed.split(',').map(str::trim).filter(|pair| !pair.is_empty()) {
                    let Some((platform, package)) = pair.split_once('=') else {
                        return Err(format!(
                            "ATTESTATION_VERIFIER_EXPECTED_PACKAGE_NAMES entry must be platform=package: `{pair}`"
                        ));
                    };
                    insert_expected_package(&mut packages, platform, package)?;
                }
            }
        }
    }
    let fallback = packages
        .get("android")
        .or_else(|| packages.get("ios"))
        .cloned()
        .unwrap_or_else(|| DEFAULT_ANDROID_PACKAGE.to_string());
    Ok((packages, fallback))
}

fn insert_expected_package(
    packages: &mut BTreeMap<String, String>,
    platform: &str,
    package: &str,
) -> Result<(), String> {
    let group = platform_group(platform);
    if !matches!(group, "android" | "ios") {
        return Err(format!("unsupported platform `{platform}` in expected package names"));
    }
    let package = package.trim();
    if package.is_empty() {
        return Err(format!("expected package name for `{group}` must not be empty"));
    }
    packages.insert(group.to_string(), package.to_string());
    Ok(())
}

#[tokio::main]
async fn main() {
    synapse_rust::common::crypto::ensure_token_hash_secret_or_exit("attestation_verifier");
    let bind = std::env::var("ATTESTATION_VERIFIER_BIND").unwrap_or_else(|_| DEFAULT_BIND.to_string());
    let mode = match read_mode() {
        Ok(mode) => mode,
        Err(error) => {
            eprintln!("attestation_verifier startup failed: {error}");
            std::process::exit(1);
        }
    };
    let (expected_package_names, expected_package_name) = match parse_expected_package_names() {
        Ok(value) => value,
        Err(error) => {
            eprintln!("attestation_verifier startup failed: {error}");
            std::process::exit(1);
        }
    };
    let production = if mode == VerifierMode::Production {
        match ProductionProviders::from_env() {
            Ok(providers) => Some(providers),
            Err(error) => {
                eprintln!("attestation_verifier production startup failed: {error}");
                std::process::exit(1);
            }
        }
    } else {
        None
    };
    let token = match read_token() {
        Ok(token) => token,
        Err(error) => {
            eprintln!("attestation_verifier startup failed: {error}");
            std::process::exit(1);
        }
    };
    let platforms = production
        .as_ref()
        .map_or_else(|| "contract-stub".to_string(), |providers| providers.configured_platforms().join(","));
    let package_summary: Vec<String> =
        expected_package_names.iter().map(|(platform, package)| format!("{platform}={package}")).collect();
    let config = Arc::new(VerifierConfig { token, mode, expected_package_names, expected_package_name, production });
    let app = build_router(config);
    let listener = match tokio::net::TcpListener::bind(&bind).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("attestation_verifier bind {bind} failed: {error}");
            std::process::exit(1);
        }
    };
    eprintln!(
        "attestation_verifier listening on http://{bind} (mode={}, platforms={}, packages={})",
        mode.label(),
        platforms,
        package_summary.join(",")
    );
    if mode == VerifierMode::Development {
        eprintln!(
            "WARNING: development contract verifier performs NO platform signature verification; \
             use ATTESTATION_VERIFIER_MODE=production with real platform credentials in production"
        );
    }
    if let Err(error) = axum::serve(listener, app).await {
        eprintln!("attestation_verifier stopped: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok<T, E: std::fmt::Display>(result: Result<T, E>, context: &str) -> T {
        match result {
            Ok(value) => value,
            Err(error) => panic!("{context}: {error}"),
        }
    }

    fn config() -> VerifierConfig {
        let mut expected_package_names = BTreeMap::new();
        expected_package_names.insert("android".to_string(), DEFAULT_ANDROID_PACKAGE.to_string());
        expected_package_names.insert("ios".to_string(), DEFAULT_IOS_PACKAGE.to_string());
        VerifierConfig {
            token: "secret-token".to_string(),
            mode: VerifierMode::Development,
            expected_package_names,
            expected_package_name: DEFAULT_ANDROID_PACKAGE.to_string(),
            production: None,
        }
    }

    fn request(attestation: &str, expected_package_name: Option<&str>) -> VerificationRequest {
        VerificationRequest {
            attestation: attestation.to_string(),
            install_id: "install-1".to_string(),
            key_id: "key-1".to_string(),
            nonce: "nonce-1234567890".to_string(),
            challenge: Some("nonce-1234567890".to_string()),
            platform: "android".to_string(),
            expected_package_name: expected_package_name.map(str::to_string),
            timestamp_ms: 1_700_000_000_000,
            method: "POST".to_string(),
            path: "/_matrix/client/v3/register".to_string(),
        }
    }

    #[tokio::test]
    async fn accepts_valid_attestation_with_nonce_and_package() {
        let response = ok(
            evaluate(&config(), &request("dev-play-integrity-token-123", Some("com.tjg.app"))).await,
            "valid request",
        );
        assert!(response.valid);
        assert!(response.integrity_ok);
        assert_eq!(response.nonce, "nonce-1234567890");
        assert_eq!(response.challenge, "nonce-1234567890");
        assert_eq!(response.package_name, "com.tjg.app");
    }

    #[tokio::test]
    async fn rejects_invalid_attestation_and_package_mismatch() {
        let rejected = ok(
            evaluate(&config(), &request("invalid-attestation-token-123", Some("com.tjg.app"))).await,
            "rejected request",
        );
        assert!(!rejected.valid);
        assert_eq!(rejected.reason, "attestation_rejected");

        let package = ok(
            evaluate(&config(), &request("dev-play-integrity-token-123", Some("com.other.app"))).await,
            "package mismatch",
        );
        assert!(!package.valid);
        assert_eq!(package.reason, "package_mismatch");
    }

    #[tokio::test]
    async fn rejects_challenge_mismatch_and_missing_fields() {
        let mut mismatch = request("dev-play-integrity-token-123", Some("com.tjg.app"));
        mismatch.challenge = Some("different-nonce".to_string());
        let response = ok(evaluate(&config(), &mismatch).await, "challenge mismatch");
        assert!(!response.valid);
        assert_eq!(response.reason, "nonce_mismatch");

        let mut missing = request("", Some("com.tjg.app"));
        assert!(evaluate(&config(), &missing).await.is_err());
        missing.attestation = "dev-play-integrity-token-123".to_string();
        missing.nonce.clear();
        assert!(evaluate(&config(), &missing).await.is_err());
    }

    #[tokio::test]
    async fn development_mode_uses_platform_package_mapping() {
        let mut ios = request("dev-devicecheck-token-123456", Some("com.tjg.ios"));
        ios.platform = "ios".to_string();
        let accepted = ok(evaluate(&config(), &ios).await, "ios package");
        assert!(accepted.valid);
        assert_eq!(accepted.package_name, "com.tjg.ios");

        ios.expected_package_name = Some("com.tjg.app".to_string());
        let rejected = ok(evaluate(&config(), &ios).await, "ios mismatch");
        assert!(!rejected.valid);
        assert_eq!(rejected.reason, "package_mismatch");
    }

    #[tokio::test]
    async fn production_mode_requires_configured_provider() {
        let mut production = config();
        production.mode = VerifierMode::Production;
        let error = evaluate(&production, &request("play-integrity-token-1234", Some("com.tjg.app")))
            .await
            .err()
            .unwrap_or_else(|| panic!("production without provider must be unavailable"));
        assert!(matches!(error, EvaluateError::Unavailable("verifier_not_configured")));
    }

    #[test]
    fn authorization_requires_bearer_token() {
        let cfg = config();
        let mut headers = HeaderMap::new();
        assert!(!verify_authorization(&cfg, &headers));
        let wrong = ok("Bearer wrong".parse::<axum::http::HeaderValue>(), "wrong auth header");
        headers.insert(axum::http::header::AUTHORIZATION, wrong);
        assert!(!verify_authorization(&cfg, &headers));
        let good = ok(format!("Bearer {}", cfg.token).parse::<axum::http::HeaderValue>(), "valid auth header");
        headers.insert(axum::http::header::AUTHORIZATION, good);
        assert!(verify_authorization(&cfg, &headers));
    }
}
