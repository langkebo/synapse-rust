use super::{NotificationPayload, PushGatewayType, PushProvider, PushResult};
use crate::error::ServiceError;
use crate::push::gateway::{validate_push_gateway_url, validate_push_gateway_url_syntax};
use async_trait::async_trait;
use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use ring::aead;
use ring::agreement;
use ring::hkdf;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::time::Duration;
use synapse_common::ApiError;
use tracing::{debug, error, info};

/// RFC 8188 record size advertised in the `aes128gcm` header.
const RECORD_SIZE: u32 = 4096;
/// AES-128-GCM authentication tag length.
const TAG_LEN: usize = 16;
/// Maximum plaintext that fits in a single RFC 8188 record.
///
/// WebPush payloads are bounded by the record size; a single record is used
/// here (payload + padding delimiter + tag must fit into `RECORD_SIZE`).
const MAX_PLAINTEXT: usize = RECORD_SIZE as usize - TAG_LEN - 1;

/// Adapter allowing HKDF to emit an exact byte length.
///
/// `ring` only implements `hkdf::KeyType` for its own algorithm types, which
/// always yield a full digest; WebPush needs 32, 16 and 12 byte outputs.
struct OutputLen(usize);

impl hkdf::KeyType for OutputLen {
    fn len(&self) -> usize {
        self.0
    }
}

/// The `WebPushProviderConfig` struct.
#[derive(Debug, Clone)]
pub struct WebPushProviderConfig {
    /// The `vapid_public_key` field.
    pub vapid_public_key: String,
    /// The `vapid_private_key` field.
    pub vapid_private_key: String,
    /// The `subject` field.
    pub subject: String,
    /// Default gateway endpoint for WebPush relay service.
    /// Individual subscription endpoints take precedence at send time.
    pub gateway_endpoint: String,
    /// The `timeout_secs` field.
    pub timeout_secs: u64,
}

impl Default for WebPushProviderConfig {
    fn default() -> Self {
        Self {
            vapid_public_key: String::new(),
            vapid_private_key: String::new(),
            subject: "mailto:admin@example.com".to_string(),
            gateway_endpoint: String::new(),
            timeout_secs: 30,
        }
    }
}

/// The `WebPushSubscription` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebPushSubscription {
    /// The `endpoint` field.
    pub endpoint: String,
    /// The `keys` field.
    pub keys: WebPushKeys,
}

/// The `WebPushKeys` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebPushKeys {
    /// The `p256dh` field.
    pub p256dh: String,
    /// The `auth` field.
    pub auth: String,
}

#[derive(Debug, Clone)]
struct EncryptedPayload {
    /// Complete RFC 8188 `aes128gcm` body: salt || rs || idlen || keyid || ciphertext.
    body: Vec<u8>,
}

#[derive(Debug, Clone, Serialize)]
struct VapidClaims {
    aud: String,
    exp: i64,
    sub: String,
}

/// The `WebPushProvider` struct.
#[derive(Debug)]
pub struct WebPushProvider {
    config: WebPushProviderConfig,
    enabled: bool,
}

impl WebPushProvider {
    /// See [`new`].
    pub fn new(config: WebPushProviderConfig) -> Self {
        let enabled = !config.vapid_public_key.is_empty() && !config.vapid_private_key.is_empty();
        Self { config, enabled }
    }

    /// See [`with_vapid_keys`].
    pub fn with_vapid_keys(public_key: String, private_key: String) -> Self {
        let config = WebPushProviderConfig {
            vapid_public_key: public_key,
            vapid_private_key: private_key,
            ..Default::default()
        };
        Self::new(config)
    }

    /// Validate a stored WebPush subscription token without network I/O.
    pub fn validate_subscription_token(token: &str) -> Result<(), ApiError> {
        let subscription: WebPushSubscription = serde_json::from_str(token)
            .map_err(|_| ApiError::bad_request("Invalid WebPush subscription token".to_string()))?;
        validate_push_gateway_url_syntax(&subscription.endpoint, &[])
            .map_err(|e| ApiError::bad_request(format!("Invalid WebPush endpoint: {e}")))
    }

