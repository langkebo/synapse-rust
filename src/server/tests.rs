use super::*;
use synapse_services::worker::types::WorkerType;
#[cfg(feature = "test-utils")]
use synapse_storage::application_service::{ApplicationServiceStorage, RegisterApplicationServiceRequest};
#[cfg(feature = "test-utils")]
use synapse_test_utils::prepare_shared_test_pool;
#[cfg(feature = "test-utils")]
use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};

#[test]
fn worker_replication_secret_check_skips_unmounted_surface() {
    // `docker/config/homeserver.yaml` ships `worker.enabled: false` with
    // `replication.http.enabled: true`; nothing is mounted there, so this gate
    // must not block startup even with no secret at all.
    let config = synapse_common::config::worker::WorkerConfig::default();
    assert!(!config.enabled);
    assert!(worker_replication_secret_check(&config).is_ok());
}

#[test]
fn worker_replication_secret_check_requires_a_secret_when_mounted_even_in_debug() {
    let mut config = synapse_common::config::worker::WorkerConfig { enabled: true, ..Default::default() };
    config.replication.http.enabled = true;

    let error = worker_replication_secret_check(&config).expect_err("mounted without a secret must be fatal");
    assert!(error.contains("neither worker.replication.http.secret"), "{error}");
}

// W-1: a debug build (e.g. `cargo build` artifact deployed by accident) must
// not start with a value that is published in this repository.
#[cfg(debug_assertions)]
#[test]
fn worker_replication_secret_check_rejects_published_values_in_debug_builds() {
    let mut config = synapse_common::config::worker::WorkerConfig { enabled: true, ..Default::default() };
    config.replication.http.enabled = true;

    for weak in ["test_worker_secret", "CHANGE_ME", "worker_replication_secret_2026"] {
        config.replication.http.secret = Some(weak.to_string());
        let error = worker_replication_secret_check(&config)
            .expect_err("published placeholder must be fatal even in debug builds");
        assert!(error.contains("known placeholder"), "{weak}: {error}");
    }
}

#[test]
fn dehydrated_device_cleanup_uses_minimum_interval() {
    assert_eq!(
        dehydrated_device_cleanup_interval(60),
        Duration::from_secs(MIN_DEHYDRATED_DEVICE_CLEANUP_INTERVAL_SECS)
    );
}

/// SEC-04：没配置任何凭据时必须是 `Disabled`（fail-closed），不能退回"匿名放行"。
#[test]
fn prometheus_auth_defaults_to_fail_closed() {
    assert_eq!(PrometheusAuth::resolve(None, false), PrometheusAuth::Disabled);
    assert!(!PrometheusAuth::Disabled.allows(None));
    assert!(!PrometheusAuth::Disabled.allows(Some("Bearer anything")));
}

/// SEC-04：`prometheus.public = true` 是唯一的匿名出口，且配置了 token 时 token 优先。
#[test]
fn prometheus_auth_public_is_explicit_and_token_wins() {
    assert_eq!(PrometheusAuth::resolve(None, true), PrometheusAuth::Public);
    assert!(PrometheusAuth::Public.allows(None));

    assert_eq!(PrometheusAuth::resolve(Some("s3cret".to_string()), true), PrometheusAuth::Token("s3cret".to_string()));
}

#[test]
fn prometheus_auth_token_requires_exact_bearer() {
    let auth = PrometheusAuth::resolve(Some("s3cret".to_string()), false);

    assert!(auth.allows(Some("Bearer s3cret")));
    assert!(!auth.allows(None));
    assert!(!auth.allows(Some("s3cret")));
    assert!(!auth.allows(Some("Bearer s3cret ")));
    assert!(!auth.allows(Some("Bearer wrong")));
    // Same length as the expected token: the constant-time comparison must
    // still reject it (regression for the非恒定时间 `==`).
    assert!(!auth.allows(Some("Bearer S3CRET")));
}

