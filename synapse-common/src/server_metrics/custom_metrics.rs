//! 自定义业务指标记录与汇总快照。

use super::*;

impl ServerMetrics {
    // ========================================================================
    // NEW HELPER METHODS FOR CUSTOM METRICS (2026-09-30)
    // Phase 1 implementation from prometheus-custom-metrics.md
    // ========================================================================

    /// Records message delivery latency (simple version).
    ///
    /// Call site: `MessagingService::send_message` (the single funnel for every
    /// client send, including the transactional-dedup path).
    pub fn record_message_delivery(&self, duration_sec: f64) {
        self.message_delivery_latency.observe(duration_sec);
    }

    /// Sets current message queue depth.
    ///
    /// Call site: the worker heartbeat (`heartbeat_load_stats` in
    /// `src/bin/synapse_worker.rs`), from the Redis task queue's pending count.
    /// A single-process deployment runs no worker and therefore reports no
    /// sample (the alert stays silent instead of reading a fake `0`).
    pub fn set_message_queue_depth(&self, depth: f64) {
        self.message_queue_depth.set(depth);
    }

    /// Records room creation duration (simple version).
    ///
    /// Call site: `LifecycleService::create_room` (the instrumentation wrapper
    /// around `create_room_inner`).
    pub fn record_room_creation(&self, duration_sec: f64) {
        self.room_creation_duration.observe(duration_sec);
    }

    /// Records E2EE handshake duration (simple version).
    ///
    /// Call site: `DeviceKeysService::claim_keys` — the client key-claim round
    /// trip that establishes Olm sessions between devices.
    pub fn record_e2ee_handshake(&self, duration_sec: f64) {
        self.e2ee_handshake_duration.observe(duration_sec);
    }

    /// Records unified room operation with granular labels.
    ///
    /// # Arguments
    /// * `operation` - Operation type: "create", "join", "leave", "upgrade", "forget"
    /// * `outcome` - Outcome: "success", "already_exists", "error", "forbidden"
    /// * `room_version` - Room version: "10", "11", "12", "unknown"
    /// * `visibility` - Visibility: "public", "private"
    /// * `error_type` - Error type if applicable: "M_FORBIDDEN", "M_INVALID_ROOM_ID", "M_UNKNOWN", "other"
    ///
    /// Call site: `LifecycleService::create_room` (operation `create`; the
    /// outcome/error_type come from the `ApiResult` the inner body returned).
    pub fn record_room_operation_labeled(
        &self,
        operation: &str,
        outcome: &str,
        room_version: &str,
        visibility: &str,
        error_type: &str,
    ) {
        self.room_operations_total.observe(&[operation, outcome, room_version, visibility, error_type]);
    }

    /// Records cache operation with cache_type, backend, operation, and result labels.
    ///
    /// # Arguments
    /// * `cache_type` - Type of cache: "room_state", "event_body", "membership", "user_profile"
    /// * `backend` - Backend used: "redis", "memory", "hybrid"
    /// * `operation` - Operation performed: "get", "set", "delete", "invalidate"
    /// * `result` - Result of operation: "hit", "miss", "success", "error"
    ///
    /// Call site: `CacheManager::record_cache_operation`, invoked from the
    /// single-key `get`/`get_checked`/`set`/`set_checked`/`delete` paths.
    pub fn record_cache_operation_labeled(&self, cache_type: &str, backend: &str, operation: &str, result: &str) {
        self.cache_operations_total.observe(&[cache_type, backend, operation, result]);
    }

    /// Returns the underlying [`MetricsCollector`] for direct registration of additional metrics.
    pub fn get_collector(&self) -> &Arc<MetricsCollector> {
        &self.collector
    }

    /// Reads all counter values and returns a snapshot [`MetricsSummary`].
    pub fn get_summary(&self) -> MetricsSummary {
        MetricsSummary {
            auth_attempts: self.auth_attempts_total.get(),
            auth_failures: self.auth_failures_total.get(),
            auth_success: self.auth_success_total.get(),
            token_validations: self.token_validations_total.get(),
            token_errors: self.token_validation_errors.get(),
            cache_hits: self.cache_hits_total.get(),
            cache_misses: self.cache_misses_total.get(),
            cache_hit_rate: self.calculate_cache_hit_rate(),
            federation_requests: self.federation_requests_total.get(),
            federation_errors: self.federation_request_errors_total.get(),
            replay_attacks_blocked: self.federation_replay_attacks_blocked.get(),
            http_requests: self.http_requests_total.get(),
            http_errors: self.http_request_errors_total.get(),
            db_errors: self.db_query_errors.get(),
            room_creates: self.room_creates_total.get(),
            room_joins: self.room_joins_total.get(),
            room_leaves: self.room_leaves_total.get(),
            sync_requests: self.sync_requests_total.get(),
            messages_sent: self.messages_sent_total.get(),
            presence_updates: self.presence_updates_total.get(),
            state_group_resolves: self.state_group_resolves_total.get(),
            csrf_validations: self.csrf_validations_total.get(),
            csrf_validation_failures: self.csrf_validation_failures_total.get(),
            // NEW CUSTOM METRICS SUMMARIES (2026-09-30)
            // Note: These dynamic counters cannot be easily summarized; removed from MetricsSummary
            // Use Prometheus directly for labeled metric aggregation.
            room_operations_total: 0,
            cache_operations_total: 0,
        }
    }

    fn calculate_cache_hit_rate(&self) -> f64 {
        let hits = self.cache_hits_total.get();
        let misses = self.cache_misses_total.get();
        let total = hits + misses;
        if total == 0 {
            0.0
        } else {
            (hits as f64 / total as f64) * 100.0
        }
    }
}