    fn crypto_error(message: &str) -> ServiceError {
        ServiceError::PushProviderError { provider: "webpush".into(), message: message.to_string() }
    }

    /// Decode a base64url (with or without padding) subscription key.
    fn decode_key(value: &str, field: &str) -> Result<Vec<u8>, ServiceError> {
        let trimmed = value.trim_end_matches('=');
        URL_SAFE_NO_PAD.decode(trimmed).or_else(|_| STANDARD_NO_PAD.decode(trimmed)).map_err(|e| {
            ServiceError::PushProviderError {
                provider: "webpush".into(),
                message: format!("Invalid subscription {field}: {e}"),
            }
        })
    }

    /// HKDF-SHA256 expand with an explicit salt into `out`.
    fn hkdf_fill(ikm: &[u8], salt: &[u8], info: &[&[u8]], out: &mut [u8]) -> Result<(), ServiceError> {
        hkdf::Salt::new(hkdf::HKDF_SHA256, salt)
            .extract(ikm)
            .expand(info, OutputLen(out.len()))
            .and_then(|okm| okm.fill(out))
            .map_err(|_| Self::crypto_error("HKDF expansion failed"))
    }

    /// Encrypt a payload per RFC 8291 (`aes128gcm` content encoding).
    ///
    /// The subscription's `p256dh` and `auth` values are mandatory: without
    /// them no end-to-end encryption is possible and the payload must never be
    /// transmitted in the clear.
    fn encrypt_payload(
        &self,
        payload: &[u8],
        subscription: &WebPushSubscription,
    ) -> Result<EncryptedPayload, ServiceError> {
        if payload.len() > MAX_PLAINTEXT {
            return Err(Self::crypto_error("WebPush payload exceeds the single-record size limit"));
        }

        let ua_public = Self::decode_key(&subscription.keys.p256dh, "p256dh")?;
        if ua_public.len() != 65 || ua_public[0] != 0x04 {
            return Err(Self::crypto_error("p256dh must be an uncompressed P-256 point"));
        }
        let auth_secret = Self::decode_key(&subscription.keys.auth, "auth")?;
        if auth_secret.len() != 16 {
            return Err(Self::crypto_error("auth must be 16 bytes"));
        }

        let rng = SystemRandom::new();
        let as_private = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
            .map_err(|_| Self::crypto_error("failed to generate ephemeral P-256 key"))?;
        let as_public = as_private
            .compute_public_key()
            .map_err(|_| Self::crypto_error("failed to derive ephemeral P-256 public key"))?
            .as_ref()
            .to_vec();

        let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &ua_public);
        let ecdh_secret = agreement::agree_ephemeral(as_private, &peer, |secret| secret.to_vec())
            .map_err(|_| Self::crypto_error("ECDH key agreement failed"))?;

        // RFC 8291 §3.4: IKM = HKDF(auth_secret, ecdh_secret,
        // "WebPush: info" || 0x00 || ua_public || as_public).
        let mut key_info = Vec::with_capacity(14 + ua_public.len() + as_public.len());
        key_info.extend_from_slice(b"WebPush: info\0");
        key_info.extend_from_slice(&ua_public);
        key_info.extend_from_slice(&as_public);
        let mut ikm = [0u8; 32];
        hkdf::Salt::new(hkdf::HKDF_SHA256, &auth_secret)
            .extract(&ecdh_secret)
            .expand(&[key_info.as_slice()], OutputLen(ikm.len()))
            .and_then(|okm| okm.fill(&mut ikm))
            .map_err(|_| Self::crypto_error("WebPush IKM derivation failed"))?;

        let mut salt = [0u8; 16];
        rng.fill(&mut salt).map_err(|_| Self::crypto_error("failed to generate WebPush salt"))?;

        let mut cek = [0u8; 16];
        Self::hkdf_fill(&ikm, &salt, &[b"Content-Encoding: aes128gcm\0".as_slice()], &mut cek)?;
        let mut nonce_bytes = [0u8; 12];
        Self::hkdf_fill(&ikm, &salt, &[b"Content-Encoding: nonce\0".as_slice()], &mut nonce_bytes)?;

