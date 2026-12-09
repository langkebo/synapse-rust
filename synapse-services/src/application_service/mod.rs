use reqwest::Client;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use synapse_common::ApiError;
use synapse_storage::application_service::*;
pub use synapse_storage::application_service::{ApplicationService, UpdateApplicationServiceRequest};
pub use synapse_storage::application_service::{
    ApplicationServiceState, ApplicationServiceUser, RegisterApplicationServiceRequest,
};
use tokio::fs;
use tracing::{info, instrument, warn};

/// The `scheduler` module.
pub mod scheduler;
pub use scheduler::ApplicationServiceScheduler;

mod models;
/// MSC4512 application service proxying (config decoding, prefix matching,
/// target resolution).
pub mod proxy;
#[cfg(test)]
mod tests;
mod transaction;

pub use models::NamespacesInfo;
pub use proxy::{AppServiceProxyConfig, AppServiceProxyTarget, ProxyScheme};

/// Clear the scheduler's persisted consecutive-failure counter on an explicit
/// admin enable (B43).
///
/// Without this the counter outlives the disable decision: the first delivery
/// failure after a re-enable reaches the old threshold again and immediately
/// disables the service (a restart resumes the stale count too). Both enable
/// paths — [`ApplicationServiceManager::update`] and the external service
/// update — write the same shared row, so both must call this.
pub(crate) async fn reset_scheduler_failure_counter(
    storage: &synapse_storage::application_service::ApplicationServiceStorage,
    as_id: &str,
) {
    if let Err(error) = storage.set_state(as_id, scheduler::SCHEDULER_STATE_CONSECUTIVE_FAILURES, "0").await {
        warn!(%error, as_id, "Failed to clear scheduler failure counter on re-enable");
    }
}

/// The `ApplicationServiceManager` struct.
pub struct ApplicationServiceManager {
    storage: Arc<synapse_storage::application_service::ApplicationServiceStorage>,
    event_reader: Arc<dyn synapse_storage::event::EventReader>,
    http_client: Client,
    server_name: String,
    /// Room storage seam used for MSC2409 ephemeral (receipt) delivery. Optional
    /// so that call sites that never deliver receipts (notably most unit tests)
    /// keep working with [`ApplicationServiceManager::new`] unchanged; production
    /// wiring injects it via [`ApplicationServiceManager::with_room_store`].
    room_store: Option<Arc<dyn synapse_storage::room::RoomStoreApi>>,
    /// Short-TTL cache of the registered MSC4512 proxy routes, so that the
    /// request fallback does not re-read the application service table for
    /// every unmatched request.
    proxy_route_cache: proxy::ProxyRouteCache,
}

/// Pick the first service whose `as_token` constant-time matches `as_token`.
///
/// Scans the whole slice (no early `break`) so lookup time does not depend on
/// which service matched. MED-29.
fn select_service_by_token(
    services: Vec<synapse_storage::application_service::ApplicationService>,
    as_token: &str,
) -> Option<synapse_storage::application_service::ApplicationService> {
    let mut matched = None;
    for service in services {
        let is_match = synapse_common::crypto::constant_time_eq(service.as_token.as_bytes(), as_token.as_bytes());
        if is_match && matched.is_none() {
            matched = Some(service);
        }
    }
    matched
}

impl ApplicationServiceManager {
    /// See [`new`].
    pub fn new(
        storage: Arc<synapse_storage::application_service::ApplicationServiceStorage>,
        event_reader: Arc<dyn synapse_storage::event::EventReader>,
        server_name: String,
    ) -> Self {
        let http_client = Client::builder()
            .timeout(Duration::from_secs(15))
            .connect_timeout(Duration::from_secs(5))
            .pool_idle_timeout(Duration::from_secs(60))
            .build()
            .unwrap_or_else(|e| {
                tracing::warn!(
                    error = %e,
                    timeout_secs = 15_u64,
                    connect_timeout_secs = 5_u64,
                    pool_idle_timeout_secs = 60_u64,
                    "Failed to build HTTP client with custom config, using default"
                );
                // F-1: 回退共享默认 client（带超时），不再退化为无超时 Client::new()
                synapse_common::http_client::default_client()
            });

        Self {
            storage,
            event_reader,
            http_client,
            server_name,
            room_store: None,
            proxy_route_cache: std::sync::Mutex::new(None),
        }
    }

