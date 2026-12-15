#[cfg(feature = "beacons")]
use crate::beacon_service::BeaconService;
use std::sync::Arc;
use std::time::Instant;
use synapse_common::config::RetentionConfig;
use synapse_common::current_timestamp_millis;
use synapse_common::metrics::{Counter, Gauge, Histogram, MetricsCollector};
use synapse_common::ApiError;

use futures::StreamExt;
use synapse_storage::retention::*;
pub use synapse_storage::retention::{CreateRoomRetentionPolicyRequest, UpdateServerRetentionPolicyRequest};
use tokio::sync::RwLock;
use tracing::{error, info, instrument, warn};

/// Aggregate outcome of one [`RetentionService::run_scheduled_cleanups`] pass
/// (BUS-22): success/failure counts are reported per room instead of only
/// logging failures.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScheduledCleanupOutcome {
    /// Rooms whose cleanup completed (including rooms with nothing to delete).
    pub rooms_succeeded: usize,
    /// Rooms whose cleanup returned an error.
    pub rooms_failed: usize,
    /// Total events deleted across all successful rooms.
    pub events_deleted: usize,
}

/// Upper bound on concurrently running per-room delete transactions for a
/// scheduled cleanup pass.
const SCHEDULED_CLEANUP_CONCURRENCY: usize = 4;

/// The `DataLifecycleCleanupSummary` struct.
#[derive(Debug, Clone, Default)]
pub struct DataLifecycleCleanupSummary {
    /// The `started_ts` field.
    pub started_ts: i64,
    /// The `completed_ts` field.
    pub completed_ts: i64,
    /// The `duration_ms` field.
    pub duration_ms: i64,
    /// The `expired_events_deleted` field.
    pub expired_events_deleted: u64,
    /// The `expired_beacons_deleted` field.
    pub expired_beacons_deleted: u64,
    /// The `expired_uploads_deleted` field.
    pub expired_uploads_deleted: u64,
    /// The `expired_audit_events_deleted` field.
    pub expired_audit_events_deleted: u64,
    /// F4: `leave` membership tombstones deleted by this cycle.
    pub expired_membership_tombstones_deleted: u64,
    /// The `failed_tasks` field.
    pub failed_tasks: u64,
}

/// The `RetentionStatusSummary` struct.
#[derive(Debug, Clone)]
pub struct RetentionStatusSummary {
    /// The `rooms_with_custom_policy` field.
    pub rooms_with_custom_policy: i64,
    /// The `server_policy_enabled` field.
    pub server_policy_enabled: bool,
    /// The `last_run` field.
    pub last_run: Option<DataLifecycleCleanupSummary>,
}

#[derive(Clone)]
struct RetentionLifecycleMetrics {
    cycles_total: Counter,
    cycles_failed_total: Counter,
    events_deleted_total: Counter,
    beacons_deleted_total: Counter,
    uploads_deleted_total: Counter,
    audit_events_deleted_total: Counter,
    membership_tombstones_deleted_total: Counter,
    last_run_ts: Gauge,
    last_failure_ts: Gauge,
    last_duration_ms: Gauge,
    last_failed_tasks: Gauge,
    last_events_deleted: Gauge,
    last_beacons_deleted: Gauge,
    last_uploads_deleted: Gauge,
    last_audit_events_deleted: Gauge,
    last_membership_tombstones_deleted: Gauge,
    cycle_duration_ms: Histogram,
}

