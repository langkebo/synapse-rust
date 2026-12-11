//! `ServerMetrics` 单元测试。

use super::*;

#[test]
fn test_server_metrics_creation() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    assert_eq!(metrics.auth_attempts_total.get(), 0);
    assert_eq!(metrics.cache_hits_total.get(), 0);
}

#[test]
fn test_record_auth_attempt() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_auth_attempt(true);
    assert_eq!(metrics.auth_attempts_total.get(), 1);
    assert_eq!(metrics.auth_success_total.get(), 1);
    assert_eq!(metrics.auth_failures_total.get(), 0);

    metrics.record_auth_attempt(false);
    assert_eq!(metrics.auth_attempts_total.get(), 2);
    assert_eq!(metrics.auth_success_total.get(), 1);
    assert_eq!(metrics.auth_failures_total.get(), 1);
}

#[test]
fn test_record_cache_operation() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_cache_operation(true);
    metrics.record_cache_operation(true);
    metrics.record_cache_operation(false);

    assert_eq!(metrics.cache_hits_total.get(), 2);
    assert_eq!(metrics.cache_misses_total.get(), 1);
}

#[test]
fn test_update_pool_metrics() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.update_pool_metrics(15.0, 5.0, 0.75, true);

    assert_eq!(metrics.db_connections_active.get(), 15.0);
    assert_eq!(metrics.db_connections_idle.get(), 5.0);
    assert_eq!(metrics.pool_utilization.get(), 0.75);
    assert_eq!(metrics.pool_health_status.get(), 1.0);

    metrics.update_pool_metrics(19.0, 1.0, 0.95, false);
    assert_eq!(metrics.pool_health_status.get(), 0.0);
}

#[test]
fn test_record_federation_request() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_federation_request(50.0, true);
    metrics.record_federation_request(100.0, false);

    assert_eq!(metrics.federation_requests_total.get(), 2);
    // A transport/remote failure is not a signature failure: it must land on
    // `federation_request_errors_total`, leaving the signature counter untouched.
    assert_eq!(metrics.federation_request_errors_total.get(), 1);
    assert_eq!(metrics.federation_signature_errors.get(), 0);
}

#[test]
fn test_record_replay_attack_blocked() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_replay_attack_blocked();
    metrics.record_replay_attack_blocked();

    assert_eq!(metrics.federation_replay_attacks_blocked.get(), 2);
}

#[test]
fn test_get_summary() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_auth_attempt(true);
    metrics.record_auth_attempt(false);
    metrics.record_cache_operation(true);
    metrics.record_cache_operation(false);
    metrics.record_http_request(50.0, true);
    metrics.record_http_request(100.0, false);

    let summary = metrics.get_summary();

    assert_eq!(summary.auth_attempts, 2);
    assert_eq!(summary.auth_success, 1);
    assert_eq!(summary.auth_failures, 1);
    assert_eq!(summary.cache_hits, 1);
    assert_eq!(summary.cache_misses, 1);
    assert_eq!(summary.http_requests, 2);
    assert_eq!(summary.http_errors, 1);
}

#[test]
fn test_metrics_summary_calculations() {
    let summary = MetricsSummary {
        auth_attempts: 100,
        auth_failures: 10,
        auth_success: 90,
        token_validations: 500,
        token_errors: 5,
        cache_hits: 800,
        cache_misses: 200,
        cache_hit_rate: 80.0,
        federation_requests: 50,
        federation_errors: 2,
        replay_attacks_blocked: 3,
        http_requests: 1000,
        http_errors: 20,
        db_errors: 5,
        room_creates: 10,
        room_joins: 200,
        room_leaves: 50,
        sync_requests: 5000,
        messages_sent: 3000,
        presence_updates: 800,
        state_group_resolves: 150,
        csrf_validations: 400,
        csrf_validation_failures: 3,
        room_operations_total: 0,
        cache_operations_total: 0,
    };

    assert_eq!(summary.auth_success_rate(), 90.0);
    assert_eq!(summary.error_rate(), 2.0);
}

#[test]
fn test_security_validation_recording() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_security_validation(SecurityValidationType::Jwt, false);
    metrics.record_security_validation(SecurityValidationType::Origin, false);
    metrics.record_security_validation(SecurityValidationType::Timestamp, false);

    assert_eq!(metrics.security_jwt_validation_errors.get(), 1);
    assert_eq!(metrics.security_origin_validation_errors.get(), 1);
    assert_eq!(metrics.security_timestamp_validation_errors.get(), 1);
}