        let unbound = aead::UnboundKey::new(&aead::AES_128_GCM, &cek)
            .map_err(|_| Self::crypto_error("failed to initialize AES-128-GCM"))?;
        let key = aead::LessSafeKey::new(unbound);

        let mut ciphertext = Vec::with_capacity(payload.len() + 1 + TAG_LEN);
        ciphertext.extend_from_slice(payload);
        // 0x02 marks the last (and only) record per RFC 8188.
        ciphertext.push(0x02);
        key.seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce_bytes),
            aead::Aad::empty(),
            &mut ciphertext,
        )
        .map_err(|_| Self::crypto_error("AES-128-GCM encryption failed"))?;

        let mut body = Vec::with_capacity(16 + 4 + 1 + as_public.len() + ciphertext.len());
        body.extend_from_slice(&salt);
        body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
        body.push(as_public.len() as u8);
        body.extend_from_slice(&as_public);
        body.extend_from_slice(&ciphertext);

        Ok(EncryptedPayload { body })
    }

    fn generate_vapid_jwt(&self, endpoint: &str) -> Result<String, ServiceError> {
        let url = url::Url::parse(endpoint).map_err(|e| ServiceError::PushProviderError {
            provider: "webpush".into(),
            message: format!("Invalid endpoint URL: {e}"),
        })?;

        let origin = format!("{}://{}", url.scheme(), url.host_str().unwrap_or("localhost"));

        if !self.config.vapid_private_key.contains("BEGIN") {
            return Err(ServiceError::PushProviderError {
                provider: "webpush".into(),
                message: "WebPush VAPID private key must be PEM encoded".into(),
            });
        }

        let now = chrono::Utc::now().timestamp();
        let exp = now + 12 * 60 * 60;

        let claims = VapidClaims { aud: origin, exp, sub: self.config.subject.clone() };

        let mut header = Header::new(Algorithm::ES256);
        header.typ = Some("JWT".to_string());

        let encoding_key = EncodingKey::from_ec_pem(self.config.vapid_private_key.as_bytes()).map_err(|e| {
            ServiceError::PushProviderError {
                provider: "webpush".into(),
                message: format!("Invalid WebPush VAPID private key: {e}"),
            }
        })?;

        encode(&header, &claims, &encoding_key).map_err(|e| ServiceError::PushProviderError {
            provider: "webpush".into(),
            message: format!("Failed to sign VAPID JWT: {e}"),
        })
    }

    async fn send_to_endpoint(
        &self,
        subscription: &WebPushSubscription,
        encrypted: EncryptedPayload,
    ) -> Result<(), ServiceError> {
        // PUSH-01: resolve once, reject private/link-local targets and pin the
        // address on the request so a second DNS answer cannot redirect us to
        // the internal network (DNS rebinding).
        let pinned = validate_push_gateway_url(&subscription.endpoint, &[]).await.map_err(|e| {
            ServiceError::PushProviderError {
                provider: "webpush".into(),
                message: format!("Blocked WebPush endpoint: {e}"),
            }
        })?;

        let parsed = url::Url::parse(&subscription.endpoint).map_err(|e| ServiceError::PushProviderError {
            provider: "webpush".into(),
            message: format!("Invalid endpoint URL: {e}"),
        })?;
        let host = parsed.host_str().ok_or_else(|| ServiceError::PushProviderError {
            provider: "webpush".into(),
            message: "WebPush endpoint is missing a host".into(),
        })?;
        let port = parsed.port_or_known_default().unwrap_or(443);

        let mut builder = reqwest::Client::builder()
            .timeout(Duration::from_secs(self.config.timeout_secs))
            .redirect(reqwest::redirect::Policy::none());
        if let Some(ip) = pinned.first() {
            builder = builder.resolve(host, SocketAddr::new(*ip, port));
        }
        let client = builder.build().map_err(|e| ServiceError::PushProviderError {
            provider: "webpush".into(),
            message: format!("Failed to build WebPush client: {e}"),
        })?;

        let jwt = self.generate_vapid_jwt(&subscription.endpoint)?;

        let response = client
            .post(&subscription.endpoint)
            .header("Authorization", format!("vapid t={}, k={}", jwt, self.config.vapid_public_key))
            .header("Content-Encoding", "aes128gcm")
            .header("Content-Type", "application/octet-stream")
            .header("TTL", "86400")
            .body(encrypted.body)
            .send()
            .await
            .map_err(|e| ServiceError::PushProviderError {
                provider: "webpush".into(),
                message: format!("HTTP request failed: {e}"),
            })?;

        let status = response.status();
        if status.is_success() {
            return Ok(());
        }

        let body = response.text().await.unwrap_or_default();
        let body: String = body.chars().take(512).collect();
        Err(ServiceError::PushProviderError {
            provider: "webpush".into(),
            message: format!("WebPush error: {status} - {body}"),
        })
    }

    /// See [`parse_subscription`].
    ///
    /// The endpoint is validated with the network-free half of the push
    /// gateway policy: `http`, IP literals and localhost-style hosts are
    /// rejected before the subscription is ever persisted or used.
    pub fn parse_subscription(&self, data: &str) -> Result<WebPushSubscription, ServiceError> {
        let subscription: WebPushSubscription =
            serde_json::from_str(data).map_err(|e| ServiceError::PushProviderError {
                provider: "webpush".into(),
                message: format!("Invalid subscription: {e}"),
            })?;
        validate_push_gateway_url_syntax(&subscription.endpoint, &[]).map_err(|e| ServiceError::PushProviderError {
            provider: "webpush".into(),
            message: format!("Invalid WebPush endpoint: {e}"),
        })?;
        Ok(subscription)
    }
}

