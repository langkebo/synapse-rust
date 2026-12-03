use super::gateway::PushGateway;
use super::providers::{
    send_with_retry, ApnsProvider, FcmProvider, NotificationCounts, NotificationPayload as ProviderPayload, PushResult,
    WebPushProvider,
};
use futures::stream::{self, StreamExt};
use std::sync::{Arc, RwLock};
use std::time::Instant;
use synapse_common::error::ApiError;
use synapse_common::server_metrics::ServerMetrics;
use synapse_storage::push_notification::*;
use tracing::{error, info, warn};

/// The providers built from `push_config` by [`PushNotificationService::initialize_providers`].
///
/// Held behind a lock so an admin config update can hot-reload them without a
/// restart; [`PushNotificationService`] is shared as an `Arc` and cannot be
/// replaced in place.
#[derive(Clone, Default)]
struct PushProviders {
    fcm: Option<Arc<FcmProvider>>,
    apns: Option<Arc<ApnsProvider>>,
    webpush: Option<Arc<WebPushProvider>>,
}

/// The `PushNotificationService` struct.
#[derive(Clone)]
pub struct PushNotificationService {
    storage: Arc<synapse_storage::push_notification::PushNotificationStorage>,
    providers: Arc<RwLock<PushProviders>>,
    push_gateway: Option<Arc<PushGateway>>,
    /// Optional account_data storage for looking up `m.ignored_user_list`
    /// so that push notifications from ignored users are suppressed.
    account_data_storage: Option<Arc<dyn synapse_storage::account_data::AccountDataStoreApi>>,
    /// Optional notification store: when set, every push decision is also recorded as
    /// a `notifications` row so the client notification endpoints have a producer
    /// (D-68). `None` in tests that only exercise delivery.
    push_store: Option<Arc<dyn synapse_storage::push::PushStoreApi>>,
    /// Delivery counters (`push_notifications_total` / `push_notification_errors_total`).
    ///
    /// `None` in unit tests that build the service directly; the container wires
    /// the real handle so `/metrics` reports live push delivery.
    server_metrics: Option<Arc<ServerMetrics>>,
}

/// Treats an empty/whitespace-only config value as "not set".
///
/// `push_config` has no per-key nullability, and every provider constructor has a
/// "disabled" state for an empty credential — building a provider from a blank
/// value would silently succeed on every send instead of failing closed.
fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.trim().is_empty())
}

/// The `NotificationPayload` struct.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct NotificationPayload {
    /// The `title` field.
    pub title: String,
    /// The `body` field.
    pub body: String,
    /// The `icon` field.
    pub icon: Option<String>,
    /// The `badge` field.
    pub badge: Option<String>,
    /// The `sound` field.
    pub sound: Option<String>,
    /// The `tag` field.
    pub tag: Option<String>,
    /// The `data` field.
    pub data: serde_json::Value,
    /// The `event_id` field.
    pub event_id: Option<String>,
    /// The `room_id` field.
    pub room_id: Option<String>,
    /// The `room_name` field.
    pub room_name: Option<String>,
    /// The `sender` field.
    pub sender: Option<String>,
    /// The `counts` field.
    pub counts: Option<NotificationCounts>,
}

/// The `SendNotificationRequest` struct.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct SendNotificationRequest {
    /// The `user_id` field.
    pub user_id: String,
    /// The `device_id` field.
    pub device_id: Option<String>,
    /// The `event_id` field.
    pub event_id: Option<String>,
    /// The `room_id` field.
    pub room_id: Option<String>,
    /// The `notification_type` field.
    pub notification_type: Option<String>,
    /// The `title` field.
    pub title: String,
    /// The `body` field.
    pub body: String,
    /// The `data` field.
    pub data: Option<serde_json::Value>,
    /// The `priority` field.
    pub priority: Option<i32>,
}

