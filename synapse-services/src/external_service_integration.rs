use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use synapse_common::current_timestamp_millis;
use synapse_common::ApiError;
use synapse_storage::application_service::*;
use tracing::{debug, info, instrument};

/// The `ExternalServiceConfig` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalServiceConfig {
    /// The `service_type` field.
    pub service_type: ExternalServiceType,
    /// The `service_id` field.
    pub service_id: String,
    /// The `display_name` field.
    pub display_name: String,
    /// The `webhook_url` field.
    pub webhook_url: Option<String>,
    /// The `api_key` field.
    pub api_key: Option<String>,
    /// The `config` field.
    pub config: serde_json::Value,
    /// The `is_enabled` field.
    pub is_enabled: bool,
}

/// The `ExternalServiceType` enum.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ExternalServiceType {
    /// The `GenericWebhook` variant.
    GenericWebhook,
    /// The `IrcBridge` variant.
    IrcBridge,
    /// The `SlackBridge` variant.
    SlackBridge,
    /// The `DiscordBridge` variant.
    DiscordBridge,
    /// The `Custom` variant.
    Custom,
}

impl std::fmt::Display for ExternalServiceType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExternalServiceType::GenericWebhook => write!(f, "generic_webhook"),
            ExternalServiceType::IrcBridge => write!(f, "irc_bridge"),
            ExternalServiceType::SlackBridge => write!(f, "slack_bridge"),
            ExternalServiceType::DiscordBridge => write!(f, "discord_bridge"),
            ExternalServiceType::Custom => write!(f, "custom"),
        }
    }
}

/// The `WebhookPayload` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookPayload {
    /// The `event_type` field.
    pub event_type: String,
    /// The `timestamp` field.
    pub timestamp: i64,
    /// The `data` field.
    pub data: serde_json::Value,
    /// The `signature` field.
    pub signature: Option<String>,
}

/// The `WebhookAuthInput` struct.
#[derive(Debug, Clone, Default)]
pub struct WebhookAuthInput {
    /// The `token` field.
    pub token: Option<String>,
    /// The `signature` field.
    pub signature: Option<String>,
}

/// The `ServiceHealthStatus` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceHealthStatus {
    /// The `service_id` field.
    pub service_id: String,
    /// The `service_type` field.
    pub service_type: ExternalServiceType,
    /// The `is_healthy` field.
    pub is_healthy: bool,
    /// The `last_check_ts` field.
    pub last_check_ts: i64,
    /// The `last_success_ts` field.
    pub last_success_ts: Option<i64>,
    /// The `last_error` field.
    pub last_error: Option<String>,
    /// The `consecutive_failures` field.
    pub consecutive_failures: i32,
}

/// Validate `url` against the shared SSRF blacklist and return an HTTP client
/// **pinned** to the verified addresses.
///
/// Redirects are disabled: a 3xx target is a new, unvalidated host and would
/// otherwise let an attacker bounce the request into the internal network after
/// the initial check passed (the same reasoning as the push gateway path).
async fn ssrf_pinned_client(url: &str, timeout: Duration) -> Result<Client, ApiError> {
    let url_owned = url.to_string();
    let resolved = tokio::task::spawn_blocking(move || {
        synapse_common::security::check_url_and_resolve(&url_owned, &synapse_common::security::ssrf_blacklist())
    })
    .await
    .map_err(|e| ApiError::internal_with_cause("SSRF validation task failed", e))?;

    let (_host, ips) =
        resolved.map_err(|e| ApiError::bad_request(format!("Refusing unsafe external service URL: {e}")))?;

    synapse_common::http_client::pinned_client_for_url(url, &ips, timeout, true)
        .map_err(|e| ApiError::internal_with_cause("Failed to build pinned HTTP client", std::io::Error::other(e)))
}

/// The `ExternalServiceIntegration` struct.
pub struct ExternalServiceIntegration {
    storage: Arc<synapse_storage::application_service::ApplicationServiceStorage>,
    server_name: String,
    health_status: Arc<tokio::sync::RwLock<HashMap<String, ServiceHealthStatus>>>,
}