/// SEC-04 门禁：未配置凭据时 `GET /metrics` 必须 401（而不是 200 明文指标）。
#[tokio::test]
async fn metrics_endpoint_returns_401_when_no_credential_is_configured() {
    use tower::ServiceExt;

    let router = Router::new()
        .route("/metrics", get(|| async { "metrics" }))
        .layer(middleware::from_fn(prometheus_auth_middleware))
        .layer(Extension(PrometheusAuth::Disabled));

    let response = router
        .oneshot(
            axum::http::Request::builder().uri("/metrics").body(axum::body::Body::empty()).expect("request must build"),
        )
        .await
        .expect("router must respond");

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn metrics_endpoint_serves_when_public_is_opted_in() {
    use tower::ServiceExt;

    let router = Router::new()
        .route("/metrics", get(|| async { "metrics" }))
        .layer(middleware::from_fn(prometheus_auth_middleware))
        .layer(Extension(PrometheusAuth::Public));

    let response = router
        .oneshot(
            axum::http::Request::builder().uri("/metrics").body(axum::body::Body::empty()).expect("request must build"),
        )
        .await
        .expect("router must respond");

    assert_eq!(response.status(), StatusCode::OK);
}

#[test]
fn dehydrated_device_cleanup_uses_background_interval_when_larger() {
    assert_eq!(dehydrated_device_cleanup_interval(900), Duration::from_secs(900));
}

#[test]
fn global_maintenance_defaults_to_master_without_workers() {
    let config = synapse_common::config::worker::WorkerConfig::default();

    assert_eq!(global_maintenance_owner(&config), WorkerType::Master);
    assert!(should_run_global_maintenance(&config));
}

#[test]
fn global_maintenance_prefers_background_worker_when_present() {
    let mut config = synapse_common::config::worker::WorkerConfig {
        enabled: true,
        instance_name: "background_worker".to_string(),
        ..Default::default()
    };
    config.instance_map.insert(
        "background_worker".to_string(),
        synapse_common::config::worker::InstanceLocationConfig {
            host: "127.0.0.1".to_string(),
            port: 8105,
            tls: false,
        },
    );

    assert_eq!(global_maintenance_owner(&config), WorkerType::Background);
    assert!(should_run_global_maintenance(&config));
}

#[test]
fn master_skips_global_maintenance_when_background_worker_exists() {
    let mut config = synapse_common::config::worker::WorkerConfig {
        enabled: true,
        instance_name: "master".to_string(),
        ..Default::default()
    };
    config.instance_map.insert(
        "background_worker".to_string(),
        synapse_common::config::worker::InstanceLocationConfig {
            host: "127.0.0.1".to_string(),
            port: 8105,
            tls: false,
        },
    );

    assert_eq!(global_maintenance_owner(&config), WorkerType::Background);
    assert!(!should_run_global_maintenance(&config));
}

#[test]
fn render_appservice_scheduler_prometheus_metrics_includes_expected_series() {
    let summary = AppserviceSchedulerTelemetrySummary {
        total_services: 2,
        scheduler_available_services: 2,
        services_in_backoff: 1,
        services_capacity_limited: 1,
        services_with_pending_transactions: 1,
        total_pending_events: 7,
        total_pending_transactions: 3,
        total_success_count: 9,
        total_failure_count: 2,
        total_backoff_count: 1,
        total_capacity_limited_count: 4,
        total_in_flight_count: 5,
    };

    let rendered = render_appservice_scheduler_prometheus_metrics(&summary);

    assert!(rendered.contains("synapse_appservice_scheduler_total_services 2"));
    assert!(rendered.contains("synapse_appservice_scheduler_backoff_services 1"));
    assert!(rendered.contains("synapse_appservice_scheduler_pending_events 7"));
    assert!(rendered.contains("synapse_appservice_scheduler_in_flight_count 5"));
}

#[cfg(feature = "test-utils")]
#[tokio::test]
async fn render_appservice_scheduler_prometheus_metrics_reflects_recovery_summary() {
    #[cfg(test)]
    crate::test_exit_hook::ensure();
    let pool = prepare_shared_test_pool().await.expect("shared test pool should be available");
    let container = synapse_services::ServiceContainer::new_test_with_pool(pool.clone()).await;
    let manager = container.admin.modules.app_service_manager.clone();
    let scheduler = container.admin.modules.app_service_scheduler.clone();
    let storage = ApplicationServiceStorage::new(&pool);

    let failing_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&failing_server).await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(503)).up_to_n_times(1).mount(&failing_server).await;

    let healthy_txn_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&healthy_txn_server).await;

    let healthy_event_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&healthy_event_server).await;

    let scenario_id = current_timestamp_millis();
    let failing_as_id = format!("prometheus-recovery-failing-{scenario_id}");
    let healthy_txn_as_id = format!("prometheus-recovery-txn-{scenario_id}");
    let healthy_event_as_id = format!("prometheus-recovery-event-{scenario_id}");
    let healthy_event_room_id = format!("!prometheus-recovery-event-{scenario_id}:localhost");

    manager
        .register(RegisterApplicationServiceRequest {
            as_id: failing_as_id.clone(),
            url: Some(failing_server.uri()),
            as_token: format!("as_token_{failing_as_id}"),
            hs_token: format!("hs_token_{failing_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("prometheus transient failing bridge".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(serde_json::json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!prometheus-recovery-failing-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("failing appservice registration should succeed");

    manager
        .register(RegisterApplicationServiceRequest {
            as_id: healthy_txn_as_id.clone(),
            url: Some(healthy_txn_server.uri()),
            as_token: format!("as_token_{healthy_txn_as_id}"),
            hs_token: format!("hs_token_{healthy_txn_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("prometheus healthy txn bridge".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(serde_json::json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!prometheus-recovery-txn-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("healthy transaction appservice registration should succeed");

    manager
        .register(RegisterApplicationServiceRequest {
            as_id: healthy_event_as_id.clone(),
            url: Some(healthy_event_server.uri()),
            as_token: format!("as_token_{healthy_event_as_id}"),
            hs_token: format!("hs_token_{healthy_event_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("prometheus healthy event bridge".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(serde_json::json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!prometheus-recovery-event-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("healthy event appservice registration should succeed");

    storage
        .create_transaction(
            &failing_as_id,
            &format!("prometheus-recovery-failing-{scenario_id}"),
            &[serde_json::json!({"type": "m.room.message", "content": {"body": "fail once"}})],
        )
        .await
        .expect("failing pending transaction should be created");
    storage
        .create_transaction(
            &healthy_txn_as_id,
            &format!("prometheus-recovery-healthy-{scenario_id}"),
            &[serde_json::json!({"type": "m.room.message", "content": {"body": "healthy"}})],
        )
        .await
        .expect("healthy pending transaction should be created");

    for event_index in 0..60 {
        manager
            .push_event(
                &healthy_event_as_id,
                &healthy_event_room_id,
                "m.room.message",
                "@bridge:localhost",
                serde_json::json!({"msgtype": "m.text", "body": format!("prometheus-event-{event_index}")}),
                None,
            )
            .await
            .expect("healthy event enqueue should succeed");
    }

    scheduler.run_once().await.expect("prometheus recovery tick one should complete");
    // tick two 落在退避窗口内，会被跳过（不重投）。
    scheduler.run_once().await.expect("prometheus recovery tick two should complete");
    // 清空退避状态 = 退避窗口已过，避免真实 sleeping 4s 等窗口过期。
    scheduler.reset_recovery_state().await;
    scheduler.run_once().await.expect("prometheus recovery tick three should complete");

    let appservice_statistics = manager.get_statistics().await.expect("scheduler statistics should load");
    let summary = summarize_appservice_scheduler_metrics(&appservice_statistics);
    let rendered = render_appservice_scheduler_prometheus_metrics(&summary);

    assert_eq!(summary.total_services, 3);
    assert_eq!(summary.scheduler_available_services, 3);
    assert_eq!(summary.services_in_backoff, 0);
    assert_eq!(summary.services_with_pending_transactions, 0);
    assert_eq!(summary.total_pending_events, 0);
    assert_eq!(summary.total_pending_transactions, 0);
    assert_eq!(summary.total_success_count, 3);

    assert!(rendered.contains("synapse_appservice_scheduler_total_services 3"));
    assert!(rendered.contains("synapse_appservice_scheduler_available_services 3"));
    assert!(rendered.contains("synapse_appservice_scheduler_backoff_services 0"));
    assert!(rendered.contains("synapse_appservice_scheduler_pending_events 0"));
    assert!(rendered.contains("synapse_appservice_scheduler_pending_transactions 0"));
    assert!(rendered.contains("synapse_appservice_scheduler_success_count 3"));
}