    /// Inject the room storage seam used for MSC2409 ephemeral (receipt)
    /// delivery. Without it, receipt delivery is skipped (see
    /// [`ApplicationServiceManager::deliver_pending_receipts`]).
    #[must_use]
    pub fn with_room_store(mut self, room_store: Arc<dyn synapse_storage::room::RoomStoreApi>) -> Self {
        self.room_store = Some(room_store);
        self
    }

    /// See [`load_from_config_files`].
    #[instrument(skip(self, config_files))]
    pub async fn load_from_config_files(&self, config_files: &[String]) -> Result<Vec<ApplicationService>, ApiError> {
        let mut imported_services = Vec::with_capacity(config_files.len());

        for config_file in config_files {
            let config_path = Path::new(config_file);
            let service = self.load_from_config_file(config_path).await?;
            imported_services.push(service);
        }

        Ok(imported_services)
    }

    /// See [`load_from_config_file`].
    #[instrument(skip(self))]
    pub async fn load_from_config_file(&self, config_path: &Path) -> Result<ApplicationService, ApiError> {
        let config_display = config_path.display().to_string();
        let raw_config = fs::read_to_string(config_path)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to read application service config", e))?;
        let request = self.parse_config_file_contents(&raw_config, &config_display)?;
        self.validate_namespace_exclusivity(&request.as_id, request.namespaces.as_ref()).await?;
        let service = self
            .storage
            .upsert_registration(request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to import application service config", e))?;

        info!(config_path = %config_display, as_id = %service.as_id, "Application service config imported");
        Ok(service)
    }

    /// See [`register`].
    #[instrument(skip(self, request))]
    pub async fn register(&self, request: RegisterApplicationServiceRequest) -> Result<ApplicationService, ApiError> {
        info!(as_id = %request.as_id, "Registering application service");

        if let Some(existing) = self
            .storage
            .get_by_id(&request.as_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check existing service", e))?
        {
            return Err(ApiError::bad_request(format!("Application service '{}' already exists", existing.as_id)));
        }

        self.validate_namespace_exclusivity(&request.as_id, request.namespaces.as_ref()).await?;

        let service = self
            .storage
            .register(request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to register application service", e))?;

        info!(as_id = %service.as_id, sender = %service.sender_localpart, "Application service registered successfully");
        Ok(service)
    }

    /// See [`get`].
    #[instrument(skip(self))]
    pub async fn get(&self, as_id: &str) -> Result<Option<ApplicationService>, ApiError> {
        self.storage
            .get_by_id(as_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get application service", e))
    }

    /// See [`get_by_token`].
    #[instrument(skip(self))]
    pub async fn get_by_token(&self, as_token: &str) -> Result<Option<ApplicationService>, ApiError> {
        let service = self
            .storage
            .get_by_token(as_token)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get application service by token", e))?;

        if let Some(ref svc) = service {
            let _unused = self.storage.update_last_seen(&svc.as_id).await.map_err(|e| {
                warn!(%e, as_id = svc.as_id, "Failed to update last seen");
            });
        }

        Ok(service)
    }

    /// See [`get_all_active`].
    #[instrument(skip(self))]
    pub async fn get_all_active(&self) -> Result<Vec<ApplicationService>, ApiError> {
        self.storage
            .get_all_active()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get active services", e))
    }

    /// See [`update`].
    #[instrument(skip(self))]
    pub async fn update(
        &self,
        as_id: &str,
        request: UpdateApplicationServiceRequest,
    ) -> Result<ApplicationService, ApiError> {
        info!(as_id = %as_id, "Updating application service");

        let service = self
            .storage
            .update(as_id, &request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to update application service", e))?
            .ok_or_else(|| ApiError::not_found("Application service not found"))?;

        info!(as_id = %as_id, "Application service updated successfully");
        if request.is_enabled == Some(true) {
            reset_scheduler_failure_counter(&self.storage, as_id).await;
        }
        Ok(service)
    }

    /// See [`unregister`].
    #[instrument(skip(self))]
    pub async fn unregister(&self, as_id: &str) -> Result<(), ApiError> {
        info!(as_id = %as_id, "Unregistering application service");

        self.storage
            .unregister(as_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to unregister application service", e))?;

        info!(as_id = %as_id, "Application service unregistered successfully");
        Ok(())
    }

    /// See [`validate_token`].
    #[instrument(skip(self))]
    pub async fn validate_token(&self, as_token: &str) -> Result<ApplicationService, ApiError> {
        // The caller already extracted an `as_token` from the Authorization header, so a
        // miss here means "presented but unknown", not "absent". Application Service API
        // (§Authentication) and `docs/sdk/appservices.md` both require M_UNKNOWN_TOKEN.
        //
        // MED-29: compare tokens in constant time instead of relying on a plaintext
        // equality. We load the (small) set of enabled services and scan all of them
        // without early exit, so a valid token's position cannot be inferred from timing.
        let services = self.get_all_active().await?;
        select_service_by_token(services, as_token)
            .ok_or_else(|| ApiError::unknown_token("Invalid application service token"))
    }

    /// See [`set_state`].
    #[instrument(skip(self))]
    pub async fn set_state(
        &self,
        as_id: &str,
        state_key: &str,
        state_value: &str,
    ) -> Result<ApplicationServiceState, ApiError> {
        self.storage
            .set_state(as_id, state_key, state_value)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to set state", e))
    }

    /// Atomically increment an integer-valued scheduler counter (B49).
    pub async fn increment_state_counter(&self, as_id: &str, state_key: &str) -> Result<i64, ApiError> {
        self.storage
            .increment_state_counter(as_id, state_key)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to increment state counter", e))
    }

    /// See [`get_state`].
    #[instrument(skip(self))]
    pub async fn get_state(&self, as_id: &str, state_key: &str) -> Result<Option<ApplicationServiceState>, ApiError> {
        self.storage
            .get_state(as_id, state_key)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get state", e))
    }

    /// See [`get_all_states`].
    #[instrument(skip(self))]
    pub async fn get_all_states(&self, as_id: &str) -> Result<Vec<ApplicationServiceState>, ApiError> {
        self.storage.get_all_states(as_id).await.map_err(|e| ApiError::internal_with_cause("Failed to get states", e))
    }

    /// See [`push_event`].
    #[instrument(skip(self, content))]
    pub async fn push_event(
        &self,
        as_id: &str,
        room_id: &str,
        event_type: &str,
        sender: &str,
        content: serde_json::Value,
        state_key: Option<&str>,
    ) -> Result<ApplicationServiceEvent, ApiError> {
        let service = self
            .storage
            .get_by_id(as_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get application service", e))?
            .ok_or_else(|| ApiError::not_found("Application service not found"))?;

        if !self.service_matches_event(&service, room_id, sender, state_key) {
            return Err(ApiError::forbidden(
                "Explicitly pushed events must target a room, sender, or state_key owned by the application service",
            ));
        }

        let event_id = format!("${}:{}", uuid::Uuid::new_v4(), self.server_name);

        let event = self
            .storage
            .add_event(&event_id, as_id, room_id, event_type, sender, content, state_key)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to add event", e))?;

        info!(as_id = %as_id, event_id = %event_id, room_id = %room_id, event_type = %event_type, "Event pushed to application service");
        Ok(event)
    }

    /// See [`enqueue_matching_event`].
    #[instrument(skip(self, content))]
    pub async fn enqueue_matching_event(
        &self,
        source_event_id: &str,
        room_id: &str,
        event_type: &str,
        sender: &str,
        content: &serde_json::Value,
        state_key: Option<&str>,
    ) -> Result<usize, ApiError> {
        let services = self.get_all_active().await?;
        let mut enqueued = 0_usize;

        for service in services {
            // Upstream 20273: an appservice registered with `url: null` has no
            // endpoint to push to, so queueing for it is pure waste — and when
            // no *other* service matched, the old code made the server walk its
            // entire event history for nothing. Checked before the regex-heavy
            // `service_matches_event`.
            if service.url.is_none() {
                continue;
            }

            if !self.service_matches_event(&service, room_id, sender, state_key) {
                continue;
            }

            let queue_event_id = format!("{source_event_id}::{}", service.as_id);
            self.storage
                .add_event(&queue_event_id, &service.as_id, room_id, event_type, sender, content.clone(), state_key)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to enqueue application service event", e))?;
            enqueued += 1;
        }

        Ok(enqueued)
    }

    /// See [`get_pending_events`].
    #[instrument(skip(self))]
    pub async fn get_pending_events(&self, as_id: &str, limit: i64) -> Result<Vec<ApplicationServiceEvent>, ApiError> {
        self.storage
            .get_pending_events(as_id, limit)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get pending events", e))
    }

    /// See [`get_pending_events_after`].
    #[instrument(skip(self))]
    pub async fn get_pending_events_after(
        &self,
        as_id: &str,
        after: Option<(i64, i64)>,
        limit: i64,
    ) -> Result<Vec<ApplicationServiceEvent>, ApiError> {
        self.storage
            .get_pending_events_after(as_id, after, limit)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get pending events", e))
    }

    /// See [`count_pending_events`].
    #[instrument(skip(self))]
    pub async fn count_pending_events(&self, as_id: &str) -> Result<i64, ApiError> {
        self.storage
            .count_pending_events(as_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to count pending events", e))
    }

    /// See [`count_pending_transactions`].
    #[instrument(skip(self))]
    pub async fn count_pending_transactions(&self, as_id: &str) -> Result<i64, ApiError> {
        self.storage
            .count_pending_transactions(as_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to count pending transactions", e))
    }

    /// See [`query_user`].
    #[instrument(skip(self))]
    pub async fn query_user(&self, user_id: &str) -> Result<Option<String>, ApiError> {
        self.storage
            .is_user_in_namespace(user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to query user namespace", e))
    }

    /// Login gate for `m.login.application_service`.
    ///
    /// The target must be a **local** user id and fall inside one of the
    /// service's *exclusive* `users` namespaces — an application service may
    /// only impersonate users it owns (MSC4190 / long-standing AS login).
    pub fn can_login_as(&self, service: &ApplicationService, user_id: &str) -> bool {
        Self::is_local_user_id(user_id, &self.server_name)
            && Self::namespace_matches(&service.namespaces, "users", user_id, true)
    }

    /// Registration gate for `POST /register` (MSC4190).
    ///
    /// 与 [`Self::can_login_as`] 的区别：**注册只要求落在服务的任一 `users` 命名空间**
    /// （上游 `is_interested_in_user` 的口径），只有登录/冒充才要求 `exclusive`。
    /// 两者不能混用 —— 拿 `exclusive` 当注册门会把"共享命名空间的 AS"挡在门外，
    /// 那是配置允许、上游也允许的形态。
    pub fn is_interested_in_user(&self, service: &ApplicationService, user_id: &str) -> bool {
        Self::is_local_user_id(user_id, &self.server_name)
            && Self::namespace_matches(&service.namespaces, "users", user_id, false)
    }

    /// See [`query_room_alias`].
    #[instrument(skip(self))]
    pub async fn query_room_alias(&self, alias: &str) -> Result<Option<String>, ApiError> {
        self.storage
            .is_room_alias_in_namespace(alias)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to query room alias namespace", e))
    }

    /// See [`query_room_id`].
    #[instrument(skip(self))]
    pub async fn query_room_id(&self, room_id: &str) -> Result<Option<String>, ApiError> {
        self.storage
            .is_room_id_in_namespace(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to query room namespace", e))
    }

    /// See [`register_virtual_user`].
    #[instrument(skip(self))]
    pub async fn register_virtual_user(
        &self,
        as_id: &str,
        user_id: &str,
        displayname: Option<&str>,
        avatar_url: Option<&str>,
    ) -> Result<ApplicationServiceUser, ApiError> {
        info!(as_id = %as_id, user_id = %user_id, "Registering virtual user");

        let service = self
            .storage
            .get_by_id(as_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get application service", e))?
            .ok_or_else(|| ApiError::not_found("Application service not found"))?;

        if !Self::is_local_user_id(user_id, &self.server_name) {
            return Err(ApiError::bad_request(format!(
                "Virtual user '{}' must belong to the local server '{}'",
                user_id, self.server_name
            )));
        }

        if !Self::namespace_matches(&service.namespaces, "users", user_id, true) {
            return Err(ApiError::forbidden(
                "Virtual user must match an exclusive user namespace owned by the application service",
            ));
        }

        let user = self
            .storage
            .register_virtual_user(as_id, user_id, displayname, avatar_url)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to register virtual user", e))?;

        info!(as_id = %as_id, user_id = %user_id, "Virtual user registered successfully");
        Ok(user)
    }

    /// See [`get_virtual_users`].
    #[instrument(skip(self))]
    pub async fn get_virtual_users(&self, as_id: &str) -> Result<Vec<ApplicationServiceUser>, ApiError> {
        self.storage
            .get_virtual_users(as_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get virtual users", e))
    }

    /// See [`get_namespaces`].
    #[instrument(skip(self))]
    pub async fn get_namespaces(&self, as_id: &str) -> Result<NamespacesInfo, ApiError> {
        let users = self
            .storage
            .get_user_namespaces(as_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get user namespaces", e))?;
        let aliases = self
            .storage
            .get_room_alias_namespaces(as_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room alias namespaces", e))?;
        let rooms = self
            .storage
            .get_room_namespaces(as_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room namespaces", e))?;

        Ok(NamespacesInfo { users, aliases, rooms })
    }

    /// See [`get_statistics`].
    #[instrument(skip(self))]
    pub async fn get_statistics(&self) -> Result<Vec<serde_json::Value>, ApiError> {
        let statistics = self
            .storage
            .get_statistics()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get statistics", e))?;
        let mut enriched = Vec::with_capacity(statistics.len());

        for mut entry in statistics {
            let as_id = entry
                .get("as_id")
                .and_then(|value| value.as_str())
                .ok_or_else(|| ApiError::internal("Application service statistics entry missing as_id"))?;
            let states = self
                .storage
                .get_all_states(as_id)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to get scheduler states", e))?;

            if let Some(object) = entry.as_object_mut() {
                object.insert("scheduler".to_string(), Self::scheduler_statistics_from_states(&states));
            }

            enriched.push(entry);
        }

        Ok(enriched)
    }

    /// See [`ping`].
    pub async fn ping(&self, as_id: &str) -> Result<bool, ApiError> {
        let service = self
            .storage
            .get_by_id(as_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get service", e))?
            .ok_or_else(|| ApiError::not_found("Application service not found"))?;

        // Upstream 20273: an appservice registered with `url: null` has no push
        // endpoint, so there is nothing to ping. Fail soft ("not alive") instead
        // of inventing a target host.
        let Some(base_url) = service.url.as_deref() else {
            warn!(as_id, "Application service has no url; skipping ping");
            return Ok(false);
        };

        let url = format!("{}/_matrix/app/v1/ping", base_url);

        let response = self
            .http_client
            .post(&url)
            .header("Authorization", format!("Bearer {}", service.hs_token))
            .json(&json!({}))
            .send()
            .await;

        match response {
            Ok(resp) if resp.status().is_success() => {
                let _unused = self
                    .storage
                    .update_last_seen(as_id)
                    .await
                    .map_err(|e| warn!(%e, as_id, "Failed to update last seen"));
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Aggregate protocols from a list of application services into a Matrix
    /// spec-compliant protocol map.
    ///
    /// Returns a JSON object mapping protocol ID to a Protocol object with
    /// `instances`, `user_fields`, and `location_fields`.
    /// Each protocol is deduplicated — if multiple AS declare the same protocol,
    /// it appears only once.
    pub fn aggregate_protocols(services: &[ApplicationService]) -> serde_json::Value {
        use serde_json::json;
        use std::collections::BTreeSet;

        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut map = serde_json::Map::new();

        for service in services {
            for protocol in &service.protocols {
                if seen.insert(protocol.clone()) {
                    map.insert(
                        protocol.clone(),
                        json!({
                            "instances": [],
                            "user_fields": [],
                            "location_fields": []
                        }),
                    );
                }
            }
        }

        serde_json::Value::Object(map)
    }
}
