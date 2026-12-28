//! Google Play Integrity 标准 API 验证。

use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde::Serialize;

use super::{nonce_matches, parse_env_u64, parse_verdict_list, ProviderError, ProviderRequest, VerifiedAttestation};

const DEFAULT_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const DEFAULT_API_BASE: &str = "https://playintegrity.googleapis.com";
const PLAY_INTEGRITY_SCOPE: &str = "https://www.googleapis.com/auth/playintegrity";

pub(crate) struct GooglePlayConfig {
    client_email: String,
    private_key: String,
    private_key_id: Option<String>,
    token_url: String,
    api_base: String,
    allowed_app_verdicts: Vec<String>,
    allowed_device_verdicts: Vec<String>,
    max_age_seconds: u64,
}

#[derive(Serialize)]
struct OAuthClaims<'a> {
    iss: &'a str,
    scope: &'a str,
    aud: &'a str,
    iat: i64,
    exp: i64,
}

impl GooglePlayConfig {
    pub(crate) fn from_env() -> Result<Self, String> {
        let service_account_file = std::env::var("ATTESTATION_GOOGLE_SERVICE_ACCOUNT_FILE").map_err(|_| {
            "ATTESTATION_GOOGLE_SERVICE_ACCOUNT_FILE is required for production android verification".to_string()
        })?;
        let raw = std::fs::read_to_string(service_account_file.trim())
            .map_err(|error| format!("failed to read ATTESTATION_GOOGLE_SERVICE_ACCOUNT_FILE: {error}"))?;
        let parsed: serde_json::Value =
            serde_json::from_str(&raw).map_err(|error| format!("invalid Google service account json: {error}"))?;
        let client_email = parsed
            .get("client_email")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| "Google service account json missing client_email".to_string())?
            .to_string();
        let private_key = parsed
            .get("private_key")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| "Google service account json missing private_key".to_string())?
            .to_string();
        let private_key_id = parsed
            .get("private_key_id")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned);
        let token_url = std::env::var("ATTESTATION_GOOGLE_TOKEN_URL")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .or_else(|| {
                parsed
                    .get("token_uri")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_else(|| DEFAULT_TOKEN_URL.to_string());
        let api_base = std::env::var("ATTESTATION_GOOGLE_PLAY_API_BASE")
            .ok()
            .map(|value| value.trim().trim_end_matches('/').to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_API_BASE.to_string());
        let max_age_seconds = parse_env_u64("ATTESTATION_GOOGLE_MAX_AGE_SECONDS", 300)?.clamp(30, 3600);
        Ok(Self {
            client_email,
            private_key,
            private_key_id,
            token_url,
            api_base,
            allowed_app_verdicts: parse_verdict_list("ATTESTATION_GOOGLE_ALLOWED_APP_VERDICTS", "PLAY_RECOGNIZED"),
            allowed_device_verdicts: parse_verdict_list(
                "ATTESTATION_GOOGLE_ALLOWED_DEVICE_VERDICTS",
                "MEETS_DEVICE_INTEGRITY",
            ),
            max_age_seconds,
        })
    }
}

pub(super) async fn verify(
    client: &reqwest::Client,
    config: &GooglePlayConfig,
    request: &ProviderRequest<'_>,
) -> Result<VerifiedAttestation, ProviderError> {
    let access_token = fetch_access_token(client, config).await?;
    let url = format!("{}/v1/{}:decodeIntegrityToken", config.api_base.trim_end_matches('/'), request.expected_package);
    let response = client
        .post(url)
        .bearer_auth(access_token)
        .json(&serde_json::json!({ "integrity_token": request.attestation }))
        .send()
        .await
        .map_err(|_| ProviderError::Unavailable("google_play_unreachable"))?;
    let status = response.status();
    if status.is_server_error()
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status == reqwest::StatusCode::UNAUTHORIZED
        || status == reqwest::StatusCode::FORBIDDEN
    {
        return Err(ProviderError::Unavailable("google_play_unavailable"));
    }
    if !status.is_success() {
        return Err(ProviderError::Invalid("google_play_token_invalid"));
    }
    let body: serde_json::Value =
        response.json().await.map_err(|_| ProviderError::Unavailable("google_play_invalid_response"))?;
    evaluate_play_integrity_payload(&body, request, config, chrono::Utc::now().timestamp_millis())
}

