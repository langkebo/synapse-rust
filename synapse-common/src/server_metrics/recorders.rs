//! `ServerMetrics` 的指标记录辅助方法（认证 / DB / 缓存 / 联邦 / HTTP 等）。

use super::*;

impl ServerMetrics {
    /// Increments auth attempts counter and branches on `success` flag.
    pub fn record_auth_attempt(&self, success: bool) {
        self.auth_attempts_total.inc();
        if success {
            self.auth_success_total.inc();
        } else {
            self.auth_failures_total.inc();
        }
    }

    /// Increments total token validations; increments error counter on failure.
    pub fn record_token_validation(&self, success: bool) {
        self.token_validations_total.inc();
        if !success {
            self.token_validation_errors.inc();
        }
    }

    /// Increments the counter for rejected post-quantum hybrid downgrade attempts.
    pub fn record_pq_hybrid_downgrade_rejection(&self) {
        self.pq_hybrid_downgrade_rejections_total.inc();
    }

    /// Records a witness STH poll that could not be completed.
    pub fn record_key_transparency_gossip_poll_failure(&self) {
        self.key_transparency_gossip_poll_failures_total.inc();
    }

    /// Records one split-view observation and whether witness quorum confirmed it.
    pub fn record_key_transparency_split_view(&self, confirmed: bool) {
        self.key_transparency_split_view_observations_total.inc();
        if confirmed {
            self.key_transparency_split_view_confirmed_total.inc();
        }
    }

    /// Records the outcome of reporting split-view evidence to external notaries.
    pub fn record_key_transparency_notary_report(&self, success: bool) {
        if success {
            self.key_transparency_notary_reports_total.inc();
        } else {
            self.key_transparency_notary_report_errors_total.inc();
        }
    }

    /// Updates the gauge for the current local Key Transparency tree size.
    pub fn set_key_transparency_tree_size(&self, tree_size: u64) {
        self.key_transparency_tree_size.set(tree_size as f64);
    }

    /// Observes a DB query duration and increments error counter on failure.
    pub fn record_db_query(&self, duration_ms: f64, success: bool) {
        self.db_query_duration.observe(duration_ms);
        if !success {
            self.db_query_errors.inc();
        }
    }

    /// Observes a DB query duration without touching the error counter.
    ///
    /// Used by the `sqlx::query` tracing layer: sqlx reports per-statement
    /// duration but no success flag (see `DbQueryMetricsLayer`). Failures are
    /// counted separately at the `From<sqlx::Error> for ApiError` boundary.
    pub fn observe_db_query_duration(&self, duration_ms: f64) {
        self.db_query_duration.observe(duration_ms);
    }

    /// Sets pool connection counts, utilization, and health status.
    pub fn update_pool_metrics(&self, active: f64, idle: f64, utilization: f64, is_healthy: bool) {
        self.db_connections_active.set(active);
        self.db_connections_idle.set(idle);
        self.pool_utilization.set(utilization);
        self.pool_health_status.set(if is_healthy { 1.0 } else { 0.0 });
    }

    /// Increments hit or miss counter based on `hit` flag.
    pub fn record_cache_operation(&self, hit: bool) {
        if hit {
            self.cache_hits_total.inc();
        } else {
            self.cache_misses_total.inc();
        }
    }

    /// Increments federation request counter and records duration.
    ///
    /// `success` describes the **outbound exchange**, not signature validity:
    /// a failure increments [`federation_request_errors_total`](Self::federation_request_errors_total).
    /// Signature failures are recorded by [`record_federation_signature_verification`]
    /// (Self::record_federation_signature_verification) instead — mixing the two made
    /// `federation_signature_errors` count DNS timeouts as signature problems.
    pub fn record_federation_request(&self, duration_ms: f64, success: bool) {
        self.federation_requests_total.inc();
        self.federation_request_duration.observe(duration_ms);
        if !success {
            self.federation_request_errors_total.inc();
        }
    }

    /// Increments verification counter and branches on success.
    pub fn record_federation_signature_verification(&self, success: bool) {
        self.federation_signature_verifications.inc();
        if !success {
            self.federation_signature_errors.inc();
        }
    }

    /// Increments the federation replay-attack blocked counter.
    pub fn record_replay_attack_blocked(&self) {
        self.federation_replay_attacks_blocked.inc();
    }

    /// Increments HTTP request counter, records duration, and increments error counter on failure.
    pub fn record_http_request(&self, duration_ms: f64, success: bool) {
        self.http_requests_total.inc();
        self.http_request_duration.observe(duration_ms);
        if !success {
            self.http_request_errors_total.inc();
        }
    }

    /// 记录某个 stream 的当前位置（`synapse_storage_stream_current_position`）。
    pub fn set_stream_position(&self, stream: StreamPosition, position: i64) {
        self.storage_stream_current_position.set(&[stream.label()], position as f64);
    }

    /// Increments the in-flight HTTP request gauge.
    pub fn http_request_started(&self) {
        self.http_active_requests.inc();
    }

    /// Decrements the in-flight HTTP request gauge.
    pub fn http_request_finished(&self) {
        self.http_active_requests.dec();
    }

    /// Increments the appropriate security validation error counter on failure.
    pub fn record_security_validation(&self, validation_type: SecurityValidationType, success: bool) {
        if !success {
            match validation_type {
                SecurityValidationType::Jwt => self.security_jwt_validation_errors.inc(),
                SecurityValidationType::Origin => self.security_origin_validation_errors.inc(),
                SecurityValidationType::Timestamp => self.security_timestamp_validation_errors.inc(),
            }
        }
    }