impl ExternalServiceIntegration {
    /// See [`new`].
    pub fn new(
        storage: Arc<synapse_storage::application_service::ApplicationServiceStorage>,
        server_name: String,
    ) -> Self {
        Self { storage, server_name, health_status: Arc::new(tokio::sync::RwLock::new(HashMap::new())) }
    }

    fn webhook_secrets<'a>(&self, service: &'a ApplicationService) -> Vec<&'a str> {
        let mut secrets = vec![service.as_token.as_str(), service.hs_token.as_str()];

        if let Some(api_key) = service.api_key.as_deref() {
            secrets.push(api_key);
        }

        for key in ["webhook_secret", "secret", "api_key"] {
            if let Some(secret) = service.config.get(key).and_then(|value| value.as_str()) {
                secrets.push(secret);
            }
        }

        // fail-closed：`secure_compare("", "")` 为真，空串密钥（如注册数据缺省）
        // 会让空 token/signature header 通过认证，必须在比较前剔除。
        secrets.retain(|secret| !secret.is_empty());

        secrets
    }

    fn verify_webhook_auth(
        &self,
        service: &ApplicationService,
        auth: &WebhookAuthInput,
        payload: &serde_json::Value,
    ) -> Result<(), ApiError> {
        let secrets = self.webhook_secrets(service);

        if auth
            .token
            .as_deref()
            .into_iter()
            .chain(auth.signature.as_deref())
            .any(|candidate| secrets.iter().any(|s| synapse_common::crypto::secure_compare(candidate, s)))
        {
            return Ok(());
        }

        let payload_bytes = serde_json::to_vec(payload)
            .map_err(|e| ApiError::internal_with_cause("Failed to serialize webhook payload", e))?;

        let signature_matches = auth.signature.as_deref().is_some_and(|signature| {
            let normalized = signature.strip_prefix("sha256=").unwrap_or(signature);
            secrets.iter().any(|secret| {
                let expected = URL_SAFE_NO_PAD.encode(synapse_common::crypto::hmac_sha256(secret, &payload_bytes));
                synapse_common::crypto::secure_compare(normalized, &expected)
                    || synapse_common::crypto::secure_compare(signature, &expected)
            })
        });

        if signature_matches {
            return Ok(());
        }

        Err(ApiError::unauthorized("Missing or invalid webhook credential".to_string()))
    }

    /// See [`register_external_service`].
    #[instrument(skip(self, config), fields(request_id = %request_id))]
    pub async fn register_external_service(
        &self,
        request_id: &str,
        config: ExternalServiceConfig,
    ) -> Result<ApplicationService, ApiError> {
        info!(
            %request_id,
            service_type = %config.service_type,
            service_id = %config.service_id,
            webhook_configured = config.webhook_url.is_some(),
            "Registering external service"
        );

        let as_id = format!("{}_{}", config.service_type, config.service_id);

        if self
            .storage
            .get_by_id(&as_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check existing service", e))?
            .is_some()
        {
            return Err(ApiError::bad_request(format!("External service '{}' already exists", as_id)));
        }

        let namespaces = self.generate_namespaces_for_service(&config);

        let request = RegisterApplicationServiceRequest {
            as_id: as_id.clone(),
            url: config.webhook_url.clone(),
            as_token: uuid::Uuid::new_v4().to_string(),
            hs_token: uuid::Uuid::new_v4().to_string(),
            sender: format!("@{}-bot:{}", config.service_id, self.server_name),
            description: Some(format!("{} integration", config.service_type)),
            is_rate_limited: Some(false),
            protocols: Some(vec![config.service_type.to_string()]),
            namespaces: Some(namespaces),
            api_key: config.api_key.clone(),
            config: Some(config.config.clone()),
        };

        let service = self
            .storage
            .register(request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to register external service", e))?;

        self.health_status.write().await.insert(
            as_id.clone(),
            ServiceHealthStatus {
                service_id: as_id,
                service_type: config.service_type.clone(),
                is_healthy: true,
                last_check_ts: current_timestamp_millis(),
                last_success_ts: None,
                last_error: None,
                consecutive_failures: 0,
            },
        );

        info!(
            %request_id,
            service_type = %config.service_type,
            service_id = %config.service_id,
            "External service registered successfully"
        );
        Ok(service)
    }

    fn generate_namespaces_for_service(&self, config: &ExternalServiceConfig) -> serde_json::Value {
        let user_prefix = format!("@{}_{{}}:{}", config.service_id, self.server_name);
        let alias_prefix = format!("#{}_{{}}:{}", config.service_id, self.server_name);

        match config.service_type {
            ExternalServiceType::IrcBridge => {
                serde_json::json!({
                    "users": [{
                        "exclusive": true,
                        "regex": format!(r"@irc_.*:{}", self.server_name)
                    }],
                    "aliases": [{
                        "exclusive": true,
                        "regex": format!(r"#irc_.*:{}", self.server_name)
                    }],
                    "rooms": []
                })
            }
            _ => {
                serde_json::json!({
                    "users": [{
                        "exclusive": true,
                        "regex": user_prefix.replace("{}", r".*")
                    }],
                    "aliases": [{
                        "exclusive": true,
                        "regex": alias_prefix.replace("{}", r".*")
                    }],
                    "rooms": []
                })
            }
        }
    }

    /// See [`handle_generic_webhook`].
    #[instrument(skip(self, payload), fields(request_id = %request_id))]
    pub async fn handle_generic_webhook(
        &self,
        request_id: &str,
        service_id: &str,
        payload: WebhookPayload,
        auth: WebhookAuthInput,
    ) -> Result<(), ApiError> {
        info!(
            %request_id,
            service_id = %service_id,
            event_type = %payload.event_type,
            "Handling generic webhook"
        );

        let as_id = format!("generic_webhook_{}", service_id);

        let service = self
            .storage
            .get_by_id(&as_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get service", e))?
            .ok_or_else(|| ApiError::not_found("Service not found"))?;

        let mut signed_payload = serde_json::to_value(&payload)
            .map_err(|e| ApiError::internal_with_cause("Failed to serialize webhook payload", e))?;
        if let Some(object) = signed_payload.as_object_mut() {
            object.remove("signature");
        }
        self.verify_webhook_auth(&service, &auth, &signed_payload)?;

        let event_id = format!("${}:{}", uuid::Uuid::new_v4(), self.server_name);
        let room_id = payload
            .data
            .get("room_id")
            .and_then(|r| r.as_str())
            .map_or_else(|| format!("!webhook_{}:{}", service_id, self.server_name), |s| s.to_string());

        self.storage
            .add_event(
                &event_id,
                &as_id,
                &room_id,
                &payload.event_type,
                &format!("@webhook_{}:{}", service_id, self.server_name),
                payload.data.clone(),
                None,
            )
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to add event", e))?;

        self.update_health_status(&as_id, true, None).await;

        Ok(())
    }

    async fn update_health_status(&self, as_id: &str, success: bool, error: Option<String>) {
        let mut status = self.health_status.write().await;
        if let Some(health) = status.get_mut(as_id) {
            health.last_check_ts = current_timestamp_millis();
            if success {
                health.is_healthy = true;
                health.last_success_ts = Some(health.last_check_ts);
                health.consecutive_failures = 0;
                health.last_error = None;
            } else {
                health.consecutive_failures += 1;
                health.last_error = error;
                if health.consecutive_failures >= 3 {
                    health.is_healthy = false;
                }
            }
        }
    }

    /// See [`get_service_health`].
    #[instrument(skip(self))]
    pub async fn get_service_health(&self, service_id: &str) -> Option<ServiceHealthStatus> {
        let status = self.health_status.read().await;
        status.get(service_id).cloned()
    }

    /// See [`get_all_health_status`].
    #[instrument(skip(self))]
    pub async fn get_all_health_status(&self) -> Vec<ServiceHealthStatus> {
        let status = self.health_status.read().await;
        status.values().cloned().collect()
    }

    /// See [`check_service_health`].
    #[instrument(skip(self), fields(request_id = %request_id))]
    pub async fn check_service_health(&self, request_id: &str, as_id: &str) -> Result<bool, ApiError> {
        let service = self
            .storage
            .get_by_id(as_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get service", e))?
            .ok_or_else(|| ApiError::not_found("Service not found"))?;

        let Some(base_url) = service.url.as_deref() else {
            // No webhook configured ⇒ nothing to probe; treat as healthy.
            return Ok(true);
        };

        let health_url = format!("{}/health", base_url);

        let client = match ssrf_pinned_client(&health_url, Duration::from_secs(10)).await {
            Ok(client) => client,
            Err(e) => {
                let error = format!("Health check refused: {e}");
                self.update_health_status(as_id, false, Some(error)).await;
                return Ok(false);
            }
        };

        match client.get(&health_url).send().await {
            Ok(resp) if resp.status().is_success() => {
                self.update_health_status(as_id, true, None).await;
                Ok(true)
            }
            Ok(resp) => {
                let error = format!("Health check failed: HTTP {}", resp.status());
                self.update_health_status(as_id, false, Some(error.clone())).await;
                Ok(false)
            }
            Err(e) => {
                let error = format!("Health check failed: {}", e);
                self.update_health_status(as_id, false, Some(error.clone())).await;
                Ok(false)
            }
        }
    }

    /// See [`unregister_external_service`].
    #[instrument(skip(self), fields(request_id = %request_id))]
    pub async fn unregister_external_service(&self, request_id: &str, service_id: &str) -> Result<(), ApiError> {
        info!(%request_id, service_id = %service_id, "Unregistering external service");

        self.storage
            .unregister(service_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to unregister service", e))?;

        self.health_status.write().await.remove(service_id);

        Ok(())
    }

    /// See [`update_external_service`].
    #[instrument(skip(self, request), fields(request_id = %request_id))]
    pub async fn update_external_service(
        &self,
        request_id: &str,
        as_id: &str,
        request: UpdateApplicationServiceRequest,
    ) -> Result<ApplicationService, ApiError> {
        let service = self
            .storage
            .update(as_id, &request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to update service", e))?
            .ok_or_else(|| ApiError::not_found("Service not found"))?;

        // B43: an explicit enable must start the scheduler failure countdown
        // from zero, otherwise the first failure re-disables the service.
        if request.is_enabled == Some(true) {
            crate::application_service::reset_scheduler_failure_counter(&self.storage, as_id).await;
        }

        Ok(service)
    }

    /// See [`list_external_services`].
    #[instrument(skip(self))]
    pub async fn list_external_services(
        &self,
        service_type: Option<ExternalServiceType>,
    ) -> Result<Vec<ApplicationService>, ApiError> {
        let services = self
            .storage
            .get_all_active()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get services", e))?;

        if let Some(stype) = service_type {
            let prefix = format!("{}_", stype);
            Ok(services.into_iter().filter(|s| s.as_id.starts_with(&prefix)).collect())
        } else {
            Ok(services)
        }
    }

    /// See [`send_to_external_service`].
    #[instrument(skip(self))]
    pub async fn send_to_external_service(&self, as_id: &str, event: serde_json::Value) -> Result<(), ApiError> {
        let service = self
            .storage
            .get_by_id(as_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get service", e))?
            .ok_or_else(|| ApiError::not_found("Service not found"))?;

        let Some(base_url) = service.url.as_deref() else {
            debug!(service_id = %as_id, url_configured = false, "Service has no URL configured, skipping send");
            return Ok(());
        };

        let client = ssrf_pinned_client(base_url, Duration::from_secs(30)).await?;

        let response = client
            .post(base_url)
            .header("Authorization", format!("Bearer {}", service.hs_token))
            .json(&event)
            .send()
            .await;

        match response {
            Ok(resp) if resp.status().is_success() => {
                self.update_health_status(as_id, true, None).await;
                Ok(())
            }
            Ok(resp) => {
                let error = format!("External service returned HTTP {}", resp.status());
                self.update_health_status(as_id, false, Some(error.clone())).await;
                Err(ApiError::internal(error))
            }
            Err(e) => {
                let error = format!("Failed to send to external service: {}", e);
                self.update_health_status(as_id, false, Some(error.clone())).await;
                Err(ApiError::internal(error))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_external_service_type_display() {
        assert_eq!(ExternalServiceType::GenericWebhook.to_string(), "generic_webhook");
    }

    #[test]
    fn test_webhook_payload_serialization() {
        let payload = WebhookPayload {
            event_type: "m.room.message".to_string(),
            timestamp: 1234567890,
            data: serde_json::json!({"body": "test"}),
            signature: Some("sig123".to_string()),
        };

        let json = serde_json::to_string(&payload).unwrap();
        let deserialized: WebhookPayload = serde_json::from_str(&json).unwrap();
        assert_eq!(payload.event_type, deserialized.event_type);
    }

    #[tokio::test]
    async fn test_verify_webhook_auth_accepts_direct_token_and_hmac_signature() {
        let integration = ExternalServiceIntegration::new(
            Arc::new(synapse_storage::application_service::ApplicationServiceStorage::new(&Arc::new(
                sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://localhost/test").expect("lazy pool"),
            ))),
            "example.com".to_string(),
        );
        let service = ApplicationService {
            id: 1,
            as_id: "generic_webhook_test".to_string(),
            url: None,
            as_token: "as-token".to_string(),
            hs_token: "hs-token".to_string(),
            sender_localpart: "@bot:example.com".to_string(),
            is_enabled: true,
            is_rate_limited: false,
            protocols: vec![],
            namespaces: serde_json::json!({}),
            created_ts: 0,
            updated_ts: None,
            description: None,
            api_key: Some("api-key".to_string()),
            config: serde_json::json!({
                "webhook_secret": "config-secret"
            }),
        };
        let payload = serde_json::json!({
            "event_type": "m.room.message",
            "timestamp": 1,
            "data": { "body": "hello" }
        });

        integration
            .verify_webhook_auth(
                &service,
                &WebhookAuthInput { token: Some("api-key".to_string()), signature: None },
                &payload,
            )
            .expect("api key should authenticate");

        let signature = format!(
            "sha256={}",
            URL_SAFE_NO_PAD
                .encode(synapse_common::crypto::hmac_sha256("config-secret", serde_json::to_vec(&payload).unwrap()))
        );

        integration
            .verify_webhook_auth(&service, &WebhookAuthInput { token: None, signature: Some(signature) }, &payload)
            .expect("hmac signature should authenticate");
    }

    #[test]
    fn test_service_health_status() {
        let status = ServiceHealthStatus {
            service_id: "test".to_string(),
            service_type: ExternalServiceType::GenericWebhook,
            is_healthy: true,
            last_check_ts: 1234567890,
            last_success_ts: Some(1234567890),
            last_error: None,
            consecutive_failures: 0,
        };

        assert!(status.is_healthy);
        assert_eq!(status.consecutive_failures, 0);
    }

    #[tokio::test]
    async fn test_ssrf_pinned_client_rejects_loopback_and_metadata() {
        // MED-11: health checks / event delivery must not reach internal ranges.
        for url in ["http://127.0.0.1:9000/hook", "http://169.254.169.254/latest/meta-data", "http://[::1]:9000/hook"] {
            let result = ssrf_pinned_client(url, Duration::from_secs(1)).await;
            assert!(result.is_err(), "{url} should have been rejected");
        }
    }
}