async fn fetch_access_token(client: &reqwest::Client, config: &GooglePlayConfig) -> Result<String, ProviderError> {
    let now = chrono::Utc::now().timestamp();
    let claims = OAuthClaims {
        iss: &config.client_email,
        scope: PLAY_INTEGRITY_SCOPE,
        aud: &config.token_url,
        iat: now,
        exp: now + 3600,
    };
    let mut header = Header::new(Algorithm::RS256);
    if let Some(kid) = config.private_key_id.as_deref() {
        header.kid = Some(kid.to_string());
    }
    let key = EncodingKey::from_rsa_pem(config.private_key.as_bytes())
        .map_err(|_| ProviderError::Unavailable("google_service_account_key_invalid"))?;
    let assertion = jsonwebtoken::encode(&header, &claims, &key)
        .map_err(|_| ProviderError::Unavailable("google_oauth_assertion_failed"))?;
    let response = client
        .post(&config.token_url)
        .form(&[("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"), ("assertion", assertion.as_str())])
        .send()
        .await
        .map_err(|_| ProviderError::Unavailable("google_oauth_unreachable"))?;
    if !response.status().is_success() {
        return Err(ProviderError::Unavailable("google_oauth_failed"));
    }
    let body: serde_json::Value =
        response.json().await.map_err(|_| ProviderError::Unavailable("google_oauth_invalid_response"))?;
    body.get("access_token")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(ToOwned::to_owned)
        .ok_or(ProviderError::Unavailable("google_oauth_missing_token"))
}

