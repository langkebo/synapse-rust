//! 本地/测试环境用客户端应用证明验证器（TJG-Client-Proof v1 契约）。
//!
//! 仅用于内网验证链路：接收 `synapse-rust` 在 Proof 验签与 nonce 防重放之后
//! POST 的证明请求，校验 Bearer Token、包名与 nonce/challenge 绑定，并按契约
//! 返回 `{valid, integrity_ok, nonce, challenge, package_name}`。
//!
//! 生产环境必须把 `client_access.attestation_verification_url` 指向真实的
//! Play Integrity / App Attest / DeviceCheck 校验服务；本二进制不做平台
//! 签名密钥校验，启动时会明确打印开发模式告警。

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

const DEFAULT_BIND: &str = "127.0.0.1:8099";
const DEFAULT_PACKAGE_NAME: &str = "com.tjg.app";
const MAX_ATTESTATION_LEN: usize = 16 * 1024;

#[derive(Clone)]
struct VerifierConfig {
    token: String,
    expected_package_name: String,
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

/// 按契约处理一次校验请求；包名/nonce/challenge 不匹配属于凭证无效（200 + valid=false），
/// 请求自身缺字段或认证失败属于调用方错误（4xx）。
fn evaluate(config: &VerifierConfig, request: &VerificationRequest) -> Result<VerificationResponse, &'static str> {
    if config.token.is_empty() {
        return Err("verifier_auth_not_configured");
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
        return Err("invalid_request");
    }
    let challenge = request.challenge.as_deref().unwrap_or(request.nonce.as_str());
    if challenge != request.nonce {
        return Ok(verdict("nonce_mismatch", false, &request.nonce, challenge, &config.expected_package_name));
    }
    if let Some(expected) = request.expected_package_name.as_deref() {
        if expected.trim() != config.expected_package_name {
            return Ok(verdict("package_mismatch", false, &request.nonce, challenge, &config.expected_package_name));
        }
    }
    let attestation = request.attestation.to_ascii_lowercase();
    if request.attestation.trim().len() < 16
        || attestation.contains("invalid")
        || attestation.starts_with("expired")
        || !matches!(request.platform.trim().to_ascii_lowercase().as_str(), "android" | "ios" | "unknown")
    {
        return Ok(verdict("attestation_rejected", false, &request.nonce, challenge, &config.expected_package_name));
    }
    Ok(verdict("ok", true, &request.nonce, challenge, &config.expected_package_name))
}

async fn verify_handler(
    State(config): State<Arc<VerifierConfig>>,
    headers: HeaderMap,
    Json(request): Json<VerificationRequest>,
) -> (StatusCode, Json<VerificationResponse>) {
    if !verify_authorization(&config, &headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(verdict("unauthorized", false, &request.nonce, &request.nonce, &config.expected_package_name)),
        );
    }
    match evaluate(&config, &request) {
        Ok(response) => (StatusCode::OK, Json(response)),
        Err(reason) => (
            StatusCode::BAD_REQUEST,
            Json(verdict(reason, false, &request.nonce, &request.nonce, &config.expected_package_name)),
        ),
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

#[tokio::main]
async fn main() {
    let bind = std::env::var("ATTESTATION_VERIFIER_BIND").unwrap_or_else(|_| DEFAULT_BIND.to_string());
    let expected_package_name = std::env::var("ATTESTATION_VERIFIER_EXPECTED_PACKAGE_NAME")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_PACKAGE_NAME.to_string());
    let token = match read_token() {
        Ok(token) => token,
        Err(error) => {
            eprintln!("attestation_verifier startup failed: {error}");
            std::process::exit(1);
        }
    };
    let config = Arc::new(VerifierConfig { token, expected_package_name });
    let app = build_router(config);
    let listener = match tokio::net::TcpListener::bind(&bind).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("attestation_verifier bind {bind} failed: {error}");
            std::process::exit(1);
        }
    };
    eprintln!(
        "attestation_verifier listening on http://{bind} (development contract verifier, expected_package_name={})",
        std::env::var("ATTESTATION_VERIFIER_EXPECTED_PACKAGE_NAME")
            .unwrap_or_else(|_| DEFAULT_PACKAGE_NAME.to_string())
    );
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
        VerifierConfig { token: "secret-token".to_string(), expected_package_name: "com.tjg.app".to_string() }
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

    #[test]
    fn accepts_valid_attestation_with_nonce_and_package() {
        let response =
            ok(evaluate(&config(), &request("dev-play-integrity-token-123", Some("com.tjg.app"))), "valid request");
        assert!(response.valid);
        assert!(response.integrity_ok);
        assert_eq!(response.nonce, "nonce-1234567890");
        assert_eq!(response.challenge, "nonce-1234567890");
        assert_eq!(response.package_name, "com.tjg.app");
    }

    #[test]
    fn rejects_invalid_attestation_and_package_mismatch() {
        let rejected =
            ok(evaluate(&config(), &request("invalid-attestation-token-123", Some("com.tjg.app"))), "rejected request");
        assert!(!rejected.valid);
        assert_eq!(rejected.reason, "attestation_rejected");

        let package = ok(
            evaluate(&config(), &request("dev-play-integrity-token-123", Some("com.other.app"))),
            "package mismatch",
        );
        assert!(!package.valid);
        assert_eq!(package.reason, "package_mismatch");
    }

    #[test]
    fn rejects_challenge_mismatch_and_missing_fields() {
        let mut mismatch = request("dev-play-integrity-token-123", Some("com.tjg.app"));
        mismatch.challenge = Some("different-nonce".to_string());
        let response = ok(evaluate(&config(), &mismatch), "challenge mismatch");
        assert!(!response.valid);
        assert_eq!(response.reason, "nonce_mismatch");

        let mut missing = request("", Some("com.tjg.app"));
        assert!(evaluate(&config(), &missing).is_err());
        missing.attestation = "dev-play-integrity-token-123".to_string();
        missing.nonce.clear();
        assert!(evaluate(&config(), &missing).is_err());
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