impl RetentionLifecycleMetrics {
    fn new(metrics: &Arc<MetricsCollector>) -> Self {
        Self {
            cycles_total: metrics.register_counter("retention_lifecycle_cycles_total".to_string()),
            cycles_failed_total: metrics.register_counter("retention_lifecycle_cycles_failed_total".to_string()),
            events_deleted_total: metrics.register_counter("retention_lifecycle_events_deleted_total".to_string()),
            beacons_deleted_total: metrics.register_counter("retention_lifecycle_beacons_deleted_total".to_string()),
            uploads_deleted_total: metrics.register_counter("retention_lifecycle_uploads_deleted_total".to_string()),
            audit_events_deleted_total: metrics
                .register_counter("retention_lifecycle_audit_events_deleted_total".to_string()),
            membership_tombstones_deleted_total: metrics
                .register_counter("retention_lifecycle_membership_tombstones_deleted_total".to_string()),
            last_run_ts: metrics.register_gauge("retention_lifecycle_last_run_ts".to_string()),
            last_failure_ts: metrics.register_gauge("retention_lifecycle_last_failure_ts".to_string()),
            last_duration_ms: metrics.register_gauge("retention_lifecycle_last_duration_ms".to_string()),
            last_failed_tasks: metrics.register_gauge("retention_lifecycle_last_failed_tasks".to_string()),
            last_events_deleted: metrics.register_gauge("retention_lifecycle_last_events_deleted".to_string()),
            last_beacons_deleted: metrics.register_gauge("retention_lifecycle_last_beacons_deleted".to_string()),
            last_uploads_deleted: metrics.register_gauge("retention_lifecycle_last_uploads_deleted".to_string()),
            last_audit_events_deleted: metrics
                .register_gauge("retention_lifecycle_last_audit_events_deleted".to_string()),
            last_membership_tombstones_deleted: metrics
                .register_gauge("retention_lifecycle_last_membership_tombstones_deleted".to_string()),
            cycle_duration_ms: metrics.register_histogram("retention_lifecycle_cycle_duration_ms".to_string()),
        }
    }

    fn observe_cycle(&self, summary: &DataLifecycleCleanupSummary) {
        self.cycles_total.inc();
        self.events_deleted_total.inc_by(summary.expired_events_deleted);
        self.beacons_deleted_total.inc_by(summary.expired_beacons_deleted);
        self.uploads_deleted_total.inc_by(summary.expired_uploads_deleted);
        self.audit_events_deleted_total.inc_by(summary.expired_audit_events_deleted);
        self.membership_tombstones_deleted_total.inc_by(summary.expired_membership_tombstones_deleted);
        self.last_run_ts.set(summary.completed_ts as f64);
        self.last_duration_ms.set(summary.duration_ms as f64);
        self.last_failed_tasks.set(summary.failed_tasks as f64);
        self.last_events_deleted.set(summary.expired_events_deleted as f64);
        self.last_beacons_deleted.set(summary.expired_beacons_deleted as f64);
        self.last_uploads_deleted.set(summary.expired_uploads_deleted as f64);
        self.last_audit_events_deleted.set(summary.expired_audit_events_deleted as f64);
        self.last_membership_tombstones_deleted.set(summary.expired_membership_tombstones_deleted as f64);
        self.cycle_duration_ms.observe(summary.duration_ms as f64);

        if summary.failed_tasks > 0 {
            self.cycles_failed_total.inc();
            self.last_failure_ts.set(summary.completed_ts as f64);
        }
    }
}

/// The `RetentionService` struct.
pub struct RetentionService {
    storage: Arc<synapse_storage::retention::RetentionStorage>,
    chunked_upload_storage: Arc<synapse_storage::media::chunked_upload::ChunkedUploadStorage>,
    audit_storage: Arc<dyn synapse_storage::audit::AuditEventStoreApi>,
    lifecycle_metrics: RetentionLifecycleMetrics,
    last_lifecycle_summary: Arc<RwLock<Option<DataLifecycleCleanupSummary>>>,
}

impl RetentionService {
    /// See [`new`].
    pub fn new(
        storage: Arc<synapse_storage::retention::RetentionStorage>,
        chunked_upload_storage: Arc<synapse_storage::media::chunked_upload::ChunkedUploadStorage>,
        metrics: &Arc<MetricsCollector>,
        audit_storage: Arc<dyn synapse_storage::audit::AuditEventStoreApi>,
    ) -> Self {
        Self {
            storage,
            chunked_upload_storage,
            audit_storage,
            lifecycle_metrics: RetentionLifecycleMetrics::new(metrics),
            last_lifecycle_summary: Arc::new(RwLock::new(None)),
        }
    }