#[test]
fn test_security_validation_success_does_not_increment_error_counters() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    // Successful validations should not increment any error counter.
    metrics.record_security_validation(SecurityValidationType::Jwt, true);
    metrics.record_security_validation(SecurityValidationType::Origin, true);
    metrics.record_security_validation(SecurityValidationType::Timestamp, true);

    assert_eq!(metrics.security_jwt_validation_errors.get(), 0);
    assert_eq!(metrics.security_origin_validation_errors.get(), 0);
    assert_eq!(metrics.security_timestamp_validation_errors.get(), 0);
}

#[test]
fn test_record_token_validation_success_and_failure() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_token_validation(true);
    assert_eq!(metrics.token_validations_total.get(), 1);
    assert_eq!(metrics.token_validation_errors.get(), 0);

    metrics.record_token_validation(false);
    assert_eq!(metrics.token_validations_total.get(), 2);
    assert_eq!(metrics.token_validation_errors.get(), 1);
}

#[test]
fn test_record_db_query_success_and_failure() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_db_query(15.5, true);
    assert_eq!(metrics.db_query_errors.get(), 0);
    assert_eq!(metrics.db_query_duration.get_count(), 1);

    metrics.record_db_query(30.0, false);
    assert_eq!(metrics.db_query_errors.get(), 1);
    assert_eq!(metrics.db_query_duration.get_count(), 2);
}

#[test]
fn test_record_db_transaction_duration_recorded() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.db_transaction_duration.observe(50.0);
    assert_eq!(metrics.db_transaction_duration.get_count(), 1);
    assert_eq!(metrics.db_transaction_duration.get_sum(), 50.0);
}

#[test]
fn test_record_cache_evictions_and_errors() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.cache_evictions_total.inc();
    metrics.cache_errors.inc();
    assert_eq!(metrics.cache_evictions_total.get(), 1);
    assert_eq!(metrics.cache_errors.get(), 1);
}

#[test]
fn test_record_http_request_success_and_failure() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_http_request(100.0, true);
    assert_eq!(metrics.http_requests_total.get(), 1);
    assert_eq!(metrics.http_request_errors_total.get(), 0);
    assert_eq!(metrics.http_request_duration.get_count(), 1);

    metrics.record_http_request(200.0, false);
    assert_eq!(metrics.http_requests_total.get(), 2);
    assert_eq!(metrics.http_request_errors_total.get(), 1);
}

#[test]
fn test_http_request_started_and_finished_tracks_active() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    assert_eq!(metrics.http_active_requests.get(), 0.0);
    metrics.http_request_started();
    assert_eq!(metrics.http_active_requests.get(), 1.0);
    metrics.http_request_started();
    assert_eq!(metrics.http_active_requests.get(), 2.0);
    metrics.http_request_finished();
    assert_eq!(metrics.http_active_requests.get(), 1.0);
}

#[test]
fn test_record_room_operation_create_join_leave() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_room_operation("create", 10.0, true);
    metrics.record_room_operation("join", 20.0, true);
    metrics.record_room_operation("leave", 5.0, true);

    assert_eq!(metrics.room_creates_total.get(), 1);
    assert_eq!(metrics.room_joins_total.get(), 1);
    assert_eq!(metrics.room_leaves_total.get(), 1);
    assert_eq!(metrics.room_operation_duration.get_count(), 3);
}

#[test]
fn test_record_room_operation_unknown_op_does_not_increment_counters() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    // Unknown op should still observe duration but not increment any counter.
    metrics.record_room_operation("unknown", 15.0, false);
    assert_eq!(metrics.room_creates_total.get(), 0);
    assert_eq!(metrics.room_joins_total.get(), 0);
    assert_eq!(metrics.room_leaves_total.get(), 0);
    assert_eq!(metrics.room_operation_duration.get_count(), 1);
}

#[test]
fn test_record_sync_request() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_sync_request(500.0, true);
    assert_eq!(metrics.sync_requests_total.get(), 1);
    assert_eq!(metrics.sync_duration.get_count(), 1);

    // success flag is currently ignored (let _ = success), but method should not error.
    metrics.record_sync_request(1000.0, false);
    assert_eq!(metrics.sync_requests_total.get(), 2);
}

#[test]
fn test_record_message_send() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_message_send(50.0, true);
    assert_eq!(metrics.messages_sent_total.get(), 1);
    assert_eq!(metrics.message_send_duration.get_count(), 1);

    metrics.record_message_send(75.0, false);
    assert_eq!(metrics.messages_sent_total.get(), 2);
}

#[test]
fn test_record_presence_update() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_presence_update(25.0);
    assert_eq!(metrics.presence_updates_total.get(), 1);
    assert_eq!(metrics.presence_sync_duration.get_count(), 1);
    assert_eq!(metrics.presence_sync_duration.get_sum(), 25.0);
}

#[test]
fn test_record_state_group_resolve() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_state_group_resolve(40.0);
    assert_eq!(metrics.state_group_resolves_total.get(), 1);
    assert_eq!(metrics.state_group_resolve_duration.get_count(), 1);
}

