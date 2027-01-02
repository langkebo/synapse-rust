//! `ServerMetrics::new` 的指标注册逻辑。

use super::*;
use std::collections::HashMap;

impl ServerMetrics {
    /// Creates a new ServerMetrics handle, registering all counters/gauges/histograms with `collector`.
    pub fn new(collector: Arc<MetricsCollector>) -> Self {
        Self {
            auth_attempts_total: collector
                .register_counter_with_labels("auth_attempts_total".to_string(), Self::labels(&[("type", "attempt")])),
            auth_failures_total: collector
                .register_counter_with_labels("auth_failures_total".to_string(), Self::labels(&[("type", "failure")])),
            auth_success_total: collector
                .register_counter_with_labels("auth_success_total".to_string(), Self::labels(&[("type", "success")])),
            token_validations_total: collector.register_counter("token_validations_total".to_string()),
            token_validation_errors: collector.register_counter("token_validation_errors".to_string()),
            pq_hybrid_downgrade_rejections_total: collector
                .register_counter("pq_hybrid_downgrade_rejections_total".to_string()),
            key_transparency_gossip_poll_failures_total: collector
                .register_counter("key_transparency_gossip_poll_failures_total".to_string()),
            key_transparency_split_view_observations_total: collector
                .register_counter("key_transparency_split_view_observations_total".to_string()),
            key_transparency_split_view_confirmed_total: collector
                .register_counter("key_transparency_split_view_confirmed_total".to_string()),
            key_transparency_notary_reports_total: collector
                .register_counter("key_transparency_notary_reports_total".to_string()),
            key_transparency_notary_report_errors_total: collector
                .register_counter("key_transparency_notary_report_errors_total".to_string()),
            key_transparency_tree_size: collector.register_gauge("key_transparency_tree_size".to_string()),

            db_query_duration: collector
                .register_histogram_with_labels("db_query_duration_ms".to_string(), Self::labels(&[("unit", "ms")])),
            db_connections_active: collector.register_gauge("db_connections_active".to_string()),
            db_connections_idle: collector.register_gauge("db_connections_idle".to_string()),
            db_query_errors: collector.register_counter("db_query_errors".to_string()),
            db_transaction_duration: collector.register_histogram_with_labels(
                "db_transaction_duration_ms".to_string(),
                Self::labels(&[("unit", "ms")]),
            ),

            cache_hits_total: collector
                .register_counter_with_labels("cache_hits_total".to_string(), Self::labels(&[("result", "hit")])),
            cache_misses_total: collector
                .register_counter_with_labels("cache_misses_total".to_string(), Self::labels(&[("result", "miss")])),
            cache_evictions_total: collector.register_counter("cache_evictions_total".to_string()),
            cache_errors: collector.register_counter("cache_errors".to_string()),

            federation_requests_total: collector.register_counter("federation_requests_total".to_string()),
            federation_request_duration: collector.register_histogram_with_labels(
                "federation_request_duration_ms".to_string(),
                Self::labels(&[("unit", "ms")]),
            ),
            federation_signature_verifications: collector
                .register_counter("federation_signature_verifications".to_string()),
            federation_request_errors_total: collector.register_counter("federation_request_errors_total".to_string()),
            federation_signature_errors: collector.register_counter("federation_signature_errors".to_string()),
            federation_replay_attacks_blocked: collector
                .register_counter("federation_replay_attacks_blocked".to_string()),

            http_requests_total: collector.register_counter("http_requests_total".to_string()),
            http_request_duration: collector.register_histogram_with_labels(
                "http_request_duration_ms".to_string(),
                Self::labels(&[("unit", "ms")]),
            ),
            http_request_errors_total: collector.register_counter("http_request_errors_total".to_string()),
            http_active_requests: collector.register_gauge("http_active_requests".to_string()),

            security_jwt_validation_errors: collector.register_counter("security_jwt_validation_errors".to_string()),
            security_origin_validation_errors: collector
                .register_counter("security_origin_validation_errors".to_string()),
            security_timestamp_validation_errors: collector
                .register_counter("security_timestamp_validation_errors".to_string()),

            pool_utilization: collector.register_gauge("pool_utilization".to_string()),
            pool_health_status: collector.register_gauge("pool_health_status".to_string()),

            total_users: collector.register_gauge("synapse_total_users".to_string()),
            total_rooms: collector.register_gauge("synapse_total_rooms".to_string()),
            storage_stream_current_position: collector
                .create_dynamic_gauge_template("synapse_storage_stream_current_position".to_string(), vec!["stream"]),
            db_table_capacity: collector
                .create_dynamic_gauge_template("synapse_db_table_capacity".to_string(), vec!["table", "metric"]),

            dehydrated_device_cleanup_total: collector.register_counter("dehydrated_device_cleanup_total".to_string()),
            dehydrated_device_cleaned_total: collector.register_counter("dehydrated_device_cleaned_total".to_string()),
            dehydrated_device_cleanup_errors_total: collector
                .register_counter("dehydrated_device_cleanup_errors_total".to_string()),
            dehydrated_device_cleanup_duration: collector.register_histogram_with_labels(
                "dehydrated_device_cleanup_duration_ms".to_string(),
                Self::labels(&[("unit", "ms")]),
            ),

            room_creates_total: collector.register_counter("room_creates_total".to_string()),
            room_joins_total: collector.register_counter("room_joins_total".to_string()),
            room_leaves_total: collector.register_counter("room_leaves_total".to_string()),

            push_notifications_total: collector.register_counter("push_notifications_total".to_string()),
            push_notification_errors_total: collector.register_counter("push_notification_errors_total".to_string()),

            room_operation_duration: collector.register_histogram_with_labels(
                "room_operation_duration_ms".to_string(),
                Self::labels(&[("unit", "ms")]),
            ),

            sync_requests_total: collector.register_counter("sync_requests_total".to_string()),
            sync_duration: collector
                .register_histogram_with_labels("sync_duration_ms".to_string(), Self::labels(&[("unit", "ms")])),
            messages_sent_total: collector.register_counter("messages_sent_total".to_string()),
            message_send_duration: collector.register_histogram_with_labels(
                "message_send_duration_ms".to_string(),
                Self::labels(&[("unit", "ms")]),
            ),

            presence_updates_total: collector.register_counter("presence_updates_total".to_string()),
            presence_sync_duration: collector.register_histogram_with_labels(
                "presence_sync_duration_ms".to_string(),
                Self::labels(&[("unit", "ms")]),
            ),

            state_group_resolves_total: collector.register_counter("state_group_resolves_total".to_string()),
            state_group_resolve_duration: collector.register_histogram_with_labels(
                "state_group_resolve_duration_ms".to_string(),
                Self::labels(&[("unit", "ms")]),
            ),

            csrf_validations_total: collector.register_counter("csrf_validations_total".to_string()),
            csrf_validation_failures_total: collector.register_counter("csrf_validation_failures_total".to_string()),

            // S-6: EventNotifier Redis subscriber failure counter
            event_notifier_subscriber_failures_total: collector
                .register_counter("event_notifier_subscriber_failures_total".to_string()),

            // B7: 阅后即焚真删除（redaction）结果与扫描量
            burn: BurnMetrics::register(&collector),

            // RED-29: RTC 计数器（写入侧在 synapse-services/src/rtc/metrics.rs）
            rtc: RtcMetricsRecord::register(&collector),

            // ========================================================================
            // NEW CUSTOM METRICS REGISTRATION (2026-09-30)
            // Phase 1 implementation from prometheus-custom-metrics.md
            // ========================================================================

            // Message Delivery Metrics
            message_delivery_latency: collector.register_histogram_with_labels(
                "message_delivery_latency_seconds".to_string(),
                Self::labels(&[("unit", "seconds")]),
            ),
            message_queue_depth: collector.register_gauge("message_queue_depth".to_string()),

            // Room Creation Metrics
            room_creation_duration: collector.register_histogram_with_labels(
                "room_creation_duration_seconds".to_string(),
                Self::labels(&[("unit", "seconds")]),
            ),

            // E2EE Handshake Metrics
            e2ee_handshake_duration: collector.register_histogram_with_labels(
                "e2ee_handshake_duration_seconds".to_string(),
                Self::labels(&[("unit", "seconds")]),
            ),

            // Enhanced Operation Metrics — using DynamicCounterTemplate for runtime label binding
            room_operations_total: collector.create_dynamic_counter_template(
                "room_operations_total".to_string(),
                vec!["operation", "outcome", "room_version", "visibility", "error_type"],
            ),
            cache_operations_total: collector.create_dynamic_counter_template(
                "cache_operations_total".to_string(),
                vec!["cache_type", "backend", "operation", "result"],
            ),
            worker_write_forward_total: collector
                .create_dynamic_counter_template("worker_write_forward_total".to_string(), vec!["stream", "outcome"]),

            megolm_share_total: collector.register_counter("megolm_share_total".to_string()),
            megolm_share_recipients_total: collector.register_counter("megolm_share_recipients_total".to_string()),
            megolm_share_db_duration_ms: collector.register_histogram_with_labels(
                "megolm_share_db_duration_ms".to_string(),
                Self::labels(&[("unit", "ms")]),
            ),
            megolm_share_cache_duration_ms: collector.register_histogram_with_labels(
                "megolm_share_cache_duration_ms".to_string(),
                Self::labels(&[("unit", "ms")]),
            ),
            megolm_share_cache_errors_total: collector.register_counter("megolm_share_cache_errors_total".to_string()),
            megolm_share_db_errors_total: collector.register_counter("megolm_share_db_errors_total".to_string()),
            megolm_session_key_read_total: collector.register_counter("megolm_session_key_read_total".to_string()),
            megolm_session_key_read_duration_ms: collector.register_histogram_with_labels(
                "megolm_session_key_read_duration_ms".to_string(),
                Self::labels(&[("unit", "ms")]),
            ),

            client_access_rejections_total: collector
                .create_dynamic_counter_template("client_access_rejections_total".to_string(), vec!["mode", "reason"]),
            client_access_proof_verification_duration_ms: collector
                .register_histogram("client_access_proof_verification_duration_ms".to_string()),
            client_access_active_installations: collector
                .register_gauge("client_access_active_installations".to_string()),
            client_access_attestation_verifier_calls_total: collector
                .register_counter("client_access_attestation_verifier_calls_total".to_string()),
            client_access_attestation_cache_hits_total: collector
                .register_counter("client_access_attestation_cache_hits_total".to_string()),
            client_access_attestation_failures_total: collector.create_dynamic_counter_template(
                "client_access_attestation_failures_total".to_string(),
                vec!["reason"],
            ),
            client_access_binding_conflicts_total: collector
                .create_dynamic_counter_template("client_access_binding_conflicts_total".to_string(), vec!["reason"]),
            client_access_key_backing_reports_total: collector.create_dynamic_counter_template(
                "client_access_key_backing_reports_total".to_string(),
                vec!["backing"],
            ),
            client_access_old_kid_bindings: collector.register_gauge("client_access_old_kid_bindings".to_string()),
            client_access_binding_cleanup_deleted_total: collector
                .register_counter("client_access_binding_cleanup_deleted_total".to_string()),
            client_access_binding_cleanup_failures_total: collector
                .register_counter("client_access_binding_cleanup_failures_total".to_string()),
            client_access_key_rotations_total: collector
                .create_dynamic_counter_template("client_access_key_rotations_total".to_string(), vec!["kind"]),
            collector,
        }
    }

    fn labels(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }
}
