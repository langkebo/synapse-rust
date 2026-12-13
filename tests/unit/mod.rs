// Basic unit tests module
// Note: Some original test files have compilation issues that need to be fixed separately

// 测试代码按 Rust 测试惯例允许 unwrap/expect/panic（与 tests/integration/mod.rs 一致）；
// 生产 lib 代码仍受 [lints.clippy] 的严格约束。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "../common/mod.rs"]
mod common;

mod admin_extra_shape_only_tests;
mod admin_shape_only_tests;
mod api_optimized_features_tests;
mod api_test_ledger_source_tests;
mod app_service_shape_only_tests;
mod background_update_shape_only_tests;

mod canonical_json_vectors;
mod ci_test_scope_tests;
mod cleanup_schema_script_tests;
mod config_mount_tests;
mod db_readiness_probe_tests;
mod dead_field_guard_tests;
mod doc_credibility_guard_tests;

#[cfg(feature = "beacons")]
mod beacon_info_parse_tests;
mod captcha_shape_only_tests;
mod client_push_service_tests;
mod core_api_tests;
mod coverage_baseline_lowering_tests;
// 覆盖率车道的产出必须与「测试是否全绿」解耦：一条假红不许抹掉整份 lcov。
mod coverage_leg_resilience_tests;
// P2「提升到 30%」的台账：target 是目标不是下限（重贴下限 = 188 文件红），
// 牙齿在"达成即删 / 记账起点不得高于基线"两条判据上。
mod coverage_drift_attribution_tests;
mod coverage_ratchet_exemption_tests;
// PR 覆盖率车道：范围由 diff → crate 的映射决定，口径是"变更行下界"（不读合并基线）。
mod e2ee_shape_only_tests;
mod event_report_shape_only_tests;
// 结构守卫：每个 `impl EventWriter` 都必须覆盖 trait 的必需方法名。
// ⚠️ 只管「方法在不在」，管不了「方法体里少一行」——行为维度由
//    notifying_event_writer_wakeup_tests 覆盖。
mod event_writer_impl_coverage_tests;
mod federation_cache_shape_only_tests;
mod federation_device_list_writer_tests;
mod federation_shape_only_tests;
mod federation_state_pdu_tests;
mod friend_shape_only_tests;
mod key_rotation_route_tests;
mod key_rotation_service_tests;
mod ledger_export_tests;
mod ledger_fingerprint_tests;
mod matrix_json_contract_tests;
mod media_quota_shape_only_tests;
mod media_service_tests;
mod media_shape_only_tests;
mod metric_instrumentation_gate_tests;
mod migration_consistency_tests;
mod migration_replayability_guard_tests;
mod migration_search_path_tests;
mod mod_guard_tests;
mod module_shape_only_tests;
mod msc4108_rendezvous_route_tests;
mod msc_semantics_guard_tests;
mod msc_tests;
// 行为守卫：装饰器漏写 after_commit 时，sync 等待者不会被唤醒。
// 纯内存（InMemoryEventStore + EventNotifier 的 DashMap），不依赖数据库。
mod notifying_event_writer_wakeup_tests;
mod placeholder_scan_tests;
mod pr_coverage_lane_tests;
mod push_notification_route_tests;
mod push_provider_wiring_tests;
mod push_shape_only_tests;
mod rate_limit_shape_only_tests;
mod reactions_shape_only_tests;
mod refresh_token_shape_only_tests;
mod registration_token_shape_only_tests;
mod require_tests_ran_mechanism_tests;
mod retention_shape_only_tests;

mod room_summary_shape_only_tests;

mod sanitizer_golden_tests;
mod search_service_tests;
mod self_silencing_config_tests;
mod server_notification_shape_only_tests;
mod sliding_sync_shape_only_tests;
mod space_shape_only_tests;
mod telemetry_shape_only_tests;
mod test_db_url_convention_tests;
mod thread_shape_only_tests;
mod ts_order_tiebreak_tests;
mod unreferenced_item_guard_tests;

mod worker_shape_only_tests;
// L-3: explicit MSC4140 delayed-events path set pinned to the real route ledger.
mod worker_delayed_events_ownership_tests;

mod rendezvous_service_tests;
mod test_connection_budget_tests;
mod test_pagination_limit_clamp_tests;
mod typing_service_tests;
#[cfg(feature = "voice-extended")]
mod voice_service_tests;

#[cfg(feature = "voice-extended")]
mod voice_route_tests;

mod identity_service_tests;
mod sso_cas_tests;
mod sso_oidc_tests;

mod security_critical_tests;
mod security_signature_check_tests;

#[cfg(test)]
mod worker_coverage_tests;
mod worker_instance_naming_tests;
mod worker_load_balancing_tests;
mod worker_runtime_topology_tests;
mod worker_surface_gate_tests;
mod worker_topology_cli_tests;
mod worker_topology_deployment_tests;
mod worker_topology_metrics_tests;
mod worker_write_forwarding_two_instance_tests;
mod worker_write_stream_tests;

mod room_domain_refactor_tests;
mod schema_lifecycle_guard_tests;
mod services_remaining_domains_refactor_tests;
mod services_sync_domain_refactor_tests;
mod sqlx_dynamic_literal_guard_tests;
mod sqlx_ratio_gate_tests;
// D-75/D-76/D-77: the唯一 `.sqlx` 写入入口 + 那两个把 `synapse_test.public` 清空的
// DB 脚本（竞态栏杆与破坏性默认都有自证）。
mod placeholder_pool_tests;
mod sqlx_cache_tooling_guard_tests;
mod storage_admin_domain_refactor_tests;
mod storage_remaining_domains_refactor_tests;
mod sync_rate_limit_config_tests;
mod template_fingerprint_inputs_tests;
mod test_ddl_guard_tests;
mod test_fixture_error_handling_tests;
mod test_isolation_marker_convention_tests;
mod test_isolation_unification_tests;
mod test_schema_housekeeping_tests;

// P-096 route tests (12 files)
mod account_compat_route_tests;
mod assembly_route_tests;
mod auth_compat_route_tests;
mod burn_after_read_route_tests;
mod context_route_tests;
mod e2e_honesty_tests;
mod ephemeral_route_tests;
mod formatting_shape_only_tests;
mod gated_module_test_gate_tests;
mod guest_route_tests;
mod mock_fidelity_tests;
mod pagination_db_gate_tests;
mod pagination_gate_tests;
mod perf_gate_honesty_tests;
mod pinned_route_tests;
mod pr_benchmark_gate_tests;
mod room_access_route_tests;
// A6: no workflow `run:` block may pipe into `tee` without `set -o pipefail`
mod workflow_pipefail_tests;

// P-097: insta snapshot tests for security-sensitive endpoint response shapes
mod security_endpoint_snapshots_tests;

// P-099 service tests (8 files)
mod admin_server_service_tests;
mod container_service_tests;
mod event_broadcaster_tests;
mod event_service_tests;
mod server_notification_service_tests;
mod sync_helpers_tests;
mod u13_interop_fixture_tests;
mod user_service_tests;

// 缓存降级指标（命中率 / 降级率）的取数口径
mod degradation_metrics_tests;