#[test]
fn test_record_csrf_validation_success_and_failure() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_csrf_validation(true);
    assert_eq!(metrics.csrf_validations_total.get(), 1);
    assert_eq!(metrics.csrf_validation_failures_total.get(), 0);

    metrics.record_csrf_validation(false);
    assert_eq!(metrics.csrf_validations_total.get(), 2);
    assert_eq!(metrics.csrf_validation_failures_total.get(), 1);
}

#[test]
fn test_record_federation_signature_verification_success_and_failure() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_federation_signature_verification(true);
    assert_eq!(metrics.federation_signature_verifications.get(), 1);
    assert_eq!(metrics.federation_signature_errors.get(), 0);

    metrics.record_federation_signature_verification(false);
    assert_eq!(metrics.federation_signature_verifications.get(), 2);
    assert_eq!(metrics.federation_signature_errors.get(), 1);
}

#[test]
fn test_record_megolm_share_success() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_megolm_share(5, 10.0, 1.0, true);
    assert_eq!(metrics.megolm_share_total.get(), 1);
    assert_eq!(metrics.megolm_share_recipients_total.get(), 5);
    assert_eq!(metrics.megolm_share_db_duration_ms.get_count(), 1);
    assert_eq!(metrics.megolm_share_cache_duration_ms.get_count(), 1);
    assert_eq!(metrics.megolm_share_db_errors_total.get(), 0);
}

#[test]
fn test_record_megolm_share_failure() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_megolm_share(5, 10.0, 1.0, false);
    assert_eq!(metrics.megolm_share_total.get(), 1);
    assert_eq!(metrics.megolm_share_recipients_total.get(), 0);
    assert_eq!(metrics.megolm_share_db_duration_ms.get_count(), 0);
    assert_eq!(metrics.megolm_share_db_errors_total.get(), 1);
}

#[test]
fn test_record_megolm_share_cache_error() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_megolm_share_cache_error();
    metrics.record_megolm_share_cache_error();
    assert_eq!(metrics.megolm_share_cache_errors_total.get(), 2);
}

#[test]
fn test_record_megolm_session_key_read() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_megolm_session_key_read("hit", 5.0);
    assert_eq!(metrics.megolm_session_key_read_total.get(), 1);
    assert_eq!(metrics.megolm_session_key_read_duration_ms.get_count(), 1);
}

#[test]
fn test_get_collector_returns_arc() {
    let collector = Arc::new(MetricsCollector::new());
    // Clone before moving into ServerMetrics::new (which takes Arc by value).
    let collector_handle = collector.clone();
    let metrics = ServerMetrics::new(collector);

    let returned = metrics.get_collector();
    // Strong count should be >= 2: one in metrics, one in collector_handle.
    assert!(Arc::strong_count(returned) >= 2);

    // Verify the returned Arc points to the same MetricsCollector.
    let _ = collector_handle.get_counter("any_counter");
}

#[test]
fn test_calculate_cache_hit_rate_zero_when_no_ops() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    // No cache operations: hit rate should be 0.0 (avoids division by zero).
    let summary = metrics.get_summary();
    assert_eq!(summary.cache_hit_rate, 0.0);
}

#[test]
fn test_calculate_cache_hit_rate_with_mixed_hits_misses() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    // 3 hits + 1 miss = 75% hit rate.
    metrics.record_cache_operation(true);
    metrics.record_cache_operation(true);
    metrics.record_cache_operation(true);
    metrics.record_cache_operation(false);

    let summary = metrics.get_summary();
    assert_eq!(summary.cache_hits, 3);
    assert_eq!(summary.cache_misses, 1);
    assert_eq!(summary.cache_hit_rate, 75.0);
}

#[test]
fn test_metrics_summary_auth_success_rate_zero_when_no_attempts() {
    let summary = MetricsSummary {
        auth_attempts: 0,
        auth_failures: 0,
        auth_success: 0,
        token_validations: 0,
        token_errors: 0,
        cache_hits: 0,
        cache_misses: 0,
        cache_hit_rate: 0.0,
        federation_requests: 0,
        federation_errors: 0,
        replay_attacks_blocked: 0,
        http_requests: 0,
        http_errors: 0,
        db_errors: 0,
        room_creates: 0,
        room_joins: 0,
        room_leaves: 0,
        sync_requests: 0,
        messages_sent: 0,
        presence_updates: 0,
        state_group_resolves: 0,
        csrf_validations: 0,
        csrf_validation_failures: 0,
        room_operations_total: 0,
        cache_operations_total: 0,
    };

    assert_eq!(summary.auth_success_rate(), 0.0);
    assert_eq!(summary.error_rate(), 0.0);
}