    /// Increments the named room-operation counter and records duration.
    pub fn record_room_operation(&self, op: &str, duration_ms: f64, success: bool) {
        match op {
            "create" => self.room_creates_total.inc(),
            "join" => self.room_joins_total.inc(),
            "leave" => self.room_leaves_total.inc(),
            _ => {}
        }
        self.room_operation_duration.observe(duration_ms);
        let _ = success;
    }

    /// Increments sync request counter and records duration.
    pub fn record_sync_request(&self, duration_ms: f64, success: bool) {
        self.sync_requests_total.inc();
        self.sync_duration.observe(duration_ms);
        let _ = success;
    }

    /// Increments messages-sent counter and records send duration.
    pub fn record_message_send(&self, duration_ms: f64, success: bool) {
        self.messages_sent_total.inc();
        self.message_send_duration.observe(duration_ms);
        let _ = success;
    }

    /// Increments presence update counter and records sync duration.
    pub fn record_presence_update(&self, duration_ms: f64) {
        self.presence_updates_total.inc();
        self.presence_sync_duration.observe(duration_ms);
    }

    /// Increments state-group resolve counter and records duration.
    pub fn record_state_group_resolve(&self, duration_ms: f64) {
        self.state_group_resolves_total.inc();
        self.state_group_resolve_duration.observe(duration_ms);
    }

    /// Increments total CSRF validations; increments failure counter on failure.
    pub fn record_csrf_validation(&self, success: bool) {
        self.csrf_validations_total.inc();
        if !success {
            self.csrf_validation_failures_total.inc();
        }
    }

    /// Record one Megolm session-key share operation.
    ///
    /// `db_duration_ms` is the database round-trip latency. `cache_duration_ms`
    /// is the best-effort cache write latency. `success` indicates whether
    /// the database write succeeded (cache failures are recorded separately
    /// via `record_megolm_share_cache_error`).
    pub fn record_megolm_share(&self, recipients: usize, db_duration_ms: f64, cache_duration_ms: f64, success: bool) {
        self.megolm_share_total.inc();
        if success {
            self.megolm_share_recipients_total.inc_by(recipients as u64);
            self.megolm_share_db_duration_ms.observe(db_duration_ms);
            self.megolm_share_cache_duration_ms.observe(cache_duration_ms);
        } else {
            self.megolm_share_db_errors_total.inc();
        }
    }

    /// Record a cache write failure during Megolm share.
    pub fn record_megolm_share_cache_error(&self) {
        self.megolm_share_cache_errors_total.inc();
    }

    /// 记录一次客户端访问中间件拒绝；`mode` 为 `audit`/`app_only`，`reason` 为错误码或具体拒绝原因。
    pub fn record_client_access_rejection(&self, mode: &str, reason: &str) {
        self.client_access_rejections_total.observe(&[mode, reason]);
    }

    /// 记录一次客户端 Proof 校验耗时（毫秒）。
    pub fn record_client_access_proof_verification(&self, duration_ms: f64) {
        self.client_access_proof_verification_duration_ms.observe(duration_ms);
    }

    /// 更新当前 active 客户端安装数。
    pub fn update_client_access_active_installations(&self, count: i64) {
        self.client_access_active_installations.set(count as f64);
    }

    /// 记录一次应用证明验证服务调用。
    pub fn record_client_access_attestation_verifier_call(&self) {
        self.client_access_attestation_verifier_calls_total.inc();
    }

    /// 记录一次应用证明验证结果缓存命中。
    pub fn record_client_access_attestation_cache_hit(&self) {
        self.client_access_attestation_cache_hits_total.inc();
    }

    /// 记录一次应用证明失败/临时不可用，`reason` 为稳定短标签。
    pub fn record_client_access_attestation_failure(&self, reason: &str) {
        self.client_access_attestation_failures_total.observe(&[reason]);
    }

    /// 记录一次客户端绑定冲突，`reason` 为稳定短标签。
    pub fn record_client_access_binding_conflict(&self, reason: &str) {
        self.client_access_binding_conflicts_total.observe(&[reason]);
    }

    /// 记录一次设备密钥 backing 上报。
    pub fn record_client_access_key_backing(&self, backing: &str) {
        self.client_access_key_backing_reports_total.observe(&[backing]);
    }

    /// 更新指向已移除/未知旧 kid 的残留绑定数量。
    pub fn update_client_access_old_kid_bindings(&self, count: i64) {
        self.client_access_old_kid_bindings.set(count.max(0) as f64);
    }

    /// 记录一次绑定清理结果：成功时累加删除数量，失败时递增失败计数。
    pub fn record_client_access_binding_cleanup(&self, deleted: u64, success: bool) {
        if success {
            if deleted > 0 {
                self.client_access_binding_cleanup_deleted_total.inc_by(deleted);
            }
        } else {
            self.client_access_binding_cleanup_failures_total.inc();
        }
    }

    /// 记录一次 Token 签名密钥轮换，`kind` 为 `normal` 或 `emergency`。
    pub fn record_client_access_key_rotation(&self, kind: &str) {
        self.client_access_key_rotations_total.observe(&[kind]);
    }

    /// Record a Megolm session-key read for a recipient.
    ///
    /// `result` is a free-form label (e.g. `"hit"`, `"miss_db_hit"`,
    /// `"miss_db_miss"`) that callers can use to slice the counter.
    pub fn record_megolm_session_key_read(&self, result: &str, duration_ms: f64) {
        self.megolm_session_key_read_total.inc();
        self.megolm_session_key_read_duration_ms.observe(duration_ms);
        // Result label is intentionally accepted for future label-aware
        // collectors; the current Counter stores a single aggregate. Avoid
        // unused-variable warnings while keeping the call site readable.
        let _ = result;
    }
}