impl PushNotificationService {
    /// See [`new`].
    pub fn new(storage: Arc<synapse_storage::push_notification::PushNotificationStorage>) -> Self {
        Self {
            storage,
            providers: Arc::new(RwLock::new(PushProviders::default())),
            push_gateway: None,
            account_data_storage: None,
            push_store: None,
            server_metrics: None,
        }
    }

    fn write_providers(&self) -> std::sync::RwLockWriteGuard<'_, PushProviders> {
        // A poisoned lock only means a previous writer panicked; the value itself is
        // still a valid `PushProviders`, so recover it rather than propagating.
        self.providers.write().unwrap_or_else(|error| error.into_inner())
    }

    fn read_providers(&self) -> std::sync::RwLockReadGuard<'_, PushProviders> {
        self.providers.read().unwrap_or_else(|error| error.into_inner())
    }

    /// See [`with_fcm_provider`].
    pub fn with_fcm_provider(self, provider: Arc<FcmProvider>) -> Self {
        self.write_providers().fcm = Some(provider);
        self
    }

    /// See [`with_apns_provider`].
    pub fn with_apns_provider(self, provider: Arc<ApnsProvider>) -> Self {
        self.write_providers().apns = Some(provider);
        self
    }

    /// See [`with_webpush_provider`].
    pub fn with_webpush_provider(self, provider: Arc<WebPushProvider>) -> Self {
        self.write_providers().webpush = Some(provider);
        self
    }

    /// See [`with_push_gateway`].
    pub fn with_push_gateway(mut self, gateway: Arc<PushGateway>) -> Self {
        self.push_gateway = Some(gateway);
        self
    }

    /// Attach the server metrics handle so push delivery is observable.
    ///
    /// Without this the `push_notifications_total` / `push_notification_errors_total`
    /// counters stay at zero forever: they would be registered and exported, yet no
    /// send path would ever increment them — a metric that silently lies to
    /// dashboards and alerts.
    pub fn with_server_metrics(mut self, server_metrics: Arc<ServerMetrics>) -> Self {
        self.server_metrics = Some(server_metrics);
        self
    }

    /// Enable `m.ignored_user_list` filtering for push rule evaluation.
    ///
    /// When set, push evaluation will look up the recipient's
    /// ignored user list and immediately return `notify: false` if the event
    /// sender is in that list (matching Synapse's behavior).
    pub fn with_account_data_storage(
        mut self,
        account_data_storage: Arc<dyn synapse_storage::account_data::AccountDataStoreApi>,
    ) -> Self {
        self.account_data_storage = Some(account_data_storage);
        self
    }

    /// Record every push decision into the notification store (D-68).
    ///
    /// The notification endpoints (`GET /_matrix/client/v3/notifications`,
    /// `GET /_matrix/client/v3/rooms/{room_id}/notifications`) read the
    /// `notifications` table; without a producer they are structurally empty. The
    /// container wires the real store, and the per-call record happens in
    /// [`send_notification`](Self::send_notification).
    pub fn with_push_store(mut self, push_store: Arc<dyn synapse_storage::push::PushStoreApi>) -> Self {
        self.push_store = Some(push_store);
        self
    }

    /// Rebuilds every provider from the current `push_config` rows.
    ///
    /// Takes `&self` on purpose: the service is shared as an `Arc`, and the admin
    /// config endpoint relies on this to apply changes without a restart.
    pub async fn initialize_providers(&self) -> Result<(), ApiError> {
        let mut providers = PushProviders::default();

        let fcm_enabled = self.storage.get_config_as_bool("fcm.enabled", false).await?;
        if fcm_enabled {
            // An empty value counts as "not configured": `FcmProvider` treats an empty
            // API key as disabled, and a `Some(disabled provider)` would silently
            // succeed on every send.
            if let Some(api_key) = non_empty(self.storage.get_config("fcm.api_key").await?) {
                providers.fcm = Some(Arc::new(FcmProvider::with_api_key(api_key)));
                info!(provider = %"fcm", provider_enabled = true, "Push provider initialized");
            }
        }

        let apns_enabled = self.storage.get_config_as_bool("apns.enabled", false).await?;
        if apns_enabled {
            if let Some(topic) = non_empty(self.storage.get_config("apns.topic").await?) {
                providers.apns = Some(Arc::new(ApnsProvider::with_topic(topic)));
                info!(provider = %"apns", provider_enabled = true, "Push provider initialized");
            }
        }

        let webpush_enabled = self.storage.get_config_as_bool("webpush.enabled", false).await?;
        if webpush_enabled {
            let public_key = non_empty(self.storage.get_config("webpush.vapid_public_key").await?);
            let private_key = non_empty(self.storage.get_config("webpush.vapid_private_key").await?);

            if let (Some(pk), Some(sk)) = (public_key, private_key) {
                providers.webpush = Some(Arc::new(WebPushProvider::with_vapid_keys(pk, sk)));
                info!(provider = %"webpush", provider_enabled = true, "Push provider initialized");
            }
        }

        *self.write_providers() = providers;
        Ok(())
    }

    /// Names of the push providers that [`initialize_providers`](Self::initialize_providers)
    /// successfully built, in a stable order.
    ///
    /// Surfaced by the admin push-config endpoints so an operator can see whether a
    /// configuration change actually produced a working provider; an empty result
    /// means every delivery is handled as "provider unavailable".
    pub fn initialized_providers(&self) -> Vec<&'static str> {
        let providers = self.read_providers();
        let mut names = Vec::new();
        if providers.fcm.is_some() {
            names.push("fcm");
        }
        if providers.apns.is_some() {
            names.push("apns");
        }
        if providers.webpush.is_some() {
            names.push("webpush");
        }
        names
    }

    /// See [`register_device`].
    pub async fn register_device(&self, request: RegisterDeviceRequest) -> Result<PushDevice, ApiError> {
        if !matches!(request.push_type.as_str(), "fcm" | "apns" | "webpush" | "upstream") {
            return Err(ApiError::bad_request("Invalid push type"));
        }

        self.storage.register_device(request).await
    }

    /// See [`unregister_device`].
    pub async fn unregister_device(&self, user_id: &str, device_id: &str) -> Result<(), ApiError> {
        self.storage.unregister_device(user_id, device_id).await
    }

    /// See [`get_user_devices`].
    pub async fn get_user_devices(&self, user_id: &str) -> Result<Vec<PushDevice>, ApiError> {
        self.storage.get_user_devices(user_id).await
    }

    /// See [`get_room_notifications`].
    pub async fn get_room_notifications(
        &self,
        user_id: &str,
        room_id: &str,
        limit: i64,
    ) -> Result<Vec<RoomNotification>, ApiError> {
        self.storage
            .get_room_notifications(user_id, room_id, limit)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room notifications", e))
    }

    /// See [`send_notification`].
    pub async fn send_notification(&self, request: SendNotificationRequest) -> Result<(), ApiError> {
        let devices = if let Some(device_id) = &request.device_id {
            let device = self.storage.get_device(&request.user_id, device_id).await?;
            match device {
                Some(d) => vec![d],
                None => return Err(ApiError::not_found("Device not found")),
            }
        } else {
            self.storage.get_user_devices(&request.user_id).await?
        };

        if devices.is_empty() {
            info!(
                user_id = %request.user_id,
                device_id = ?request.device_id,
                notification_type = ?request.notification_type,
                "No push devices registered for notification"
            );
            return Ok(());
        }

        let device_count = devices.len();
        let priority = request.priority.unwrap_or(5);
        let data = request.data.clone().unwrap_or(serde_json::json!({}));

        // P2: Build batch insertion requests instead of N individual INSERTs.
        let batch_requests: Vec<QueueNotificationRequest> = devices
            .iter()
            .map(|device| {
                let content = serde_json::json!({
                    "title": &request.title,
                    "body": &request.body,
                    "data": &data,
                    "push_type": &device.push_type,
                    "push_token": &device.push_token,
                });
                QueueNotificationRequest {
                    user_id: request.user_id.clone(),
                    device_id: device.device_id.clone(),
                    event_id: request.event_id.clone(),
                    room_id: request.room_id.clone(),
                    notification_type: request.notification_type.clone(),
                    content,
                    priority,
                }
            })
            .collect();

        self.storage.queue_notifications_batch(&batch_requests).await?;

        // D-68: record the notification **after** the queue write succeeded — a failed
        // queue write must not leave an inbox entry for a push that never happened.
        // Errors propagate (no swallowed failure): the caller sees a 5xx instead of a
        // silently missing notification.
        if let Some(push_store) = &self.push_store {
            push_store
                .record_notification(
                    &request.user_id,
                    request.event_id.as_deref(),
                    request.room_id.as_deref(),
                    request.notification_type.as_deref().unwrap_or("message"),
                    synapse_common::current_timestamp_millis(),
                )
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to record notification", e))?;
        }

        info!(
            user_id = %request.user_id,
            device_id = ?request.device_id,
            notification_type = ?request.notification_type,
            priority,
            device_count,
            "Queued push notifications"
        );
        Ok(())
    }

    /// See [`process_pending_notifications`].
    pub async fn process_pending_notifications(&self, batch_size: i32) -> Result<u64, ApiError> {
        let notifications = self.storage.get_pending_notifications(batch_size).await?;

        // P2: Process notifications concurrently with bounded parallelism
        // (max 8 concurrent provider calls). Each send_to_provider call is an
        // independent outbound HTTP request — no ordering dependency between
        // different user/device pairs.
        const MAX_CONCURRENT_SENDS: usize = 8;

        let results: Vec<(PushNotificationQueue, Result<(), ApiError>)> = stream::iter(notifications.into_iter())
            .map(|notification| async {
                let result = self.send_to_provider(&notification).await;
                (notification, result)
            })
            .buffer_unordered(MAX_CONCURRENT_SENDS)
            .collect()
            .await;

        let mut processed = 0u64;
        for (notification, result) in results {
            // `push_notifications_total` / `push_notification_errors_total` are
            // incremented here, at the single point where the delivery outcome is
            // decided: every `send_to_provider` error path (uninitialized provider,
            // gateway failure, device lookup failure) collapses into this `Err`
            // arm, so counting here cannot miss one — which counting inside
            // `send_to_provider` would, because several of its branches return early.
            if let Some(metrics) = &self.server_metrics {
                metrics.push_notifications_total.inc();
            }
            match result {
                Ok(_) => {
                    self.storage.mark_notification_sent(notification.id).await?;
                    processed += 1;
                }
                Err(e) => {
                    if let Some(metrics) = &self.server_metrics {
                        metrics.push_notification_errors_total.inc();
                    }
                    let should_retry = notification.attempts < notification.max_attempts - 1;
                    self.storage.mark_notification_failed(notification.id, &e.to_string(), should_retry).await?;
                }
            }
        }

        Ok(processed)
    }

    async fn send_to_provider(&self, notification: &PushNotificationQueue) -> Result<(), ApiError> {
        let start = Instant::now();

        let device = self
            .storage
            .get_device(&notification.user_id, &notification.device_id)
            .await?
            .ok_or_else(|| ApiError::not_found("Device not found"))?;

        let push_type = device.push_type.as_str();
        let push_token = device.push_token.clone();

        let content: NotificationPayload = serde_json::from_value(notification.content.clone())
            .map_err(|e| ApiError::bad_request(format!("Invalid notification content: {e}")))?;

        let provider_payload = ProviderPayload {
            title: content.title.clone(),
            body: content.body.clone(),
            icon: content.icon.clone(),
            badge: content.badge.clone(),
            sound: content.sound.clone(),
            tag: content.tag.clone(),
            data: content.data.clone(),
            event_id: content.event_id.clone(),
            room_id: content.room_id.clone(),
            room_name: content.room_name.clone(),
            sender: content.sender.clone(),
            counts: content
                .counts
                .as_ref()
                .map(|c| NotificationCounts { unread: c.unread, missed_calls: c.missed_calls }),
        };

        // Clone the provider handle out of the lock and release it before awaiting:
        // holding a `std` guard across an await would block the admin config endpoint.
        let (fcm, apns, webpush) = {
            let providers = self.read_providers();
            (providers.fcm.clone(), providers.apns.clone(), providers.webpush.clone())
        };

        let result = match push_type {
            "fcm" => match fcm {
                Some(provider) => send_with_retry(provider.as_ref(), &push_token, &provider_payload).await,
                None => self.provider_unavailable("fcm").await?,
            },
            "apns" => match apns {
                Some(provider) => send_with_retry(provider.as_ref(), &push_token, &provider_payload).await,
                None => self.provider_unavailable("apns").await?,
            },
            "webpush" => match webpush {
                Some(provider) => send_with_retry(provider.as_ref(), &push_token, &provider_payload).await,
                None => self.provider_unavailable("webpush").await?,
            },
            "upstream" => self.send_upstream(&push_token, &content).await?,
            _ => return Err(ApiError::bad_request("Invalid push type")),
        };

        let response_time_ms = start.elapsed().as_millis() as i32;
        let success = result.is_success;
        let error_message = result.error;
        let provider_response = result.provider_response;

        let log_request =
            CreateNotificationLogRequest::new(&notification.user_id, &notification.device_id, push_type, success)
                .event_id(notification.event_id.as_deref().unwrap_or(""))
                .room_id(notification.room_id.as_deref().unwrap_or(""))
                .notification_type(notification.notification_type.as_deref().unwrap_or(""))
                .response_time_ms(response_time_ms);

        let log_request = if !success {
            if let Some(error) = &error_message {
                log_request.error_message(error)
            } else {
                log_request
            }
        } else {
            log_request
        };

        let log_request =
            if let Some(resp) = &provider_response { log_request.provider_response(resp) } else { log_request };

        // Bookkeeping after the provider call is best effort. It must NOT decide the
        // delivery outcome: `process_pending_notifications` turns an `Err` here into
        // `mark_notification_failed`, so a failing log/device write after a *successful*
        // send would retry an already-delivered push (duplicate notifications).
        if let Err(error) = self.storage.create_notification_log(&log_request).await {
            warn!(
                %error,
                user_id = %notification.user_id,
                device_id = %notification.device_id,
                push_type,
                "Failed to persist the push notification log; the delivery outcome is unaffected"
            );
        }

        if success {
            if let Err(error) =
                self.storage.update_device_last_used(&notification.user_id, &notification.device_id).await
            {
                warn!(%error, device_id = %notification.device_id, "Failed to update push device last_used_at");
            }
            Ok(())
        } else {
            if let Some(error) = &error_message {
                if let Err(record_error) =
                    self.storage.record_device_error(&notification.user_id, &notification.device_id, error).await
                {
                    warn!(%record_error, device_id = %notification.device_id, "Failed to record the push device error");
                }
            }
            Err(ApiError::internal(error_message.unwrap_or_else(|| "Push failed".to_string())))
        }
    }

    /// Handles a notification whose provider was never initialized.
    ///
    /// `initialize_providers` leaves a provider `None` in two situations:
    ///   1. the push type is disabled in `push_config` — there is nothing to send
    ///      and retrying forever would be pointless, so the notification is skipped;
    ///   2. the push type is enabled but its credentials/config are missing, or the
    ///      startup config read failed — this is a misconfiguration, and reporting it
    ///      as a successful delivery (the previous "fallback" behaviour) silently
    ///      dropped every push. Fail closed instead, so the failure lands in the
    ///      notification log and the queue's retry/backoff path.
    async fn provider_unavailable(&self, push_type: &str) -> Result<PushResult, ApiError> {
        let enabled = self.storage.get_config_as_bool(&format!("{push_type}.enabled"), false).await?;

        if !enabled {
            info!(provider = %push_type, provider_enabled = false, "Push provider disabled, skipping notification");
            return Ok(PushResult::success());
        }

        Err(ApiError::internal_with_cause(
            "Push provider is not initialized",
            std::io::Error::other(format!(
                "{push_type}.enabled is true but the provider failed to start; \
                 check the push_config credentials and the startup logs"
            )),
        ))
    }

    async fn send_upstream(&self, _target: &str, payload: &NotificationPayload) -> Result<PushResult, ApiError> {
        info!(
            provider = %"upstream",
            event_id = ?payload.event_id,
            room_id = ?payload.room_id,
            title_present = !payload.title.is_empty(),
            "Sending upstream push notification"
        );

        // If push_gateway is configured, use it to send real HTTP notification
        if let Some(gateway) = &self.push_gateway {
            // Build PushNotification from NotificationPayload
            let gateway_notification = super::gateway::PushNotification {
                notification: super::gateway::NotificationContent {
                    event_id: payload.event_id.clone().unwrap_or_default(),
                    room_id: payload.room_id.clone().unwrap_or_default(),
                    event_type: payload
                        .data
                        .get("type")
                        .and_then(|v| v.as_str())
                        .unwrap_or("m.room.message")
                        .to_string(),
                    sender: payload.sender.clone().unwrap_or_default(),
                    room_name: payload.room_name.clone(),
                    room_alias: None,
                    user_is_target: None,
                    counts: super::gateway::NotificationCounts {
                        missed_calls: payload.counts.as_ref().map_or(0, |c| c.missed_calls),
                        unread: payload.counts.as_ref().map(|c| c.unread),
                    },
                    devices: None,
                },
                devices: None,
            };

            // Send via push gateway with SSRF protection (URL validation inside send_notification)
            match gateway.send_notification(_target, &gateway_notification).await {
                Ok(response) => {
                    info!(rejected = response.rejected.len(), "Push gateway delivery completed");
                    Ok(PushResult::success())
                }
                Err(e) => {
                    error!(error = %e, "Push gateway delivery failed");
                    Err(ApiError::internal_with_cause("Push gateway error", e))
                }
            }
        } else {
            Err(ApiError::internal("upstream push provider is not initialized; configure push_gateway_url"))
        }
    }

    /// See [`cleanup_old_logs`].
    pub async fn cleanup_old_logs(&self, days: i32) -> Result<u64, ApiError> {
        self.storage.cleanup_old_logs(days).await
    }

    /// See [`list_config`].
    pub async fn list_config(&self) -> Result<Vec<PushConfigEntry>, ApiError> {
        self.storage.list_config().await
    }

    /// See [`set_config`].
    pub async fn set_config(&self, config_key: &str, config_value: &str) -> Result<PushConfigEntry, ApiError> {
        self.storage.set_config(config_key, config_value).await
    }

    /// See [`delete_config`].
    pub async fn delete_config(&self, config_key: &str) -> Result<bool, ApiError> {
        self.storage.delete_config(config_key).await
    }
}

/// The `push_config` keys that [`PushNotificationService::initialize_providers`] reads.
///
/// This is the single source of truth for the admin config endpoint's allowlist:
/// accepting a key nothing consumes would turn `push_config` into a graveyard of
/// settings that appear applied but are not.
pub const SUPPORTED_PUSH_CONFIG_KEYS: &[&str] = &[
    "fcm.enabled",
    "fcm.api_key",
    "apns.enabled",
    "apns.topic",
    "webpush.enabled",
    "webpush.vapid_public_key",
    "webpush.vapid_private_key",
];

/// The subset of [`SUPPORTED_PUSH_CONFIG_KEYS`] whose value is a credential and
/// must be masked when read back through the admin API.
pub const SECRET_PUSH_CONFIG_KEYS: &[&str] = &["fcm.api_key", "webpush.vapid_private_key"];

#[cfg(test)]
mod db_tests;
