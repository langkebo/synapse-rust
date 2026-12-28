//! Apple DeviceCheck 设备令牌服务端校验。
//!
//! 注意：DeviceCheck 令牌本身不携带 nonce，无法像 Play Integrity 那样校验
//! 内嵌挑战；请求新鲜度由 Proof 签名的 nonce/timestamp 保证。若后续升级为
//! App Attest，可在同一 provider 边界下替换为 attestation/assertion 校验。

use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde::Serialize;

use super::{ProviderError, ProviderRequest, VerifiedAttestation};

const DEFAULT_BASE_URL: &str = "https://api.devicecheck.apple.com";

pub(crate) struct AppleDeviceCheckConfig {
    key_pem: String,
    key_id: String,
    team_id: String,
    base_url: String,
}

#[derive(Serialize)]
struct DeviceCheckClaims<'a> {
    iss: &'a str,
    iat: i64,
}

impl AppleDeviceCheckConfig {
    pub(crate) fn from_env() -> Result<Self, String> {
        let key_file = std::env::var("ATTESTATION_APPLE_DEVICECHECK_KEY_FILE").map_err(|_| {
            "ATTESTATION_APPLE_DEVICECHECK_KEY_FILE is required for production ios verification".to_string()
        })?;
        let key_pem = std::fs::read_to_string(key_file.trim())
            .map_err(|error| format!("failed to read ATTESTATION_APPLE_DEVICECHECK_KEY_FILE: {error}"))?;
        if key_pem.trim().is_empty() {
            return Err("ATTESTATION_APPLE_DEVICECHECK_KEY_FILE is empty".to_string());
        }
        let key_id = required_env("ATTESTATION_APPLE_KEY_ID")?;
        let team_id = required_env("ATTESTATION_APPLE_TEAM_ID")?;
        let base_url = std::env::var("ATTESTATION_APPLE_BASE_URL")
            .ok()
            .map(|value| value.trim().trim_end_matches('/').to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
        Ok(Self { key_pem, key_id, team_id, base_url })
    }
}

fn required_env(name: &str) -> Result<String, String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("{name} is required for production ios verification"))
}

pub(super) async fn verify(
    client: &reqwest::Client,
    config: &AppleDeviceCheckConfig,
    request: &ProviderRequest<'_>,
) -> Result<VerifiedAttestation, ProviderError> {
    let mut header = Header::new(Algorithm::ES256);
    header.kid = Some(config.key_id.clone());
    let claims = DeviceCheckClaims { iss: &config.team_id, iat: chrono::Utc::now().timestamp() };
    let key = EncodingKey::from_ec_pem(config.key_pem.as_bytes())
        .map_err(|_| ProviderError::Unavailable("apple_devicecheck_key_invalid"))?;
    let jwt = jsonwebtoken::encode(&header, &claims, &key)
        .map_err(|_| ProviderError::Unavailable("apple_devicecheck_jwt_failed"))?;
    let url = format!("{}/v1/validate_device_token", config.base_url.trim_end_matches('/'));
    let response = client
        .post(url)
        .bearer_auth(jwt)
        .json(&serde_json::json!({
            "device_token": request.attestation,
            "transaction_id": uuid::Uuid::new_v4().to_string(),
        }))
        .send()
        .await
        .map_err(|_| ProviderError::Unavailable("apple_devicecheck_unreachable"))?;
    evaluate_status(response.status(), request.expected_package)
}

fn evaluate_status(status: reqwest::StatusCode, expected_package: &str) -> Result<VerifiedAttestation, ProviderError> {
    if status.is_success() {
        return Ok(VerifiedAttestation { package_name: expected_package.to_string() });
    }
    if status.is_client_error()
        && status != reqwest::StatusCode::UNAUTHORIZED
        && status != reqwest::StatusCode::FORBIDDEN
        && status != reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        return Err(ProviderError::Invalid("apple_devicecheck_token_invalid"));
    }
    Err(ProviderError::Unavailable("apple_devicecheck_unavailable"))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn maps_devicecheck_http_statuses() {
        let accepted = evaluate_status(reqwest::StatusCode::OK, "com.tjg.ios")
            .unwrap_or_else(|error| panic!("200 must pass: {error:?}"));
        assert_eq!(accepted.package_name, "com.tjg.ios");
        assert_eq!(
            evaluate_status(reqwest::StatusCode::BAD_REQUEST, "com.tjg.ios").err(),
            Some(ProviderError::Invalid("apple_devicecheck_token_invalid"))
        );
        assert_eq!(
            evaluate_status(reqwest::StatusCode::UNAUTHORIZED, "com.tjg.ios").err(),
            Some(ProviderError::Unavailable("apple_devicecheck_unavailable"))
        );
        assert_eq!(
            evaluate_status(reqwest::StatusCode::SERVICE_UNAVAILABLE, "com.tjg.ios").err(),
            Some(ProviderError::Unavailable("apple_devicecheck_unavailable"))
        );
    }

    #[tokio::test]
    async fn validates_device_token_with_es256_jwt() {
        use axum::extract::State;
        use axum::http::{HeaderMap, StatusCode};
        use axum::routing::post;
        use axum::{Json, Router};

        const TEST_EC_KEY: &str = include_str!("testdata/apple-test-key.p8");

        #[derive(Clone, Default)]
        struct Seen {
            authorization: Arc<std::sync::Mutex<String>>,
            body: Arc<std::sync::Mutex<String>>,
        }

        async fn handler(
            State(seen): State<Seen>,
            headers: HeaderMap,
            body: String,
        ) -> (StatusCode, Json<serde_json::Value>) {
            let authorization =
                headers.get(axum::http::header::AUTHORIZATION).and_then(|value| value.to_str().ok()).unwrap_or("");
            if let Ok(mut guard) = seen.authorization.lock() {
                *guard = authorization.to_string();
            }
            if let Ok(mut guard) = seen.body.lock() {
                *guard = body;
            }
            (StatusCode::OK, Json(serde_json::json!({})))
        }

        let seen = Seen::default();
        let app = Router::new().route("/v1/validate_device_token", post(handler)).with_state(seen.clone());
        let listener = match tokio::net::TcpListener::bind("127.0.0.1:0").await {
            Ok(listener) => listener,
            Err(error) => panic!("bind mock DeviceCheck server failed: {error}"),
        };
        let address = match listener.local_addr() {
            Ok(address) => address,
            Err(error) => panic!("read mock DeviceCheck address failed: {error}"),
        };
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let config = AppleDeviceCheckConfig {
            key_pem: TEST_EC_KEY.to_string(),
            key_id: "TESTKEY123".to_string(),
            team_id: "TEAM123456".to_string(),
            base_url: format!("http://{address}"),
        };
        let request = ProviderRequest {
            platform_group: "ios",
            attestation: "device-token",
            nonce: "mock-nonce",
            expected_package: "com.tjg.ios",
        };
        let client = reqwest::Client::new();
        let verified = match verify(&client, &config, &request).await {
            Ok(verified) => verified,
            Err(error) => panic!("mock DeviceCheck verification failed: {error:?}"),
        };
        assert_eq!(verified.package_name, "com.tjg.ios");
        let authorization = seen.authorization.lock().map(|value| value.clone()).unwrap_or_default();
        assert!(authorization.starts_with("Bearer eyJ"));
        assert!(authorization.matches('.').count() == 2);
        assert!(seen.body.lock().is_ok_and(|value| value.contains("device-token")));
        server.abort();
    }
}