#[async_trait]
impl PushProvider for WebPushProvider {
    fn name(&self) -> &str {
        "webpush"
    }

    async fn send(&self, token: &str, payload: &NotificationPayload) -> PushResult {
        if !self.enabled {
            debug!("WebPush provider is disabled");
            return PushResult::success();
        }

        let subscription = match self.parse_subscription(token) {
            Ok(s) => s,
            Err(e) => {
                let msg = e.to_string();
                error!(
                    %e,
                    title_present = !payload.title.is_empty(),
                    room_id = payload.room_id,
                    event_id = payload.event_id,
                    "Invalid WebPush subscription"
                );
                return PushResult::failure(&msg);
            }
        };

        info!(
            endpoint_present = !subscription.endpoint.is_empty(),
            endpoint_len = subscription.endpoint.len(),
            title_present = !payload.title.is_empty(),
            room_id = payload.room_id,
            event_id = payload.event_id,
            "Sending WebPush notification"
        );

        let payload_json = serde_json::to_string(&serde_json::json!({
            "title": payload.title,
            "body": payload.body,
            "icon": payload.icon,
            "badge": payload.badge,
            "tag": payload.tag,
            "data": payload.data,
        }))
        .unwrap_or_else(|_| "{}".to_string());

        let encrypted = match self.encrypt_payload(payload_json.as_bytes(), &subscription) {
            Ok(encrypted) => encrypted,
            Err(e) => {
                let msg = e.to_string();
                error!(
                    %e,
                    title_present = !payload.title.is_empty(),
                    room_id = payload.room_id,
                    event_id = payload.event_id,
                    "Failed to encrypt WebPush payload"
                );
                return PushResult::failure(&msg);
            }
        };

        match self.send_to_endpoint(&subscription, encrypted).await {
            Ok(_) => {
                debug!(
                    title_present = !payload.title.is_empty(),
                    room_id = payload.room_id,
                    event_id = payload.event_id,
                    "WebPush successful"
                );
                PushResult::success()
            }
            Err(e) => {
                let msg = e.to_string();
                let should_retry = msg.contains("429") || msg.contains("503") || msg.contains("500");

                error!(%e, title_present = !payload.title.is_empty(), room_id = payload.room_id, event_id = payload.event_id, "WebPush error");

                if should_retry {
                    PushResult::retryable_failure(&msg)
                } else {
                    PushResult::failure(&msg)
                }
            }
        }
    }

    fn is_enabled(&self) -> bool {
        self.enabled
    }

    fn gateway_type(&self) -> PushGatewayType {
        PushGatewayType::WebPush
    }

    fn endpoint(&self) -> &str {
        &self.config.gateway_endpoint
    }
}

#[cfg(test)]
mod tests;