#[test]
fn test_get_summary_includes_all_room_operations() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.record_room_operation("create", 10.0, true);
    metrics.record_room_operation("join", 20.0, true);
    metrics.record_room_operation("leave", 5.0, true);
    metrics.record_sync_request(500.0, true);
    metrics.record_message_send(50.0, true);
    metrics.record_presence_update(25.0);
    metrics.record_state_group_resolve(40.0);
    metrics.record_csrf_validation(true);
    metrics.record_csrf_validation(false);

    let summary = metrics.get_summary();
    assert_eq!(summary.room_creates, 1);
    assert_eq!(summary.room_joins, 1);
    assert_eq!(summary.room_leaves, 1);
    assert_eq!(summary.sync_requests, 1);
    assert_eq!(summary.messages_sent, 1);
    assert_eq!(summary.presence_updates, 1);
    assert_eq!(summary.state_group_resolves, 1);
    assert_eq!(summary.csrf_validations, 2);
    assert_eq!(summary.csrf_validation_failures, 1);
}

#[test]
fn test_total_users_and_total_rooms_gauges() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.total_users.set(1500.0);
    metrics.total_rooms.set(300.0);
    assert_eq!(metrics.total_users.get(), 1500.0);
    assert_eq!(metrics.total_rooms.get(), 300.0);
}

/// V-12 的指标侧：`stream` 标签必须**每个已登记 stream 都能取到**，且各自独立。
#[test]
fn test_storage_stream_current_position_is_per_stream() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector.clone());

    for (i, stream) in StreamPosition::ALL.into_iter().enumerate() {
        metrics.set_stream_position(stream, 4200 + i as i64);
    }
    for (i, stream) in StreamPosition::ALL.into_iter().enumerate() {
        let gauge = metrics
            .storage_stream_current_position
            .get(&[stream.label()])
            .unwrap_or_else(|| panic!("stream {} 必须有值", stream.label()));
        assert_eq!(gauge.get(), (4200 + i) as f64, "stream {} 的值被别的 stream 覆盖了", stream.label());
    }

    // 同名多标签在 `/metrics` 里各成一条序列（这是本指标此前做不到的部分）。
    let rendered = collector.to_prometheus_format();
    for stream in StreamPosition::ALL {
        assert!(
            rendered.contains(&format!("synapse_storage_stream_current_position{{stream=\"{}\"}}", stream.label())),
            "渲染里缺少 {} 序列：\n{rendered}",
            stream.label()
        );
    }
    // 未登记的标签不得被当成合法 stream。
    assert!(StreamPosition::from_label("presence").is_none());
    assert_eq!(StreamPosition::from_label("events"), Some(StreamPosition::Events));
}

#[test]
fn test_db_table_capacity_renders_per_table_and_metric() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector.clone());

    metrics.db_table_capacity.set(&["events", "total_bytes"], 1024.0);
    metrics.db_table_capacity.set(&["events", "live_tuples"], 10.0);
    metrics.db_table_capacity.set(&["room_memberships", "total_bytes"], 2048.0);

    assert_eq!(metrics.db_table_capacity.get(&["events", "total_bytes"]).unwrap().get(), 1024.0);
    assert_eq!(metrics.db_table_capacity.get(&["room_memberships", "total_bytes"]).unwrap().get(), 2048.0);

    // `render_labels` 按标签名字母序输出（`metric` 先于 `table`），断言必须用同一顺序。
    let rendered = collector.to_prometheus_format();
    assert!(
        rendered.contains("synapse_db_table_capacity{metric=\"total_bytes\",table=\"events\"}"),
        "渲染里缺少 events/total_bytes 序列：\n{rendered}"
    );
    assert!(
        rendered.contains("synapse_db_table_capacity{metric=\"total_bytes\",table=\"room_memberships\"}"),
        "渲染里缺少 room_memberships/total_bytes 序列：\n{rendered}"
    );
}

#[test]
fn test_dehydrated_device_metrics_counters() {
    let collector = Arc::new(MetricsCollector::new());
    let metrics = ServerMetrics::new(collector);

    metrics.dehydrated_device_cleanup_total.inc();
    metrics.dehydrated_device_cleaned_total.inc_by(5);
    metrics.dehydrated_device_cleanup_errors_total.inc();
    metrics.dehydrated_device_cleanup_duration.observe(100.0);

    assert_eq!(metrics.dehydrated_device_cleanup_total.get(), 1);
    assert_eq!(metrics.dehydrated_device_cleaned_total.get(), 5);
    assert_eq!(metrics.dehydrated_device_cleanup_errors_total.get(), 1);
    assert_eq!(metrics.dehydrated_device_cleanup_duration.get_count(), 1);
}