/// 校验 Play Integrity 解密后的 payload（`tokenPayloadExternal`）。
pub(crate) fn evaluate_play_integrity_payload(
    payload: &serde_json::Value,
    request: &ProviderRequest<'_>,
    config: &GooglePlayConfig,
    now_ms: i64,
) -> Result<VerifiedAttestation, ProviderError> {
    let root = payload.get("tokenPayloadExternal").unwrap_or(payload);
    let request_details = root.get("requestDetails").ok_or(ProviderError::Invalid("google_play_missing_request"))?;
    let request_package = request_details
        .get("requestPackageName")
        .and_then(serde_json::Value::as_str)
        .ok_or(ProviderError::Invalid("google_play_missing_package"))?;
    if request_package != request.expected_package {
        return Err(ProviderError::Invalid("package_mismatch"));
    }
    let returned_nonce = request_details
        .get("nonce")
        .and_then(serde_json::Value::as_str)
        .ok_or(ProviderError::Invalid("google_play_missing_nonce"))?;
    if !nonce_matches(returned_nonce, request.nonce) {
        return Err(ProviderError::Invalid("nonce_mismatch"));
    }
    let timestamp_ms = request_details
        .get("timestampMillis")
        .and_then(serde_json::Value::as_i64)
        .ok_or(ProviderError::Invalid("google_play_missing_timestamp"))?;
    let max_age_ms = i64::try_from(config.max_age_seconds).unwrap_or(i64::MAX).saturating_mul(1000);
    if timestamp_ms <= 0 || (now_ms - timestamp_ms).abs() > max_age_ms {
        return Err(ProviderError::Invalid("google_play_token_expired"));
    }
    let app_integrity = root.get("appIntegrity").ok_or(ProviderError::Invalid("google_play_missing_app_integrity"))?;
    if let Some(app_package) = app_integrity.get("packageName").and_then(serde_json::Value::as_str) {
        if app_package != request.expected_package {
            return Err(ProviderError::Invalid("package_mismatch"));
        }
    }
    let app_verdict = app_integrity
        .get("appRecognitionVerdict")
        .and_then(serde_json::Value::as_str)
        .ok_or(ProviderError::Invalid("google_play_missing_app_verdict"))?;
    if !config.allowed_app_verdicts.iter().any(|allowed| allowed == app_verdict) {
        return Err(ProviderError::Invalid("google_play_app_verdict_rejected"));
    }
    let device_verdicts = root
        .get("deviceIntegrity")
        .and_then(|value| value.get("deviceRecognitionVerdict"))
        .and_then(serde_json::Value::as_array)
        .ok_or(ProviderError::Invalid("google_play_missing_device_verdict"))?;
    let device_ok = device_verdicts
        .iter()
        .filter_map(serde_json::Value::as_str)
        .any(|verdict| config.allowed_device_verdicts.iter().any(|allowed| allowed == verdict));
    if !device_ok {
        return Err(ProviderError::Invalid("google_play_device_verdict_rejected"));
    }
    Ok(VerifiedAttestation { package_name: request_package.to_string() })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine as _;

    fn config() -> GooglePlayConfig {
        GooglePlayConfig {
            client_email: "verifier@example.iam.gserviceaccount.com".to_string(),
            private_key: String::new(),
            private_key_id: None,
            token_url: DEFAULT_TOKEN_URL.to_string(),
            api_base: DEFAULT_API_BASE.to_string(),
            allowed_app_verdicts: vec!["PLAY_RECOGNIZED".to_string()],
            allowed_device_verdicts: vec!["MEETS_DEVICE_INTEGRITY".to_string()],
            max_age_seconds: 300,
        }
    }

    fn request<'a>(nonce: &'a str, expected_package: &'a str) -> ProviderRequest<'a> {
        ProviderRequest { platform_group: "android", attestation: "integrity-token", nonce, expected_package }
    }

    fn payload(nonce: &str, package: &str, timestamp_ms: i64) -> serde_json::Value {
        serde_json::json!({
            "tokenPayloadExternal": {
                "requestDetails": {
                    "requestPackageName": package,
                    "nonce": nonce,
                    "timestampMillis": timestamp_ms
                },
                "appIntegrity": {
                    "packageName": package,
                    "appRecognitionVerdict": "PLAY_RECOGNIZED"
                },
                "deviceIntegrity": {
                    "deviceRecognitionVerdict": ["MEETS_DEVICE_INTEGRITY"]
                }
            }
        })
    }

    #[test]
    fn accepts_bound_play_integrity_payload() {
        let now_ms = 1_700_000_000_000;
        let nonce = "challenge-nonce-123";
        let body = payload(&URL_SAFE_NO_PAD.encode(nonce), "com.tjg.app", now_ms - 1_000);
        let verified = evaluate_play_integrity_payload(&body, &request(nonce, "com.tjg.app"), &config(), now_ms)
            .unwrap_or_else(|error| panic!("valid payload rejected: {error:?}"));
        assert_eq!(verified.package_name, "com.tjg.app");
    }

    #[test]
    fn rejects_package_nonce_verdict_and_expiry_violations() {
        let now_ms = 1_700_000_000_000;
        let nonce = "challenge-nonce-123";

        let wrong_package = payload(nonce, "com.other.app", now_ms);
        assert_eq!(
            evaluate_play_integrity_payload(&wrong_package, &request(nonce, "com.tjg.app"), &config(), now_ms).err(),
            Some(ProviderError::Invalid("package_mismatch"))
        );

        let wrong_nonce = payload("different-nonce", "com.tjg.app", now_ms);
        assert_eq!(
            evaluate_play_integrity_payload(&wrong_nonce, &request(nonce, "com.tjg.app"), &config(), now_ms).err(),
            Some(ProviderError::Invalid("nonce_mismatch"))
        );

        let expired = payload(nonce, "com.tjg.app", now_ms - 301_000);
        assert_eq!(
            evaluate_play_integrity_payload(&expired, &request(nonce, "com.tjg.app"), &config(), now_ms).err(),
            Some(ProviderError::Invalid("google_play_token_expired"))
        );

        let mut bad_app = payload(nonce, "com.tjg.app", now_ms);
        bad_app["tokenPayloadExternal"]["appIntegrity"]["appRecognitionVerdict"] =
            serde_json::Value::String("UNRECOGNIZED_VERSION".to_string());
        assert_eq!(
            evaluate_play_integrity_payload(&bad_app, &request(nonce, "com.tjg.app"), &config(), now_ms).err(),
            Some(ProviderError::Invalid("google_play_app_verdict_rejected"))
        );

        let mut bad_device = payload(nonce, "com.tjg.app", now_ms);
        bad_device["tokenPayloadExternal"]["deviceIntegrity"]["deviceRecognitionVerdict"] =
            serde_json::json!(["MEETS_BASIC_INTEGRITY"]);
        assert_eq!(
            evaluate_play_integrity_payload(&bad_device, &request(nonce, "com.tjg.app"), &config(), now_ms).err(),
            Some(ProviderError::Invalid("google_play_device_verdict_rejected"))
        );
    }

    #[tokio::test]
    async fn exchanges_service_account_jwt_and_decodes_integrity_token() {
        use axum::extract::State;
        use axum::http::{HeaderMap, StatusCode};
        use axum::routing::post;
        use axum::{Json, Router};

        const TEST_RSA_KEY: &str = include_str!("../../../certs/matrix.test-key.pem");

        #[derive(Clone, Default)]
        struct Seen {
            token_form: Arc<std::sync::Mutex<String>>,
            decode_body: Arc<std::sync::Mutex<String>>,
        }

        async fn token_handler(State(seen): State<Seen>, body: String) -> Json<serde_json::Value> {
            if let Ok(mut guard) = seen.token_form.lock() {
                *guard = body;
            }
            Json(serde_json::json!({ "access_token": "mock-access-token" }))
        }

        async fn decode_handler(
            State(seen): State<Seen>,
            headers: HeaderMap,
            body: String,
        ) -> (StatusCode, Json<serde_json::Value>) {
            if headers.get(axum::http::header::AUTHORIZATION).and_then(|value| value.to_str().ok())
                != Some("Bearer mock-access-token")
            {
                return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "error": "unauthorized" })));
            }
            if let Ok(mut guard) = seen.decode_body.lock() {
                *guard = body;
            }
            let now_ms = chrono::Utc::now().timestamp_millis();
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "tokenPayloadExternal": {
                        "requestDetails": {
                            "requestPackageName": "com.tjg.app",
                            "nonce": "mock-nonce",
                            "timestampMillis": now_ms
                        },
                        "appIntegrity": {
                            "packageName": "com.tjg.app",
                            "appRecognitionVerdict": "PLAY_RECOGNIZED"
                        },
                        "deviceIntegrity": {
                            "deviceRecognitionVerdict": ["MEETS_DEVICE_INTEGRITY"]
                        }
                    }
                })),
            )
        }

        let seen = Seen::default();
        let app = Router::new()
            .route("/token", post(token_handler))
            .route("/v1/com.tjg.app:decodeIntegrityToken", post(decode_handler))
            .with_state(seen.clone());
        let listener = match tokio::net::TcpListener::bind("127.0.0.1:0").await {
            Ok(listener) => listener,
            Err(error) => panic!("bind mock Google server failed: {error}"),
        };
        let address = match listener.local_addr() {
            Ok(address) => address,
            Err(error) => panic!("read mock Google server address failed: {error}"),
        };
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let mut cfg = config();
        cfg.private_key = TEST_RSA_KEY.to_string();
        cfg.token_url = format!("http://{address}/token");
        cfg.api_base = format!("http://{address}");
        let client = reqwest::Client::new();
        let verified = match verify(&client, &cfg, &request("mock-nonce", "com.tjg.app")).await {
            Ok(verified) => verified,
            Err(error) => panic!("mock Play Integrity verification failed: {error:?}"),
        };
        assert_eq!(verified.package_name, "com.tjg.app");
        assert!(seen.token_form.lock().is_ok_and(|value| value.contains("assertion=")));
        assert!(seen.decode_body.lock().is_ok_and(|value| value.contains("integrity-token")));
        server.abort();
    }
}