    /// See [`get_room_policy`].
    #[instrument(skip(self))]
    pub async fn get_room_policy(&self, room_id: &str) -> Result<Option<RoomRetentionPolicy>, ApiError> {
        let policy = self
            .storage
            .get_room_policy(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room policy", e))?;

        Ok(policy)
    }

    /// See [`get_effective_policy`].
    #[instrument(skip(self))]
    pub async fn get_effective_policy(&self, room_id: &str) -> Result<EffectiveRetentionPolicy, ApiError> {
        let policy = self
            .storage
            .get_effective_policy(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get effective policy", e))?;

        Ok(policy)
    }

    /// See [`set_room_policy`].
    #[instrument(skip(self))]
    pub async fn set_room_policy(
        &self,
        request: CreateRoomRetentionPolicyRequest,
    ) -> Result<RoomRetentionPolicy, ApiError> {
        info!(
            room_id = %request.room_id,
            max_lifetime = ?request.max_lifetime,
            min_lifetime = ?request.min_lifetime,
            expire_on_clients = ?request.is_expire_on_clients,
            "Setting retention policy for room"
        );

        if let Some(max_lifetime) = request.max_lifetime {
            if max_lifetime < 0 {
                return Err(ApiError::bad_request("max_lifetime cannot be negative"));
            }
        }

        let policy = self
            .storage
            .create_room_policy(request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create room policy", e))?;

        Ok(policy)
    }

    /// See [`update_room_policy`].
    #[instrument(skip(self))]
    pub async fn update_room_policy(
        &self,
        room_id: &str,
        request: UpdateRoomRetentionPolicyRequest,
    ) -> Result<RoomRetentionPolicy, ApiError> {
        let policy = self
            .storage
            .update_room_policy(room_id, request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to update room policy", e))?;

        Ok(policy)
    }

    /// See [`delete_room_policy`].
    #[instrument(skip(self))]
    pub async fn delete_room_policy(&self, room_id: &str) -> Result<(), ApiError> {
        info!(room_id = %room_id, "Deleting retention policy for room");

        self.storage
            .delete_room_policy(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete room policy", e))?;

        Ok(())
    }

    /// See [`get_server_policy`].
    #[instrument(skip(self))]
    pub async fn get_server_policy(&self) -> Result<ServerRetentionPolicy, ApiError> {
        let policy = self
            .storage
            .get_server_policy()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get server policy", e))?;

        Ok(policy)
    }

    /// See [`get_server_policy_optional`].
    #[instrument(skip(self))]
    pub async fn get_server_policy_optional(&self) -> Result<Option<ServerRetentionPolicy>, ApiError> {
        let policy = self
            .storage
            .get_server_policy_optional()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get server policy", e))?;

        Ok(policy)
    }

    /// Resolve the effective retention policy for a room.
    ///
    /// Returns the room-level policy if one exists; otherwise falls back
    /// to the server-wide default policy, and finally to a hardcoded
    /// default with no max_lifetime.
    #[instrument(skip(self))]
    pub async fn resolve_effective_policy(&self, room_id: &str) -> Result<RoomRetentionPolicy, ApiError> {
        let room_policy = self.get_room_policy(room_id).await?;

        if let Some(policy) = room_policy {
            return Ok(policy);
        }

        let server_policy = self.get_server_policy_optional().await?;

        match server_policy {
            Some(sp) => Ok(RoomRetentionPolicy {
                room_id: room_id.to_string(),
                id: 0,
                max_lifetime: sp.max_lifetime,
                min_lifetime: sp.min_lifetime,
                is_expire_on_clients: sp.is_expire_on_clients,
                is_server_default: true,
                created_ts: sp.created_ts,
                updated_ts: sp.updated_ts,
            }),
            None => Ok(RoomRetentionPolicy {
                room_id: room_id.to_string(),
                id: 0,
                max_lifetime: None,
                min_lifetime: 0,
                is_expire_on_clients: false,
                is_server_default: true,
                created_ts: 0,
                updated_ts: 0,
            }),
        }
    }

    /// See [`update_server_policy`].
    #[instrument(skip(self))]
    pub async fn update_server_policy(
        &self,
        request: UpdateServerRetentionPolicyRequest,
    ) -> Result<ServerRetentionPolicy, ApiError> {
        info!(
            max_lifetime = ?request.max_lifetime,
            min_lifetime = ?request.min_lifetime,
            expire_on_clients = ?request.is_expire_on_clients,
            "Updating server retention policy"
        );

        let policy = self
            .storage
            .update_server_policy(request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to update server policy", e))?;

        Ok(policy)
    }

    /// See [`upsert_server_policy`].
    #[instrument(skip(self))]
    pub async fn upsert_server_policy(
        &self,
        request: UpdateServerRetentionPolicyRequest,
    ) -> Result<ServerRetentionPolicy, ApiError> {
        info!(
            max_lifetime = ?request.max_lifetime,
            min_lifetime = ?request.min_lifetime,
            expire_on_clients = ?request.is_expire_on_clients,
            "Upserting server retention policy"
        );

        let policy = self
            .storage
            .upsert_server_policy(request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to upsert server policy", e))?;

        Ok(policy)
    }

    /// See [`run_cleanup`].
    #[instrument(skip(self))]
    pub async fn run_cleanup(&self, room_id: &str) -> Result<RetentionCleanupLog, ApiError> {
        info!(room_id = %room_id, "Running retention cleanup for room");

        let policy = self
            .storage
            .get_effective_policy(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get policy", e))?;

        let max_lifetime =
            policy.max_lifetime.ok_or_else(|| ApiError::bad_request("No retention policy configured for this room"))?;
        let cutoff_ts = crate::event_archive_service::retention_cutoff_ts(current_timestamp_millis(), max_lifetime);
        let started_ts = current_timestamp_millis();

        match self.storage.delete_local_messages_before(room_id, cutoff_ts).await {
            Ok(deleted_count) => {
                info!(events_deleted = deleted_count, room_id = room_id, "Retention cleanup completed");

                Ok(RetentionCleanupLog {
                    id: 0,
                    room_id: room_id.to_string(),
                    events_deleted: deleted_count,
                    state_events_deleted: 0,
                    media_deleted: 0,
                    bytes_freed: 0,
                    started_ts,
                    completed_ts: Some(current_timestamp_millis()),
                    status: "completed".to_string(),
                    error_message: None,
                })
            }
            Err(e) => {
                let error_msg = format!("Failed to delete events: {e}");
                error!(room_id = room_id, error = %e, "Retention cleanup failed");
                Err(ApiError::internal(error_msg))
            }
        }
    }

    /// See [`get_rooms_with_policies`].
    #[instrument(skip(self))]
    pub async fn get_rooms_with_policies(&self) -> Result<Vec<RoomRetentionPolicy>, ApiError> {
        let policies = self
            .storage
            .get_rooms_with_policies()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get rooms with policies", e))?;

        Ok(policies)
    }

    /// See [`run_scheduled_cleanups`].
    pub async fn run_scheduled_cleanups(&self) -> Result<usize, ApiError> {
        Ok(self.run_scheduled_cleanups_detailed().await?.events_deleted)
    }

    /// Runs the scheduled per-room retention cleanups with bounded concurrency
    /// and returns per-room success/failure counts (BUS-22).
    ///
    /// Rooms are processed with at most [`SCHEDULED_CLEANUP_CONCURRENCY`] delete
    /// transactions in flight, instead of strictly serialising every room; a
    /// failing room no longer disappears into a `warn!` only — it is counted in
    /// [`ScheduledCleanupOutcome::rooms_failed`].
    pub async fn run_scheduled_cleanups_detailed(&self) -> Result<ScheduledCleanupOutcome, ApiError> {
        info!(cleanup_scope = %"scheduled", "Running scheduled retention cleanups");

        let policies = self
            .storage
            .get_rooms_with_policies()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get policies", e))?;

        info!(policy_count = policies.len(), "Loaded retention policies for scheduled cleanups");

        let targets: Vec<String> =
            policies.into_iter().filter(|policy| policy.max_lifetime.is_some()).map(|policy| policy.room_id).collect();

        let results: Vec<(String, Result<RetentionCleanupLog, ApiError>)> = futures::stream::iter(targets)
            .map(|room_id| async move {
                let result = self.run_cleanup(&room_id).await;
                (room_id, result)
            })
            .buffer_unordered(SCHEDULED_CLEANUP_CONCURRENCY)
            .collect()
            .await;

        let mut outcome = ScheduledCleanupOutcome::default();
        for (room_id, result) in results {
            match result {
                Ok(log) => {
                    outcome.rooms_succeeded += 1;
                    outcome.events_deleted += log.events_deleted as usize;
                }
                Err(e) => {
                    outcome.rooms_failed += 1;
                    warn!(error = %e, room_id = %room_id, "Failed to run cleanup for room");
                }
            }
        }

        info!(
            rooms_succeeded = outcome.rooms_succeeded,
            rooms_failed = outcome.rooms_failed,
            events_deleted = outcome.events_deleted,
            "Scheduled retention cleanups finished"
        );

        Ok(outcome)
    }

    /// See [`get_last_lifecycle_summary`].
    pub async fn get_last_lifecycle_summary(&self) -> Option<DataLifecycleCleanupSummary> {
        self.last_lifecycle_summary.read().await.clone()
    }

    /// See [`get_status_summary`].
    #[instrument(skip(self))]
    pub async fn get_status_summary(&self) -> Result<RetentionStatusSummary, ApiError> {
        let rooms_with_custom_policy = self
            .storage
            .count_room_policies()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to count room retention policies", e))?;
        let server_policy_enabled = self
            .storage
            .has_server_policy()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check server retention policy", e))?;
        let last_run = self.get_last_lifecycle_summary().await;

        Ok(RetentionStatusSummary { rooms_with_custom_policy, server_policy_enabled, last_run })
    }

    /// See [`run_data_lifecycle_cycle`].
    #[cfg(feature = "beacons")]
    #[instrument(skip(self, beacon_service, config))]
    pub async fn run_data_lifecycle_cycle(
        &self,
        beacon_service: &BeaconService,
        config: &RetentionConfig,
    ) -> DataLifecycleCleanupSummary {
        let started_ts = current_timestamp_millis();
        let started = Instant::now();
        let mut summary = DataLifecycleCleanupSummary { started_ts, ..Default::default() };

        self.cleanup_expired_events(&mut summary, config.archive.enabled).await;

        match beacon_service.cleanup_expired_beacons().await {
            Ok(count) => {
                summary.expired_beacons_deleted = count;
            }
            Err(error) => {
                summary.failed_tasks += 1;
                warn!(error = %error, started_ts, failed_tasks = summary.failed_tasks, "Failed to cleanup expired beacons");
            }
        }

        self.finish_lifecycle_cycle(&mut summary, config, started_ts, started).await
    }

    /// See [`run_data_lifecycle_cycle_no_beacons`].
    #[cfg(not(feature = "beacons"))]
    #[instrument(skip(self, config))]
    pub async fn run_data_lifecycle_cycle_no_beacons(&self, config: &RetentionConfig) -> DataLifecycleCleanupSummary {
        let started_ts = current_timestamp_millis();
        let started = Instant::now();
        let mut summary = DataLifecycleCleanupSummary { started_ts, ..Default::default() };

        self.cleanup_expired_events(&mut summary, config.archive.enabled).await;

        self.finish_lifecycle_cycle(&mut summary, config, started_ts, started).await
    }

    async fn cleanup_expired_events(&self, summary: &mut DataLifecycleCleanupSummary, archive_enabled: bool) {
        if archive_enabled {
            // ARCH-04: cold archive service owns export → verify → delete when enabled.
            return;
        }
        let started_ts = summary.started_ts;
        match self.run_scheduled_cleanups_detailed().await {
            Ok(outcome) => {
                summary.expired_events_deleted = outcome.events_deleted as u64;
                summary.failed_tasks += outcome.rooms_failed as u64;
            }
            Err(error) => {
                summary.failed_tasks += 1;
                warn!(error = %error, started_ts, failed_tasks = summary.failed_tasks, "Failed to run scheduled retention cleanups");
            }
        }
    }

    async fn finish_lifecycle_cycle(
        &self,
        summary: &mut DataLifecycleCleanupSummary,
        config: &RetentionConfig,
        started_ts: i64,
        started: Instant,
    ) -> DataLifecycleCleanupSummary {
        match self.cleanup_expired_uploads().await {
            Ok(count) => {
                summary.expired_uploads_deleted = count;
            }
            Err(error) => {
                summary.failed_tasks += 1;
                warn!(error = %error, started_ts, failed_tasks = summary.failed_tasks, "Failed to cleanup expired uploads");
            }
        }

        match self.cleanup_audit_events(config.audit_retention_days, started_ts).await {
            Ok(count) => {
                summary.expired_audit_events_deleted = count;
            }
            Err(error) => {
                summary.failed_tasks += 1;
                warn!(
                    error = %error,
                    started_ts,
                    audit_retention_days = config.audit_retention_days,
                    failed_tasks = summary.failed_tasks,
                    "Failed to cleanup expired audit events"
                );
            }
        }

        // F4: independent of `archive.enabled`; ttl=0 short-circuits before any SQL.
        match self.cleanup_membership_tombstones(config.membership_tombstone_ttl, started_ts).await {
            Ok(count) => {
                summary.expired_membership_tombstones_deleted = count;
            }
            Err(error) => {
                summary.failed_tasks += 1;
                warn!(
                    error = %error,
                    started_ts,
                    membership_tombstone_ttl = config.membership_tombstone_ttl,
                    failed_tasks = summary.failed_tasks,
                    "Failed to cleanup membership tombstones"
                );
            }
        }

        summary.duration_ms = started.elapsed().as_millis() as i64;
        summary.completed_ts = current_timestamp_millis();
        self.lifecycle_metrics.observe_cycle(summary);
        let result = summary.clone();
        *self.last_lifecycle_summary.write().await = Some(result.clone());

        info!(
            expired_events_deleted = result.expired_events_deleted,
            expired_beacons_deleted = result.expired_beacons_deleted,
            expired_uploads_deleted = result.expired_uploads_deleted,
            expired_audit_events_deleted = result.expired_audit_events_deleted,
            expired_membership_tombstones_deleted = result.expired_membership_tombstones_deleted,
            failed_tasks = result.failed_tasks,
            duration_ms = result.duration_ms,
            "Completed data lifecycle cleanup cycle"
        );

        result
    }

    async fn cleanup_expired_uploads(&self) -> Result<u64, ApiError> {
        self.chunked_upload_storage.cleanup_expired().await
    }

    async fn cleanup_audit_events(&self, retention_days: u64, now_ts: i64) -> Result<u64, ApiError> {
        let Some(cutoff_ts) = Self::cutoff_ts_from_days(now_ts, retention_days) else {
            return Ok(0);
        };

        self.audit_storage
            .delete_events_before(cutoff_ts)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to cleanup audit events", e))
    }

    async fn cleanup_membership_tombstones(&self, retention_days: u64, now_ts: i64) -> Result<u64, ApiError> {
        let Some(cutoff_ts) = Self::cutoff_ts_from_days(now_ts, retention_days) else {
            return Ok(0);
        };

        self.storage
            .delete_membership_tombstones_before(cutoff_ts)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to cleanup membership tombstones", e))
    }

    fn cutoff_ts_from_days(now_ts: i64, retention_days: u64) -> Option<i64> {
        if retention_days == 0 {
            return None;
        }

        let retention_ms = retention_days.saturating_mul(24 * 60 * 60 * 1000);
        Some(now_ts.saturating_sub(retention_ms.min(i64::MAX as u64) as i64))
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[cfg(test)]
mod db_tests;
